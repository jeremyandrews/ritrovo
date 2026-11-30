//! Comment notices to a conference's subscribers: one per subscriber, mailed
//! at once or kept for a daily digest (STATUS 37.6, P11 and P12).
//!
//! # The path a notice takes
//!
//! 1. **`tap_comment_insert`** ([`on_comment_insert`]). A published comment on
//!    a published conference on Live enqueues one job on this plugin's
//!    `ritrovo_notifications` queue for every subscriber except the commenter.
//!    Nothing is decided about delivery here: the tap runs inside the request
//!    that posted the comment, and one job per recipient is what the kernel's
//!    mail contract asks for (`trovato_sdk::host::mail_send_to_user`).
//! 2. **`tap_queue_worker`** ([`work`]). Each job checks again that the
//!    comment is still published, the conference still on Live and the member
//!    still subscribed, then either mails the member now (preference "each
//!    comment", the default) or stores the notice in `pending_notifications`
//!    for the digest (preference "daily digest").
//! 3. **`tap_cron`** ([`digest`]). Once per UTC day per member, the stored
//!    notices from before today go out as one mail and are deleted. A run that
//!    finds nothing sends nothing.
//!
//! # What a notice may say
//!
//! Only what the recipient could read on the page: a comment the kernel
//! publishes (`status = 1`) on a published conference on Live, which every
//! signed-in member may view. Each step re-checks it, so a comment unpublished
//! or a conference pulled back to an internal stage between the post and the
//! send is never mailed, and a stored notice about one is dropped from the
//! digest. A comment that lands unpublished, awaiting moderation, notifies
//! nobody: approving it later fires `tap_comment_update`, which is not this
//! row's.
//!
//! # Idempotency of the digest
//!
//! The kernel's built-in cron timer and `/cron/{key}` share one lock, and this
//! does not rely on it. Before mailing a member, a run inserts
//! `(user_id, today)` into `ritrovo_notify_digest_sent`, whose primary key is
//! the pair, and goes on only when its insert wrote the row. Two runs that
//! overlap both try; one gets the row and sends; the other gets zero rows and
//! sends nothing. A send that fails for a reason that may pass (a full rate
//! limit bucket, no mail transport) gives the claim back, so the next run tries
//! again; one the member asked for (they unsubscribed from this plugin's mail)
//! keeps it and drops the notices.

use trovato_sdk::host;
use trovato_sdk::host_errors;
use trovato_sdk::types::LIVE_STAGE_UUID;

use crate::web;

/// The one kind of notice there is today. Stored in `event_type` so the table
/// can carry a second kind (a conference's dates changing, P9) without a
/// migration.
pub const COMMENT_EVENT: &str = "comment";

/// The member's choice. No row means [`Mode::Each`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Mail each comment as it is posted.
    Each,
    /// Keep them for one mail a day.
    Daily,
}

impl Mode {
    /// The stored value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Each => "each",
            Self::Daily => "daily",
        }
    }

    /// The stored value back, `None` for anything else.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "each" => Some(Self::Each),
            "daily" => Some(Self::Daily),
            _ => None,
        }
    }
}

/// One job on the queue: who to tell about which comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub user_id: String,
    pub item_id: String,
    pub comment_id: String,
}

impl Job {
    /// The payload as it is queued.
    pub fn payload(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": COMMENT_EVENT,
            "user_id": self.user_id,
            "item_id": self.item_id,
            "comment_id": self.comment_id,
        })
    }

    /// A payload back, `None` when it is not one this plugin queued: a job
    /// with a missing or malformed id is dropped rather than retried.
    pub fn from_payload(payload: &serde_json::Value) -> Option<Self> {
        if payload.get("kind").and_then(|v| v.as_str()) != Some(COMMENT_EVENT) {
            return None;
        }
        let id = |key: &str| {
            payload
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|v| web::is_uuid(v))
                .map(str::to_string)
        };
        Some(Self {
            user_id: id("user_id")?,
            item_id: id("item_id")?,
            comment_id: id("comment_id")?,
        })
    }
}

/// What a notice says about one comment, read fresh from the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub item_id: String,
    pub comment_id: String,
    pub title: String,
    pub author: String,
    pub subject: String,
    pub excerpt: String,
}

// ─── 1. tap_comment_insert ────────────────────────────────────────────

/// Enqueue one notice per subscriber other than the commenter. Returns how
/// many were queued, for the tap's answer.
pub fn on_comment_insert(comment: &serde_json::Value) -> usize {
    let text = |key: &str| comment.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let (comment_id, item_id, author_id) = (text("id"), text("item_id"), text("author_id"));
    if !(web::is_uuid(comment_id) && web::is_uuid(item_id)) {
        return 0;
    }
    // A comment held for moderation is not one anybody else can read yet.
    if comment.get("status").and_then(serde_json::Value::as_i64) != Some(1) {
        return 0;
    }
    if !conference_is_live(item_id) {
        return 0;
    }

    let mut queued = 0;
    for user_id in subscribers(item_id, author_id) {
        let job = Job {
            user_id,
            item_id: item_id.to_string(),
            comment_id: comment_id.to_string(),
        };
        match host::queue_push(crate::QUEUE_NAME, &job.payload()) {
            Ok(()) => queued += 1,
            Err(code) => host::log(
                "error",
                crate::PLUGIN_NAME,
                &format!("could not queue a comment notice: host error {code}"),
            ),
        }
    }
    queued
}

/// Every member subscribed to `item_id`, except `author_id`.
fn subscribers(item_id: &str, author_id: &str) -> Vec<String> {
    // The commenter is excluded in SQL when their id is a uuid, and in any
    // case by the filter below, so a malformed author can never mean "nobody
    // is excluded" by way of a cast error.
    let rows = query(
        "SELECT user_id::text AS user_id FROM user_subscriptions \
         WHERE item_id = $1::uuid ORDER BY created",
        &[serde_json::json!(item_id)],
    );
    rows.into_iter()
        .filter_map(|row| row.get("user_id")?.as_str().map(str::to_string))
        .filter(|user_id| user_id != author_id)
        .collect()
}

// ─── 2. tap_queue_worker ──────────────────────────────────────────────

/// What the worker did with one job, for its answer and its tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Mailed,
    Stored,
    /// The comment, the conference or the subscription is gone, or the job
    /// was not one of ours. Nothing is said to anybody.
    Dropped,
    /// The mail or the store failed. Logged; not retried, so one member's
    /// unreachable address cannot hold a queue slot forever.
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mailed => "mailed",
            Self::Stored => "stored",
            Self::Dropped => "dropped",
            Self::Failed => "failed",
        }
    }
}

/// Deliver one job, now or into the digest.
pub fn work(payload: &serde_json::Value) -> Outcome {
    let Some(job) = Job::from_payload(payload) else {
        return Outcome::Dropped;
    };
    if !still_subscribed(&job.user_id, &job.item_id) {
        return Outcome::Dropped;
    }
    let Some(notice) = notice(&job.item_id, &job.comment_id) else {
        return Outcome::Dropped;
    };

    match preference(&job.user_id) {
        Mode::Each => {
            let site = site_url();
            let (subject, body) = single_mail(&notice, &site, &job.user_id);
            match host::mail_send_to_user(&job.user_id, &subject, &body) {
                Ok(()) => Outcome::Mailed,
                Err(host_errors::ERR_MAIL_OPTED_OUT) => Outcome::Dropped,
                Err(code) => {
                    host::log(
                        "warn",
                        crate::PLUGIN_NAME,
                        &format!("a comment notice could not be mailed: host error {code}"),
                    );
                    Outcome::Failed
                }
            }
        }
        Mode::Daily => {
            let stored = host::execute_raw(
                "INSERT INTO pending_notifications (user_id, event_type, item_id, payload) \
                 VALUES ($1::uuid, $2, $3::uuid, $4::jsonb)",
                &[
                    serde_json::json!(job.user_id),
                    serde_json::json!(COMMENT_EVENT),
                    serde_json::json!(job.item_id),
                    serde_json::json!(
                        serde_json::json!({ "comment_id": job.comment_id }).to_string()
                    ),
                ],
            );
            match stored {
                Ok(_) => Outcome::Stored,
                Err(code) => {
                    host::log(
                        "error",
                        crate::PLUGIN_NAME,
                        &format!("a comment notice could not be stored: host error {code}"),
                    );
                    Outcome::Failed
                }
            }
        }
    }
}

// ─── 3. tap_cron ──────────────────────────────────────────────────────

/// Send every digest member who has stored notices from before today one mail
/// listing them, then delete them. Returns how many digests were sent.
pub fn digest() -> usize {
    // Every member with a notice stored before the start of today (UTC). A
    // notice stored today waits for tomorrow's digest, which is what makes it
    // a daily mail rather than one per cron run.
    let members = query(
        "SELECT DISTINCT user_id::text AS user_id FROM pending_notifications \
         WHERE NOT sent AND event_type = $1 \
           AND created < EXTRACT(EPOCH FROM date_trunc('day', now() AT TIME ZONE 'UTC') \
                                 AT TIME ZONE 'UTC')::bigint",
        &[serde_json::json!(COMMENT_EVENT)],
    );
    let site = site_url();
    let mut sent = 0;
    for user_id in members
        .iter()
        .filter_map(|row| row.get("user_id")?.as_str())
    {
        if digest_one(user_id, &site) {
            sent += 1;
        }
    }
    sent
}

/// One member's digest. `true` when a mail was queued.
fn digest_one(user_id: &str, site: &str) -> bool {
    // The claim. Exactly one of any number of overlapping runs writes the row.
    let claimed = host::execute_raw(
        "INSERT INTO ritrovo_notify_digest_sent (user_id, day) \
         VALUES ($1::uuid, (now() AT TIME ZONE 'UTC')::date) ON CONFLICT DO NOTHING",
        &[serde_json::json!(user_id)],
    );
    if claimed != Ok(1) {
        return false;
    }

    // The notices, oldest first, each still readable: the comment published
    // and the conference on Live. A notice that no longer is drops out here,
    // and is deleted with the rest below.
    let rows = query(
        "SELECT p.id::text AS notice_id, i.id::text AS item_id, c.id::text AS comment_id \
         FROM pending_notifications p \
         LEFT JOIN comment c ON c.id = (p.payload->>'comment_id')::uuid AND c.status = 1 \
         LEFT JOIN item i ON i.id = p.item_id AND i.id = c.item_id AND i.type = 'conference' \
              AND i.status = 1 AND i.stage_id = $2::uuid \
         WHERE p.user_id = $1::uuid AND NOT p.sent AND p.event_type = $3 \
           AND p.created < EXTRACT(EPOCH FROM date_trunc('day', now() AT TIME ZONE 'UTC') \
                                   AT TIME ZONE 'UTC')::bigint \
         ORDER BY p.created",
        &[
            serde_json::json!(user_id),
            serde_json::json!(LIVE_STAGE_UUID),
            serde_json::json!(COMMENT_EVENT),
        ],
    );
    let ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get("notice_id")?.as_str().map(str::to_string))
        .collect();
    let notices: Vec<Notice> = rows
        .iter()
        .filter_map(|row| {
            let item_id = row.get("item_id")?.as_str()?;
            let comment_id = row.get("comment_id")?.as_str()?;
            notice(item_id, comment_id)
        })
        .collect();

    if notices.is_empty() {
        // Everything stored had stopped being readable. Nothing is sent, the
        // stale notices go, and the claim stays: there is nothing more today.
        clear(&ids);
        return false;
    }

    let (subject, body) = digest_mail(&notices, site, user_id);
    match host::mail_send_to_user(user_id, &subject, &body) {
        Ok(()) => {
            clear(&ids);
            true
        }
        Err(host_errors::ERR_MAIL_OPTED_OUT) => {
            // The member asked for none of this plugin's mail. The notices
            // would never go, so they are dropped; the claim stays.
            clear(&ids);
            false
        }
        Err(code) => {
            host::log(
                "warn",
                crate::PLUGIN_NAME,
                &format!("a digest could not be mailed: host error {code}; retrying next run"),
            );
            let _ = host::execute_raw(
                "DELETE FROM ritrovo_notify_digest_sent \
                 WHERE user_id = $1::uuid AND day = (now() AT TIME ZONE 'UTC')::date",
                &[serde_json::json!(user_id)],
            );
            false
        }
    }
}

/// Delete the notices a digest covered.
fn clear(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let _ = host::execute_raw(
        // An array parameter reaches the host as its JSON text
        // (`crates/kernel/src/host/db.rs`, `bind_json_params`), so it is
        // unpacked here rather than cast to `uuid[]`.
        "DELETE FROM pending_notifications WHERE id IN \
         (SELECT value::uuid FROM jsonb_array_elements_text($1::jsonb))",
        &[serde_json::json!(ids)],
    );
}

// ─── Reads ────────────────────────────────────────────────────────────

/// Rows of a SELECT, empty on any failure (logged).
fn query(sql: &str, params: &[serde_json::Value]) -> Vec<serde_json::Value> {
    match host::query_raw(sql, params) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(code) => {
            host::log(
                "error",
                crate::PLUGIN_NAME,
                &format!("a notification query failed: host error {code}"),
            );
            Vec::new()
        }
    }
}

/// Whether `item_id` is a published conference on Live.
fn conference_is_live(item_id: &str) -> bool {
    !query(
        "SELECT 1 AS live FROM item WHERE id = $1::uuid AND type = 'conference' \
         AND status = 1 AND stage_id = $2::uuid",
        &[
            serde_json::json!(item_id),
            serde_json::json!(LIVE_STAGE_UUID),
        ],
    )
    .is_empty()
}

fn still_subscribed(user_id: &str, item_id: &str) -> bool {
    crate::subscriptions::is_subscribed(user_id, item_id)
}

/// The comment and its conference, when both are still readable by any
/// member: the comment published, the conference published and on Live.
fn notice(item_id: &str, comment_id: &str) -> Option<Notice> {
    let row = query(
        "SELECT i.title, c.author_id::text AS author_id, c.subject, c.body \
         FROM comment c JOIN item i ON i.id = c.item_id \
         WHERE c.id = $1::uuid AND c.item_id = $2::uuid AND c.status = 1 \
           AND i.type = 'conference' AND i.status = 1 AND i.stage_id = $3::uuid",
        &[
            serde_json::json!(comment_id),
            serde_json::json!(item_id),
            serde_json::json!(LIVE_STAGE_UUID),
        ],
    )
    .into_iter()
    .next()?;
    let text = |key: &str| {
        row.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    Some(Notice {
        item_id: item_id.to_string(),
        comment_id: comment_id.to_string(),
        title: text("title"),
        author: author_name(&text("author_id")),
        subject: text("subject"),
        excerpt: excerpt(&text("body")),
    })
}

/// The commenter's public name, through the kernel's user directory, which
/// hands a plugin public facts and never an address.
fn author_name(author_id: &str) -> String {
    if !web::is_uuid(author_id) {
        return "Someone".to_string();
    }
    host::load_users(&[author_id])
        .ok()
        .and_then(|users| users.into_iter().next())
        .map(|user| {
            if user.display_name.trim().is_empty() {
                user.name
            } else {
                user.display_name
            }
        })
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "Someone".to_string())
}

/// The member's preference. No row, or one this plugin cannot read, is
/// [`Mode::Each`].
pub fn preference(user_id: &str) -> Mode {
    query(
        "SELECT mode FROM ritrovo_notify_preference WHERE user_id = $1::uuid",
        &[serde_json::json!(user_id)],
    )
    .into_iter()
    .next()
    .and_then(|row| Mode::parse(row.get("mode")?.as_str()?))
    .unwrap_or(Mode::Each)
}

/// Store the member's preference.
pub fn set_preference(user_id: &str, mode: Mode) -> bool {
    host::execute_raw(
        "INSERT INTO ritrovo_notify_preference (user_id, mode) VALUES ($1::uuid, $2) \
         ON CONFLICT (user_id) DO UPDATE SET mode = EXCLUDED.mode, \
         changed = EXTRACT(EPOCH FROM NOW())::bigint",
        &[serde_json::json!(user_id), serde_json::json!(mode.as_str())],
    )
    .is_ok()
}

/// Where links in a mail start: the plugin's `site_url` variable
/// (`plugin.ritrovo_notify.site_url` in the kernel's site config, set by
/// `demo/config`), without a trailing slash. Empty when unset, and a mail then
/// carries site-relative paths. A plugin cannot read the kernel's own site
/// URL (FRICTION.md, `G-PLUGIN-HAS-NO-SITE-URL`).
fn site_url() -> String {
    host::variables_get("site_url", "")
        .unwrap_or_default()
        .trim()
        .trim_end_matches('/')
        .to_string()
}

// ─── The mail ─────────────────────────────────────────────────────────

/// A comment body as plain text for a mail: tags taken out, whitespace
/// collapsed, and cut at 300 characters on a character boundary.
pub fn excerpt(body: &str) -> String {
    let mut text = String::with_capacity(body.len());
    let mut in_tag = false;
    for c in body.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    const MAX: usize = 300;
    if collapsed.chars().count() <= MAX {
        collapsed
    } else {
        let cut: String = collapsed.chars().take(MAX).collect();
        format!("{}...", cut.trim_end())
    }
}

/// One line of control characters removed, for a subject.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The block one comment takes in a mail.
fn comment_block(notice: &Notice, site: &str) -> String {
    let mut block = format!("{} commented on {}:\n", notice.author, notice.title);
    if !notice.subject.trim().is_empty() {
        block.push_str(&format!("\n{}\n", notice.subject.trim()));
    }
    block.push_str(&format!(
        "\n{}\n\nRead it: {site}/item/{}#comment-{}\n",
        notice.excerpt, notice.item_id, notice.comment_id
    ));
    block
}

/// The footer every notice carries: why it came, and where to change that.
/// The kernel adds its own unsubscribe link for all of this plugin's mail.
fn footer(site: &str, user_id: &str) -> String {
    format!(
        "\nYou get this because you follow the conference on Ritrovo. To stop following it, \
         or to have comments sent as one daily digest instead, open your subscriptions:\n\
         {site}/user/{user_id}/subscriptions\n"
    )
}

/// The mail for one comment, sent at once.
pub fn single_mail(notice: &Notice, site: &str, user_id: &str) -> (String, String) {
    let subject = one_line(&format!("New comment on {}", notice.title));
    let body = format!("{}{}", comment_block(notice, site), footer(site, user_id));
    (subject, body)
}

/// The daily digest: every stored notice, oldest first, in one mail.
pub fn digest_mail(notices: &[Notice], site: &str, user_id: &str) -> (String, String) {
    let subject = match notices.len() {
        1 => "Your Ritrovo digest: 1 new comment".to_string(),
        n => format!("Your Ritrovo digest: {n} new comments"),
    };
    let mut body = String::from("New comments on the conferences you follow:\n");
    for notice in notices {
        body.push_str("\n----\n\n");
        body.push_str(&comment_block(notice, site));
    }
    body.push_str("\n----\n");
    body.push_str(&footer(site, user_id));
    (subject, body)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const UID: &str = "11111111-1111-4111-8111-111111111111";
    const CONF: &str = "33333333-3333-4333-8333-333333333333";
    const COMMENT: &str = "44444444-4444-4444-8444-444444444444";

    fn notice(title: &str, body: &str) -> Notice {
        Notice {
            item_id: CONF.to_string(),
            comment_id: COMMENT.to_string(),
            title: title.to_string(),
            author: "carol".to_string(),
            subject: String::new(),
            excerpt: excerpt(body),
        }
    }

    #[test]
    fn a_job_round_trips_through_its_payload() {
        let job = Job {
            user_id: UID.into(),
            item_id: CONF.into(),
            comment_id: COMMENT.into(),
        };
        assert_eq!(Job::from_payload(&job.payload()), Some(job));
    }

    #[test]
    fn a_payload_that_is_not_ours_is_dropped() {
        assert_eq!(Job::from_payload(&serde_json::json!({})), None);
        assert_eq!(
            Job::from_payload(&serde_json::json!({
                "kind": "comment", "user_id": "x", "item_id": CONF, "comment_id": COMMENT
            })),
            None
        );
        assert_eq!(
            Job::from_payload(&serde_json::json!({
                "kind": "other", "user_id": UID, "item_id": CONF, "comment_id": COMMENT
            })),
            None
        );
    }

    #[test]
    fn the_preference_reads_back_and_anything_else_is_none() {
        assert_eq!(Mode::parse("each"), Some(Mode::Each));
        assert_eq!(Mode::parse("daily"), Some(Mode::Daily));
        assert_eq!(Mode::parse("weekly"), None);
        assert_eq!(Mode::parse(Mode::Daily.as_str()), Some(Mode::Daily));
    }

    #[test]
    fn an_excerpt_is_plain_text_and_bounded() {
        assert_eq!(excerpt("<p>Hello  <b>there</b></p>"), "Hello there");
        let long = "a".repeat(400);
        let cut = excerpt(&long);
        assert!(cut.ends_with("..."), "{cut}");
        assert_eq!(cut.chars().count(), 303);
        // A multi-byte character at the cut does not panic.
        assert!(excerpt(&"é".repeat(400)).ends_with("..."));
    }

    #[test]
    fn a_single_mail_names_the_conference_and_the_comment_and_links_both() {
        let (subject, body) = single_mail(
            &notice("RustConf 2026", "See you there"),
            "http://localhost:3000",
            UID,
        );
        assert_eq!(subject, "New comment on RustConf 2026");
        assert!(body.contains("carol commented on RustConf 2026"), "{body}");
        assert!(body.contains("See you there"), "{body}");
        assert!(
            body.contains(&format!(
                "http://localhost:3000/item/{CONF}#comment-{COMMENT}"
            )),
            "{body}"
        );
        assert!(
            body.contains(&format!("http://localhost:3000/user/{UID}/subscriptions")),
            "{body}"
        );
    }

    #[test]
    fn a_title_cannot_break_the_subject_line() {
        let (subject, _) = single_mail(&notice("Evil\r\nBcc: x", "b"), "", UID);
        assert!(
            !subject.contains('\n') && !subject.contains('\r'),
            "{subject}"
        );
    }

    #[test]
    fn a_digest_lists_every_notice_and_counts_them() {
        let notices = vec![notice("RustConf", "first"), notice("GoLab", "second")];
        let (subject, body) = digest_mail(&notices, "", UID);
        assert_eq!(subject, "Your Ritrovo digest: 2 new comments");
        let first = body.find("RustConf").unwrap();
        let second = body.find("GoLab").unwrap();
        assert!(first < second, "oldest first: {body}");
        let (subject, _) = digest_mail(&notices[..1], "", UID);
        assert_eq!(subject, "Your Ritrovo digest: 1 new comment");
    }
}
