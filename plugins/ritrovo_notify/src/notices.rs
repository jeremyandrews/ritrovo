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
//!    mail contract asks for (`trovato_sdk::host::mail_send_to_user`). The
//!    kernel has no batch enqueue, so it is one `queue-push` per subscriber.
//! 2. **`tap_queue_worker`** ([`work`]). Each job checks again
//!    that the comment is still published, the conference still on Live and
//!    the member still subscribed, then either mails the member now
//!    (preference "each comment", the default) or stores the notice in
//!    `pending_notifications` for the digest (preference "daily digest").
//! 3. **`tap_cron`** ([`digest`]). Once per UTC day per member, the stored
//!    notices from before today go out as one mail and are deleted. A run that
//!    finds nothing sends nothing.
//!
//! # A failure that may pass is retried
//!
//! A worker step that fails for a reason that may pass (a database read or
//! write, a full rate limit bucket, no mail transport, a failed delivery) is
//! [`Outcome::Failed`], which `tap_queue_worker` returns as an error, so the
//! kernel puts the job back with a backoff and dead-letters it after its last
//! attempt (`crates/kernel/src/cron/mod.rs`, `mark_job_failed`). A step that
//! cannot succeed later (the comment gone, the member unsubscribed, the member
//! blocked or opted out of this plugin's mail) is [`Outcome::Dropped`] and the
//! job ends. A failure is never read as "no preference" or "not readable", so
//! a digest member is never mailed at once because a read failed, and a notice
//! is never dropped from a digest because its read failed.
//!
//! # What a notice may say
//!
//! Only what the recipient could read on the page, as far as a plugin can
//! tell: a comment its conference's page shows (published, not erased, under no
//! unpublished comment) on a published conference on Live, to a member still
//! subscribed to it. On this site every
//! role, the anonymous one included, holds `access content`, which is what a
//! published Live conference asks of a reader
//! (`crates/kernel/src/content/item_service.rs:2546-2551`), and the kernel
//! itself refuses to mail a blocked account. A plugin cannot ask what another
//! member's roles grant (FRICTION.md, `G-PLUGIN-CANNOT-ASK-WHAT-A-MEMBER-MAY-DO`),
//! so a site that withdrew `access content` from some members would need that
//! from the kernel before this mail could follow it. Each step re-checks the
//! rest, so a comment unpublished, a conference pulled back to an internal
//! stage or a subscription ended between the post and the send is never
//! mailed, and a stored notice about one is dropped from the digest. A comment
//! that lands unpublished, awaiting moderation, notifies nobody: approving it
//! later fires `tap_comment_update`, which is not this row's.
//!
//! # The digest is sent once
//!
//! The kernel's built-in cron timer and `/cron/{key}` share one lock, and this
//! does not rely on it. A run reads the UTC day once and binds it into every
//! statement after, so a run that crosses midnight still speaks about the day
//! it started on. Before mailing a member it inserts `(user_id, day)` into
//! `ritrovo_notify_digest_sent`, whose primary key is the pair, and goes on
//! only when its insert wrote the row. It then marks the member's notices from
//! before that day as sent and tags them with the day, reads the tagged ones,
//! mails them, and deletes them. A notice marked sent is never read again, so
//! a delete that fails leaves it behind but never mails it twice; a run that
//! stops between marking and mailing loses that one digest rather than
//! repeating it. A send that fails for a reason that may pass unmarks the
//! notices and gives the day back, so the next run tries again. Day markers
//! older than a week are deleted: only the current day's is ever read.

use std::collections::{HashMap, HashSet};

use trovato_sdk::host;
use trovato_sdk::host_errors;
use trovato_sdk::types::Item;

use crate::{subscriptions, web};

/// The one kind of notice there is today. Stored in `event_type` so the table
/// can carry a second kind (a conference's dates changing, P9) without a
/// migration.
pub const COMMENT_EVENT: &str = "comment";

/// The most members one cron run sends digests to. The rest are next run's:
/// a member already sent today is not selected again, so a backlog drains
/// over a few runs instead of holding one.
const DIGEST_MEMBERS_PER_RUN: u32 = 200;

/// How much of a comment body is read for an excerpt. The excerpt is 300
/// characters of text; markup can take more than that, but not this much.
const BODY_READ_CHARS: usize = 4000;

/// Day markers older than this are deleted.
const MARKER_DAYS_KEPT: u32 = 7;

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

    /// The preference from the rows of its query: no row (or a value this
    /// plugin did not write) is [`Mode::Each`]; a failed read stays a failure.
    pub fn from_rows(rows: Result<Vec<serde_json::Value>, i32>) -> Result<Self, i32> {
        Ok(rows?
            .first()
            .and_then(|row| Self::parse(row.get("mode")?.as_str()?))
            .unwrap_or(Self::Each))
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
    if !matches!(subscriptions::live_conference(item_id), Ok(Some(_))) {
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

/// Every member subscribed to `item_id`, except `author_id`. The SQL selects
/// every subscriber and the filter below takes the commenter out.
fn subscribers(item_id: &str, author_id: &str) -> Vec<String> {
    query(
        "SELECT user_id::text AS user_id FROM ritrovo_notify_subscription WHERE item_id = $1::uuid",
        &[serde_json::json!(item_id)],
    )
    .unwrap_or_default()
    .into_iter()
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
    /// The comment, the conference or the subscription is gone, the member
    /// cannot be mailed, or the job was not one of ours. Nothing is said to
    /// anybody, and the job ends.
    Dropped,
    /// A read, the store or the send failed for a reason that may pass.
    /// Logged; the kernel retries the job with a backoff.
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

/// Whether a mail error is final for this member: they opted out of this
/// plugin's mail, or have no usable account (blocked, gone, no address).
/// Anything else (a rate limit, no transport, a failed delivery) may pass.
pub fn mail_error_is_final(code: i32) -> bool {
    matches!(
        code,
        host_errors::ERR_MAIL_OPTED_OUT | host_errors::ERR_MAIL_RECIPIENT_UNAVAILABLE
    )
}

/// Deliver one job, now or into the digest.
pub fn work(payload: &serde_json::Value) -> Outcome {
    let Some(job) = Job::from_payload(payload) else {
        return Outcome::Dropped;
    };
    let row = match readable(&job) {
        Ok(Some(row)) => row,
        Ok(None) => return Outcome::Dropped,
        Err(_) => return Outcome::Failed,
    };
    let mode = match preference(&job.user_id) {
        Ok(mode) => mode,
        Err(code) => {
            host::log(
                "warn",
                crate::PLUGIN_NAME,
                &format!(
                    "a member's notification preference could not be read: host error {code}; retrying"
                ),
            );
            return Outcome::Failed;
        }
    };

    match mode {
        Mode::Each => {
            let notice = notice_from(&row, &job.item_id, &job.comment_id, &HashMap::new());
            let (subject, body) = single_mail(&notice, &site_url(), &job.user_id);
            match host::mail_send_to_user(&job.user_id, &subject, &body) {
                Ok(()) => Outcome::Mailed,
                Err(code) if mail_error_is_final(code) => Outcome::Dropped,
                Err(code) => {
                    host::log(
                        "warn",
                        crate::PLUGIN_NAME,
                        &format!(
                            "a comment notice could not be mailed: host error {code}; retrying"
                        ),
                    );
                    Outcome::Failed
                }
            }
        }
        Mode::Daily => {
            // Only the comment's id is stored: the digest reads the rest
            // fresh, so nothing here builds the mail's text.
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
                        &format!(
                            "a comment notice could not be stored: host error {code}; retrying"
                        ),
                    );
                    Outcome::Failed
                }
            }
        }
    }
}

/// The comment and its conference, when the notice may still be given.
/// `Ok(None)` when it may not; `Err` when a read failed.
fn readable(job: &Job) -> Result<Option<serde_json::Value>, i32> {
    let taken = [(job.item_id.clone(), job.comment_id.clone())];
    Ok(readable_comments(&job.user_id, &taken)?.pop())
}

/// Of the `(conference, comment)` pairs in `taken`, those `user_id` may be told
/// of, in order, with what a notice says: the conference's `title`, and the
/// comment's `author_id`, `subject` and `body`.
///
/// The queue worker and cron have nobody signed in, so the kernel reads as its
/// `system` account (`item_background` in the manifest) and answers what that
/// account may see. The recipient's own right to read is what is checked here:
/// they still follow the conference, it is published on Live, and the comment is
/// one its page shows ([`Thread::shows`]). That the comment is on that conference
/// needs no check: the pair is the kernel's own, from the comment's insert, and a
/// comment never moves to another item.
///
/// Conferences and comments are each read once, however many of the pairs share
/// them. No host interface lists comments, so each is a call of its own.
fn readable_comments(
    user_id: &str,
    taken: &[(String, String)],
) -> Result<Vec<serde_json::Value>, i32> {
    let mut titles: HashMap<&str, Option<String>> = HashMap::new();
    let mut thread = Thread::default();
    let mut readable = Vec::new();
    for (item_id, comment_id) in taken {
        if !titles.contains_key(item_id.as_str()) {
            let title = if subscriptions::subscribed(user_id, item_id)? {
                subscriptions::live_conference(item_id)?.map(|conference| conference.title)
            } else {
                None
            };
            titles.insert(item_id, title);
        }
        let Some(Some(title)) = titles.get(item_id.as_str()) else {
            continue;
        };
        if !thread.shows(comment_id)? {
            continue;
        }
        let Some(comment) = thread.comment(comment_id)? else {
            continue;
        };
        let body = comment.get_text("body").unwrap_or_default();
        readable.push(serde_json::json!({
            "item_id": item_id,
            "comment_id": comment_id,
            "title": title,
            "author_id": comment.author_id.to_string(),
            "subject": comment.title,
            "body": body.chars().take(BODY_READ_CHARS).collect::<String>(),
        }));
    }
    Ok(readable)
}

/// The comments read so far, by id; `None` for one there is not.
#[derive(Default)]
struct Thread(HashMap<String, Option<Item>>);

impl Thread {
    fn comment(&mut self, id: &str) -> Result<Option<&Item>, i32> {
        if !self.0.contains_key(id) {
            let found = host::get_item(id)?.filter(|item| item.item_type == "comment");
            self.0.insert(id.to_string(), found);
        }
        Ok(self.0.get(id).and_then(Option::as_ref))
    }

    /// Whether the page of its conference shows this comment: published, not
    /// what stands in for an erased one, and under no comment that is not
    /// published, since a moderated comment takes its replies off the page too.
    fn shows(&mut self, id: &str) -> Result<bool, i32> {
        let Some(comment) = self.comment(id)? else {
            return Ok(false);
        };
        if comment.fields.get("tombstone") == Some(&serde_json::Value::Bool(true)) {
            return Ok(false);
        }
        let mut above = Some(id.to_string());
        let mut passed = HashSet::new();
        while let Some(id) = above {
            let Some(comment) = self.comment(&id)?.filter(|comment| comment.status == 1) else {
                return Ok(false);
            };
            above = comment
                .fields
                .get("parent")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            // A thread is a tree; this ends the walk if one ever is not.
            if !passed.insert(id) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// A text column of a row, empty when it has none.
fn text<'a>(row: &'a serde_json::Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

// ─── 3. tap_cron ──────────────────────────────────────────────────────

/// The UTC day a cron run speaks about, read once: the day as `YYYY-MM-DD`
/// and its first second as a unix time.
struct Day {
    day: String,
    start: i64,
}

fn today() -> Result<Day, i32> {
    let row = query(
        "SELECT (now() AT TIME ZONE 'UTC')::date::text AS day, \
                EXTRACT(EPOCH FROM date_trunc('day', now() AT TIME ZONE 'UTC') \
                                   AT TIME ZONE 'UTC')::bigint AS start",
        &[],
    )?
    .into_iter()
    .next()
    .ok_or(host_errors::ERR_SQL_FAILED)?;
    Ok(Day {
        day: row
            .get("day")
            .and_then(|v| v.as_str())
            .ok_or(host_errors::ERR_SQL_FAILED)?
            .to_string(),
        start: row
            .get("start")
            .and_then(serde_json::Value::as_i64)
            .ok_or(host_errors::ERR_SQL_FAILED)?,
    })
}

/// Send every digest member who has stored notices from before today one mail
/// listing them, then delete them. Returns how many digests were sent.
pub fn digest() -> usize {
    let Ok(day) = today() else {
        host::log(
            "error",
            crate::PLUGIN_NAME,
            "the digest could not read the date; next run",
        );
        return 0;
    };
    // Only today's marker is ever read; older ones are history nobody asks for.
    let _ = host::execute_raw(
        "DELETE FROM ritrovo_notify_digest_sent WHERE day < $1::date - $2::int",
        &[
            serde_json::json!(day.day),
            serde_json::json!(MARKER_DAYS_KEPT),
        ],
    );

    // Every member with a notice stored before the start of the day, and not
    // yet sent that day. A notice stored today waits for tomorrow's digest,
    // which is what makes it a daily mail rather than one per cron run.
    let members = query(
        "SELECT DISTINCT p.user_id::text AS user_id FROM pending_notifications p \
         WHERE NOT p.sent AND p.event_type = $1 AND p.created < $2::bigint \
           AND NOT EXISTS (SELECT 1 FROM ritrovo_notify_digest_sent d \
                           WHERE d.user_id = p.user_id AND d.day = $3::date) \
         ORDER BY user_id LIMIT $4::bigint",
        &[
            serde_json::json!(COMMENT_EVENT),
            serde_json::json!(day.start),
            serde_json::json!(day.day),
            serde_json::json!(DIGEST_MEMBERS_PER_RUN),
        ],
    )
    .unwrap_or_default();
    let site = site_url();
    members
        .iter()
        .filter_map(|row| row.get("user_id")?.as_str())
        .filter(|user_id| digest_one(user_id, &day, &site))
        .count()
}

/// One member's digest. `true` when a mail was queued.
fn digest_one(user_id: &str, day: &Day, site: &str) -> bool {
    // The claim. Exactly one of any number of overlapping runs writes the row.
    let claimed = host::execute_raw(
        "INSERT INTO ritrovo_notify_digest_sent (user_id, day, sent_at) \
         VALUES ($1::uuid, $2::date, EXTRACT(EPOCH FROM now())::bigint) ON CONFLICT DO NOTHING",
        &[serde_json::json!(user_id), serde_json::json!(day.day)],
    );
    if claimed != Ok(1) {
        return false;
    }

    // Take this day's notices: marked sent, so no later read sees them, and
    // tagged with the day, so this run reads back exactly these.
    let marked = host::execute_raw(
        "UPDATE pending_notifications \
         SET sent = TRUE, sent_at = EXTRACT(EPOCH FROM now())::bigint, \
             payload = payload || jsonb_build_object('digest_day', $2::text) \
         WHERE user_id = $1::uuid AND NOT sent AND event_type = $3 AND created < $4::bigint",
        &[
            serde_json::json!(user_id),
            serde_json::json!(day.day),
            serde_json::json!(COMMENT_EVENT),
            serde_json::json!(day.start),
        ],
    );
    if marked.is_err() {
        give_back(user_id, day);
        return false;
    }

    // The taken notices, oldest first, with what each says when it is still
    // readable: the comment published, the conference on Live, the member
    // still subscribed. One that no longer is says nothing and is deleted with
    // the rest. A read that fails gives everything back.
    let taken = query(
        "SELECT p.payload->>'comment_id' AS comment_id, p.item_id::text AS item_id \
         FROM pending_notifications p \
         WHERE p.user_id = $1::uuid AND p.sent AND p.payload->>'digest_day' = $2 \
         ORDER BY p.created",
        &[serde_json::json!(user_id), serde_json::json!(day.day)],
    );
    let read = taken.and_then(|rows| {
        let pairs: Vec<(String, String)> = rows
            .iter()
            .filter_map(|row| {
                let id = |key: &str| row.get(key)?.as_str().filter(|id| web::is_uuid(id));
                Some((id("item_id")?.to_string(), id("comment_id")?.to_string()))
            })
            .collect();
        readable_comments(user_id, &pairs)
    });
    let readable = match read {
        Ok(readable) => readable,
        Err(_) => {
            give_back(user_id, day);
            return false;
        }
    };

    if readable.is_empty() {
        // Everything stored had stopped being readable. Nothing is sent, the
        // stale notices go, and the claim stays: there is nothing more today.
        finish(user_id, day);
        return false;
    }

    let authors = author_names(&readable);
    let notices: Vec<Notice> = readable
        .iter()
        .map(|row| notice_from(row, text(row, "item_id"), text(row, "comment_id"), &authors))
        .collect();

    let (subject, body) = digest_mail(&notices, site, user_id);
    match host::mail_send_to_user(user_id, &subject, &body) {
        Ok(()) => {
            finish(user_id, day);
            true
        }
        Err(code) if mail_error_is_final(code) => {
            // The member asked for none of this plugin's mail, or cannot be
            // mailed. The notices would never go, so they are dropped; the
            // claim stays.
            finish(user_id, day);
            false
        }
        Err(code) => {
            host::log(
                "warn",
                crate::PLUGIN_NAME,
                &format!("a digest could not be mailed: host error {code}; retrying next run"),
            );
            give_back(user_id, day);
            false
        }
    }
}

/// Delete the notices this day's digest took. If the delete fails they stay
/// marked sent, and nothing reads a sent notice again.
fn finish(user_id: &str, day: &Day) {
    if let Err(code) = host::execute_raw(
        "DELETE FROM pending_notifications \
         WHERE user_id = $1::uuid AND sent AND payload->>'digest_day' = $2",
        &[serde_json::json!(user_id), serde_json::json!(day.day)],
    ) {
        host::log(
            "warn",
            crate::PLUGIN_NAME,
            &format!(
                "sent digest notices could not be deleted: host error {code}; they stay marked sent"
            ),
        );
    }
}

/// Put this day's notices back and give up the day's claim, for the next run.
/// Both name the run's own day, never "now", so a run that crossed midnight
/// cannot release the next day's claim.
fn give_back(user_id: &str, day: &Day) {
    let unmarked = host::execute_raw(
        "UPDATE pending_notifications \
         SET sent = FALSE, sent_at = NULL, payload = payload - 'digest_day' \
         WHERE user_id = $1::uuid AND sent AND payload->>'digest_day' = $2",
        &[serde_json::json!(user_id), serde_json::json!(day.day)],
    );
    if unmarked.is_ok() {
        let _ = host::execute_raw(
            "DELETE FROM ritrovo_notify_digest_sent WHERE user_id = $1::uuid AND day = $2::date",
            &[serde_json::json!(user_id), serde_json::json!(day.day)],
        );
    }
}

// ─── Reads ────────────────────────────────────────────────────────────

/// Rows of a SELECT. A failed query, or an answer that is not rows, is an
/// error (logged), never an empty answer.
fn query(sql: &str, params: &[serde_json::Value]) -> Result<Vec<serde_json::Value>, i32> {
    let result = host::query_raw(sql, params).and_then(|raw| {
        serde_json::from_str::<Vec<serde_json::Value>>(&raw)
            .map_err(|_| host_errors::ERR_SERIALIZE_FAILED)
    });
    if let Err(code) = result {
        host::log(
            "error",
            crate::PLUGIN_NAME,
            &format!("a notification query failed: host error {code}"),
        );
    }
    result
}

/// A notice from a row carrying `title`, `author_id`, `subject` and `body`.
/// The author's name comes from `authors` when it is there, and is looked up
/// on its own otherwise.
fn notice_from(
    row: &serde_json::Value,
    item_id: &str,
    comment_id: &str,
    authors: &HashMap<String, String>,
) -> Notice {
    let text = |key: &str| row.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let author_id = text("author_id");
    let author = authors
        .get(author_id)
        .cloned()
        .unwrap_or_else(|| author_name(author_id));
    Notice {
        item_id: item_id.to_string(),
        comment_id: comment_id.to_string(),
        title: text("title").to_string(),
        author,
        subject: text("subject").to_string(),
        excerpt: excerpt(text("body")),
    }
}

/// The public name of every author in `rows`, in one directory call.
fn author_names(rows: &[serde_json::Value]) -> HashMap<String, String> {
    let mut ids: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.get("author_id")?.as_str())
        .filter(|id| web::is_uuid(id))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return HashMap::new();
    }
    host::load_users(&ids)
        .unwrap_or_default()
        .into_iter()
        .map(|user| {
            let name = shown_name(user.display_name, user.name);
            (user.id, name)
        })
        .collect()
}

/// The name to show: the display name, else the account name, else "Someone".
fn shown_name(display_name: String, name: String) -> String {
    [display_name, name]
        .into_iter()
        .find(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Someone".to_string())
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
        .map(|user| shown_name(user.display_name, user.name))
        .unwrap_or_else(|| "Someone".to_string())
}

/// The member's preference: no row is [`Mode::Each`]; a read that failed is
/// an error, never the default.
pub fn preference(user_id: &str) -> Result<Mode, i32> {
    Mode::from_rows(query(
        "SELECT mode FROM ritrovo_notify_preference WHERE user_id = $1::uuid",
        &[serde_json::json!(user_id)],
    ))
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
         {site}/subscriptions/{user_id}\n"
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
    fn a_failed_preference_read_is_a_failure_and_never_the_default() {
        assert_eq!(
            Mode::from_rows(Err(host_errors::ERR_SQL_FAILED)),
            Err(host_errors::ERR_SQL_FAILED)
        );
        assert_eq!(Mode::from_rows(Ok(vec![])), Ok(Mode::Each));
        assert_eq!(
            Mode::from_rows(Ok(vec![serde_json::json!({ "mode": "daily" })])),
            Ok(Mode::Daily)
        );
    }

    #[test]
    fn only_an_opt_out_or_an_unusable_account_ends_a_notice() {
        assert!(mail_error_is_final(host_errors::ERR_MAIL_OPTED_OUT));
        assert!(mail_error_is_final(
            host_errors::ERR_MAIL_RECIPIENT_UNAVAILABLE
        ));
        for passing in [
            host_errors::ERR_MAIL_RATE_LIMITED,
            host_errors::ERR_MAIL_SEND_FAILED,
            host_errors::ERR_MAIL_NOT_CONFIGURED,
            host_errors::ERR_NO_SERVICES,
        ] {
            assert!(!mail_error_is_final(passing), "{passing}");
        }
    }

    #[test]
    fn a_name_falls_back_from_display_name_to_account_name_to_someone() {
        assert_eq!(shown_name("Carol R.".into(), "carol".into()), "Carol R.");
        assert_eq!(shown_name(" ".into(), "carol".into()), "carol");
        assert_eq!(shown_name(String::new(), String::new()), "Someone");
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
            body.contains(&format!("http://localhost:3000/subscriptions/{UID}")),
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
