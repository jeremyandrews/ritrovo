//! A member's conference subscriptions: the list, and the two writes.
//!
//! # Where a subscription is stored
//!
//! In `ritrovo_notify_subscription`, this plugin's own table
//! (`migrations/003_own_subscriptions.sql`): the member, the conference and
//! when, gone with either. It was the kernel's `user_subscriptions` until the
//! kernel closed its tables to plugins (Trovato `e1ee4726`).
//!
//! What a subscription is *about* is the kernel's: a conference is read through
//! `query` and `get-item`, which leave out what the member may not see.
//!
//! # Where the toggle is
//!
//! On the conference page, as of A12b: `tap_item_view` renders it and the
//! conference template places it (`crate::view`). Every Subscribe and
//! Unsubscribe button posts here, the conference page's included, and this
//! page answers with the outcome in words and a link back to the conference,
//! since a plugin route cannot redirect (FRICTION.md,
//! `G-PLUGIN-RESPONSE-CANNOT-REDIRECT`). `?conference={uuid}` still renders the
//! toggle for one conference on this page.
//!
//! # The delivery preference
//!
//! The page also holds how the member hears about new comments on what they
//! follow: each comment as it is posted (the default) or one daily digest.
//! `PATH_PREFERENCE` stores it; `crate::notices` reads it.

use trovato_sdk::host;
use trovato_sdk::types::{ApiRequest, ApiResponse, Item, LIVE_STAGE_UUID};

use crate::notices::{self, Mode};
use crate::web;

/// The member's own list. `{uid}` is a path parameter the kernel extracts.
pub const PATH_LIST: &str = "/subscriptions/{uid}";

/// Where the Subscribe form posts.
pub const PATH_SUBSCRIBE: &str = "/subscriptions/{uid}/subscribe";

/// Where the Unsubscribe form posts.
pub const PATH_UNSUBSCRIBE: &str = "/subscriptions/{uid}/unsubscribe";

/// Where the delivery preference form posts.
pub const PATH_PREFERENCE: &str = "/subscriptions/{uid}/preference";

/// This plugin's own table of who follows what.
const TABLE: &str = "ritrovo_notify_subscription";

/// One row of the member's list.
pub struct Row {
    pub item_id: String,
    pub title: String,
}

/// What a write did, so the page can say it.
enum Outcome {
    Subscribed(String),
    Unsubscribed(String),
    AlreadySubscribed(String),
    NotSubscribed(String),
    NoSuchConference,
    PreferenceSaved(Mode),
    NoSuchPreference,
    Failed,
}

impl Outcome {
    /// The sentence shown above the list.
    fn message(&self) -> String {
        match self {
            Self::Subscribed(title) => {
                format!("You are now subscribed to {}.", web::escape(title))
            }
            Self::Unsubscribed(title) => {
                format!("You are no longer subscribed to {}.", web::escape(title))
            }
            Self::AlreadySubscribed(title) => {
                format!("You were already subscribed to {}.", web::escape(title))
            }
            Self::NotSubscribed(title) => {
                format!("You were not subscribed to {}.", web::escape(title))
            }
            Self::NoSuchConference => {
                "That conference could not be found. It may have been removed.".to_string()
            }
            Self::PreferenceSaved(Mode::Each) => {
                "Saved. You will get a mail for each new comment.".to_string()
            }
            Self::PreferenceSaved(Mode::Daily) => {
                "Saved. You will get one mail a day listing new comments.".to_string()
            }
            Self::NoSuchPreference => "Choose one of the two options.".to_string(),
            Self::Failed => {
                "Your subscriptions could not be changed. Please try again.".to_string()
            }
        }
    }

    /// The CSS class, so a failure does not read like a success.
    fn class(&self) -> &'static str {
        match self {
            Self::NoSuchConference | Self::NoSuchPreference | Self::Failed => "ritrovo-errors",
            _ => "ritrovo-saved",
        }
    }

    /// The HTTP status. A refused write is not a 200 dressed as one.
    fn status(&self) -> u16 {
        match self {
            Self::NoSuchConference => 404,
            Self::NoSuchPreference => 422,
            Self::Failed => 500,
            _ => 200,
        }
    }
}

// ─── Handlers ─────────────────────────────────────────────────────────

/// The member's own list of subscriptions.
///
/// `?conference={uuid}` additionally renders the Subscribe or Unsubscribe form
/// for that conference, with its current state. That is the address a link on a
/// conference page would point at, once the kernel gives a template a way to
/// render one only for a signed-in visitor.
pub fn show(request: &ApiRequest) -> ApiResponse {
    let Some(uid) = own_uid(request) else {
        return refused();
    };
    let focus = request.query.get("conference").map(String::as_str);
    ApiResponse::themed_with_status(
        200,
        "Your subscriptions",
        page(&uid, &request.csrf_token, focus, None),
    )
}

/// Subscribe the signed-in member to one conference.
pub fn subscribe(request: &ApiRequest) -> ApiResponse {
    write(request, true)
}

/// Unsubscribe the signed-in member from one conference.
pub fn unsubscribe(request: &ApiRequest) -> ApiResponse {
    write(request, false)
}

/// Store how the member hears about new comments.
pub fn set_preference(request: &ApiRequest) -> ApiResponse {
    let Some(uid) = own_uid(request) else {
        return refused();
    };
    let outcome = match Mode::parse(&web::field(&request.body, "mode")) {
        None => Outcome::NoSuchPreference,
        Some(mode) if notices::set_preference(&uid, mode) => Outcome::PreferenceSaved(mode),
        Some(_) => Outcome::Failed,
    };
    rendered(&uid, request, None, outcome)
}

/// The body both writes share.
///
/// The CSRF token was already checked by the kernel, before dispatch, for every
/// state-changing method; this never sees a request that failed it.
fn write(request: &ApiRequest, subscribing: bool) -> ApiResponse {
    let Some(uid) = own_uid(request) else {
        return refused();
    };

    let item_id = web::field(&request.body, "item_id");
    if !web::is_uuid(&item_id) {
        return rendered(&uid, request, Some(&item_id), Outcome::NoSuchConference);
    }

    // Resolve the title first, which is also the existence and eligibility
    // check: a member may only subscribe to a published conference on Live. Without it
    // this endpoint would accept any uuid, and a row naming an item the member
    // cannot see would put its title on their list the day it was published.
    let Some(title) = conference_title(&item_id) else {
        return rendered(&uid, request, Some(&item_id), Outcome::NoSuchConference);
    };

    let already = is_subscribed(&uid, &item_id);
    let outcome = match (subscribing, already) {
        (true, true) => Outcome::AlreadySubscribed(title),
        (false, false) => Outcome::NotSubscribed(title),
        (true, false) => {
            if store(&uid, &item_id) {
                Outcome::Subscribed(title)
            } else {
                Outcome::Failed
            }
        }
        (false, true) => {
            if remove(&uid, &item_id) {
                Outcome::Unsubscribed(title)
            } else {
                Outcome::Failed
            }
        }
    };

    rendered(&uid, request, Some(&item_id), outcome)
}

/// Render the list with an outcome above it.
fn rendered(uid: &str, request: &ApiRequest, focus: Option<&str>, outcome: Outcome) -> ApiResponse {
    ApiResponse::themed_with_status(
        outcome.status(),
        "Your subscriptions",
        page(uid, &request.csrf_token, focus, Some(&outcome)),
    )
}

/// The uid in the path, when it is the caller's own.
///
/// The privacy rule, and the only one this plugin has: a member may read and
/// change their own subscriptions and nobody else's. The kernel has already
/// established that the caller holds `manage own subscriptions` and is signed
/// in; what it cannot know is that `{uid}` names them, because the permission
/// is not per-row.
fn own_uid(request: &ApiRequest) -> Option<String> {
    let uid = request.params.get("uid")?;
    // An anonymous caller never reaches here — the route's permission is one no
    // anonymous role holds — but the check does not rely on that, because a
    // misconfigured grant should cost a 403 rather than somebody's list.
    if request.authenticated && !request.user_id.is_empty() && uid == &request.user_id {
        Some(uid.clone())
    } else {
        None
    }
}

/// Another member's list is a 403, and says so without naming what is there.
fn refused() -> ApiResponse {
    ApiResponse::themed_with_status(
        403,
        "Your subscriptions",
        "<p class=\"ritrovo-errors\">You can only see your own subscriptions.</p>\
         <p><a href=\"/user\">Your account</a></p>"
            .to_string(),
    )
}

// ─── Storage ──────────────────────────────────────────────────────────

/// The most rows one `query` call answers.
const QUERY_PAGE: u32 = 100;

/// Every conference this member subscribes to, newest first; at most `limit`
/// of them when one is given.
///
/// Asked of `item` and joined to the subscriptions, so the list reads as
/// conference names and holds only what the member may see. Published
/// conferences on Live alone, whatever stage an editor is working on: a
/// withdrawn one, or one pulled back to an internal stage, leaves the list. The
/// row stays in the table, because the conference may well come back.
pub fn list(user_id: &str, limit: Option<u32>) -> Vec<Row> {
    match read_list(user_id, limit) {
        Ok(rows) => rows,
        Err(code) => {
            host::log(
                "error",
                crate::PLUGIN_NAME,
                &format!("could not read subscriptions: host error {code}"),
            );
            Vec::new()
        }
    }
}

/// [`list`], every page of it or the error that stopped it. Two subscriptions
/// of the same second are told apart by the conference's id, so that no page
/// repeats or skips one.
fn read_list(user_id: &str, limit: Option<u32>) -> Result<Vec<Row>, i32> {
    let definition = serde_json::json!({
        "base_table": "item",
        "item_type": "conference",
        "fields": [{"field_name": "id"}, {"field_name": "title"}],
        "relationships": [{
            "name": "subscription",
            "target_table": TABLE,
            "join_type": "inner",
            "local_field": "id",
            "foreign_field": "item_id",
        }],
        "filters": [
            {"field": "user_id", "table_alias": "subscription", "operator": "equals", "value": user_id},
            {"field": "status", "operator": "equals", "value": 1},
            {"field": "stage_id", "operator": "equals", "value": LIVE_STAGE_UUID},
        ],
        "sorts": [
            {"field": "created", "table_alias": "subscription", "direction": "desc"},
            {"field": "id", "direction": "desc"},
        ],
    });
    let per_page = limit.unwrap_or(QUERY_PAGE).min(QUERY_PAGE);
    let mut rows = Vec::new();
    for page in 1.. {
        let result = host::query(
            &definition,
            &serde_json::json!({"page": page, "per_page": per_page}),
        )?;
        // The kernel stopped looking before the page was full: what is missing
        // must not read as "that is all of them".
        if result.access_capped {
            return Err(trovato_sdk::host_errors::ERR_QUERY_BOUND);
        }
        rows.extend(result.items.iter().filter_map(|row| {
            Some(Row {
                item_id: row.get("id")?.as_str()?.to_string(),
                title: row.get("title")?.as_str()?.to_string(),
            })
        }));
        if !result.has_next || limit.is_some_and(|limit| rows.len() >= limit as usize) {
            break;
        }
    }
    if let Some(limit) = limit {
        rows.truncate(limit as usize);
    }
    Ok(rows)
}

/// The title of a published conference on Live, or `None` when there is no
/// such thing. Incoming and Curated conferences are published and are not
/// Live: a member cannot see one, so this answers as if it did not exist.
fn conference_title(item_id: &str) -> Option<String> {
    live_conference(item_id).ok()?.map(|item| item.title)
}

/// A published conference on Live, as whoever this runs for may see it:
/// `Ok(None)` when it is not one, or not theirs to see.
pub fn live_conference(item_id: &str) -> Result<Option<Item>, i32> {
    Ok(host::get_item(item_id)?.filter(|item| {
        item.item_type == "conference"
            && item.status == 1
            && item.stage_id.to_string() == LIVE_STAGE_UUID
    }))
}

/// Whether this member already subscribes to this conference.
pub fn is_subscribed(user_id: &str, item_id: &str) -> bool {
    subscribed(user_id, item_id).unwrap_or(false)
}

/// [`is_subscribed`], for a caller to whom a read that failed is not a "no".
pub fn subscribed(user_id: &str, item_id: &str) -> Result<bool, i32> {
    host::db::select(&serde_json::json!({
        "table": TABLE,
        "columns": ["item_id"],
        "where": {"user_id": user_id, "item_id": item_id},
    }))
    .map(|rows| !rows.is_empty())
}

/// Write the subscription, returning whether it is now there.
///
/// `ON CONFLICT DO NOTHING` rather than a check first: two tabs pressing
/// Subscribe would otherwise race, and the loser would be a primary-key
/// violation rather than the state the member asked for. It also means a zero
/// row count is success, which is why the caller establishes `already` before
/// deciding what to say.
fn store(user_id: &str, item_id: &str) -> bool {
    host::execute_raw(
        "INSERT INTO ritrovo_notify_subscription (user_id, item_id) \
         VALUES ($1::uuid, $2::uuid) ON CONFLICT (user_id, item_id) DO NOTHING",
        &[serde_json::json!(user_id), serde_json::json!(item_id)],
    )
    .is_ok()
}

/// Remove the subscription, returning whether the statement ran.
fn remove(user_id: &str, item_id: &str) -> bool {
    host::execute_raw(
        "DELETE FROM ritrovo_notify_subscription WHERE user_id = $1::uuid AND item_id = $2::uuid",
        &[serde_json::json!(user_id), serde_json::json!(item_id)],
    )
    .is_ok()
}

// ─── The page ─────────────────────────────────────────────────────────

/// The whole page: an outcome, the focused conference's form, and the list.
fn page(uid: &str, token: &str, focus: Option<&str>, outcome: Option<&Outcome>) -> String {
    let mut html = String::new();

    if let Some(outcome) = outcome {
        html.push_str(&format!(
            r#"<p class="{}">{}</p>"#,
            outcome.class(),
            outcome.message()
        ));
    }

    let rows = list(uid, None);

    // The focused conference, when the caller named one and it exists. Rendered
    // above the list because it is what they came here to change.
    if let Some(item_id) = focus.filter(|id| web::is_uuid(id))
        && let Some(title) = conference_title(item_id)
    {
        let subscribed = rows.iter().any(|row| row.item_id == item_id);
        html.push_str(&format!(
            r#"<div class="ritrovo-subscription-toggle"><h2>{title}</h2>{form}<p><a href="/item/{id}" class="ritrovo-back">Back to {title}</a></p></div>"#,
            title = web::escape(&title),
            id = web::escape(item_id),
            form = toggle_form(uid, token, item_id, subscribed, "this conference"),
        ));
    }

    html.push_str("<h2>Conferences you follow</h2>");

    if rows.is_empty() {
        html.push_str(r#"<p class="ritrovo-empty">You are not following any conferences yet.</p>"#);
    } else {
        html.push_str(r#"<ul class="ritrovo-subscriptions">"#);
        for row in &rows {
            html.push_str(&format!(
                r#"<li class="ritrovo-subscription"><a href="/item/{id}">{title}</a> {form}</li>"#,
                id = web::escape(&row.item_id),
                title = web::escape(&row.title),
                form = toggle_form(uid, token, &row.item_id, true, &row.title),
            ));
        }
        html.push_str("</ul>");
    }

    html.push_str(&preference_form(
        uid,
        token,
        notices::preference(uid).unwrap_or(notices::Mode::Each),
    ));

    html
}

/// How the member hears about new comments on the conferences they follow.
///
/// Two radio buttons and a Save button, posted as a plain form. The current
/// choice is checked, so the form states it.
fn preference_form(uid: &str, token: &str, current: Mode) -> String {
    let checked = |mode: Mode| if mode == current { " checked" } else { "" };
    format!(
        r#"<form method="post" action="{action}" class="ritrovo-preference-form" id="notification-preference">
<input type="hidden" name="_token" value="{token}">
<fieldset>
<legend>When someone comments on a conference you follow</legend>
<p><label><input type="radio" name="mode" value="each"{each}> Mail me each comment as it is posted</label></p>
<p><label><input type="radio" name="mode" value="daily"{daily}> Mail me one daily digest instead</label></p>
</fieldset>
<button type="submit">Save</button>
</form>"#,
        action = web::escape(&PATH_PREFERENCE.replace("{uid}", uid)),
        token = web::escape(token),
        each = checked(Mode::Each),
        daily = checked(Mode::Daily),
    )
}

/// One Subscribe or Unsubscribe button, as a form that needs no JavaScript.
///
/// A `<form method="post">` rather than a link, because it changes something:
/// a GET that writes is a GET a crawler will make. There is no AJAX half at
/// all — the kernel's form AJAX is administrator-only and routes through a
/// form service no route calls (`G-AJAX-ADMIN-ONLY-NO-CONDITIONAL-FIELDS`).
fn toggle_form(uid: &str, token: &str, item_id: &str, subscribed: bool, label: &str) -> String {
    let (path, verb) = if subscribed {
        (PATH_UNSUBSCRIBE, "Unsubscribe")
    } else {
        (PATH_SUBSCRIBE, "Subscribe")
    };
    format!(
        r#"<form method="post" action="{action}" class="ritrovo-subscribe-form">
<input type="hidden" name="_token" value="{token}">
<input type="hidden" name="item_id" value="{item_id}">
<button type="submit">{verb}<span class="sr-only"> from {label}</span></button>
</form>"#,
        action = web::escape(&path.replace("{uid}", uid)),
        token = web::escape(token),
        item_id = web::escape(item_id),
        label = web::escape(label),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const UID: &str = "11111111-1111-4111-8111-111111111111";
    const OTHER: &str = "22222222-2222-4222-8222-222222222222";
    const CONF: &str = "33333333-3333-4333-8333-333333333333";

    fn request(uid: &str, caller: &str, authenticated: bool) -> ApiRequest {
        let mut request = ApiRequest::new(
            "subscriptions_show",
            "GET",
            PATH_LIST,
            caller,
            authenticated,
        );
        request.params.insert("uid".to_string(), uid.to_string());
        request
    }

    #[test]
    fn a_member_may_read_their_own_list() {
        assert_eq!(own_uid(&request(UID, UID, true)).as_deref(), Some(UID));
    }

    #[test]
    fn another_members_list_is_refused() {
        assert!(own_uid(&request(OTHER, UID, true)).is_none());
        assert_eq!(refused().status, 403);
    }

    #[test]
    fn an_unauthenticated_caller_is_refused_even_naming_their_own_uid() {
        // The route's permission already stops this. The check does not lean on
        // that, because a grant that reached the anonymous role by mistake
        // should cost a 403 rather than every member's list.
        assert!(own_uid(&request(UID, UID, false)).is_none());
    }

    #[test]
    fn a_request_with_no_uid_in_the_path_is_refused() {
        let request = ApiRequest::new("subscriptions_show", "GET", PATH_LIST, UID, true);
        assert!(own_uid(&request).is_none());
    }

    #[test]
    fn the_form_carries_the_token_and_the_item_and_needs_no_javascript() {
        let html = toggle_form(UID, "tok-123", CONF, false, "RustConf");
        assert!(html.contains(r#"name="_token" value="tok-123""#), "{html}");
        assert!(
            html.contains(&format!(r#"name="item_id" value="{CONF}""#)),
            "{html}"
        );
        assert!(html.contains(r#"method="post""#), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
    }

    #[test]
    fn the_form_posts_to_the_members_own_path() {
        let html = toggle_form(UID, "tok", CONF, false, "RustConf");
        assert!(
            html.contains(&format!(r#"action="/subscriptions/{UID}/subscribe""#)),
            "{html}"
        );
        assert!(!html.contains("{uid}"), "the path template leaked: {html}");
    }

    #[test]
    fn a_subscribed_conference_offers_unsubscribe_and_the_reverse() {
        assert!(toggle_form(UID, "t", CONF, true, "x").contains(">Unsubscribe"));
        assert!(toggle_form(UID, "t", CONF, false, "x").contains(">Subscribe"));
    }

    #[test]
    fn a_title_is_escaped_into_the_button_label() {
        let html = toggle_form(UID, "t", CONF, true, "<script>alert(1)</script>");
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

    #[test]
    fn every_outcome_says_what_happened_and_carries_an_honest_status() {
        assert!(
            Outcome::Subscribed("RustConf".into())
                .message()
                .contains("now subscribed to RustConf")
        );
        assert!(
            Outcome::Unsubscribed("RustConf".into())
                .message()
                .contains("no longer subscribed")
        );
        assert!(
            Outcome::AlreadySubscribed("RustConf".into())
                .message()
                .contains("already subscribed")
        );
        assert!(
            Outcome::NotSubscribed("RustConf".into())
                .message()
                .contains("were not subscribed")
        );
        assert_eq!(Outcome::Subscribed("x".into()).status(), 200);
        assert_eq!(Outcome::NoSuchConference.status(), 404);
        assert_eq!(Outcome::Failed.status(), 500);
    }

    #[test]
    fn a_failure_does_not_read_like_a_success() {
        assert_eq!(Outcome::Failed.class(), "ritrovo-errors");
        assert_eq!(Outcome::NoSuchConference.class(), "ritrovo-errors");
        assert_eq!(Outcome::Subscribed("x".into()).class(), "ritrovo-saved");
    }

    #[test]
    fn a_conference_title_is_escaped_into_the_outcome() {
        let message = Outcome::Subscribed("<b>x</b>".into()).message();
        assert!(!message.contains("<b>"), "{message}");
        assert!(message.contains("&lt;b&gt;"), "{message}");
    }
}
