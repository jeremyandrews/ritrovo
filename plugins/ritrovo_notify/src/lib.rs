//! Subscriptions and notifications for Ritrovo conferences.
//!
//! A signed-in member follows a conference from its own page, sees what they
//! follow on the front page and on a page of their own, and hears about new
//! comments on it by mail: each one as it is posted, or one digest a day.
//!
//! | tap | what it does | where |
//! |---|---|---|
//! | [`tap_perm`] | `manage own subscriptions`, the one permission | here |
//! | [`tap_menu`] + [`tap_page`] | the member's list, subscribe, unsubscribe, the delivery preference | `subscriptions` |
//! | [`tap_item_view`] | the toggle on a conference page, the My Subscriptions tile on the front page | `view` |
//! | [`tap_comment_insert`] | one queued notice per subscriber but the commenter | `notices` |
//! | [`tap_queue_info`] + [`tap_queue_worker`] | mail the notice now, or store it for the digest | `notices` |
//! | [`tap_cron`] | one digest mail a day per member who chose it | `notices` |
//!
//! # The rule every tap here follows
//!
//! **Nothing is declared that has nothing behind it.** That is the rule this
//! plugin was emptied for at 0.102, when its menu entry 404ed and its button did
//! nothing. One permission is declared, not the two `README.md` once listed:
//! `administer notifications` would gate a settings screen that does not exist.
//! Every menu entry is a `MenuRoute::route` whose callback [`tap_page`] serves,
//! asserted by a unit test below rather than by reading. `tap_item_update` is
//! not declared: its producer, the importer firing a tap when it changes a
//! conference, is still blocked on the kernel (STATUS P9).

use trovato_sdk::prelude::*;
use trovato_sdk::types::{ApiRequest, ApiResponse, MenuRoute};

mod notices;
mod subscriptions;
mod view;
mod web;

/// Plugin name, for logging calls.
pub const PLUGIN_NAME: &str = "ritrovo_notify";

/// The permission every route here is gated on.
///
/// This plugin's own, declared by [`tap_perm`] and granted to the
/// `authenticated user` role in `demo/config`, so every signed-in member holds
/// it and no anonymous visitor does. The kernel checks it before dispatch, so
/// an anonymous request never reaches this module — and, because the kernel
/// filters the menu it renders to what the viewer may open, an anonymous
/// visitor is not shown the entry either.
///
/// `ritrovo_forms` had to borrow a kernel permission for the same job, because
/// at 0.102 a plugin's own permission could not be granted to anybody. That
/// workaround is not needed here.
pub(crate) const MEMBER: &str = "manage own subscriptions";

/// The queue this plugin owns: one job per comment notice per subscriber.
pub(crate) const QUEUE_NAME: &str = "ritrovo_notifications";

/// Declare this plugin's permissions.
///
/// One, for now. See the module comment for why `administer notifications` is
/// not here: it would gate a settings screen that does not exist.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        MEMBER,
        "Subscribe to conferences, and see your own subscriptions",
    )]
}

/// Register the routes.
///
/// Four entries: the member's list, and one per write. Only the `GET` is
/// `visible`, because a navigation entry for a `POST` is a link that cannot be
/// followed. `parent("/user")` puts it in the user menu, beside the profile
/// `ritrovo_forms` serves, which is where a person looks for their own things
/// and — since the kernel filters that menu per viewer — the one affordance
/// that is correctly hidden from an anonymous visitor.
///
/// `{uid}` is a path parameter; the kernel extracts it and hands it over in
/// `ApiRequest::params`. It is in the path because the privacy rule needs
/// something to refuse: a list at `/user/subscriptions` could only ever be the
/// caller's own, and story 37.3 asks that another member's be refused.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::route("GET", subscriptions::PATH_LIST, "subscriptions_show")
            .title("Your subscriptions")
            .permission(MEMBER)
            .parent("/user")
            .weight(15)
            .visible(),
        MenuRoute::route("POST", subscriptions::PATH_SUBSCRIBE, "subscribe").permission(MEMBER),
        MenuRoute::route("POST", subscriptions::PATH_UNSUBSCRIBE, "unsubscribe").permission(MEMBER),
        MenuRoute::route("POST", subscriptions::PATH_PREFERENCE, "preference").permission(MEMBER),
    ]
}

/// Serve one request.
///
/// Routed on `callback` rather than on the path, which is what the kernel hands
/// over and what lets one path carry two methods.
#[plugin_tap]
pub fn tap_page(request: ApiRequest) -> ApiResponse {
    match request.callback.as_str() {
        "subscriptions_show" => subscriptions::show(&request),
        "subscribe" => subscriptions::subscribe(&request),
        "unsubscribe" => subscriptions::unsubscribe(&request),
        "preference" => subscriptions::set_preference(&request),
        other => ApiResponse::error(404, &format!("no such callback: {other}")),
    }
}

/// Declare the `ritrovo_notifications` queue.
///
/// [`tap_comment_insert`] fills it with one job per subscriber and
/// [`tap_queue_worker`] drains it. The shape is what the kernel reads: a JSON
/// **array** (`parse_max_concurrency` returns 1 for an object), with
/// `concurrency` the only key read. `max_retries` and `retry_delay_seconds`
/// are not declared because the kernel reads neither.
#[plugin_tap]
pub fn tap_queue_info() -> serde_json::Value {
    serde_json::json!([
        {
            "name": QUEUE_NAME,
            "concurrency": 1
        }
    ])
}

/// The Subscribe toggle on a conference page, and the My Subscriptions tile
/// on the front page. See `view` for how each reaches its template.
#[plugin_tap]
pub fn tap_item_view(item: Item) -> String {
    view::render(&item)
}

/// Queue one notice per subscriber of the conference commented on, except
/// the commenter.
#[plugin_tap]
pub fn tap_comment_insert(comment: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "queued": notices::on_comment_insert(&comment) })
}

/// Deliver one queued notice: mail it now, or store it for the digest.
///
/// A failure that may pass is an error, so the kernel retries the job with a
/// backoff and dead-letters it after its last attempt; a notice that can never
/// go (the comment or the subscription gone, the member opted out) ends the
/// job with `"dropped"`. An `Ok` answer from a `#[plugin_tap]` worker is
/// success whatever it says (FRICTION.md `G-QUEUE-WORKER-ERROR-IS-SUCCESS`),
/// which is why this one returns a `Result`.
#[plugin_tap_result]
pub fn tap_queue_worker(job: serde_json::Value) -> Result<serde_json::Value, String> {
    match notices::work(&job) {
        notices::Outcome::Failed => Err("the notice could not be delivered yet; retrying".into()),
        outcome => Ok(serde_json::json!({ "outcome": outcome.as_str() })),
    }
}

/// Send the day's digests.
#[plugin_tap]
pub fn tap_cron(_input: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "digests": notices::digest() })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const NIL_UUID: &str = "00000000-0000-0000-0000-000000000000";

    fn routes() -> Vec<MenuRoute> {
        __inner_tap_menu()
    }

    #[test]
    fn every_route_is_reachable() {
        // A menu entry whose `handler_type` is not "route", or which names no
        // callback, is a path that 404s and a handler that is dead code. This
        // plugin was emptied for shipping exactly that.
        for route in routes() {
            assert_eq!(route.handler_type, "route", "{}", route.path);
            assert!(!route.callback.is_empty(), "{}", route.path);
        }
    }

    #[test]
    fn every_registered_callback_is_served() {
        for route in routes() {
            let request =
                ApiRequest::new(&route.callback, &route.method, &route.path, NIL_UUID, true);
            assert_ne!(
                __inner_tap_page(request).status,
                404,
                "{} dispatches to nothing",
                route.callback
            );
        }
    }

    #[test]
    fn an_unknown_callback_is_a_404() {
        let request = ApiRequest::new("no_such_thing", "GET", "/x", NIL_UUID, true);
        assert_eq!(__inner_tap_page(request).status, 404);
    }

    #[test]
    fn every_route_is_gated_on_the_members_permission() {
        // An ungated route here would be a page a stranger could post to. The
        // kernel treats an empty permission as public, and `MenuRoute::route`
        // defaults to empty, so forgetting one is silent without this.
        for route in routes() {
            assert_eq!(route.permission, MEMBER, "{} is ungated", route.path);
        }
    }

    #[test]
    fn the_permission_every_route_is_gated_on_is_one_this_plugin_declares() {
        // The gate and the declaration drifting apart would leave every route
        // permanently 403: the kernel checks a string no role can be granted.
        let declared: Vec<String> = __inner_tap_perm().into_iter().map(|p| p.name).collect();
        assert!(declared.contains(&MEMBER.to_string()), "{declared:?}");
    }

    #[test]
    fn no_permission_is_declared_that_nothing_checks() {
        // The rule this plugin was stripped for. `administer notifications` is
        // absent on purpose; it lands with the screen it gates.
        let declared = __inner_tap_perm();
        assert_eq!(declared.len(), 1, "{:?}", declared.len());
        assert_eq!(declared[0].name, MEMBER);
    }

    #[test]
    fn only_a_get_ever_shows_in_navigation() {
        for route in routes().into_iter().filter(|r| r.visible) {
            assert_eq!(route.method, "GET", "{} is a visible POST", route.path);
        }
    }

    #[test]
    fn the_list_sits_under_the_user_menu() {
        let entry = routes()
            .into_iter()
            .find(|r| r.path == subscriptions::PATH_LIST && r.visible)
            .expect("the list has a visible entry");
        assert_eq!(entry.parent.as_deref(), Some("/user"));
    }

    #[test]
    fn every_write_is_a_post() {
        for path in [
            subscriptions::PATH_SUBSCRIBE,
            subscriptions::PATH_UNSUBSCRIBE,
            subscriptions::PATH_PREFERENCE,
        ] {
            let route = routes()
                .into_iter()
                .find(|r| r.path == path)
                .expect("the write is registered");
            assert_eq!(route.method, "POST", "{path} writes on a {}", route.method);
        }
    }

    #[test]
    fn every_route_is_scoped_to_one_member_by_its_path() {
        // The privacy rule needs something to refuse. A path with no `{uid}`
        // could only ever be the caller's own.
        for route in routes() {
            assert!(route.path.contains("{uid}"), "{} is not scoped", route.path);
        }
    }

    #[test]
    fn the_queue_is_declared_as_the_array_the_kernel_reads() {
        // `parse_max_concurrency` reads a JSON array and returns 1 for anything
        // else, so the object this plugin used to return was ignored in full.
        let declared = __inner_tap_queue_info();
        let queues = declared.as_array().expect("an array: {declared}");
        assert_eq!(queues.len(), 1);
        assert_eq!(queues[0]["name"], QUEUE_NAME);
        assert_eq!(queues[0]["concurrency"], 1);
    }

    #[test]
    fn the_queue_declares_no_key_the_kernel_ignores() {
        // `max_retries` and `retry_delay_seconds` were declared here and read
        // by nothing. A declaration the kernel ignores is a promise to the next
        // reader that nothing keeps.
        let declared = __inner_tap_queue_info();
        let queue = &declared.as_array().expect("an array")[0];
        let keys: Vec<&String> = queue.as_object().expect("an object").keys().collect();
        assert_eq!(keys.len(), 2, "{keys:?}");
        for ignored in ["max_retries", "retry_delay_seconds"] {
            assert!(queue.get(ignored).is_none(), "{ignored} is declared again");
        }
    }
}
