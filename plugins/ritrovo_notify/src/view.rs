//! What this plugin adds to a page through `tap_item_view`: the Subscribe
//! toggle on a conference page (STATUS P8), and the My Subscriptions tile on
//! the front page (STATUS D12).
//!
//! # How a view tap's output reaches the page
//!
//! Since Trovato `c8d1883` (B74.1) the item template gets every plugin's view
//! tap output on its own, as `plugin_output`, apart from the kernel's field
//! dump in `children` (`crates/kernel/src/routes/item.rs:554-562`, `:742`), and
//! names its viewer as `viewer` (`:745`). The page template is rendered from
//! the same context, so it has both as well.
//!
//! `plugin_output` is still ONE string for every plugin: on a conference page
//! it is `ritrovo_cfp`'s badge, then `ritrovo_translate`'s switcher, then this
//! plugin's toggle, concatenated (`item.rs:558-561`), and the conference
//! template already draws its own badge and switcher. So each block here is
//! wrapped in an HTML comment marker, and the template prints the part between
//! two markers and nothing else. That split is safe where the old one on
//! `children` was not: every value this plugin and its neighbours print goes
//! through an escaper that turns `<` into `&lt;`, so no plugin's output can
//! contain the marker except this plugin's own. FRICTION.md,
//! `G-PLUGIN-OUTPUT-IS-ONE-STRING-FOR-EVERY-PLUGIN`.
//!
//! # Why the toggle's token is in the page template
//!
//! A view tap is given no CSRF token: `tap_item_view` runs with a request state
//! built from the viewer alone (`crates/kernel/src/content/item_service.rs:1569`
//! and `:772-774`), and the item template's context has none either
//! (`item.rs:729-776`). The only token on an item page is `csrf_token`, which
//! `inject_site_context_for` adds for a signed-in viewer after the item
//! template has rendered (`crates/kernel/src/routes/helpers.rs:429-431`), for
//! the page template. Ritrovo's page template already posts its Log out form
//! with it.
//!
//! So the toggle is two halves that the HTML `form` attribute joins, and that
//! need no JavaScript: Ritrovo's `page.html` renders one hidden
//! `<form id="ritrovo-subscription-form">` carrying `_token` and `item_id` on a
//! conference page for a signed-in viewer, and this tap renders the visible
//! button that submits it, with `formaction` naming subscribe or unsubscribe,
//! because only this tap knows which. FRICTION.md,
//! `G-VIEW-TAP-HAS-NO-CSRF-TOKEN`.

use trovato_sdk::host;
use trovato_sdk::types::{Item, LIVE_STAGE_UUID};

use crate::{subscriptions, web};

/// The front page item when the plugin's `front_page_item` variable is unset:
/// `demo/config/variable.site_front_page.yml`'s `/item/{id}`, the seeded
/// "Welcome to Ritrovo" page. Its view tap output is where the My
/// Subscriptions tile comes from. Held to the config by
/// `demo/checks/tests/demo_wiring.rs`.
///
/// A plugin cannot read the site's own `site_front_page` setting (its
/// variables are namespaced to `plugin.ritrovo_notify.*`, FRICTION.md
/// `G-PLUGIN-HAS-NO-SITE-URL`), so a site that makes another item its front
/// page sets `plugin.ritrovo_notify.front_page_item` to that item's id as well;
/// no rebuild is needed.
pub const FRONT_PAGE_ITEM: &str = "7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06";

/// The front page item's id: the plugin's `front_page_item` variable, else
/// [`FRONT_PAGE_ITEM`].
fn front_page_item() -> String {
    host::variables_get("front_page_item", FRONT_PAGE_ITEM)
        .ok()
        .map(|id| id.trim().to_string())
        .filter(|id| web::is_uuid(id))
        .unwrap_or_else(|| FRONT_PAGE_ITEM.to_string())
}

/// The marker around the toggle, which `elements/item--conference.html` splits
/// `plugin_output` on.
pub const TOGGLE_MARKER: &str = "<!--ritrovo-subscribe-->";

/// The marker around the tile, which `page--front.html` splits on.
pub const TILE_MARKER: &str = "<!--ritrovo-my-subscriptions-->";

/// The `id` of the hidden form in Ritrovo's `page.html` the toggle submits.
pub const FORM_ID: &str = "ritrovo-subscription-form";

/// At most this many conferences in the tile; the rest are one link away.
const TILE_ROWS: usize = 8;

/// Who is looking, as the view tap can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Viewer {
    /// Not signed in, or signed in without `manage own subscriptions`: offered
    /// a sign in link, never a control that would refuse them.
    Visitor,
    /// A signed-in member who may subscribe, by id.
    Member(String),
}

/// The viewer of the page this tap is rendering.
///
/// `current-user-id` answers the nil uuid for an anonymous visitor, so the id
/// alone is not enough; the permission is the same one every route here is
/// gated on.
fn viewer() -> Viewer {
    let id = host::current_user_id();
    if web::is_uuid(&id)
        && id != "00000000-0000-0000-0000-000000000000"
        && host::current_user_has_permission(crate::MEMBER)
    {
        Viewer::Member(id)
    } else {
        Viewer::Visitor
    }
}

/// The view tap's body.
pub fn render(item: &Item) -> String {
    let id = item.id.to_string();
    if item.item_type == "conference" {
        // Only a published conference on Live takes subscriptions, so only one
        // shows the control. An editor previewing an Incoming or Curated one
        // sees nothing here, and the endpoint refuses it anyway.
        let live = item.status == 1 && item.stage_id.to_string() == LIVE_STAGE_UUID;
        if !live {
            return String::new();
        }
        return match viewer() {
            Viewer::Visitor => toggle_html(&id, None),
            Viewer::Member(uid) => {
                let following = subscriptions::is_subscribed(&uid, &id);
                toggle_html(&id, Some((&uid, following)))
            }
        };
    }
    if id == front_page_item()
        && let Viewer::Member(uid) = viewer()
    {
        let rows: Vec<(String, String)> = subscriptions::list(&uid, Some(TILE_ROWS as u32))
            .into_iter()
            .map(|row| (row.item_id, row.title))
            .collect();
        return tile_html(&uid, &rows);
    }
    String::new()
}

/// The toggle for one conference.
///
/// `member` is `None` for a visitor, who gets a sign in link that comes back
/// to this page, and `Some((uid, following))` for a member, who gets the button
/// that submits the page's hidden form to subscribe or to unsubscribe. The
/// sentence before the button says the current state in words, so the label is
/// never the only statement of it.
pub fn toggle_html(item_id: &str, member: Option<(&str, bool)>) -> String {
    let inner = match member {
        None => format!(
            r#"<p class="ritrovo-subscribe__signin"><a href="/user/login?destination=/item/{id}">Sign in to subscribe</a> and hear about new comments on this conference.</p>"#,
            id = web::escape(item_id),
        ),
        Some((uid, following)) => {
            let (path, verb, state) = if following {
                (
                    subscriptions::PATH_UNSUBSCRIBE,
                    "Unsubscribe",
                    "You follow this conference.",
                )
            } else {
                (
                    subscriptions::PATH_SUBSCRIBE,
                    "Subscribe",
                    "Follow this conference to hear about new comments.",
                )
            };
            format!(
                r#"<p class="ritrovo-subscribe__state">{state}</p><button type="submit" form="{form}" formaction="{action}" name="return" value="item" class="ritrovo-subscribe__button">{verb}</button> <a class="ritrovo-subscribe__manage" href="{list}">Your subscriptions</a>"#,
                form = FORM_ID,
                action = web::escape(&path.replace("{uid}", uid)),
                list = web::escape(&subscriptions::PATH_LIST.replace("{uid}", uid)),
            )
        }
    };
    format!(r#"{TOGGLE_MARKER}<div class="ritrovo-subscribe">{inner}</div>{TOGGLE_MARKER}"#)
}

/// The My Subscriptions tile: the member's own Live conferences, newest
/// subscription first, in the markup the kernel gives its own tiles
/// (`crates/kernel/src/services/tile.rs`, `wrap_tile`), so the front page's
/// tile grid styles it like its neighbours.
pub fn tile_html(uid: &str, rows: &[(String, String)]) -> String {
    let mut body = String::new();
    if rows.is_empty() {
        body.push_str(
            r#"<p class="tile-list__empty">You are not following any conferences yet. Open one and press Subscribe.</p>"#,
        );
    } else {
        body.push_str(r#"<ul class="tile-list">"#);
        for (id, title) in rows.iter().take(TILE_ROWS) {
            body.push_str(&format!(
                r#"<li class="tile-list__item"><a href="/item/{id}">{title}</a></li>"#,
                id = web::escape(id),
                title = web::escape(title),
            ));
        }
        body.push_str("</ul>");
    }
    body.push_str(&format!(
        r#"<p class="tile-more"><a href="{list}">Your subscriptions &rarr;</a></p>"#,
        list = web::escape(&subscriptions::PATH_LIST.replace("{uid}", uid)),
    ));
    format!(
        "{TILE_MARKER}<div class=\"tile tile--plugin tile--my_subscriptions\" id=\"tile-my_subscriptions\">\n\
         <h3 class=\"tile__title\">My Subscriptions</h3>\n\
         <div class=\"tile__content\">\n{body}</div>\n</div>\n{TILE_MARKER}"
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    const UID: &str = "11111111-1111-4111-8111-111111111111";
    const CONF: &str = "33333333-3333-4333-8333-333333333333";

    /// The part between the two markers, as the templates take it.
    fn between(html: &str, marker: &str) -> String {
        let parts: Vec<&str> = html.split(marker).collect();
        assert_eq!(parts.len(), 3, "two markers expected: {html}");
        parts[1].to_string()
    }

    #[test]
    fn a_visitor_is_offered_a_sign_in_link_and_no_button() {
        let html = toggle_html(CONF, None);
        let inner = between(&html, TOGGLE_MARKER);
        assert!(inner.contains("/user/login?destination=/item/"), "{inner}");
        assert!(!inner.contains("<button"), "{inner}");
        assert!(!inner.contains("formaction"), "{inner}");
    }

    #[test]
    fn a_member_not_following_is_offered_subscribe_and_the_reverse() {
        let html = toggle_html(CONF, Some((UID, false)));
        assert!(html.contains(">Subscribe</button>"), "{html}");
        assert!(
            html.contains(&format!(
                r#"formaction="/user/{UID}/subscriptions/subscribe""#
            )),
            "{html}"
        );
        let html = toggle_html(CONF, Some((UID, true)));
        assert!(html.contains(">Unsubscribe</button>"), "{html}");
        assert!(html.contains("You follow this conference."), "{html}");
        assert!(
            html.contains(&format!(
                r#"formaction="/user/{UID}/subscriptions/unsubscribe""#
            )),
            "{html}"
        );
    }

    #[test]
    fn the_button_submits_the_page_form_and_needs_no_javascript() {
        let html = toggle_html(CONF, Some((UID, false)));
        assert!(html.contains(&format!(r#"form="{FORM_ID}""#)), "{html}");
        assert!(html.contains(r#"type="submit""#), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
    }

    #[test]
    fn the_tile_lists_the_members_conferences_escaped_and_links_their_list() {
        let rows = vec![(CONF.to_string(), "<b>RustConf</b>".to_string())];
        let html = tile_html(UID, &rows);
        let inner = between(&html, TILE_MARKER);
        assert!(inner.contains("tile--my_subscriptions"), "{inner}");
        assert!(
            inner.contains(&format!(r#"href="/item/{CONF}""#)),
            "{inner}"
        );
        assert!(inner.contains("&lt;b&gt;RustConf&lt;/b&gt;"), "{inner}");
        assert!(
            inner.contains(&format!(r#"href="/user/{UID}/subscriptions""#)),
            "{inner}"
        );
    }

    #[test]
    fn an_empty_tile_says_so() {
        let html = tile_html(UID, &[]);
        assert!(html.contains("not following any conferences yet"), "{html}");
    }

    #[test]
    fn no_escaped_value_can_forge_a_marker() {
        // The templates split on the markers. A title printed through the
        // escaper cannot close one early.
        let rows = vec![(CONF.to_string(), TILE_MARKER.to_string())];
        let html = tile_html(UID, &rows);
        assert_eq!(html.matches(TILE_MARKER).count(), 2, "{html}");
    }
}
