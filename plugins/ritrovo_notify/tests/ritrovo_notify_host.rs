#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ritrovo_notify` on the real kernel: install, enable, the migration, the
//! subscription routes driven the way a browser drives them, and the comment
//! thread `demo/config` now opens to every signed-in member.
//!
//! Everything here runs against the **compiled** module loaded from the
//! assembled overlay and the kernel's own router, session and database. No SDK
//! stub answers anything: a test that passes because a host function returned a
//! default is a test that proves nothing about what ships.
//!
//! Needs Postgres (`DATABASE_URL`) and Redis (`REDIS_URL`), and the assembled
//! overlay:
//!
//! ```text
//! cargo build --target wasm32-wasip1 --release && scripts/assemble-overlay.sh
//! ```

#[path = "../../../tests/host/mod.rs"]
mod host;

use host::serial;
use uuid::Uuid;

const PLUGIN: &str = "ritrovo_notify";

/// The path the plugin registers, with `{uid}` filled in.
fn list_path(uid: Uuid) -> String {
    format!("/subscriptions/{uid}")
}

fn subscribe_path(uid: Uuid) -> String {
    format!("/subscriptions/{uid}/subscribe")
}

fn unsubscribe_path(uid: Uuid) -> String {
    format!("/subscriptions/{uid}/unsubscribe")
}

/// Pull the plugin's own CSRF token out of a page it rendered.
///
/// The token is single-use and minted per request, so a write has to be driven
/// from the page that offered it, exactly as a browser does.
fn token_from(html: &str) -> String {
    let marker = r#"name="_token" value=""#;
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("no _token in the page: {html}"))
        + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("the token is quoted");
    rest[..end].to_string()
}

/// One hidden input's value out of a kernel-rendered form: the first one after
/// the start of `html`.
fn hidden(html: &str, name: &str) -> String {
    let marker = format!(r#"name="{name}" value=""#);
    let start = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no {name} input in: {html}"))
        + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("the value is quoted");
    rest[..end].to_string()
}

/// How many rows the kernel's table holds for this member and item.
async fn rows(pool: &sqlx::PgPool, user_id: Uuid, item_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE user_id = $1 AND item_id = $2",
    )
    .bind(user_id)
    .bind(item_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[test]
fn the_kernel_installs_enables_and_loads_the_module() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::uninstall(&pool, PLUGIN).await;

        host::install_and_enable(&pool, PLUGIN)
            .await
            .unwrap_or_else(|e| panic!("the kernel would not install {PLUGIN}: {e}"));
        assert_eq!(
            host::plugin_status(&pool, PLUGIN).await,
            Some(trovato_kernel::plugin::status::STATUS_ENABLED)
        );

        let disp = host::dispatcher(PLUGIN);
        let compiled = disp.runtime().get_plugin(PLUGIN).unwrap();
        compiled
            .info
            .check_api_compatibility()
            .unwrap_or_else(|e| panic!("{e:#}"));

        // The module loaded at all, which is the check that the manifest's
        // `host_interfaces` covers what the compiled module imports: the kernel
        // builds this plugin's linker from that list and refuses a module that
        // imports anything else. The list is derived from the import section
        // rather than from reading the source: `db` and `logging` as before,
        // since A47 `item-api` and `query` (the conferences and comments, which
        // SQL used to read), and since A12b `user-api` (the view tap's viewer, a commenter's
        // name), `queue` (a notice per subscriber), `mail` (the notices) and
        // `variables` (the site URL links in a mail start with).
        assert_eq!(
            compiled
                .info
                .capabilities
                .as_ref()
                .map(|c| c.host_interfaces.clone())
                .unwrap_or_default(),
            [
                "db",
                "item-api",
                "logging",
                "mail",
                "query",
                "queue",
                "user-api",
                "variables"
            ]
        );
    });
}

#[test]
fn the_migrations_apply_and_apply_again_as_a_no_op() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::uninstall(&pool, PLUGIN).await;
        sqlx::raw_sql("DROP TABLE IF EXISTS pending_notifications")
            .execute(&pool)
            .await
            .unwrap();

        let first = host::run_migrations(&pool, PLUGIN).await;
        assert_eq!(
            first,
            [
                "migrations/001_create_pending_notifications.sql",
                "migrations/002_create_preference_and_digest_marker.sql",
                "migrations/003_own_subscriptions.sql",
            ]
        );
        assert_eq!(host::applied_migrations(&pool, PLUGIN).await, first);

        assert!(
            host::run_migrations(&pool, PLUGIN).await.is_empty(),
            "the runner re-applied a recorded migration"
        );
        host::replay_migrations_raw(&pool, PLUGIN).await;

        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_name = 'pending_notifications' ORDER BY ordinal_position",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            columns,
            [
                "id",
                "user_id",
                "event_type",
                "item_id",
                "payload",
                "created",
                "sent",
                "sent_at"
            ]
        );
    });
}

/// The declaration the eventual queue fix attaches to.
///
/// Asserted through the kernel's dispatcher rather than by calling the tap
/// function, because the shape that matters is the JSON the kernel parses. It
/// reads a JSON **array** and returns a concurrency of 1 for anything else, so
/// the object this plugin used to return was ignored in full.
#[test]
fn the_queue_declaration_loads_and_the_kernel_reads_it_as_an_array() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::install_and_enable(&pool, PLUGIN).await.unwrap();

        let disp = host::dispatcher(PLUGIN);
        assert!(
            !disp.registry().get_handlers("tap_queue_info").is_empty(),
            "tap_queue_info is not registered"
        );

        let output = host::dispatch(
            &pool,
            &disp,
            PLUGIN,
            "tap_queue_info",
            "{}",
            host::visitor(&pool, &[]).await,
            host::offline_client(),
        )
        .await;
        let declared = host::json(&output);
        // `#[plugin_tap]` may hand back a JSON string wrapping the value, which
        // is the same double encoding the kernel's own parser accepts.
        let declared = match declared.as_str() {
            Some(inner) => host::json(inner),
            None => declared,
        };

        let queues = declared
            .as_array()
            .unwrap_or_else(|| panic!("the kernel reads an array; got {declared}"));
        assert_eq!(queues.len(), 1, "{declared}");
        assert_eq!(queues[0]["name"], "ritrovo_notifications");
        assert_eq!(queues[0]["concurrency"], 1);

        // Keys the kernel ignores are not declared. `max_retries` and
        // `retry_delay_seconds` were here and read by nothing.
        let object = queues[0].as_object().unwrap();
        assert_eq!(object.len(), 2, "{object:?}");
    });
}

/// The permission the routes are gated on is one a role can actually hold.
///
/// This is the tap that was dispatched nowhere at 0.102. It fails against a
/// kernel that does not dispatch `tap_perm`, which is the point: it is the
/// assertion that the gap closed.
#[test]
fn the_declared_permission_is_stored_where_the_kernel_looks() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::install_and_enable(&pool, PLUGIN).await.unwrap();

        let disp = host::dispatcher(PLUGIN);
        let output = host::dispatch(
            &pool,
            &disp,
            PLUGIN,
            "tap_perm",
            "{}",
            host::visitor(&pool, &[]).await,
            host::offline_client(),
        )
        .await;

        let registry =
            trovato_kernel::plugin::permission_registry::PluginPermissionRegistry::from_tap_results(
                vec![(PLUGIN.to_string(), output)],
            );
        trovato_kernel::plugin::permission_registry::persist(&pool, &registry)
            .await
            .expect("persist declared permissions");

        let stored: Option<String> = sqlx::query_scalar(
            "SELECT plugin FROM plugin_permission WHERE name = 'manage own subscriptions'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert_eq!(stored.as_deref(), Some(PLUGIN));
    });
}

/// Subscribe, then unsubscribe, through the real routes as a real member.
///
/// The row is read back from `ritrovo_notify_subscription`, the kernel's own table, which
/// is the half of step 3's first decision that had to be proved rather than
/// argued: the database policy admits a kernel table a plugin did not create.
#[test]
fn a_member_subscribes_and_unsubscribes_and_the_row_lands_in_the_plugins_table() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Subscribable Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-05-01" }),
        )
        .await;

        let (cookies, uid) = app.login_as_new_member(&[]).await;

        // The list starts empty and offers the Subscribe form for this
        // conference, because the page was asked for with it in focus.
        let page = app
            .get(
                &format!("{}?conference={}", list_path(uid), conference.id),
                &cookies,
            )
            .await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(
            page.body.contains("not following any conferences"),
            "{}",
            page.body
        );
        assert!(page.body.contains(">Subscribe"), "{}", page.body);
        assert_eq!(rows(&pool, uid, conference.id).await, 0);

        // Subscribe, posting the way a browser posts: form-urlencoded, the
        // token in the body, no header.
        let token = token_from(&page.body);
        let posted = app
            .post_form(
                &subscribe_path(uid),
                &format!("_token={token}&item_id={}", conference.id),
                &cookies,
            )
            .await;
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert!(posted.body.contains("now subscribed to"), "{}", posted.body);
        assert_eq!(
            rows(&pool, uid, conference.id).await,
            1,
            "the row did not land in ritrovo_notify_subscription"
        );

        // The list now names it, and offers Unsubscribe instead.
        let page = app.get(&list_path(uid), &cookies).await;
        assert!(page.body.contains("Subscribable Conf"), "{}", page.body);
        assert!(page.body.contains(">Unsubscribe"), "{}", page.body);

        // Unsubscribe, and it is gone.
        let token = token_from(&page.body);
        let posted = app
            .post_form(
                &unsubscribe_path(uid),
                &format!("_token={token}&item_id={}", conference.id),
                &cookies,
            )
            .await;
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert!(
            posted.body.contains("no longer subscribed"),
            "{}",
            posted.body
        );
        assert_eq!(rows(&pool, uid, conference.id).await, 0, "the row survived");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(conference.id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// One member's list is not another's.
#[test]
fn the_list_is_the_members_own_and_another_members_is_refused() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Private Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-06-01" }),
        )
        .await;

        // One member subscribes.
        let (cookies, uid) = app.login_as_new_member(&[]).await;
        let page = app
            .get(
                &format!("{}?conference={}", list_path(uid), conference.id),
                &cookies,
            )
            .await;
        let token = token_from(&page.body);
        app.post_form(
            &subscribe_path(uid),
            &format!("_token={token}&item_id={}", conference.id),
            &cookies,
        )
        .await;

        // Their own list shows it.
        let own = app.get(&list_path(uid), &cookies).await;
        assert_eq!(own.status, 200);
        assert!(own.body.contains("Private Conf"), "{}", own.body);

        // Another member, holding the same permission, is refused — and is not
        // told what is on the list they were refused.
        let (other_cookies, other_uid) = app.login_as_new_member(&[]).await;
        let theirs = app.get(&list_path(uid), &other_cookies).await;
        assert_eq!(theirs.status, 403, "{}", theirs.body);
        assert!(!theirs.body.contains("Private Conf"), "{}", theirs.body);

        // And their own list is genuinely empty rather than the first member's.
        let own_other = app.get(&list_path(other_uid), &other_cookies).await;
        assert_eq!(own_other.status, 200);
        assert!(
            !own_other.body.contains("Private Conf"),
            "{}",
            own_other.body
        );

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(conference.id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// An anonymous visitor is offered nothing and can post nothing.
#[test]
fn an_anonymous_visitor_sees_no_control_and_cannot_post_to_the_endpoint() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Anonymous Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-07-01" }),
        )
        .await;
        let stranger = Uuid::now_v7();

        // The list is not served to an anonymous visitor at all, so there is no
        // page on which a Subscribe control could appear. 401 rather than 403
        // because they are not signed in; a redirect to the login form is what
        // this would be if a plugin route could set a header
        // (`G-PLUGIN-ROUTE-NO-HEADERS`).
        let page = app.get(&list_path(stranger), "").await;
        assert_eq!(page.status, 401, "{}", page.body);
        assert!(!page.body.contains("Subscribe"), "{}", page.body);

        // The conference page offers no subscribe control either, which is the
        // finding rather than the feature: the item template's context carries
        // no viewer, so a control rendered there would be shown to everyone.
        let conference_page = app.get(&format!("/item/{}", conference.id), "").await;
        assert_eq!(conference_page.status, 200);
        assert!(
            !conference_page.body.contains("ritrovo-subscribe-form"),
            "a subscribe control reached an anonymous conference page"
        );

        // A direct post is refused, with nothing written.
        let posted = app
            .post_form(
                &subscribe_path(stranger),
                &format!("_token=forged&item_id={}", conference.id),
                "",
            )
            .await;
        assert!(
            posted.status == 401 || posted.status == 403,
            "an anonymous post was answered {}: {}",
            posted.status,
            posted.body
        );
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE item_id = $1",
        )
        .bind(conference.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(total, 0, "an anonymous post wrote a subscription");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(conference.id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// A subscription to something that is not a published conference is refused.
///
/// Without this the endpoint would take any uuid, and a row naming an item the
/// member cannot see would put its title on their list the day it was published.
#[test]
fn a_subscription_to_something_that_is_not_a_published_conference_is_refused() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        // A real conference, only so the page has a form on it to take a token
        // from: an empty list offers no control and therefore no token, which is
        // correct and is why this fixture exists.
        let real = host::create_conference(
            &pool,
            &items,
            "Real Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-09-01" }),
        )
        .await;

        let (cookies, uid) = app.login_as_new_member(&[]).await;

        for bogus in [Uuid::now_v7().to_string(), "not-a-uuid".to_string()] {
            // A fresh page each time: the token is single-use.
            let page = app
                .get(
                    &format!("{}?conference={}", list_path(uid), real.id),
                    &cookies,
                )
                .await;
            let token = token_from(&page.body);

            let posted = app
                .post_form(
                    &subscribe_path(uid),
                    &format!("_token={token}&item_id={bogus}"),
                    &cookies,
                )
                .await;
            assert_eq!(posted.status, 404, "{bogus} was accepted: {}", posted.body);
            assert!(
                posted.body.contains("could not be found"),
                "{}",
                posted.body
            );
        }

        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE user_id = $1",
        )
        .bind(uid)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(total, 0, "a refused subscription still wrote a row");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(real.id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// A conference on an internal stage cannot be subscribed to, and a subscription
/// to one does not show on the member's list.
///
/// Incoming and Curated conferences are published (`status = 1`) and are not
/// Live: a member cannot see them, so the subscribe endpoint must not confirm one
/// exists, by title or otherwise, and the list must not name one. The second
/// half uses a row written straight into the kernel's table, standing for a
/// subscription made while the conference was Live and kept when an editor
/// pulled it back.
#[test]
fn a_conference_not_on_live_cannot_be_subscribed_to_and_is_not_listed() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let live = host::create_conference(
            &pool,
            &items,
            "Live Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-09-01" }),
        )
        .await;
        let incoming = host::create_conference(
            &pool,
            &items,
            "Incoming Secret Conf",
            Some(host::INCOMING_STAGE),
            serde_json::json!({ "field_start_date": "2027-09-02" }),
        )
        .await;
        let curated = host::create_conference(
            &pool,
            &items,
            "Curated Secret Conf",
            Some(host::CURATED_STAGE),
            serde_json::json!({ "field_start_date": "2027-09-03" }),
        )
        .await;

        let (cookies, uid) = app.login_as_new_member(&[]).await;

        for hidden_item in [&incoming, &curated] {
            let page = app
                .get(
                    &format!("{}?conference={}", list_path(uid), live.id),
                    &cookies,
                )
                .await;
            let token = token_from(&page.body);
            let posted = app
                .post_form(
                    &subscribe_path(uid),
                    &format!("_token={token}&item_id={}", hidden_item.id),
                    &cookies,
                )
                .await;
            assert_eq!(
                posted.status, 404,
                "{} was accepted: {}",
                hidden_item.title, posted.body
            );
            assert!(
                !posted.body.contains(&hidden_item.title),
                "the refusal named {}: {}",
                hidden_item.title,
                posted.body
            );
            assert_eq!(rows(&pool, uid, hidden_item.id).await, 0);
        }

        // One subscription to a Live conference and one kept from before the
        // curated conference was pulled back: only the Live one is listed.
        for item in [&live, &curated] {
            sqlx::query(
                "INSERT INTO ritrovo_notify_subscription (user_id, item_id) VALUES ($1, $2)",
            )
            .bind(uid)
            .bind(item.id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let page = app.get(&list_path(uid), &cookies).await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(page.body.contains("Live Conf"), "{}", page.body);
        assert!(
            !page.body.contains("Curated Secret Conf"),
            "the list names a conference that is not Live: {}",
            page.body
        );

        sqlx::query("DELETE FROM ritrovo_notify_subscription WHERE user_id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        for item in [&live, &incoming, &curated] {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item.id)
                .execute(&pool)
                .await
                .unwrap();
        }
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE user_id = $1) \
                  + (SELECT COUNT(*) FROM item WHERE id = ANY($2))",
        )
        .bind(uid)
        .bind(vec![live.id, incoming.id, curated.id])
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");
    });
}

/// A signed-in member posts a comment on a conference, and the reply nests.
///
/// This is story 37.1 driven through the kernel's real comment route, and what
/// it really tests is `demo/config`: the member holds `post comments` only
/// because the authenticated role grants it, which is a thing no role could
/// hold before 0.103.0 dispatched `tap_perm`. Before that change this same
/// request was a 403.
///
/// **Where the token comes from.** The comment form on the conference's own
/// page, as a browser takes it: the kernel renders that form through its forms
/// pipeline since Trovato 0468762 ("Account and comment forms on the form
/// pipeline"), and a post must carry both its `_token` and the `_form_build_id`
/// it was rendered with (`check_as`, crates/kernel/src/routes/admin_form.rs:145).
/// A token minted on some other page is a valid CSRF token and is still not
/// this form, and the kernel answers it with a redirect and writes nothing. So
/// each post reads a fresh form, and the route under test is the kernel's own.
///
/// **What this does not cover, and where that is covered.** The rendered thread:
/// the depth class, the reply link, the form a signed-in member sees instead of
/// "Log in to post a comment". None of it can render without the kernel's
/// templates. `scripts/verify-demo.sh` asserts all of it against the released
/// image, where those templates are the ones the site actually serves.
#[test]
fn a_member_posts_a_comment_on_a_conference_and_a_reply_nests_under_it() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::enable_comments(&app.state, &pool).await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Commentable Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-08-01" }),
        )
        .await;

        let (cookies, _) = app.login_as_new_member(&[]).await;

        // One form per post: the token store is single-use, and the build id
        // names one rendering of the form.
        let form = |app: &'static host::App, cookies: String| async move {
            let page = app.get(&format!("/item/{}", conference.id), &cookies).await;
            assert_eq!(page.status, 200, "{}", page.body);
            let start = page
                .body
                .find(r#"id="comment-form""#)
                .unwrap_or_else(|| panic!("no comment form on the item page: {}", page.body));
            let html = &page.body[start..];
            format!(
                "_token={}&_form_build_id={}",
                hidden(html, "_token"),
                hidden(html, "_form_build_id")
            )
        };

        let first = form(app, cookies.clone()).await;
        let posted = app
            .post_form(
                &format!("/api/v1/item/{}/comments", conference.id),
                &format!("{first}&parent_id=&body=A+first+comment"),
                &cookies,
            )
            .await;
        assert!(
            posted.status < 400,
            "a signed-in member could not comment: {} {}",
            posted.status,
            posted.body
        );
        // A form post is answered with a redirect whose query names the
        // outcome; a refused token is a redirect too, to `?comment=error`.
        assert!(
            posted.location.contains("comment=posted"),
            "the kernel did not post the comment: {}",
            posted.location
        );

        let (parent, depth): (Uuid, i16) = sqlx::query_as(
            "SELECT id, depth FROM comment WHERE item_id = $1 ORDER BY created DESC LIMIT 1",
        )
        .bind(conference.id)
        .fetch_one(&pool)
        .await
        .expect("the comment landed");
        assert_eq!(depth, 0, "a comment with no parent is not at the root");

        let second = form(app, cookies.clone()).await;
        let replied = app
            .post_form(
                &format!("/api/v1/item/{}/comments", conference.id),
                &format!("{second}&parent_id={parent}&body=A+threaded+reply"),
                &cookies,
            )
            .await;
        assert!(
            replied.status < 400,
            "the reply was refused: {} {}",
            replied.status,
            replied.body
        );
        assert!(
            replied.location.contains("comment=posted"),
            "the kernel did not post the reply: {}",
            replied.location
        );

        // The kernel's trigger computes depth from the parent, and the thread
        // reader is what the template renders from: this is the nesting.
        let thread = app
            .state
            .comments_if_enabled()
            .expect("comments are enabled")
            .thread(
                conference.id,
                trovato_kernel::content::comment_kind::ThreadOrder::OldestFirst,
                None,
                50,
            )
            .await
            .expect("read the thread")
            .comments;
        assert_eq!(thread.len(), 2, "{thread:?}");
        assert_eq!(thread[0].comment.depth, 0);
        assert_eq!(
            thread[1].comment.depth, 1,
            "the reply is not nested under its parent"
        );
        assert_eq!(thread[1].comment.parent_id, Some(parent));
        assert!(thread[0].comment.body.contains("A first comment"));
        assert!(thread[1].comment.body.contains("A threaded reply"));

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(conference.id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// An anonymous visitor cannot comment, which is the other half of the grant.
#[test]
fn an_anonymous_visitor_cannot_comment() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::enable_comments(&app.state, &pool).await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Anonymous Comment Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-10-01" }),
        )
        .await;

        let posted = app
            .post_form(
                &format!("/api/v1/item/{}/comments", conference.id),
                "_token=forged&parent_id=&body=Spam",
                "",
            )
            .await;
        // Not a success. A form post is answered with a redirect back to the
        // item carrying `?comment=error` rather than a status, which is why
        // this asks "not 2xx" rather than naming one code, and why the row
        // count below is the assertion that actually matters: a redirect that
        // had written the comment would look identical here.
        assert!(
            !(200..300).contains(&posted.status),
            "an anonymous comment was accepted: {} {}",
            posted.status,
            posted.body
        );

        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM comment WHERE item_id = $1")
            .bind(conference.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(total, 0, "an anonymous post wrote a comment");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(conference.id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

// ===========================================================================
// A12b: the toggle on the conference page (P8), the My Subscriptions tile
// (D12), comment notices (37.6), the queue worker (P11) and the digest (P12).
//
// Every test below removes what it made before it returns: the accounts, the
// subscriptions, the comments, the queued jobs, the stored notices, the digest
// markers, the preference rows and the queued mail. `leftovers` is the check.
// ===========================================================================

use std::sync::Arc;

use trovato_kernel::services::email::EmailService;
use trovato_kernel::tap::RequestState;

/// The front page item, as `demo/config/variable.site_front_page.yml` names it.
const FRONT_PAGE: &str = "7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06";

/// An email service whose transport is never used: nothing here drains the
/// outbox, so every message a plugin sends stays a queued `mail_outbox` row
/// the test can read, and the transport points at a port nothing listens on.
fn outbox(pool: &sqlx::PgPool) -> Arc<EmailService> {
    let transport = trovato_kernel::services::mail_transport::SmtpTransport::new(
        "127.0.0.1",
        9,
        None,
        None,
        "none",
    )
    .expect("transport");
    Arc::new(EmailService::new(
        pool.clone(),
        Arc::new(transport),
        "ritrovo@example.test".to_string(),
        "http://localhost:3000".to_string(),
        trovato_kernel::config::MailConfig::default(),
    ))
}

/// Dispatch one of this plugin's taps the way the kernel's background paths
/// do: services with the email service attached.
async fn dispatch_with_mail(
    pool: &sqlx::PgPool,
    email: &Arc<EmailService>,
    tap: &str,
    input: &str,
) -> String {
    let disp = host::dispatcher(PLUGIN);
    let services =
        host::services(pool, &disp, host::offline_client()).with_email(Arc::clone(email));
    disp.dispatch_to_plugin(
        tap,
        input,
        PLUGIN,
        RequestState::new(host::background(pool).await, services),
    )
    .await
    .unwrap_or_else(|| panic!("{PLUGIN} did not answer {tap}"))
    .output
}

/// The address the harness gave a member it created.
async fn address_of(pool: &sqlx::PgPool, uid: Uuid) -> String {
    sqlx::query_scalar("SELECT mail FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The mail this plugin queued for one address: (subject, text body).
async fn mail_to(pool: &sqlx::PgPool, address: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT subject, coalesce(text_body, '') FROM mail_outbox \
         WHERE recipient = $1 AND category = 'plugin:ritrovo_notify' ORDER BY id",
    )
    .bind(address)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// This plugin's queued jobs for one conference, as payloads.
async fn queued_for(pool: &sqlx::PgPool, item_id: Uuid) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT payload FROM plugin_queue WHERE plugin_name = $1 \
         AND payload->>'item_id' = $2 ORDER BY id",
    )
    .bind(PLUGIN)
    .bind(item_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Subscribe a member directly, for a test that is not about the toggle.
async fn subscribe(pool: &sqlx::PgPool, uid: Uuid, item_id: Uuid) {
    sqlx::query("INSERT INTO ritrovo_notify_subscription (user_id, item_id) VALUES ($1, $2)")
        .bind(uid)
        .bind(item_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn prefer_daily(pool: &sqlx::PgPool, uid: Uuid) {
    sqlx::query("INSERT INTO ritrovo_notify_preference (user_id, mode) VALUES ($1, 'daily')")
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
}

/// A comment, through the kernel's comment service.
async fn comment(
    pool: &sqlx::PgPool,
    item_id: Uuid,
    author: Uuid,
    body: &str,
    status: i16,
) -> serde_json::Value {
    say(pool, item_id, None, author, body, status).await
}

/// A published reply to a comment.
async fn reply(
    pool: &sqlx::PgPool,
    item_id: Uuid,
    parent: &str,
    author: Uuid,
    body: &str,
) -> serde_json::Value {
    say(
        pool,
        item_id,
        Some(parent.parse().unwrap()),
        author,
        body,
        1,
    )
    .await
}

async fn say(
    pool: &sqlx::PgPool,
    item_id: Uuid,
    parent_id: Option<Uuid>,
    author: Uuid,
    body: &str,
    status: i16,
) -> serde_json::Value {
    let comment = host::quiet_comments(pool)
        .create(
            trovato_kernel::models::CreateComment {
                item_id,
                parent_id,
                author_id: author,
                subject: None,
                body: body.to_string(),
                body_format: Some("plain_text".to_string()),
                status: Some(status),
            },
            &host::background(pool).await,
        )
        .await
        .unwrap();
    serde_json::to_value(&comment).unwrap()
}

/// Unpublish a conference's comments, as a moderator does, where the plugin's
/// jobs read them.
async fn unpublish_comments(pool: &sqlx::PgPool, item_id: Uuid) {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM comment WHERE item_id = $1")
        .bind(item_id)
        .fetch_all(pool)
        .await
        .unwrap();
    assert!(!ids.is_empty(), "no comment to unpublish");
    let services = host::services(pool, &host::dispatcher(PLUGIN), host::offline_client());
    let comments = trovato_kernel::services::comment::CommentService::new(pool.clone(), services);
    for id in ids {
        comments
            .update(
                id,
                trovato_kernel::models::UpdateComment {
                    status: Some(0),
                    ..Default::default()
                },
                &host::background(pool).await,
            )
            .await
            .unwrap()
            .expect("the comment is there");
    }
}

/// Remove everything a test made: its accounts and everything that hangs off
/// them, its conferences and their comments, this plugin's queued jobs for
/// them, and the mail queued for the accounts.
async fn clean_up(pool: &sqlx::PgPool, users: &[Uuid], items: &[Uuid]) {
    for item in items {
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1 AND payload->>'item_id' = $2")
            .bind(PLUGIN)
            .bind(item.to_string())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM pending_notifications WHERE item_id = $1")
            .bind(item)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item)
            .execute(pool)
            .await
            .unwrap();
    }
    for user in users {
        let address = address_of(pool, *user).await;
        sqlx::query("DELETE FROM mail_outbox WHERE recipient = $1")
            .bind(&address)
            .execute(pool)
            .await
            .unwrap();
        for statement in [
            "DELETE FROM pending_notifications WHERE user_id = $1",
            "DELETE FROM ritrovo_notify_digest_sent WHERE user_id = $1",
            "DELETE FROM ritrovo_notify_preference WHERE user_id = $1",
            "DELETE FROM ritrovo_notify_subscription WHERE user_id = $1",
            "DELETE FROM user_mail_preference WHERE user_id = $1",
            "DELETE FROM item WHERE type = 'comment' AND author_id = $1",
        ] {
            sqlx::query(statement)
                .bind(user)
                .execute(pool)
                .await
                .unwrap();
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(pool)
            .await
            .unwrap();
    }
    let left = leftovers(pool, users, items).await;
    assert_eq!(left, 0, "the test left {left} row(s) behind");
}

/// Rows anywhere this suite writes that still name a test's accounts or
/// conferences.
async fn leftovers(pool: &sqlx::PgPool, users: &[Uuid], items: &[Uuid]) -> i64 {
    let users: Vec<Uuid> = users.to_vec();
    let items: Vec<Uuid> = items.to_vec();
    let item_text: Vec<String> = items.iter().map(Uuid::to_string).collect();
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM users WHERE id = ANY($1)) \
              + (SELECT count(*) FROM ritrovo_notify_subscription WHERE user_id = ANY($1) OR item_id = ANY($2)) \
              + (SELECT count(*) FROM pending_notifications WHERE user_id = ANY($1) OR item_id = ANY($2)) \
              + (SELECT count(*) FROM ritrovo_notify_digest_sent WHERE user_id = ANY($1)) \
              + (SELECT count(*) FROM ritrovo_notify_preference WHERE user_id = ANY($1)) \
              + (SELECT count(*) FROM comment WHERE item_id = ANY($2) OR author_id = ANY($1)) \
              + (SELECT count(*) FROM item WHERE id = ANY($2)) \
              + (SELECT count(*) FROM plugin_queue WHERE plugin_name = 'ritrovo_notify' \
                   AND payload->>'item_id' = ANY($3))",
    )
    .bind(&users)
    .bind(&items)
    .bind(&item_text)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The hidden form Ritrovo's `page.html` renders for the toggle, from a page.
fn subscription_form(html: &str) -> &str {
    let start = html
        .find(r#"id="ritrovo-subscription-form""#)
        .unwrap_or_else(|| panic!("no subscription form on the page: {html}"));
    &html[start..]
}

/// P8. A member sees Subscribe on a Live conference's own page, presses it,
/// and the page then offers Unsubscribe. The button is the view tap's, the
/// token is the page's: the post goes exactly where a browser would send it.
#[test]
fn a_member_subscribes_from_the_conference_page_and_the_toggle_turns_to_unsubscribe() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Toggle Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-09-01" }),
        )
        .await;
        let (cookies, uid) = app.login_as_new_member(&[]).await;

        let page = app.get(&format!("/item/{}", conference.id), &cookies).await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(page.body.contains(">Subscribe</button>"), "{}", page.body);
        assert!(
            page.body
                .contains(r#"form="ritrovo-subscription-form" formaction="/subscriptions/"#),
            "the button does not submit the page's form: {}",
            page.body
        );
        let form = subscription_form(&page.body);
        assert!(
            form.contains(&format!(r#"name="item_id" value="{}""#, conference.id)),
            "{form}"
        );
        let token = hidden(form, "_token");

        // The browser submits the hidden form to the button's formaction, with
        // the button's own name and value.
        let posted = app
            .post_form(
                &subscribe_path(uid),
                &format!("_token={token}&item_id={}&return=item", conference.id),
                &cookies,
            )
            .await;
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert!(
            posted.body.contains("now subscribed to Toggle Conf"),
            "{}",
            posted.body
        );
        assert!(
            posted.body.contains(&format!(
                r#"<a href="/item/{}" class="ritrovo-back">Back to Toggle Conf</a>"#,
                conference.id
            )),
            "{}",
            posted.body
        );
        assert_eq!(rows(&pool, uid, conference.id).await, 1);

        let page = app.get(&format!("/item/{}", conference.id), &cookies).await;
        assert!(page.body.contains(">Unsubscribe</button>"), "{}", page.body);
        assert!(
            page.body.contains("You follow this conference."),
            "{}",
            page.body
        );
        assert!(!page.body.contains(">Subscribe</button>"), "{}", page.body);

        // And back again, from the same place.
        let token = hidden(subscription_form(&page.body), "_token");
        let posted = app
            .post_form(
                &unsubscribe_path(uid),
                &format!("_token={token}&item_id={}&return=item", conference.id),
                &cookies,
            )
            .await;
        assert!(
            posted.body.contains("no longer subscribed"),
            "{}",
            posted.body
        );
        assert_eq!(rows(&pool, uid, conference.id).await, 0);

        clean_up(&pool, &[uid], &[conference.id]).await;
    });
}

/// P8. A visitor is offered a sign in link and nothing that would refuse them:
/// no button, and no form carrying a token.
#[test]
fn a_visitor_sees_a_sign_in_link_and_no_subscribe_control() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Visitor Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-09-02" }),
        )
        .await;

        let page = app.get(&format!("/item/{}", conference.id), "").await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(
            page.body.contains(&format!(
                r#"href="/user/login?destination=/item/{}">Sign in to subscribe"#,
                conference.id
            )),
            "{}",
            page.body
        );
        assert!(
            !page.body.contains("ritrovo-subscribe__button"),
            "{}",
            page.body
        );
        assert!(
            !page.body.contains("ritrovo-subscription-form"),
            "{}",
            page.body
        );

        clean_up(&pool, &[], &[conference.id]).await;
    });
}

/// The account menu a page draws, out of a page Ritrovo's `page.html` laid out,
/// with the `&#x2F;` Tera writes for a `/` in an attribute decoded, as a
/// browser decodes it.
fn account_menu(html: &str) -> String {
    let start = html
        .find(r#"<nav class="user-nav""#)
        .unwrap_or_else(|| panic!("no account menu on the page: {html}"));
    let rest = &html[start..];
    rest[..rest.find("</nav>").expect("the account menu is closed")].replace("&#x2F;", "/")
}

/// D18. "Your subscriptions", a `tap_menu` entry with `parent("/user")` and a
/// `{uid}` path, is in the account menu of a signed-in member, with `{uid}` made
/// that member's own id, and the link opens their list. A visitor's account
/// menu does not carry it.
///
/// The kernel hands a page every plugin entry under a parent as
/// `menus_by_parent` (Trovato `0c0f5a2`, B74.2), filtered to the viewer and with
/// `{uid}` filled in; Ritrovo's `page.html` draws `menus_by_parent["/user"]` in
/// its account menu.
#[test]
fn your_subscriptions_is_in_a_member_s_account_menu_with_their_own_id() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference = host::create_conference(
            &pool,
            &items,
            "Menu Conf",
            None,
            serde_json::json!({ "field_start_date": "2027-09-04" }),
        )
        .await;
        let page_path = format!("/item/{}", conference.id);
        let (cookies, uid) = app.login_as_new_member(&[]).await;

        let page = app.get(&page_path, &cookies).await;
        assert_eq!(page.status, 200, "{}", page.body);
        let menu = account_menu(&page.body);
        let own = format!(r#"href="{}""#, list_path(uid));
        assert!(
            menu.contains(&own) && menu.contains(">Your subscriptions</a>"),
            "the account menu has no Your subscriptions link to {}: {menu}",
            list_path(uid)
        );
        assert!(
            !menu.contains("{uid}"),
            "the account menu links an unresolved {{uid}}: {menu}"
        );
        let list = app.get(&list_path(uid), &cookies).await;
        assert_eq!(
            list.status, 200,
            "the account menu's link does not open: {}",
            list.body
        );

        let anonymous = app.get(&page_path, "").await;
        assert_eq!(anonymous.status, 200, "{}", anonymous.body);
        assert!(
            !account_menu(&anonymous.body).contains("subscriptions"),
            "a visitor's account menu offers subscriptions"
        );

        clean_up(&pool, &[uid], &[conference.id]).await;
    });
}

/// P8. A conference off Live shows no toggle, even to someone who may read
/// it, and a post naming it writes nothing.
#[test]
fn the_toggle_is_refused_off_live() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let curated = host::create_conference(
            &pool,
            &items,
            "Curated Toggle Conf",
            Some(host::CURATED_STAGE),
            serde_json::json!({ "field_start_date": "2027-09-03" }),
        )
        .await;
        let (cookies, uid) = app.login_as_new_member(&[]).await;
        let admin = app.login_as_new_admin().await;
        let admin_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM users WHERE name LIKE 'ritrovo-test-admin-%' ORDER BY created DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        // An administrator may read it; the view tap still offers nothing.
        let page = app.get(&format!("/item/{}", curated.id), &admin).await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(page.body.contains("Curated Toggle Conf"), "{}", page.body);
        assert!(!page.body.contains("ritrovo-subscribe"), "{}", page.body);

        // A member posting to subscribe anyway is refused and nothing is written.
        let list = app.get(&list_path(uid), &cookies).await;
        let token = token_from(&list.body);
        let posted = app
            .post_form(
                &subscribe_path(uid),
                &format!("_token={token}&item_id={}&return=item", curated.id),
                &cookies,
            )
            .await;
        assert_eq!(posted.status, 404, "{}", posted.body);
        assert!(
            posted.body.contains("could not be found"),
            "{}",
            posted.body
        );
        assert_eq!(rows(&pool, uid, curated.id).await, 0);

        clean_up(&pool, &[uid, admin_id], &[curated.id]).await;
    });
}

/// D12. The front page lists the viewing member's own subscriptions, and only
/// theirs; a visitor sees no tile at all.
#[test]
fn the_front_page_tile_lists_the_viewing_members_own_subscriptions() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        // The front page item is seed content, outside the config set. It is
        // imported from its own file through the kernel's config importer,
        // and removed again only if this test is what put it there.
        let front: Uuid = FRONT_PAGE.parse().unwrap();
        let existed: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
            .bind(front)
            .fetch_one(&pool)
            .await
            .unwrap();
        if !existed {
            let dir =
                std::env::temp_dir().join(format!("ritrovo-front-{}", Uuid::now_v7().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            let name = format!("item.{FRONT_PAGE}.yml");
            std::fs::copy(
                host::repo_root()
                    .join("demo/config/seed-content")
                    .join(&name),
                dir.join(&name),
            )
            .unwrap();
            let storage = trovato_kernel::config_storage::DirectConfigStorage::new(pool.clone());
            trovato_kernel::config_storage::yaml::import_config(&storage, &pool, &dir, false)
                .await
                .unwrap_or_else(|e| panic!("import the front page item: {e:#}"));
            std::fs::remove_dir_all(&dir).unwrap();
        }

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        // Over already, so the front page's own list of upcoming conferences
        // names neither and only the tile can.
        let past = serde_json::json!({ "field_start_date": "2020-03-01" });
        let mine =
            host::create_conference(&pool, &items, "Followed Tile Conf", None, past.clone()).await;
        let theirs =
            host::create_conference(&pool, &items, "Someone Elses Tile Conf", None, past.clone())
                .await;
        let (cookies, uid) = app.login_as_new_member(&[]).await;
        let (other_cookies, other) = app.login_as_new_member(&[]).await;
        subscribe(&pool, uid, mine.id).await;
        subscribe(&pool, other, theirs.id).await;

        let page = app.get(&format!("/item/{FRONT_PAGE}"), &cookies).await;
        assert_eq!(page.status, 200, "{}", page.body);
        let start = page
            .body
            .find("tile--my_subscriptions")
            .unwrap_or_else(|| panic!("no My Subscriptions tile for a member: {}", page.body));
        let tile = &page.body[start..];
        let tile = &tile[..tile.find("</div>\n</div>").unwrap_or(tile.len())];
        assert!(
            tile.contains(&format!(
                r#"<a href="/item/{}">Followed Tile Conf</a>"#,
                mine.id
            )),
            "{tile}"
        );
        assert!(!tile.contains("Someone Elses Tile Conf"), "{tile}");
        assert!(
            tile.contains(&format!(r#"href="/subscriptions/{uid}""#)),
            "{tile}"
        );

        let page = app
            .get(&format!("/item/{FRONT_PAGE}"), &other_cookies)
            .await;
        assert!(
            page.body.contains("Someone Elses Tile Conf"),
            "{}",
            page.body
        );
        assert!(!page.body.contains("Followed Tile Conf"), "{}", page.body);

        let page = app.get(&format!("/item/{FRONT_PAGE}"), "").await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(
            !page.body.contains("tile--my_subscriptions"),
            "{}",
            page.body
        );

        clean_up(&pool, &[uid, other], &[mine.id, theirs.id]).await;
        if !existed {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(front)
                .execute(&pool)
                .await
                .unwrap();
        }
    });
}

/// 37.6. A comment posted through the kernel's own route queues one notice per
/// subscriber, and none for the commenter or for anyone not subscribed.
#[test]
fn a_comment_queues_one_notice_per_subscriber_and_none_for_the_commenter() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::enable_comments(&app.state, &pool).await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference =
            host::create_conference(&pool, &items, "Noticed Conf", None, serde_json::json!({}))
                .await;
        let (commenter_cookies, commenter) = app.login_as_new_member(&[]).await;
        let (_, first) = app.login_as_new_member(&[]).await;
        let (_, second) = app.login_as_new_member(&[]).await;
        let (_, bystander) = app.login_as_new_member(&[]).await;
        for uid in [commenter, first, second] {
            subscribe(&pool, uid, conference.id).await;
        }

        let page = app
            .get(&format!("/item/{}", conference.id), &commenter_cookies)
            .await;
        let start = page
            .body
            .find(r#"id="comment-form""#)
            .expect("a comment form");
        let html = &page.body[start..];
        let posted = app
            .post_form(
                &format!("/api/v1/item/{}/comments", conference.id),
                &format!(
                    "_token={}&_form_build_id={}&parent_id=&body=Is+there+a+student+discount%3F",
                    hidden(html, "_token"),
                    hidden(html, "_form_build_id")
                ),
                &commenter_cookies,
            )
            .await;
        assert!(
            posted.location.contains("comment=posted"),
            "{} {}",
            posted.status,
            posted.location
        );

        let jobs = queued_for(&pool, conference.id).await;
        let mut recipients: Vec<String> = jobs
            .iter()
            .map(|job| job["user_id"].as_str().unwrap().to_string())
            .collect();
        recipients.sort();
        let mut expected = vec![first.to_string(), second.to_string()];
        expected.sort();
        assert_eq!(recipients, expected, "{jobs:?}");
        let comment_id: Uuid = sqlx::query_scalar("SELECT id FROM comment WHERE item_id = $1")
            .bind(conference.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        for job in &jobs {
            assert_eq!(job["comment_id"], comment_id.to_string(), "{job}");
            assert_eq!(job["kind"], "comment", "{job}");
        }

        clean_up(
            &pool,
            &[commenter, first, second, bystander],
            &[conference.id],
        )
        .await;
    });
}

/// 37.6. A comment held for moderation, or one on a conference off Live,
/// queues nothing: a notice never reveals what a member could not read.
#[test]
fn an_unpublished_comment_or_a_conference_off_live_queues_nothing() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let live = host::create_conference(
            &pool,
            &items,
            "Held Comment Conf",
            None,
            serde_json::json!({}),
        )
        .await;
        let incoming = host::create_conference(
            &pool,
            &items,
            "Incoming Comment Conf",
            None,
            serde_json::json!({}),
        )
        .await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, reader) = app.login_as_new_member(&[]).await;
        subscribe(&pool, reader, live.id).await;
        subscribe(&pool, reader, incoming.id).await;

        let email = outbox(&pool);
        let held = comment(&pool, live.id, author, "awaiting moderation", 0).await;
        let output =
            dispatch_with_mail(&pool, &email, "tap_comment_insert", &held.to_string()).await;
        assert!(output.contains(r#""queued":0"#), "{output}");
        let hidden_stage = comment(&pool, incoming.id, author, "on an internal stage", 1).await;
        // The kernel takes no comment on an internal stage, so this one was made
        // before its conference went back to one.
        sqlx::query("UPDATE item SET stage_id = $1::uuid WHERE id = $2")
            .bind(host::INCOMING_STAGE)
            .bind(incoming.id)
            .execute(&pool)
            .await
            .unwrap();
        let output = dispatch_with_mail(
            &pool,
            &email,
            "tap_comment_insert",
            &hidden_stage.to_string(),
        )
        .await;
        assert!(output.contains(r#""queued":0"#), "{output}");
        assert!(queued_for(&pool, live.id).await.is_empty());
        assert!(queued_for(&pool, incoming.id).await.is_empty());

        clean_up(&pool, &[author, reader], &[live.id, incoming.id]).await;
    });
}

/// P11. The worker mails an "each comment" member at once, naming the
/// conference and the comment, and stores the notice for a "daily digest"
/// member without mailing them.
#[test]
fn the_worker_mails_each_comment_members_now_and_stores_the_digest_members_notice() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference =
            host::create_conference(&pool, &items, "Worker Conf", None, serde_json::json!({}))
                .await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, now_member) = app.login_as_new_member(&[]).await;
        let (_, daily_member) = app.login_as_new_member(&[]).await;
        subscribe(&pool, now_member, conference.id).await;
        subscribe(&pool, daily_member, conference.id).await;
        prefer_daily(&pool, daily_member).await;

        let email = outbox(&pool);
        let posted = comment(&pool, conference.id, author, "Is the venue step free?", 1).await;
        dispatch_with_mail(&pool, &email, "tap_comment_insert", &posted.to_string()).await;
        let jobs = queued_for(&pool, conference.id).await;
        assert_eq!(jobs.len(), 2, "{jobs:?}");
        for job in &jobs {
            let output =
                dispatch_with_mail(&pool, &email, "tap_queue_worker", &job.to_string()).await;
            let expected = if job["user_id"] == now_member.to_string() {
                "mailed"
            } else {
                "stored"
            };
            assert!(output.contains(expected), "{job} -> {output}");
        }

        let mail = mail_to(&pool, &address_of(&pool, now_member).await).await;
        assert_eq!(mail.len(), 1, "{mail:?}");
        assert_eq!(mail[0].0, "New comment on Worker Conf");
        assert!(
            mail[0].1.contains("commented on Worker Conf"),
            "{}",
            mail[0].1
        );
        assert!(
            mail[0].1.contains("Is the venue step free?"),
            "{}",
            mail[0].1
        );
        assert!(
            mail[0].1.contains(&format!(
                "/item/{}#comment-{}",
                conference.id,
                posted["id"].as_str().unwrap()
            )),
            "{}",
            mail[0].1
        );
        assert!(
            mail_to(&pool, &address_of(&pool, daily_member).await)
                .await
                .is_empty()
        );
        assert!(
            mail_to(&pool, &address_of(&pool, author).await)
                .await
                .is_empty()
        );

        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pending_notifications WHERE user_id = $1 AND item_id = $2 AND NOT sent",
        )
        .bind(daily_member)
        .bind(conference.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, 1);

        // A job whose comment has since been unpublished says nothing.
        unpublish_comments(&pool, conference.id).await;
        let output =
            dispatch_with_mail(&pool, &email, "tap_queue_worker", &jobs[0].to_string()).await;
        assert!(output.contains("dropped"), "{output}");

        clean_up(&pool, &[author, now_member, daily_member], &[conference.id]).await;
    });
}

/// P12. Stored notices from before today go out as one digest a day, listing
/// each, and are cleared; two cron runs at once send one mail; a run that
/// finds nothing sends nothing; a notice whose conference left Live is
/// dropped, never mailed.
#[test]
fn the_digest_batches_clears_and_is_sent_once_under_overlapping_cron_runs() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let first = host::create_conference(
            &pool,
            &items,
            "Digest Conf One",
            None,
            serde_json::json!({}),
        )
        .await;
        let second = host::create_conference(
            &pool,
            &items,
            "Digest Conf Two",
            None,
            serde_json::json!({}),
        )
        .await;
        let pulled = host::create_conference(
            &pool,
            &items,
            "Digest Conf Pulled",
            None,
            serde_json::json!({}),
        )
        .await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, reader) = app.login_as_new_member(&[]).await;
        let (_, idle) = app.login_as_new_member(&[]).await;
        for conference in [&first, &second, &pulled] {
            subscribe(&pool, reader, conference.id).await;
        }
        prefer_daily(&pool, reader).await;
        prefer_daily(&pool, idle).await;

        let email = outbox(&pool);
        for (conference, body) in [
            (&first, "First digest comment"),
            (&second, "Second digest comment"),
            (&pulled, "Comment on a pulled conference"),
        ] {
            let posted = comment(&pool, conference.id, author, body, 1).await;
            dispatch_with_mail(&pool, &email, "tap_comment_insert", &posted.to_string()).await;
            for job in queued_for(&pool, conference.id).await {
                let output =
                    dispatch_with_mail(&pool, &email, "tap_queue_worker", &job.to_string()).await;
                assert!(output.contains("stored"), "{output}");
            }
        }
        let reader_address = address_of(&pool, reader).await;

        // Stored today: not yet. The digest is the day before's notices.
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        assert!(mail_to(&pool, &reader_address).await.is_empty());

        // Yesterday's, now, and one conference has left Live since.
        sqlx::query(
            "UPDATE pending_notifications SET created = created - 86400 WHERE user_id = $1",
        )
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE item SET stage_id = $1::uuid WHERE id = $2")
            .bind(host::INCOMING_STAGE)
            .bind(pulled.id)
            .execute(&pool)
            .await
            .unwrap();

        // Two runs at once, as the kernel's timer and /cron/{key} could be.
        let (a, b) = tokio::join!(
            dispatch_with_mail(&pool, &email, "tap_cron", "{}"),
            dispatch_with_mail(&pool, &email, "tap_cron", "{}"),
        );
        let mail = mail_to(&pool, &reader_address).await;
        assert_eq!(
            mail.len(),
            1,
            "one digest, not one per run: {a} {b} {mail:?}"
        );
        assert_eq!(mail[0].0, "Your Ritrovo digest: 2 new comments");
        let body = &mail[0].1;
        assert!(
            body.contains("Digest Conf One") && body.contains("First digest comment"),
            "{body}"
        );
        assert!(
            body.contains("Digest Conf Two") && body.contains("Second digest comment"),
            "{body}"
        );
        assert!(
            !body.contains("Digest Conf Pulled"),
            "a conference off Live reached a digest: {body}"
        );
        assert!(!body.contains("pulled conference"), "{body}");

        // Cleared, the pulled one included, and marked sent for today.
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM pending_notifications WHERE user_id = $1")
                .bind(reader)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, 0);
        let marked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ritrovo_notify_digest_sent WHERE user_id = $1",
        )
        .bind(reader)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marked, 1);

        // A third run, and a member with nothing stored: nothing more is sent.
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        assert_eq!(mail_to(&pool, &reader_address).await.len(), 1);
        assert!(
            mail_to(&pool, &address_of(&pool, idle).await)
                .await
                .is_empty()
        );

        clean_up(
            &pool,
            &[author, reader, idle],
            &[first.id, second.id, pulled.id],
        )
        .await;
    });
}

/// P11. The preference is the member's to set, from their own page, and the
/// page states it.
#[test]
fn a_member_chooses_the_daily_digest_on_their_subscriptions_page() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        let (cookies, uid) = app.login_as_new_member(&[]).await;

        let page = app.get(&list_path(uid), &cookies).await;
        assert!(
            page.body.contains(r#"value="each" checked"#),
            "each comment is the default: {}",
            page.body
        );
        assert!(!page.body.contains("Nothing is emailed"), "{}", page.body);

        let start = page.body.find("ritrovo-preference-form").unwrap();
        let token = hidden(&page.body[start..], "_token");
        let posted = app
            .post_form(
                &format!("/subscriptions/{uid}/preference"),
                &format!("_token={token}&mode=daily"),
                &cookies,
            )
            .await;
        assert_eq!(posted.status, 200, "{}", posted.body);
        assert!(posted.body.contains("one mail a day"), "{}", posted.body);
        assert!(
            posted.body.contains(r#"value="daily" checked"#),
            "{}",
            posted.body
        );
        let mode: String =
            sqlx::query_scalar("SELECT mode FROM ritrovo_notify_preference WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(mode, "daily");

        // Anything but the two choices is refused and changes nothing.
        let token = hidden(
            &posted.body[posted.body.find("ritrovo-preference-form").unwrap()..],
            "_token",
        );
        let refused = app
            .post_form(
                &format!("/subscriptions/{uid}/preference"),
                &format!("_token={token}&mode=hourly"),
                &cookies,
            )
            .await;
        assert_eq!(refused.status, 422, "{}", refused.body);

        clean_up(&pool, &[uid], &[]).await;
    });
}

/// Drain this plugin's queue the way the cron route does, until nothing due is
/// left, with the email service attached or not. Returns the totals.
async fn drain(
    pool: &sqlx::PgPool,
    email: Option<Arc<EmailService>>,
) -> trovato_kernel::cron::QueueDrainStats {
    // The drain never touches Redis; `CronService` holds a client for the
    // kernel's other queues, and opening one does not connect.
    let redis = redis::Client::open(host::redis_url()).unwrap();
    let mut cron = trovato_kernel::cron::CronService::new(redis, pool.clone());
    let disp = host::dispatcher(PLUGIN);
    cron.set_item_service(host::background_items(pool, &disp));
    cron.set_gather_service(host::background_gather(pool, &disp));
    cron.set_tap_dispatcher(disp);
    cron.set_email_service(email);
    let cron = Arc::new(cron);
    let mut total = trovato_kernel::cron::QueueDrainStats::default();
    loop {
        let stats = cron
            .drain_plugin_queues()
            .await
            .expect("drain plugin queues");
        let handled = stats.succeeded + stats.retried + stats.dead_lettered + stats.errors;
        total.succeeded += stats.succeeded;
        total.retried += stats.retried;
        total.dead_lettered += stats.dead_lettered;
        total.errors += stats.errors;
        if handled == 0 {
            return total;
        }
    }
}

/// Make every job this plugin has queued for `item_id` due now, as its backoff
/// running out would.
async fn make_due(pool: &sqlx::PgPool, item_id: Uuid) {
    sqlx::query(
        "UPDATE plugin_queue SET next_attempt_at = 0 \
         WHERE plugin_name = $1 AND payload->>'item_id' = $2",
    )
    .bind(PLUGIN)
    .bind(item_id.to_string())
    .execute(pool)
    .await
    .unwrap();
}

/// The attempt count of each job this plugin has queued for `item_id`. The
/// queue is shared with jobs other tests left, so a test reads its own.
async fn attempts_for(pool: &sqlx::PgPool, item_id: Uuid) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT attempts FROM plugin_queue WHERE plugin_name = $1 \
         AND payload->>'item_id' = $2 AND status = 'ready' ORDER BY id",
    )
    .bind(PLUGIN)
    .bind(item_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn stored_for(pool: &sqlx::PgPool, uid: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pending_notifications WHERE user_id = $1")
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// P11. A worker step that fails for a reason that may pass leaves the job
/// on the kernel's queue, and the notice goes once when the reason has gone:
/// a preference that could not be read is never taken for "each comment", and
/// a send with no mail transport is retried rather than lost.
#[test]
fn a_notice_that_fails_for_a_passing_reason_is_retried_and_delivered_once() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference =
            host::create_conference(&pool, &items, "Retry Conf", None, serde_json::json!({})).await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, now_member) = app.login_as_new_member(&[]).await;
        let (_, daily_member) = app.login_as_new_member(&[]).await;
        subscribe(&pool, now_member, conference.id).await;
        subscribe(&pool, daily_member, conference.id).await;
        prefer_daily(&pool, daily_member).await;

        let email = outbox(&pool);
        let posted = comment(&pool, conference.id, author, "Retried notice", 1).await;
        dispatch_with_mail(&pool, &email, "tap_comment_insert", &posted.to_string()).await;
        assert_eq!(queued_for(&pool, conference.id).await.len(), 2);
        let now_address = address_of(&pool, now_member).await;

        // 1. The preference cannot be read. Neither member is mailed at once,
        //    the digest member least of all, and both jobs stay queued.
        sqlx::query(
            "ALTER TABLE ritrovo_notify_preference RENAME TO ritrovo_notify_preference_away",
        )
        .execute(&pool)
        .await
        .unwrap();
        let unreadable = drain(&pool, Some(Arc::clone(&email))).await;
        sqlx::query(
            "ALTER TABLE ritrovo_notify_preference_away RENAME TO ritrovo_notify_preference",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(unreadable.retried >= 2, "{unreadable:?}");
        assert_eq!(attempts_for(&pool, conference.id).await, vec![1, 1]);
        assert!(mail_to(&pool, &now_address).await.is_empty());
        assert!(
            mail_to(&pool, &address_of(&pool, daily_member).await)
                .await
                .is_empty(),
            "a digest member was mailed at once because their preference could not be read"
        );
        assert_eq!(stored_for(&pool, daily_member).await, 0);
        assert_eq!(queued_for(&pool, conference.id).await.len(), 2);

        // 2. The preference reads; the site has no mail transport. The digest
        //    member's notice is stored; the other is retried, not lost.
        make_due(&pool, conference.id).await;
        drain(&pool, None).await;
        assert_eq!(stored_for(&pool, daily_member).await, 1);
        assert!(mail_to(&pool, &now_address).await.is_empty());
        assert_eq!(
            attempts_for(&pool, conference.id).await,
            vec![2],
            "the notice was not kept for another attempt"
        );

        // 3. The transport is back: the notice goes, once.
        make_due(&pool, conference.id).await;
        drain(&pool, Some(Arc::clone(&email))).await;
        make_due(&pool, conference.id).await;
        drain(&pool, Some(Arc::clone(&email))).await;
        let mail = mail_to(&pool, &now_address).await;
        assert_eq!(mail.len(), 1, "{mail:?}");
        assert!(mail[0].1.contains("Retried notice"), "{}", mail[0].1);
        assert!(queued_for(&pool, conference.id).await.is_empty());
        assert_eq!(stored_for(&pool, daily_member).await, 1);

        clean_up(&pool, &[author, now_member, daily_member], &[conference.id]).await;
    });
}

/// P12. A member who unsubscribes after a notice was stored for their digest
/// is not sent it: the digest re-checks the subscription, as the worker does.
#[test]
fn a_member_who_unsubscribes_before_the_digest_is_not_sent_the_stored_notice() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let conference =
            host::create_conference(&pool, &items, "Left Conf", None, serde_json::json!({})).await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (cookies, reader) = app.login_as_new_member(&[]).await;
        subscribe(&pool, reader, conference.id).await;
        prefer_daily(&pool, reader).await;

        let email = outbox(&pool);
        let posted = comment(&pool, conference.id, author, "Said after they left", 1).await;
        dispatch_with_mail(&pool, &email, "tap_comment_insert", &posted.to_string()).await;
        for job in queued_for(&pool, conference.id).await {
            let output =
                dispatch_with_mail(&pool, &email, "tap_queue_worker", &job.to_string()).await;
            assert!(output.contains("stored"), "{output}");
        }
        assert_eq!(stored_for(&pool, reader).await, 1);

        // Unsubscribe through the member's own route, as a browser would.
        let page = app.get(&list_path(reader), &cookies).await;
        let token = token_from(&page.body);
        let posted = app
            .post_form(
                &unsubscribe_path(reader),
                &format!("_token={token}&item_id={}", conference.id),
                &cookies,
            )
            .await;
        assert!(
            posted.body.contains("no longer subscribed"),
            "{}",
            posted.body
        );

        sqlx::query(
            "UPDATE pending_notifications SET created = created - 86400 WHERE user_id = $1",
        )
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        let mail = mail_to(&pool, &address_of(&pool, reader).await).await;
        assert!(
            mail.is_empty(),
            "a digest went to a member who had unsubscribed: {mail:?}"
        );
        assert_eq!(
            stored_for(&pool, reader).await,
            0,
            "the stale notice was kept"
        );

        clean_up(&pool, &[author, reader], &[conference.id]).await;
    });
}

/// What a notice says is what the conference's page shows. A job that names
/// an erased comment, or a published reply under one a moderator took down, is
/// given to nobody, neither at once nor in a digest; a reply whose whole thread
/// is there is given.
#[test]
fn a_notice_is_given_only_of_a_comment_its_conference_s_page_shows() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let conference =
            host::create_conference(&pool, &items, "Shown Conf", None, serde_json::json!({})).await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, now) = app.login_as_new_member(&[]).await;
        let (_, daily) = app.login_as_new_member(&[]).await;
        for reader in [now, daily] {
            subscribe(&pool, reader, conference.id).await;
        }
        prefer_daily(&pool, daily).await;

        let id_of = |made: serde_json::Value| made["id"].as_str().unwrap().to_string();
        let top = id_of(comment(&pool, conference.id, author, "Thread top", 1).await);
        let nested = id_of(reply(&pool, conference.id, &top, author, "Nested words").await);
        let erased = id_of(comment(&pool, conference.id, author, "Erased words", 1).await);
        let down = id_of(comment(&pool, conference.id, author, "Moderated words", 1).await);
        let under = id_of(reply(&pool, conference.id, &down, author, "Orphaned words").await);
        let deeper = id_of(reply(&pool, conference.id, &under, author, "Deeper words").await);

        let email = outbox(&pool);
        let work = async |reader: Uuid, comment_id: &str| {
            let job = serde_json::json!({
                "kind": "comment",
                "user_id": reader, "item_id": conference.id, "comment_id": comment_id,
            });
            dispatch_with_mail(&pool, &email, "tap_queue_worker", &job.to_string()).await
        };
        // Everything on this conference is stored for the digest while its page
        // still shows it.
        for id in [&nested, &erased, &under, &deeper] {
            let output = work(daily, id).await;
            assert!(output.contains("stored"), "{output}");
        }
        for sql in [
            format!("UPDATE item SET status = 0 WHERE id = '{down}'"),
            format!(
                "UPDATE item SET fields = fields || '{{\"tombstone\": true}}' WHERE id = '{erased}'"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&pool)
                .await
                .unwrap();
        }
        for id in [&erased, &down, &under, &deeper] {
            for reader in [now, daily] {
                let output = work(reader, id).await;
                assert!(output.contains("dropped"), "{id}: {output}");
            }
        }
        let output = work(now, &nested).await;
        assert!(output.contains("mailed"), "{output}");

        sqlx::query(
            "UPDATE pending_notifications SET created = created - 86400 WHERE user_id = $1",
        )
        .bind(daily)
        .execute(&pool)
        .await
        .unwrap();
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        for reader in [now, daily] {
            let mail = mail_to(&pool, &address_of(&pool, reader).await).await;
            assert_eq!(mail.len(), 1, "{mail:?}");
            assert!(mail[0].1.contains("Nested words"), "{mail:?}");
            for hidden in ["Erased", "Moderated", "Orphaned", "Deeper"] {
                assert!(!mail[0].1.contains(hidden), "{hidden}: {mail:?}");
            }
        }
        assert_eq!(stored_for(&pool, daily).await, 0);

        clean_up(&pool, &[author, now, daily], &[conference.id]).await;
    });
}

/// A digest of many comments on one conference has every one, in order, and
/// reads the conference and the subscription once for all of them.
#[test]
fn a_digest_of_many_comments_on_one_conference_has_every_one() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let conference =
            host::create_conference(&pool, &items, "Busy Conf", None, serde_json::json!({})).await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, reader) = app.login_as_new_member(&[]).await;
        subscribe(&pool, reader, conference.id).await;
        prefer_daily(&pool, reader).await;
        for n in 0..101 {
            let made = comment(&pool, conference.id, author, &format!("Words {n:03}."), 1).await;
            sqlx::query(
                "INSERT INTO pending_notifications (user_id, event_type, item_id, payload, created) \
                 VALUES ($1, 'comment', $2, jsonb_build_object('comment_id', $3::text), $4)",
            )
            .bind(reader)
            .bind(conference.id)
            .bind(made["id"].as_str().unwrap())
            .bind(host::now() - 200_000 + n)
            .execute(&pool)
            .await
            .unwrap();
        }

        let email = outbox(&pool);
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        let mail = mail_to(&pool, &address_of(&pool, reader).await).await;
        assert_eq!(mail.len(), 1);
        let at: Vec<usize> = (0..101)
            .map(|n| {
                mail[0]
                    .1
                    .find(&format!("Words {n:03}."))
                    .unwrap_or_else(|| panic!("comment {n} is missing"))
            })
            .collect();
        assert!(at.is_sorted(), "{at:?}");

        clean_up(&pool, &[author, reader], &[conference.id]).await;
    });
}

/// P12. A digest run that cannot read its notices gives every one back and
/// the day with them, never a smaller digest; what it gives back is its own
/// day's claim and no other; a notice already in a sent digest is never mailed
/// again; and day markers older than a week are deleted.
#[test]
fn a_failed_digest_read_keeps_every_notice_and_only_its_own_days_claim() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let first =
            host::create_conference(&pool, &items, "Kept Conf One", None, serde_json::json!({}))
                .await;
        let second =
            host::create_conference(&pool, &items, "Kept Conf Two", None, serde_json::json!({}))
                .await;
        let (_, author) = app.login_as_new_member(&[]).await;
        let (_, reader) = app.login_as_new_member(&[]).await;
        subscribe(&pool, reader, first.id).await;
        subscribe(&pool, reader, second.id).await;
        prefer_daily(&pool, reader).await;

        let email = outbox(&pool);
        for (conference, body) in [(&first, "Kept comment one"), (&second, "Kept comment two")] {
            let posted = comment(&pool, conference.id, author, body, 1).await;
            dispatch_with_mail(&pool, &email, "tap_comment_insert", &posted.to_string()).await;
            for job in queued_for(&pool, conference.id).await {
                dispatch_with_mail(&pool, &email, "tap_queue_worker", &job.to_string()).await;
            }
        }
        sqlx::query(
            "UPDATE pending_notifications SET created = created - 86400 WHERE user_id = $1",
        )
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
        // Tomorrow's claim, as a run that has already crossed midnight holds
        // it, and a marker a month old.
        for statement in [
            "INSERT INTO ritrovo_notify_digest_sent (user_id, day) \
             VALUES ($1, (now() AT TIME ZONE 'UTC')::date + 1)",
            "INSERT INTO ritrovo_notify_digest_sent (user_id, day) \
             VALUES ($1, (now() AT TIME ZONE 'UTC')::date - 30)",
        ] {
            sqlx::query(statement)
                .bind(reader)
                .execute(&pool)
                .await
                .unwrap();
        }
        let reader_address = address_of(&pool, reader).await;

        // The read fails: subscriptions cannot be read for a moment.
        sqlx::query(
            "ALTER TABLE ritrovo_notify_subscription RENAME TO ritrovo_notify_subscription_away",
        )
        .execute(&pool)
        .await
        .unwrap();
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        sqlx::query(
            "ALTER TABLE ritrovo_notify_subscription_away RENAME TO ritrovo_notify_subscription",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(mail_to(&pool, &reader_address).await.is_empty());
        let unsent: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pending_notifications \
             WHERE user_id = $1 AND NOT sent AND NOT payload ? 'digest_day'",
        )
        .bind(reader)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(unsent, 2, "a failed read dropped a notice from the digest");
        let days: Vec<String> = sqlx::query_scalar(
            "SELECT (day - (now() AT TIME ZONE 'UTC')::date)::text \
             FROM ritrovo_notify_digest_sent WHERE user_id = $1 ORDER BY day",
        )
        .bind(reader)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            days,
            vec!["1".to_string()],
            "today's claim is given back, tomorrow's is kept and the month-old marker is gone"
        );

        // The next run sends both, in one mail.
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        let mail = mail_to(&pool, &reader_address).await;
        assert_eq!(mail.len(), 1, "{mail:?}");
        assert!(
            mail[0].1.contains("Kept comment one") && mail[0].1.contains("Kept comment two"),
            "{}",
            mail[0].1
        );
        assert_eq!(stored_for(&pool, reader).await, 0);

        // A notice left marked sent by a digest whose delete failed is not
        // mailed again by a later day's run.
        sqlx::query(
            "INSERT INTO pending_notifications (user_id, event_type, item_id, payload, created, sent) \
             VALUES ($1, 'comment', $2, \
                     jsonb_build_object('comment_id', (SELECT id::text FROM comment WHERE item_id = $2 LIMIT 1), \
                                        'digest_day', ((now() AT TIME ZONE 'UTC')::date - 1)::text), \
                     EXTRACT(EPOCH FROM now())::bigint - 172800, TRUE)",
        )
        .bind(reader)
        .bind(first.id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "DELETE FROM ritrovo_notify_digest_sent \
             WHERE user_id = $1 AND day = (now() AT TIME ZONE 'UTC')::date",
        )
        .bind(reader)
        .execute(&pool)
        .await
        .unwrap();
        dispatch_with_mail(&pool, &email, "tap_cron", "{}").await;
        assert_eq!(
            mail_to(&pool, &reader_address).await.len(),
            1,
            "a notice from a sent digest was mailed again"
        );

        clean_up(&pool, &[author, reader], &[first.id, second.id]).await;
    });
}

/// Every page this plugin shows in a menu is reached through the kernel's
/// router as the server builds it: no kernel route answers the path first, and
/// the plugin serves it (`host::App::assert_every_plugin_menu_page_is_reached`).
#[test]
fn every_menu_page_of_the_plugin_is_reached_behind_the_kernel_routes() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        let checked = app.assert_every_plugin_menu_page_is_reached().await;
        assert!(checked > 0, "{PLUGIN} shows no page in a menu");
    });
}
