#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ritrovo_access` on the real kernel: install, enable, the API check, the
//! permissions it declares, and the editorial-stage gate as
//! `ItemService::check_access` applies it.
//!
//! The unit tests call `tap_item_access` with hand-built input. This suite puts
//! real conference Items on the tutorial's real `incoming` and `curated` stages
//! and asks the kernel, so it also covers what the unit tests cannot: that the
//! kernel resolves the stage's machine name and passes it, that it consults the
//! plugin at all for an internal stage, and that it lets a Deny win.
//!
//! Needs Postgres (`DATABASE_URL`) and the assembled overlay:
//!
//! ```text
//! cargo build --target wasm32-wasip1 --release && scripts/assemble-overlay.sh
//! ```

#[path = "../../../tests/host/mod.rs"]
mod host;

#[path = "../../../tests/host/ai.rs"]
mod ai;

use trovato_kernel::tap::UserContext;

use host::{CURATED_STAGE, INCOMING_STAGE, serial};

const PLUGIN: &str = "ritrovo_access";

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
        assert_eq!(
            host::applied_migrations(&pool, PLUGIN).await,
            ["migrations/001_grant_system_edit_conferences.sql"]
        );
        // The account cron and the queue worker act as may edit a conference.
        assert!(host::background(&pool).await.can("edit conferences"));

        let disp = host::dispatcher(PLUGIN);
        let compiled = disp.runtime().get_plugin(PLUGIN).unwrap();
        compiled
            .info
            .check_api_compatibility()
            .unwrap_or_else(|e| panic!("{e:#}"));
    });
}

#[test]
fn tap_perm_declares_the_editorial_permissions() {
    serial(async {
        let pool = host::fresh_pool().await;
        let disp = host::dispatcher(PLUGIN);
        let output = host::dispatch(
            &pool,
            &disp,
            PLUGIN,
            "tap_perm",
            "{}",
            host::background(&pool).await,
            host::offline_client(),
        )
        .await;
        let mut names: Vec<String> = host::json(&output)
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "edit any comments",
                "edit conferences",
                "edit own comments",
                "post comments",
                "publish conferences",
                "view curated conferences",
                "view incoming conferences",
            ]
        );
    });
}

#[test]
fn incoming_and_curated_conferences_are_gated_by_permission() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::install_and_enable(&pool, PLUGIN).await.unwrap();
        host::import_demo_config(&pool).await;
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let dates = serde_json::json!({
            "field_start_date": "2027-03-01",
            "field_end_date": "2027-03-02",
        });
        let incoming = host::create_conference(
            &pool,
            &items,
            "Unreviewed Conf",
            Some(INCOMING_STAGE),
            dates.clone(),
        )
        .await;
        let curated = host::create_conference(
            &pool,
            &items,
            "Reviewed Conf",
            Some(CURATED_STAGE),
            dates.clone(),
        )
        .await;
        let live = host::create_conference(&pool, &items, "Public Conf", None, dates.clone()).await;
        // A member's submission as `ritrovo_forms` stores it: on Incoming and
        // unpublished. Since Trovato `2dbac18e` (B411) only a plugin's
        // `GrantUnpublished` opens an unpublished item; a plain `Grant` counts
        // as Neutral on it.
        let submitted = items
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: "conference".to_string(),
                    title: "Submitted Conf".to_string(),
                    author_id: host::any_user(&pool).await,
                    status: Some(0),
                    promote: None,
                    sticky: None,
                    fields: Some(dates),
                    stage_id: Some(uuid::Uuid::parse_str(INCOMING_STAGE).unwrap()),
                    language: None,
                    log: None,
                },
                &trovato_kernel::tap::UserContext::administrator(
                    host::any_user(&pool).await,
                    vec![],
                ),
            )
            .await
            .unwrap();

        let reader = host::visitor(&pool, &["access content"]).await;
        let incoming_viewer =
            host::visitor(&pool, &["access content", "view incoming conferences"]).await;
        let curated_viewer =
            host::visitor(&pool, &["access content", "view curated conferences"]).await;
        let editor = host::visitor(&pool, &["access content", "edit conferences"]).await;

        // (who, which Item, operation, allowed)
        let cases = [
            (
                "anonymous",
                &UserContext::anonymous(),
                &incoming,
                "view",
                false,
            ),
            (
                "anonymous",
                &UserContext::anonymous(),
                &curated,
                "view",
                false,
            ),
            ("reader", &reader, &incoming, "view", false),
            ("reader", &reader, &curated, "view", false),
            ("reader", &reader, &live, "view", true),
            ("incoming viewer", &incoming_viewer, &incoming, "view", true),
            ("incoming viewer", &incoming_viewer, &curated, "view", false),
            (
                "incoming viewer",
                &incoming_viewer,
                &incoming,
                "edit",
                false,
            ),
            ("curated viewer", &curated_viewer, &curated, "view", true),
            ("curated viewer", &curated_viewer, &incoming, "view", false),
            ("curated viewer", &curated_viewer, &curated, "delete", false),
            ("editor", &editor, &incoming, "view", true),
            ("editor", &editor, &curated, "view", true),
            ("editor", &editor, &incoming, "edit", true),
            ("editor", &editor, &curated, "delete", true),
            ("editor", &editor, &live, "update", true),
            ("reader", &reader, &live, "update", false),
            ("reader", &reader, &submitted, "view", false),
            (
                "incoming viewer",
                &incoming_viewer,
                &submitted,
                "view",
                true,
            ),
            ("curated viewer", &curated_viewer, &submitted, "view", false),
            ("editor", &editor, &submitted, "view", true),
            ("editor", &editor, &submitted, "edit", true),
            (
                "incoming viewer",
                &incoming_viewer,
                &submitted,
                "edit",
                false,
            ),
        ];

        let mut wrong = Vec::new();
        for (who, user, item, operation, allowed) in cases {
            let got = items.check_access(item, operation, user).await.unwrap();
            if got != allowed {
                wrong.push(format!(
                    "{who} {operation} '{}': got {got}, want {allowed}",
                    item.title
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "access decisions wrong:\n{}",
            wrong.join("\n")
        );

        // And the view path turns a Deny into the absence a 404 is built from.
        assert!(
            items
                .load_for_view(incoming.id, &reader)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            items
                .load_for_view(incoming.id, &incoming_viewer)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            items
                .load_for_view(submitted.id, &editor)
                .await
                .unwrap()
                .is_some(),
            "an editor cannot open an unpublished submission on Incoming"
        );
        assert!(
            items
                .load_for_view(submitted.id, &reader)
                .await
                .unwrap()
                .is_none()
        );
    });
}

/// The ids of the role files in `demo/config` whose `permissions:` list
/// `permission`.
///
/// A role file is a flat YAML document: an `id:` line and one `- name` line per
/// permission, which is all this reads. Sorted, so a failure lists them in a
/// stable order.
fn demo_role_ids_granting(permission: &str) -> Vec<String> {
    let dir = host::repo_root().join("demo/config");
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !(name.starts_with("role.") && name.ends_with(".yml")) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let grants = text
            .lines()
            .any(|line| line.trim_end() == format!("- {permission}"));
        if !grants {
            continue;
        }
        let id = text
            .lines()
            .find_map(|line| line.strip_prefix("id:"))
            .unwrap_or_else(|| panic!("{name} has no id line"))
            .trim()
            .trim_matches('"')
            .to_string();
        ids.push(id);
    }
    ids.sort();
    ids
}

/// The four role-and-stage combinations that decide the brief, driven through
/// the real roles rather than through a permission set the test made up.
///
/// The suite above proves the tap decides correctly when the kernel hands it a
/// permission set. It cannot prove that anybody holds that set, because it
/// builds the set itself.
///
/// So this one imports `demo/config`, creates the three editorial users with
/// their real roles as the demo bootstrap does, and resolves each viewer's permissions
/// the way a request does. If a role file stops granting what the plugin reads,
/// this fails and the other suite still passes.
#[test]
fn the_real_roles_grant_what_the_editorial_workflow_needs() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::uninstall(&pool, PLUGIN).await;
        host::install_and_enable(&pool, PLUGIN).await.unwrap();
        host::import_demo_config(&pool).await;

        // editor_alice, publisher_bob and viewer_carol, active and with
        // their real roles, made as the demo bootstrap makes them.
        host::create_demo_users(&pool).await;

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let dates = serde_json::json!({
            "field_start_date": "2027-03-01",
            "field_end_date": "2027-03-02",
            "field_editor_notes": "Ask the organisers about the CFP deadline.",
        });
        let incoming = host::create_conference(
            &pool,
            &items,
            "Unreviewed Conf",
            Some(INCOMING_STAGE),
            dates.clone(),
        )
        .await;
        let curated = host::create_conference(
            &pool,
            &items,
            "Reviewed Conf",
            Some(CURATED_STAGE),
            dates.clone(),
        )
        .await;
        let live = host::create_conference(&pool, &items, "Public Conf", None, dates).await;

        let reader = host::visitor_named(&pool, "viewer_carol").await;
        let editor = host::visitor_named(&pool, "editor_alice").await;
        let publisher = host::visitor_named(&pool, "publisher_bob").await;
        // The real anonymous visitor, not `UserContext::anonymous()`: that one
        // carries no permissions at all, so it would fail the kernel's
        // published-content check for a reason that has nothing to do with
        // stages. The seeded `anonymous` user resolves through the anonymous
        // role, which is where `access content` comes from.
        let anonymous = host::visitor_named(&pool, "anonymous").await;

        // The roles have to be real before anything below means anything.
        assert!(
            editor.permissions.iter().any(|p| p == "edit conferences"),
            "editor_alice does not hold the permission the plugin reads as \
             editorial standing; demo/config/role.*.yml and the plugin \
             have drifted apart. She holds: {:?}",
            editor.permissions
        );
        assert!(
            publisher
                .permissions
                .iter()
                .any(|p| p == "delete any content"),
            "publisher_bob does not hold the permission that separates a \
             publisher from an editor. He holds: {:?}",
            publisher.permissions
        );
        assert!(
            !reader.permissions.iter().any(|p| p == "edit conferences"),
            "viewer_carol holds an editor's permission, so the roles no longer \
             differ. She holds: {:?}",
            reader.permissions
        );

        // Everyone who may read content may search it. The kernel gates
        // `/search` and `/api/v1/search` on `search content` (B160), and its
        // migration's grant is revoked by this import, whose role files are
        // authoritative; a role file that drops the line takes search away
        // from that role with a 401 or 403.
        for (who, viewer) in [
            ("anonymous", &anonymous),
            ("viewer_carol", &reader),
            ("editor_alice", &editor),
            ("publisher_bob", &publisher),
        ] {
            assert!(
                viewer.permissions.iter().any(|p| p == "access content"),
                "{who} cannot read content. Holds: {:?}",
                viewer.permissions
            );
            assert!(
                viewer.permissions.iter().any(|p| p == "search content"),
                "{who} may read content but not search it; a demo/config \
                 role file has dropped `search content`. Holds: {:?}",
                viewer.permissions
            );
        }
        // Per role, not per user: viewer_carol would still search through the
        // authenticated role if the viewer file alone dropped the line. Every
        // role file in demo/config that grants `access content`, read from the
        // files rather than listed here, so a role added later is held to the
        // same rule.
        let readers = demo_role_ids_granting("access content");
        assert!(
            readers
                .iter()
                .any(|id| id == "00000000-0000-0000-0000-000000000001"),
            "the anonymous role file no longer grants `access content`, or the \
             role files could not be read: {readers:?}"
        );
        let can_search: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT p.role_id::text FROM role_permissions p \
             WHERE p.role_id::text = ANY($1) AND p.permission = 'search content'",
        )
        .bind(&readers)
        .fetch_all(&pool)
        .await
        .unwrap();
        let cannot_search: Vec<&String> = readers
            .iter()
            .filter(|id| !can_search.contains(id))
            .collect();
        assert!(
            cannot_search.is_empty(),
            "these demo/config roles may read content but not search it: \
             {cannot_search:?}"
        );

        // The four that matter: each internal stage, seen by someone with
        // editorial standing and by someone without.
        let cases = [
            ("anonymous", &anonymous, &incoming, "view", false),
            ("anonymous", &anonymous, &curated, "view", false),
            ("viewer_carol", &reader, &incoming, "view", false),
            ("viewer_carol", &reader, &curated, "view", false),
            ("editor_alice", &editor, &incoming, "view", true),
            ("editor_alice", &editor, &curated, "view", true),
            ("publisher_bob", &publisher, &incoming, "view", true),
            ("publisher_bob", &publisher, &curated, "view", true),
            // Live is public to anyone holding `access content`, which every
            // role here does, and the kernel answers before asking the plugin.
            ("anonymous", &anonymous, &live, "view", true),
            ("viewer_carol", &reader, &live, "view", true),
            // Reading an internal stage is not permission to change it.
            ("viewer_carol", &reader, &incoming, "edit", false),
            ("viewer_carol", &reader, &live, "edit", false),
            ("editor_alice", &editor, &incoming, "edit", true),
            ("editor_alice", &editor, &curated, "delete", true),
        ];

        let mut wrong = Vec::new();
        for (who, user, item, operation, allowed) in cases {
            let got = items.check_access(item, operation, user).await.unwrap();
            if got != allowed {
                wrong.push(format!(
                    "{who} {operation} '{}': got {got}, want {allowed}",
                    item.title
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "the real roles decide wrongly:\n{}",
            wrong.join("\n")
        );
    });
}

/// The kernel's content list, filtered to conferences changed in one stage:
/// what the "Editorial queue" menu entry opens on Incoming.
fn stage_list(stage: &str) -> String {
    format!("/admin/content?type=conference&changed_in={stage}")
}

/// "Move selected to stage" on the kernel's content list, as a browser posts
/// it: the bulk form's own token and build id, read off the list filtered to
/// the stage the conference is on.
///
/// Returns the page the move lands on, whose flash message says how it went.
async fn move_on_content_list(
    app: &host::App,
    cookies: &str,
    list: &str,
    to: &str,
    id: uuid::Uuid,
) -> String {
    let page = app.get(list, cookies).await;
    assert_eq!(page.status, 200, "{}", page.body);
    let form = &page.body[page
        .body
        .find(r#"id="content_bulk_form""#)
        .unwrap_or_else(|| panic!("no bulk form on {list}: {}", page.body))..];
    let body = format!(
        "{}&action=move_to_stage&stage={to}&ids%5B%5D={id}",
        form_tokens(form)
    );
    let moved = app.post_form("/admin/content/bulk", &body, cookies).await;
    assert_eq!(moved.status, 303, "{}", moved.body);
    let landed = app.get(&moved.location, cookies).await;
    assert_eq!(landed.status, 200, "{}", landed.body);
    landed.body
}

/// The stage a conference is on, as stored.
async fn stage_of(pool: &sqlx::PgPool, id: uuid::Uuid) -> String {
    sqlx::query_scalar::<_, uuid::Uuid>("SELECT stage_id FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
        .to_string()
}

/// Delete conferences and accounts a test made, and prove nothing is left.
async fn clean_up(pool: &sqlx::PgPool, items: &[uuid::Uuid], users: &[uuid::Uuid]) {
    for (sql, ids) in [
        ("DELETE FROM item WHERE id = ANY($1)", items),
        ("DELETE FROM user_roles WHERE user_id = ANY($1)", users),
        ("DELETE FROM users WHERE id = ANY($1)", users),
    ] {
        sqlx::query(sql).bind(ids).execute(pool).await.unwrap();
    }
    let leftover: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM item WHERE id = ANY($1)) \
              + (SELECT count(*) FROM item_revision WHERE item_id = ANY($1)) \
              + (SELECT count(*) FROM users WHERE id = ANY($2)) \
              + (SELECT count(*) FROM user_roles WHERE user_id = ANY($2))",
    )
    .bind(items)
    .bind(users)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(leftover, 0, "the test left rows behind");
}

/// The editorial pipeline on the kernel's own content list.
///
/// An editor, who is no administrator, opens `/admin/content`, sees the
/// Incoming conferences and only those when it is filtered to that stage, and
/// moves one to Curated with the bulk action. The move writes a revision. The
/// workflow decides each move: Incoming to Live is no transition, so it is
/// refused and the conference stays. A member gets 403 for the list and moves
/// nothing.
#[test]
fn an_editor_moves_incoming_to_curated_on_the_kernel_s_content_list() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let mut made = Vec::new();
        for (title, stage) in [
            ("Quollconf Incoming", Some(INCOMING_STAGE)),
            ("Quollconf Second Incoming", Some(INCOMING_STAGE)),
            ("Quollconf Curated", Some(CURATED_STAGE)),
            ("Quollconf Live", None),
            ("Quollconf Third Incoming", Some(INCOMING_STAGE)),
        ] {
            made.push(
                host::create_conference(&pool, &items, title, stage, serde_json::json!({}))
                    .await
                    .id,
            );
        }
        let (first, second) = (made[0], made[1]);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID.to_string();
        let incoming_list = stage_list(INCOMING_STAGE);

        let (editor, editor_id) = app.login_as_new_member(&["editor"]).await;
        let list = app.get(&incoming_list, &editor).await;
        assert_eq!(list.status, 200, "{}", list.body);
        assert!(
            list.body.contains("Quollconf Incoming")
                && list.body.contains("Quollconf Second Incoming"),
            "the list filtered to Incoming lacks what is on it"
        );
        assert!(
            !list.body.contains("Quollconf Curated") && !list.body.contains("Quollconf Live"),
            "the list filtered to Incoming shows another stage's conference"
        );
        assert!(
            list.body.contains(r#"value="move_to_stage""#),
            "an editor is not offered the stage move"
        );

        let revisions = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_revision WHERE item_id = $1")
                .bind(first)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let before = revisions().await;
        let done = move_on_content_list(app, &editor, &incoming_list, CURATED_STAGE, first).await;
        assert_eq!(
            stage_of(&pool, first).await,
            CURATED_STAGE,
            "the editor's move did not land on Curated: {done}"
        );
        assert_eq!(revisions().await, before + 1, "the move wrote no revision");

        // No transition goes from Incoming to Live.
        move_on_content_list(app, &editor, &incoming_list, &live, second).await;
        assert_eq!(
            stage_of(&pool, second).await,
            INCOMING_STAGE,
            "a move the workflow does not name was made"
        );

        // The same for a publisher, who may publish: `publish content` takes a
        // conference from Curated to Live, never straight from Incoming.
        let (publisher, publisher_id) = app.login_as_new_member(&["publisher"]).await;
        move_on_content_list(app, &publisher, &incoming_list, &live, second).await;
        assert_eq!(
            stage_of(&pool, second).await,
            INCOMING_STAGE,
            "a publisher skipped Curated"
        );
        move_on_content_list(app, &publisher, &incoming_list, CURATED_STAGE, second).await;
        assert_eq!(stage_of(&pool, second).await, CURATED_STAGE);
        let curated_list = stage_list(CURATED_STAGE);
        move_on_content_list(app, &publisher, &curated_list, &live, second).await;
        assert_eq!(
            stage_of(&pool, second).await,
            live,
            "the publisher may not publish at all, so the refusal above proves nothing"
        );

        // A member is refused the list. The action's form is only on that
        // list, so a post with a token that is good for the member's session
        // names no form the kernel built for them, and is refused as well.
        let third = made[4];
        let (member, member_id) = app.login_as_new_member(&[]).await;
        let refused = app.get(&incoming_list, &member).await;
        assert_eq!(refused.status, 403, "{}", refused.body);
        let token = csrf(&app.get("/search?q=quoll", &member).await.body);
        let refused = app
            .post_form(
                "/admin/content/bulk",
                &format!(
                    "_token={token}&action=move_to_stage&stage={CURATED_STAGE}&ids%5B%5D={third}"
                ),
                &member,
            )
            .await;
        assert_eq!(refused.status, 400, "{}", refused.body);
        assert_eq!(stage_of(&pool, third).await, INCOMING_STAGE);

        // With a form the kernel did build for them it is the permission that
        // refuses: someone who opened the list as an editor and is a plain
        // member by the time they press Apply moves nothing. The post itself is
        // taken, because every member holds `edit own content`; the batch it
        // starts then refuses the conference, which is not theirs.
        let list = app.get(&incoming_list, &editor).await;
        let form = &list.body[list.body.find(r#"id="content_bulk_form""#).unwrap()..];
        let body = format!(
            "{}&action=move_to_stage&stage={CURATED_STAGE}&ids%5B%5D={third}",
            form_tokens(form)
        );
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
            .bind(editor_id)
            .execute(&pool)
            .await
            .unwrap();
        app.state.permissions().invalidate_user(editor_id);
        let refused = app.post_form("/admin/content/bulk", &body, &editor).await;
        assert_eq!(refused.status, 303, "{}", refused.body);
        assert!(
            refused.location.contains("batch="),
            "the post ran no batch, so this measures nothing: {}",
            refused.location
        );
        assert_eq!(
            stage_of(&pool, third).await,
            INCOMING_STAGE,
            "a member with a valid form moved a conference"
        );

        clean_up(&pool, &made, &[editor_id, publisher_id, member_id]).await;
    });
}

/// Publishing from the content list needs the kernel's `publish content`, the
/// permission the workflow names on Curated to Live.
///
/// A role with every editor's permission and `delete any content`, the old
/// stand-in for a publisher, but without `publish content`, is refused and the
/// conference stays on Curated. The real publisher role, which holds
/// `publish content`, moves it to Live.
#[test]
fn publishing_from_the_content_list_needs_publish_content() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let curated = host::create_conference(
            &pool,
            &items,
            "Gatekept Conf",
            Some(CURATED_STAGE),
            serde_json::json!({
                "field_start_date": "2027-03-01",
                "field_end_date": "2027-03-02",
            }),
        )
        .await;

        // A role that is everything a publisher used to be except the kernel's
        // publish permission.
        let role = "ritrovo_test_deleter";
        sqlx::query("DELETE FROM roles WHERE machine_name = $1")
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
        let role_id = uuid::Uuid::now_v7();
        sqlx::query("INSERT INTO roles (id, machine_name, name) VALUES ($1, $2, $2)")
            .bind(role_id)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
        for permission in [
            "access content",
            "access administration pages",
            "use stages",
            "edit any content",
            "edit conferences",
            "delete any content",
        ] {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                .bind(role_id)
                .bind(permission)
                .execute(&pool)
                .await
                .unwrap();
        }

        let list = stage_list(CURATED_STAGE);
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID.to_string();

        let (deleter, deleter_id) = app.login_as_new_member(&[role]).await;
        let refused = move_on_content_list(app, &deleter, &list, &live, curated.id).await;
        assert_eq!(
            stage_of(&pool, curated.id).await,
            CURATED_STAGE,
            "a role without `publish content` published the conference: {refused}"
        );

        let (publisher, publisher_id) = app.login_as_new_member(&["publisher"]).await;
        let published = move_on_content_list(app, &publisher, &list, &live, curated.id).await;
        assert_eq!(
            stage_of(&pool, curated.id).await,
            live,
            "the publisher's publish did not move the conference: {published}"
        );

        clean_up(&pool, &[curated.id], &[deleter_id, publisher_id]).await;
        sqlx::query("DELETE FROM roles WHERE machine_name = $1")
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// `editor_notes` is removed from the Item before anything renders it.
///
/// This is the test that says the field hiding is access control rather than
/// presentation: it never looks at HTML. It asks the kernel for the Item as each
/// viewer sees it and checks the field is not in `fields` at all. A template
/// that hid the value would pass no part of this.
#[test]
fn editor_notes_is_stripped_from_the_item_a_reader_is_given() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::uninstall(&pool, PLUGIN).await;
        host::install_and_enable(&pool, PLUGIN).await.unwrap();
        host::import_demo_config(&pool).await;
        // editor_alice, publisher_bob and viewer_carol, active and with
        // their real roles, made as the demo bootstrap makes them.
        host::create_demo_users(&pool).await;

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let notes = "Ask the organisers about the CFP deadline.";
        let live = host::create_conference(
            &pool,
            &items,
            "Public Conf",
            None,
            serde_json::json!({
                "field_start_date": "2027-03-01",
                "field_end_date": "2027-03-02",
                "field_city": "Trieste",
                "field_editor_notes": notes,
            }),
        )
        .await;

        let reader = host::visitor_named(&pool, "viewer_carol").await;
        let editor = host::visitor_named(&pool, "editor_alice").await;

        // `load_for_view` hands back the Item and whatever the view taps
        // appended; the Item is the half that matters here.
        let (as_reader, _) = items
            .load_for_view(live.id, &reader)
            .await
            .unwrap()
            .expect("a published Live conference is visible to a reader");
        assert!(
            as_reader.fields.get("field_editor_notes").is_none(),
            "editor_notes reached a reader; fields were {:?}",
            as_reader.fields
        );
        // The rest of the item is untouched: this hides one field, not the page.
        assert_eq!(
            as_reader.fields.get("field_city").and_then(|v| v.as_str()),
            Some("Trieste"),
            "hiding editor_notes took another field with it"
        );

        let (as_editor, _) = items
            .load_for_view(live.id, &editor)
            .await
            .unwrap()
            .expect("a published Live conference is visible to an editor");
        assert_eq!(
            as_editor
                .fields
                .get("field_editor_notes")
                .and_then(|v| v.as_str()),
            Some(notes),
            "an editor could not see editor_notes"
        );
    });
}

// ===========================================================================
// The conference edit form (A6, story 36.1)
// ===========================================================================
//
// The form an editor uses to change a conference is the KERNEL's, at
// `/item/{id}/edit`, generated from `demo/config/item_type.conference.yml`.
// Ritrovo writes no code for it and this suite writes no code to test it: what
// these two tests do is drive the real route, through the real router, as the
// editor `ritrovo_access` decides may reach it, and record what comes back.
//
// They live in this suite because reaching that form at all is this plugin's
// decision: `tap_item_access` is what turns "holds `edit conferences`" into a
// 200 on an internal stage, and a test of the form that ran as an administrator
// would prove nothing about whether an editor can use it.

/// An editor can open the conference edit form, and it is built from the type.
///
/// Every field `item_type.conference.yml` declares gets a widget without anybody
/// writing one, which is the story's "auto-generated from the Item Type
/// definition" and the reason Ritrovo configures rather than codes here.
///
/// Two things are asserted as carefully as the widgets:
///
/// - **`field_topics` is a tag picker, and round-trips.** Until A12a it had no
///   widget at all: it was not declared, because through 0.103 no field kind
///   could hold it (`G-NO-CATEGORY-REFERENCE-FIELD-KIND`), and this test
///   asserted the absence. It is now a `CategoryReference` to `topics` (STATUS
///   29.1): one slot per stored tag, showing the tag's label and holding its
///   uuid, one empty slot, the tags endpoint for autocomplete, and "Add
///   another". An editor's save of two topics stores exactly those two, as the
///   array the gathers read, and the conference page shows both labels.
/// - **The block editor loads.** `field_description` is a `Blocks` field, the
///   kernel's rich text. Through 0.103 this page rendered the editor's
///   container with no script, so nothing attached
///   (`G-ITEM-EDIT-FORM-LOADS-NO-ASSETS`); since the kernel's one form pipeline
///   the page loads `block-editor.js`, so an editor gets the WYSIWYG.
#[test]
fn the_conference_edit_form_is_generated_from_the_type_and_loads_the_block_editor() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        // A clean slate: the conference type carries a unique index on
        // `field_source_id`, so a fixture left by an earlier test collides.
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let conference = host::create_conference(
            &pool,
            &items,
            "Editable Conf",
            None,
            conference_fields(&pool).await,
        )
        .await;

        let (cookies, _) = app.login_as_new_member(&["editor"]).await;
        let form = app
            .get(&format!("/item/{}/edit", conference.id), &cookies)
            .await;
        assert_eq!(form.status, 200, "{}", form.body);

        // Declared, so rendered. Nobody wrote these widgets.
        for field in [
            "field_url",
            "field_start_date",
            "field_end_date",
            "field_city",
            "field_country",
            "field_online",
            "field_cfp_url",
            "field_cfp_end_date",
            "field_description",
            "field_logo",
            // Multi-value fields render one widget per value since the
            // kernel's 0.107 line (G-CARDINALITY-IS-INERT, fixed).
            "field_venue_photos[0]",
            "field_venue_photos[1]",
            "field_schedule_pdf",
            "field_speakers[0]",
            "field_topics[0]",
            "field_topics[1]",
            "field_has_cfp",
            "field_language",
            "field_source_id",
            "field_editor_notes",
        ] {
            assert!(
                form.body.contains(&format!(r#"name="{field}""#)),
                "{field} has no widget on the generated form"
            );
        }

        // The topic widget: the stored tag's uuid in the slot, its label shown,
        // and the kernel's tags endpoint for this category behind it.
        let rust = host::topic_term(&pool, "Rust").await;
        let devops = host::topic_term(&pool, "DevOps").await;
        let slot = widget_html(&form.body, "field_topics[0]");
        assert!(slot.contains(&format!(r#"value="{rust}""#)), "{slot}");
        let shown = autocomplete_html(&form.body, "field_topics[0]");
        assert!(shown.contains(r#"value="Rust""#), "{shown}");
        assert!(shown.contains(r#"data-target-type="topics""#), "{shown}");
        // Tera escapes `/` in an attribute as `&#x2F;`, which the browser reads
        // back as `/`.
        assert!(
            shown
                .replace("&#x2F;", "/")
                .contains(r#"data-autocomplete-url="/api/v1/tags/autocomplete?category=""#),
            "{shown}"
        );
        assert!(
            form.body
                .contains(r#"data-ajax-trigger="add_field_topics""#),
            "the topics field has no Add another"
        );

        // The round trip: the editor keeps Rust and adds DevOps in the empty
        // slot, as the autocomplete fills its hidden input.
        let path = format!("/item/{}/edit", conference.id);
        let body = [
            form_tokens(&form.body),
            "title=Editable+Conf".to_string(),
            "status=1".to_string(),
            "field_start_date=2027-05-01".to_string(),
            "field_end_date=2027-05-03".to_string(),
            format!("field_topics%5B0%5D={rust}"),
            format!("field_topics%5B1%5D={devops}"),
        ]
        .join("&");
        let saved = app.post_form(&path, &body, &cookies).await;
        assert_saved_to_item(&pool, &saved, conference.id).await;
        let topics: serde_json::Value =
            sqlx::query_scalar("SELECT fields->'field_topics' FROM item WHERE id = $1")
                .bind(conference.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(topics, serde_json::json!([rust, devops]));

        // Reopened, the form shows both by label; the page shows both pills.
        let reopened = app.get(&path, &cookies).await;
        assert!(
            autocomplete_html(&reopened.body, "field_topics[1]").contains(r#"value="DevOps""#),
            "{}",
            reopened.body
        );
        let page = app.get(&format!("/item/{}", conference.id), "").await;
        assert_eq!(page.status, 200, "{}", page.body);
        for label in ["Rust", "DevOps"] {
            assert!(
                page.body.contains(&format!(r#"">{label}</a></li>"#))
                    && page.body.contains(r#"class="topic-pill""#),
                "the page shows no {label} pill: {}",
                page.body
            );
        }

        // A value that is not a tag of `topics` is refused by the kernel, on
        // the form as on every write path, and nothing is stored.
        let fresh = app.get(&path, &cookies).await;
        let bad = [
            form_tokens(&fresh.body),
            "title=Editable+Conf".to_string(),
            "status=1".to_string(),
            "field_start_date=2027-05-01".to_string(),
            "field_end_date=2027-05-03".to_string(),
            format!("field_topics%5B0%5D={}", conference.id),
        ]
        .join("&");
        let refused = app.post_form(&path, &bad, &cookies).await;
        let after: serde_json::Value =
            sqlx::query_scalar("SELECT fields->'field_topics' FROM item WHERE id = $1")
                .bind(conference.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            after,
            serde_json::json!([rust, devops]),
            "a value that is not a topic was stored ({}): {}",
            refused.status,
            refused.body
        );

        // The block editor's container is rendered and, since the kernel's
        // one form pipeline, the editor itself is loaded with it: the Blocks
        // field is a WYSIWYG on this form now, not a container nothing fills.
        assert!(
            form.body.contains("data-block-editor"),
            "the Blocks field rendered no editor container: {}",
            form.body
        );
        assert!(
            form.body.contains("block-editor.js"),
            "the edit page no longer loads the block editor: {}",
            form.body
        );
    });
}

/// Saving through that form keeps every field, including the ones it did not
/// render.
///
/// This was a **pin on a loss** through Trovato 0.103: the form built a fresh
/// field map out of the POST body and `Item::update` wrote it whole, so
/// `field_topics` (no widget) and the two multi-value fields (one widget over an
/// array) were gone after any editor's save (`G-FORM-SAVE-DROPS-EVERY-FIELD-THE-
/// FORM-DID-NOT-RENDER`, `G-CARDINALITY-IS-INERT`). Since the kernel's 0.107
/// line a form save starts from the stored fields and overwrites only what the
/// form rendered, a multi-value field posts `name[0]`, `name[1]` and is stored
/// as an array, and a Boolean is stored as a JSON boolean. This now pins that.
#[test]
fn saving_the_edit_form_keeps_every_field_including_the_ones_it_did_not_render() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let mut before = conference_fields(&pool).await;
        // A value the conference type does not declare, so the form renders no
        // widget for it and the browser posts nothing for it: what this test
        // is named for. Every declared field has a widget since A12a.
        before["field_unrendered_note"] = serde_json::json!("kept without a widget");
        let conference =
            host::create_conference(&pool, &items, "Round Trip Conf", None, before.clone()).await;

        // What went in: three multi-value fields, each a JSON array.
        for field in ["field_topics", "field_speakers", "field_venue_photos"] {
            assert!(
                before[field].is_array(),
                "{field} was not stored as an array to begin with"
            );
        }

        let (cookies, _) = app.login_as_new_member(&["editor"]).await;
        let path = format!("/item/{}/edit", conference.id);
        let form = app.get(&path, &cookies).await;
        assert_eq!(form.status, 200, "{}", form.body);

        // Submit the way a browser does: the fields the form rendered, and only
        // those. A file input posts nothing in a urlencoded body, which is also
        // what a browser sends when the visitor picks no new file.
        let body = [
            form_tokens(&form.body),
            "title=Round+Trip+Conf".to_string(),
            "status=1".to_string(),
            "field_url=https%3A%2F%2Fexample.test".to_string(),
            "field_start_date=2027-05-01".to_string(),
            "field_end_date=2027-05-03".to_string(),
            "field_city=Torino".to_string(),
            "field_country=Italy".to_string(),
            "field_cfp_url=https%3A%2F%2Fexample.test%2Fcfp".to_string(),
            "field_cfp_end_date=2027-03-01".to_string(),
            "field_language=en".to_string(),
            "field_source_id=round-trip".to_string(),
            "field_editor_notes=Checked+the+dates.".to_string(),
            "field_speakers%5B0%5D=0193a5a0-0005-7000-8000-000000000001".to_string(),
            "field_venue_photos%5B0%5D=public%3A%2F%2Fvenue-a.jpg".to_string(),
            "field_venue_photos%5B1%5D=public%3A%2F%2Fvenue-b.jpg".to_string(),
            // Rendered since A12a (STATUS 29.1, 36.3), so posted as a browser
            // posts them: the topic slot's hidden input, unchanged, and the
            // CFP switch, ticked because the CFP fields are showing.
            format!(
                "field_topics%5B0%5D={}",
                before["field_topics"][0].as_str().unwrap()
            ),
            "field_has_cfp=1".to_string(),
        ]
        .join("&");
        assert!(
            !form.body.contains("field_unrendered_note"),
            "the form renders the undeclared field: {}",
            form.body
        );
        assert!(!body.contains("field_unrendered_note"));
        let saved = app.post_form(&path, &body, &cookies).await;
        assert_saved_to_item(&pool, &saved, conference.id).await;

        let after: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(conference.id)
            .fetch_one(&pool)
            .await
            .unwrap();

        // Kept: the value the form never rendered and the browser never posted.
        assert_eq!(
            after["field_unrendered_note"],
            serde_json::json!("kept without a widget"),
            "a field the form did not render was lost on a save: {after}"
        );

        // Kept: everything the form rendered and the browser posted.
        assert_eq!(after["field_city"], serde_json::json!("Torino"));
        assert_eq!(after["field_country"], serde_json::json!("Italy"));
        assert_eq!(after["field_start_date"], serde_json::json!("2027-05-01"));
        assert_eq!(after["field_end_date"], serde_json::json!("2027-05-03"));
        assert_eq!(
            after["field_editor_notes"],
            serde_json::json!("Checked the dates.")
        );

        // Kept: the topics, posted back as the form showed them. Until A12a
        // the form could not render this field at all; the undeclared value
        // above now stands in for it.
        assert_eq!(
            after["field_topics"], before["field_topics"],
            "field_topics was lost on a save: {after}"
        );
        // Kept: the two multi-value fields, as arrays.
        assert_eq!(
            after["field_speakers"], before["field_speakers"],
            "field_speakers did not round-trip: {after}"
        );
        assert_eq!(
            after["field_venue_photos"], before["field_venue_photos"],
            "field_venue_photos did not round-trip: {after}"
        );

        // A Boolean the form showed and the browser left unchecked is stored as
        // JSON `false`, not a string.
        assert_eq!(
            after["field_online"],
            serde_json::json!(false),
            "an unchecked Boolean was not stored as false: {after}"
        );
    });
}

/// Story 36.3's conditional CFP fields, for an editor (not an administrator).
///
/// `field_cfp_url` and `field_cfp_end_date` carry `settings.visible_when:
/// {field: field_has_cfp, equals: "1"}` (Trovato `65cf830`, B71.4). The edit
/// form wraps them in a container the kernel's `form-states.js` shows and hides
/// as the editor ticks the box, rendered `hidden` when the stored switch is
/// off; and the kernel, on a save with the box unticked, keeps their stored
/// values, whatever was posted for them. On the site `ritrovo_cfp` then empties
/// them, which `ritrovo_cfp_host.rs` tests
/// (`unticking_the_cfp_switch_on_the_edit_form_withdraws_the_cfp_from_the_page`);
/// this suite loads no plugin but `ritrovo_access`. Without JavaScript the form still submits: the box is
/// a plain checkbox, and the server applies the same rule.
#[test]
fn the_cfp_fields_show_only_while_the_cfp_switch_is_ticked() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let mut fields = conference_fields(&pool).await;
        fields["field_has_cfp"] = serde_json::json!(false);
        let off = host::create_conference(&pool, &items, "No CFP Yet Conf", None, fields).await;

        let (cookies, _) = app.login_as_new_member(&["editor"]).await;
        let path = format!("/item/{}/edit", off.id);
        let form = app.get(&path, &cookies).await;
        assert_eq!(form.status, 200, "{}", form.body);

        // Both CFP inputs sit in one wrapper per field, each naming the switch
        // and hidden while it is off; the switch itself is a plain checkbox.
        for field in ["field_cfp_url", "field_cfp_end_date"] {
            let wrapper = when_wrapper(&form.body, field);
            assert!(
                wrapper.contains(r#"data-visible-when-field="field_has_cfp""#)
                    && wrapper.contains(r#"data-visible-when-equals="1""#),
                "{field} is not conditional on the switch: {wrapper}"
            );
            assert!(
                wrapper.contains(r#"hidden="hidden""#),
                "{field} shows with the switch off: {wrapper}"
            );
        }
        assert!(
            widget_html(&form.body, "field_has_cfp").contains(r#"type="checkbox""#),
            "{}",
            form.body
        );
        assert!(
            form.body.contains("form-states.js"),
            "the edit page does not load the conditional-field script: {}",
            form.body
        );

        // Saved with the switch still off: the posted CFP values are not kept.
        let body = [
            form_tokens(&form.body),
            "title=No+CFP+Yet+Conf".to_string(),
            "status=1".to_string(),
            "field_start_date=2027-05-01".to_string(),
            "field_end_date=2027-05-03".to_string(),
            "field_cfp_url=https%3A%2F%2Fchanged.test%2Fcfp".to_string(),
            "field_cfp_end_date=2027-04-01".to_string(),
        ]
        .join("&");
        let saved = app.post_form(&path, &body, &cookies).await;
        assert_saved_to_item(&pool, &saved, off.id).await;
        let stored: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(off.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            stored["field_cfp_url"],
            serde_json::json!("https://example.test/cfp")
        );
        assert_eq!(
            stored["field_cfp_end_date"],
            serde_json::json!("2027-03-01")
        );
        assert_eq!(stored["field_has_cfp"], serde_json::json!(false));

        // The editor ticks the box and types the CFP: shown, and saved.
        let form = app.get(&path, &cookies).await;
        let body = [
            form_tokens(&form.body),
            "title=No+CFP+Yet+Conf".to_string(),
            "status=1".to_string(),
            "field_start_date=2027-05-01".to_string(),
            "field_end_date=2027-05-03".to_string(),
            "field_has_cfp=1".to_string(),
            "field_cfp_url=https%3A%2F%2Fchanged.test%2Fcfp".to_string(),
            "field_cfp_end_date=2027-04-01".to_string(),
        ]
        .join("&");
        let saved = app.post_form(&path, &body, &cookies).await;
        assert_saved_to_item(&pool, &saved, off.id).await;
        let stored: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(off.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored["field_has_cfp"], serde_json::json!(true));
        assert_eq!(
            stored["field_cfp_url"],
            serde_json::json!("https://changed.test/cfp")
        );
        assert_eq!(
            stored["field_cfp_end_date"],
            serde_json::json!("2027-04-01")
        );

        // Reopened with the switch on, the CFP fields are not hidden.
        let form = app.get(&path, &cookies).await;
        for field in ["field_cfp_url", "field_cfp_end_date"] {
            assert!(
                !when_wrapper(&form.body, field).contains(r#"hidden="hidden""#),
                "{field} is hidden with the switch on"
            );
        }

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            conference_count(&pool).await,
            0,
            "the test left a conference behind"
        );
    });
}

/// Story 36.3's "Add another speaker" and topic autocomplete, for an editor.
///
/// "Add another" is the kernel's (Trovato `65cf830`, B71.4): the button posts
/// to `/system/ajax`, which since that commit takes any editor who may open
/// the form, and answers with the next widget for the field, built on the
/// server. Ritrovo's `form/container.html` gives the speakers' button its
/// label. Without JavaScript the form always carries one empty slot, so a
/// speaker is added by filling it and saving. Topic autocomplete is the
/// kernel's tags endpoint for the `topics` category (B72.3).
#[test]
fn an_editor_adds_another_speaker_and_gets_topic_suggestions() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let conference = host::create_conference(
            &pool,
            &items,
            "Add Another Conf",
            None,
            conference_fields(&pool).await,
        )
        .await;

        let (cookies, _) = app.login_as_new_member(&["editor"]).await;
        let form = app
            .get(&format!("/item/{}/edit", conference.id), &cookies)
            .await;
        assert_eq!(form.status, 200, "{}", form.body);

        // The button, labelled for speakers; the other fields keep the kernel's.
        let button = form
            .body
            .find(r#"data-ajax-trigger="add_field_speakers""#)
            .map(|at| &form.body[at..at + form.body[at..].find("</button>").unwrap()])
            .unwrap_or_else(|| panic!("no Add another on speakers: {}", form.body));
        assert!(button.ends_with(">Add another speaker"), "{button}");
        assert!(
            form.body
                .contains(r#"data-ajax-trigger="add_field_topics""#),
            "{}",
            form.body
        );
        // The stored speaker, then an empty slot, rendered on the server.
        assert!(
            form.body.contains(r#"name="field_speakers[1]""#),
            "{}",
            form.body
        );
        // The slot's value is a hidden input; the box an editor types into has
        // no name and posts nothing, so without JavaScript the slot cannot be
        // filled (G-REFERENCE-WIDGET-NEEDS-JAVASCRIPT, docs/FORMS.md).
        assert!(
            widget_html(&form.body, "field_speakers[1]").contains(r#"type="hidden""#),
            "{}",
            form.body
        );
        let typed = autocomplete_html(&form.body, "field_speakers[1]");
        assert!(!typed.contains("name="), "{typed}");

        // One click: what the kernel's trovato.js posts.
        let token = ajax_token(&form.body);
        let response = post_json(
            app,
            "/system/ajax",
            serde_json::json!({
                "form_build_id": hidden(&form.body, "_form_build_id"),
                "trigger": "add_field_speakers",
                "values": {},
            }),
            &cookies,
            &token,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.body);
        let answer: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        let commands = answer["commands"].as_array().cloned().unwrap_or_default();
        let append = commands
            .iter()
            .find(|c| c["selector"] == "#field_speakers-items")
            .unwrap_or_else(|| panic!("no widget appended to the speakers: {answer}"));
        let html = append.to_string();
        assert!(
            html.contains(r#"name=\"field_speakers[2]\""#),
            "the next speaker slot is not field_speakers[2]: {html}"
        );
        assert!(html.contains("record-ref-autocomplete"), "{html}");

        // Topic autocomplete: the editor types "Ru", the kernel suggests Rust.
        let suggestions = app
            .get("/api/v1/tags/autocomplete?category=topics&q=Ru", &cookies)
            .await;
        assert_eq!(suggestions.status, 200, "{}", suggestions.body);
        let found: serde_json::Value = serde_json::from_str(&suggestions.body).unwrap();
        let rust = host::topic_term(&pool, "Rust").await;
        assert!(
            found
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["title"] == "Rust" && t["id"] == serde_json::json!(rust)),
            "no Rust among {found}"
        );

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            conference_count(&pool).await,
            0,
            "the test left a conference behind"
        );
    });
}

/// Ritrovo's `form/container.html` is the kernel's, but for the button label.
///
/// It overrides a kernel form template to say "Add another speaker" (the
/// kernel's label is one string for every field, `G-ADD-ANOTHER-LABEL-IS-ONE-STRING`).
/// A copy drifts the day the kernel's changes; this fails that day.
#[test]
fn the_form_container_override_differs_from_the_kernel_s_only_in_the_button_label() {
    let kernel =
        std::fs::read_to_string(host::kernel_source_dir().join("templates/form/container.html"))
            .unwrap();
    let ours = std::fs::read_to_string(
        host::repo_root().join("docs/tutorial/templates/form/container.html"),
    )
    .unwrap();
    let ours = &ours[ours.find("-#}\n").expect("the override's header comment") + 4..];
    let label = r#"{% if name == "field_speakers" %}{{ t(s="Add another speaker") }}{% else %}{{ t(s="Add another") }}{% endif %}"#;
    assert!(ours.contains(label), "the override lost its label");
    assert_eq!(
        ours.replace(label, r#"{{ t(s="Add another") }}"#),
        kernel,
        "the kernel's templates/form/container.html changed; carry the change over"
    );
}

/// The wrapper the kernel renders a `visible_when` field in, opening tag only.
fn when_wrapper<'a>(html: &'a str, field: &str) -> &'a str {
    let marker = format!(r#"id="{field}--when-wrapper""#);
    let at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("{field} has no visible_when wrapper: {html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

/// The token a kernel form gives its AJAX calls: `_ajax_token`, or `_token`
/// for a form rendered without one, as `trovato.js` picks it.
fn ajax_token(html: &str) -> String {
    if html.contains(r#"name="_ajax_token" value=""#) {
        hidden(html, "_ajax_token")
    } else {
        hidden(html, "_token")
    }
}

async fn conference_count(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM item WHERE type = 'conference'")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Story 35.4 on the pinned kernel: an editor's save writes a revision with its
/// log message, and the same editor can list, preview, compare and revert. At
/// 0.103.0 the history page was a 500 for any item with a revision
/// (`G-REVISION-HISTORY-500`) and compare and preview did not exist
/// (`G-REVISION-NO-COMPARE`). This drives the kernel's own routes, as a
/// browser would, and reads the result back from the item.
#[test]
fn an_editor_lists_previews_compares_and_reverts_revisions() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();

        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let fields = conference_fields(&pool).await;
        let conference =
            host::create_conference(&pool, &items, "Revision Conf", None, fields).await;
        let first: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM item_revision WHERE item_id = $1 ORDER BY created, id LIMIT 1",
        )
        .bind(conference.id)
        .fetch_one(&pool)
        .await
        .unwrap();

        // The edit: Torino becomes Milano, with a log message.
        let (cookies, _) = app.login_as_new_member(&["editor"]).await;
        let path = format!("/item/{}/edit", conference.id);
        let form = app.get(&path, &cookies).await;
        assert_eq!(form.status, 200, "{}", form.body);
        let body = [
            form_tokens(&form.body),
            "title=Revision+Conf".to_string(),
            "status=1".to_string(),
            "field_start_date=2027-05-01".to_string(),
            "field_end_date=2027-05-03".to_string(),
            "field_city=Milano".to_string(),
            "field_country=Italy".to_string(),
            "log=Moved+to+Milano".to_string(),
        ]
        .join("&");
        let saved = app.post_form(&path, &body, &cookies).await;
        assert_saved_to_item(&pool, &saved, conference.id).await;
        let second: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM item_revision WHERE item_id = $1 ORDER BY created DESC, id DESC LIMIT 1",
        )
        .bind(conference.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_ne!(first, second, "the save wrote no revision");

        // The history: both revisions and the log message.
        let history_path = format!("/item/{}/revisions", conference.id);
        let history = app.get(&history_path, &cookies).await;
        assert_eq!(history.status, 200, "{}", history.body);
        assert!(history.body.contains("Moved to Milano"), "{}", history.body);
        assert!(
            history.body.contains(&first.to_string()),
            "{}",
            history.body
        );

        // Preview of the first revision shows its value.
        let preview = app
            .get(
                &format!("/item/{}/revisions/{first}", conference.id),
                &cookies,
            )
            .await;
        assert_eq!(preview.status, 200, "{}", preview.body);
        assert!(preview.body.contains("Torino"), "{}", preview.body);

        // Compare shows both sides of the change.
        let compare = app
            .get(
                &format!(
                    "/item/{}/revisions/compare?from={first}&to={second}",
                    conference.id
                ),
                &cookies,
            )
            .await;
        assert_eq!(compare.status, 200, "{}", compare.body);
        assert!(
            compare.body.contains("Torino") && compare.body.contains("Milano"),
            "{}",
            compare.body
        );

        // Revert to the first revision, posting what the history page's revert
        // button posts. Since Trovato 37f92eb (B83c) the page has one hidden
        // revert form, `revision_revert_form`, on the forms pipeline, and a
        // revert must carry that form's `_token` and `_form_build_id`; before it,
        // the page's token alone. So the fields come from the revert form when
        // the kernel renders one, and the page's token otherwise.
        let revert_fields = match history.body.find(r#"id="revision_revert_form""#) {
            Some(start) => form_tokens(&history.body[start..]),
            None => format!("_token={}", csrf(&history.body)),
        };
        let reverted = app
            .post_form(
                &format!("/item/{}/revert/{first}", conference.id),
                &revert_fields,
                &cookies,
            )
            .await;
        assert!(
            (300..400).contains(&reverted.status),
            "the revert was refused: {} {}",
            reverted.status,
            reverted.body
        );
        let city: Option<String> =
            sqlx::query_scalar("SELECT fields->>'field_city' FROM item WHERE id = $1")
                .bind(conference.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(city.as_deref(), Some("Torino"), "the revert did not apply");
    });
}

/// A conference carrying every field the brief's model gives one.
async fn conference_fields(pool: &sqlx::PgPool) -> serde_json::Value {
    serde_json::json!({
        "field_url": "https://example.test",
        "field_start_date": "2027-05-01",
        "field_end_date": "2027-05-03",
        "field_city": "Torino",
        "field_country": "Italy",
        "field_online": false,
        "field_cfp_url": "https://example.test/cfp",
        "field_cfp_end_date": "2027-03-01",
        "field_language": "en",
        "field_source_id": "round-trip",
        "field_editor_notes": "Ask about the CFP deadline.",
        "field_has_cfp": true,
        "field_topics": [host::topic_term(pool, "Rust").await],
        "field_speakers": ["0193a5a0-0005-7000-8000-000000000001"],
        "field_venue_photos": ["public://venue-a.jpg", "public://venue-b.jpg"],
    })
}

/// The opening tag of the input named `name` on a kernel-rendered form.
fn widget_html<'a>(html: &'a str, name: &str) -> &'a str {
    let marker = format!(r#"name="{name}""#);
    let at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no {name} input in: {html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

/// The visible text input of the reference widget whose value is `name`: it
/// shows the target's label and carries the autocomplete's endpoint.
fn autocomplete_html<'a>(html: &'a str, name: &str) -> &'a str {
    let marker = format!(r#"id="{name}_autocomplete""#);
    let at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no {name} autocomplete in: {html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    &html[start..=end]
}

/// One hidden input's value out of a kernel-rendered form.
fn hidden(html: &str, name: &str) -> String {
    let marker = format!(r#"name="{name}" value=""#);
    let start = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no {name} input in: {html}"))
        + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').unwrap();
    rest[..end].to_string()
}

/// The CSRF token out of a kernel-rendered form, which names it `_token` since
/// the kernel's one form renderer (it was `_csrf`).
fn csrf(html: &str) -> String {
    hidden(html, "_token")
}

/// A browser's save of a kernel item form lands on the item: a 303 whose
/// `Location` is the item's own address, its live alias when it has one and
/// `/item/{id}` when not (Trovato `bda41d64`, B157b). Anything else (200 with
/// the form again, a 403, a redirect elsewhere) is a refused save.
async fn assert_saved_to_item(pool: &sqlx::PgPool, saved: &host::Response, id: uuid::Uuid) {
    assert_eq!(saved.status, 303, "the save was refused: {}", saved.body);
    let aliases: Vec<String> = sqlx::query_scalar(
        "SELECT alias FROM url_alias WHERE source = $1 AND stage_id = $2 AND language = 'en'",
    )
    .bind(format!("/item/{id}"))
    .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
    .fetch_all(pool)
    .await
    .unwrap();
    if aliases.is_empty() {
        assert_eq!(
            saved.location,
            format!("/item/{id}"),
            "the save landed elsewhere"
        );
    } else {
        assert!(
            aliases.contains(&saved.location),
            "the save landed on {}, not on the item's alias {aliases:?}",
            saved.location
        );
    }
}

/// What a urlencoded save of a kernel item form must carry: the CSRF token and
/// the build id of the form it was rendered for, without which the kernel
/// answers "This form has expired" and saves nothing.
fn form_tokens(html: &str) -> String {
    format!(
        "_token={}&_form_build_id={}",
        hidden(html, "_token"),
        hidden(html, "_form_build_id")
    )
}

/// The plugin, the configuration and the importer's state table, which the seed
/// reads (created by the importer's own migration rather than by hand), with no
/// conference and no trace of an earlier import or seed.
async fn prepare_seed(pool: &sqlx::PgPool) {
    host::install_and_enable(pool, PLUGIN).await.unwrap();
    host::import_demo_config(pool).await;
    host::run_migrations(pool, "ritrovo_importer").await;
    sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = 'ritrovo_importer'")
        .execute(pool)
        .await
        .unwrap();
    clean_up_seed(pool).await;
}

/// Delete every conference, the importer's marker and the seed's variables, and
/// prove nothing is left.
async fn clean_up_seed(pool: &sqlx::PgPool) {
    for sql in [
        "DELETE FROM item WHERE type = 'conference'",
        "DELETE FROM ritrovo_state WHERE name = 'historical_import_queued'",
        "DELETE FROM site_config WHERE key LIKE 'plugin.ritrovo_access.%demo_seed%'",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
    let leftover: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM item WHERE type = 'conference') \
              + (SELECT count(*) FROM item_revision WHERE log LIKE 'Demo seed:%') \
              + (SELECT count(*) FROM ritrovo_state WHERE name = 'historical_import_queued') \
              + (SELECT count(*) FROM site_config WHERE key LIKE 'plugin.ritrovo_access.%demo_seed%')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(leftover, 0, "the test left rows behind");
}

/// `count` upcoming conferences on Incoming, a day apart.
async fn create_upcoming(
    pool: &sqlx::PgPool,
    items: &trovato_kernel::content::ItemService,
    count: u32,
) {
    for n in 0..count {
        let day = format!("2099-01-{:02}", n + 1);
        host::create_conference(
            pool,
            items,
            &format!("Upcoming {n}"),
            Some(INCOMING_STAGE),
            serde_json::json!({"field_start_date": day, "field_end_date": day}),
        )
        .await;
    }
}

/// Record that the importer has queued everything, as its `tap_install` does.
async fn import_finished(pool: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO ritrovo_state (name, value) VALUES ('historical_import_queued', '1') \
         ON CONFLICT (name) DO UPDATE SET value = '1'",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// One cron call to the plugin, as the kernel's `system` account.
async fn seed_cron(
    pool: &sqlx::PgPool,
    disp: &std::sync::Arc<trovato_kernel::tap::TapDispatcher>,
) -> serde_json::Value {
    host::json(
        &host::dispatch(
            pool,
            disp,
            PLUGIN,
            "tap_cron",
            &serde_json::json!({"timestamp": host::now()}).to_string(),
            host::background(pool).await,
            host::offline_client(),
        )
        .await,
    )
}

/// How many conferences are on a stage.
async fn on_stage(pool: &sqlx::PgPool, stage: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM item WHERE type = 'conference' AND stage_id = $1::uuid",
    )
    .bind(stage)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The demo seed runs once the import has finished, however small the feed.
///
/// It used to wait for 80 upcoming conferences, and the live feed fell to 54 in
/// November 2026: the seed never ran, and the weekly demo found nothing on
/// Curated and almost nothing Live. This drives the real `tap_cron` over eight
/// upcoming conferences and one past one, first with the import still arriving
/// (it must wait), then with the importer's completion recorded and its queue
/// empty (it must seed, splitting three to one and leaving the past one alone).
#[test]
fn the_demo_seed_waits_for_the_import_and_then_seeds_a_small_feed() {
    serial(async {
        let pool = host::fresh_pool().await;
        prepare_seed(&pool).await;

        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        create_upcoming(&pool, &items, 8).await;
        let past = serde_json::json!({
            "field_start_date": "2001-01-01",
            "field_end_date": "2001-01-02",
        });
        host::create_conference(&pool, &items, "Long Gone", Some(INCOMING_STAGE), past).await;

        let waiting = seed_cron(&pool, &disp).await;
        assert_eq!(
            waiting["status"], "waiting",
            "seeded before the import finished: {waiting}"
        );

        import_finished(&pool).await;

        let seeded = seed_cron(&pool, &disp).await;
        assert_eq!(seeded["status"], "seeded", "{seeded}");
        assert_eq!(seeded["published"], 6, "{seeded}");
        assert_eq!(seeded["curated"], 2, "{seeded}");

        assert_eq!(on_stage(&pool, CURATED_STAGE).await, 2);
        // Each move went through the item service: it wrote a revision.
        // Six were curated and then published, two curated.
        let moves: Vec<(String, i64)> = sqlx::query_as(
            "SELECT r.log, count(*) FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.type = 'conference' AND r.log LIKE 'Demo seed:%' GROUP BY 1 ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            moves,
            [
                ("Demo seed: moved to curated".to_string(), 8),
                ("Demo seed: moved to live".to_string(), 6)
            ],
            "the seed's moves wrote no revisions of their own"
        );
        assert_eq!(
            on_stage(&pool, INCOMING_STAGE).await,
            1,
            "the past conference stays on Incoming"
        );

        let again = seed_cron(&pool, &disp).await;
        assert_eq!(again["status"], "skipped", "the seed ran twice: {again}");

        clean_up_seed(&pool).await;
    });
}

/// A seed that cannot finish is finished by a later cron call, with the
/// conferences it chose at the start and no others.
///
/// First the choice cannot be stored, so nothing moves. Then one conference's
/// publish is refused by the database, after it reached Curated: the run must
/// not count as done. By the next call a sooner conference has been imported,
/// which a fresh choice would have published in its place.
#[test]
fn a_demo_seed_that_fails_part_way_is_finished_by_the_next_cron_call() {
    serial(async {
        let pool = host::fresh_pool().await;
        prepare_seed(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        create_upcoming(&pool, &items, 8).await;
        import_finished(&pool).await;
        let live = trovato_kernel::models::stage::LIVE_STAGE_ID.to_string();

        sqlx::raw_sql(
            "CREATE FUNCTION ritrovo_test_refuse() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
             CREATE TRIGGER ritrovo_test_refuse BEFORE INSERT OR UPDATE ON site_config \
             FOR EACH ROW WHEN (NEW.key LIKE '%demo_seed_plan') \
             EXECUTE FUNCTION ritrovo_test_refuse()",
        )
        .execute(&pool)
        .await
        .unwrap();
        let unstored = seed_cron(&pool, &disp).await;
        assert_eq!(unstored["status"], "retrying", "{unstored}");
        assert_eq!(on_stage(&pool, INCOMING_STAGE).await, 8);

        sqlx::raw_sql(
            "DROP TRIGGER ritrovo_test_refuse ON site_config; \
             CREATE TRIGGER ritrovo_test_refuse BEFORE UPDATE ON item \
             FOR EACH ROW WHEN (NEW.title = 'Upcoming 2' \
               AND OLD.stage_id = '0193a5a0-0000-7000-8000-000000000003') \
             EXECUTE FUNCTION ritrovo_test_refuse()",
        )
        .execute(&pool)
        .await
        .unwrap();
        let partial = seed_cron(&pool, &disp).await;
        assert_eq!(partial["status"], "retrying", "{partial}");
        assert_eq!(on_stage(&pool, &live).await, 5);
        assert_eq!(on_stage(&pool, CURATED_STAGE).await, 3);

        sqlx::raw_sql(
            "DROP TRIGGER ritrovo_test_refuse ON item; DROP FUNCTION ritrovo_test_refuse()",
        )
        .execute(&pool)
        .await
        .unwrap();
        let sooner = host::create_conference(
            &pool,
            &items,
            "Sooner",
            Some(INCOMING_STAGE),
            serde_json::json!({
                "field_start_date": "2098-01-01",
                "field_end_date": "2098-01-01",
            }),
        )
        .await;
        let finished = seed_cron(&pool, &disp).await;
        assert_eq!(finished["status"], "seeded", "{finished}");
        assert_eq!(finished["published"], 1, "{finished}");
        assert_eq!(on_stage(&pool, &live).await, 6);
        assert_eq!(on_stage(&pool, CURATED_STAGE).await, 2);
        assert_eq!(
            stage_of(&pool, sooner.id).await,
            INCOMING_STAGE,
            "the retry published a conference the seed had not chosen"
        );
        let again = seed_cron(&pool, &disp).await;
        assert_eq!(again["status"], "skipped", "{again}");

        clean_up_seed(&pool).await;
    });
}

/// The titles `/api/v1/search` answered, in order.
fn search_titles(body: &str) -> Vec<String> {
    let value = host::json(body);
    value["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no data array in {body}"))
        .iter()
        .filter_map(|r| r["title"].as_str().map(str::to_string))
        .collect()
}

/// `use stages` is held by the roles whose members edit conferences, and by no
/// other.
///
/// The kernel's one stage resolver (`crates/kernel/src/routes/helpers.rs`,
/// `read_stages`) lets a holder of `use stages` read the stage they asked for
/// with Live beneath it, whatever that stage is. So the grant is the whole of
/// the decision about who searches an editorial stage, and it belongs only on a
/// role that may edit what is on those stages: in this demo, a role holding
/// `edit conferences` (the editorial signal `ritrovo_access` reads, see the
/// editor role file). Visitors, members and viewers never hold it.
#[test]
fn use_stages_is_granted_to_the_roles_that_edit_and_to_no_other() {
    let editor = "0193a5a0-0002-7000-8000-000000000002".to_string();
    let publisher = "0193a5a0-0002-7000-8000-000000000003".to_string();
    assert_eq!(
        demo_role_ids_granting("use stages"),
        vec![editor, publisher],
        "use stages must be granted to the editor and the publisher, and to no other role"
    );
    for role in demo_role_ids_granting("use stages") {
        assert!(
            demo_role_ids_granting("edit conferences").contains(&role),
            "role {role} may search an editorial stage but may not edit what is on it"
        );
    }
}

/// D18. "Editorial queue", a `tap_menu` link with `parent("/admin/content")`
/// to the kernel's content list filtered to Incoming, is in the admin bar of an
/// editor, who may open it, and the link opens; a member, who may not, has no
/// admin bar entry for it. Ritrovo's `page.html`
/// draws `menus_by_parent["/admin/content"]` (Trovato `0c0f5a2`) in its admin
/// bar. Both accounts are deleted before the test ends.
#[test]
fn the_editorial_queue_is_in_an_editor_s_admin_bar_and_not_a_member_s() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;

        let (editor, editor_id) = app.login_as_new_member(&["editor"]).await;
        let (member, member_id) = app.login_as_new_member(&[]).await;
        let admin_bar = |html: &str| -> String {
            html.find(r#"<nav class="container admin-nav""#)
                .map(|start| {
                    let rest = &html[start..];
                    rest[..rest.find("</nav>").unwrap_or(rest.len())].replace("&#x2F;", "/")
                })
                .unwrap_or_default()
        };
        let page = app.get("/search?q=wombat", &editor).await;
        assert_eq!(page.status, 200, "{}", page.body);
        let bar = admin_bar(&page.body);
        assert!(
            bar.contains(&format!(
                r#"href="{}""#,
                stage_list(INCOMING_STAGE).replace('&', "&amp;")
            )) && bar.contains(">Editorial queue</a>"),
            "an editor's admin bar has no Editorial queue: {bar}"
        );
        let queue = app.get(&stage_list(INCOMING_STAGE), &editor).await;
        assert_eq!(queue.status, 200, "{}", queue.body);

        let page = app.get("/search?q=wombat", &member).await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(
            !admin_bar(&page.body).contains("Editorial queue")
                && !admin_bar(&page.body).contains("/admin/content?"),
            "a member's page offers the editorial queue"
        );

        let made = vec![editor_id, member_id];
        sqlx::query("DELETE FROM user_roles WHERE user_id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM users WHERE id = ANY($1)) \
                  + (SELECT count(*) FROM user_roles WHERE user_id = ANY($1))",
        )
        .bind(&made)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");
    });
}

/// POST `/admin/stage/switch` as the session in `cookies`, with that session's
/// own CSRF token (taken from the kernel's edit form at `form_path`, or from the
/// search page when the session may not open an edit form). `stage` is a stage
/// id, or `None` to go back to Live.
async fn switch_stage(
    app: &host::App,
    cookies: &str,
    token_page: &str,
    stage: Option<&str>,
) -> host::Response {
    let page = app.get(token_page, cookies).await;
    let body = match stage {
        Some(id) => format!(r#"{{"stage_id":"{id}"}}"#),
        None => r#"{"stage_id":null}"#.to_string(),
    };
    app.send(
        axum::http::Request::post("/admin/stage/switch")
            .header("content-type", "application/json")
            .header("x-csrf-token", csrf(&page.body))
            .header(axum::http::header::COOKIE, cookies)
            .body(axum::body::Body::from(body))
            .unwrap(),
    )
    .await
}

/// The titles `/api/v1/search?q=quokkafest` answers this session, sorted.
async fn quokkafest_titles(app: &host::App, cookies: &str) -> Vec<String> {
    let response = app.get("/api/v1/search?q=quokkafest", cookies).await;
    assert_eq!(response.status, 200, "{}", response.body);
    let mut titles = search_titles(&response.body);
    titles.sort();
    titles
}

/// Search is stage-aware: everyone searches Live, and an editor searches the
/// editorial stage they are on as well (D14).
///
/// One conference on each of the three stages, all three titled with the same
/// unusual word, then the kernel's own search route asked for it:
///
/// - **anonymous**, **a member** with no named role and **a viewer**: the Live
///   one only, and a member's or a viewer's attempt to switch stage is refused
///   for want of `use stages`, not for its token;
/// - **an editor** (the demo's real `editor` role): the Live one until they
///   switch; on Incoming, the Incoming one and the Live one and never the
///   Curated one; on Curated, which the editor role may edit (the edit form of
///   the Curated conference opens for them), the Curated one and the Live one;
///   back on Live, the Live one only. The JSON search and the search page agree;
/// - **a publisher** on Incoming: the Incoming one and the Live one;
/// - **an administrator switched to Incoming**: the Incoming one and the Live
///   one, never the Curated one, as before.
///
/// The stage is per session: the anonymous answer is Live throughout. The
/// browser's search is the Pagefind index, which the kernel builds from Live
/// items only (`crates/kernel/src/cron/pagefind.rs`), so it has no editor view;
/// `scripts/verify-demo.sh` holds the demo's index to the Live count.
///
/// Everything the test writes, the three conferences and every account it
/// signs in, is deleted before it ends, and a leftover count proves it.
#[test]
fn search_returns_live_to_visitors_and_members_and_an_editor_s_stage_to_an_editor_on_it() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;

        let users_before: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM users")
            .fetch_all(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let mut fields = conference_fields(&pool).await;
        let mut ids = Vec::new();
        for (title, stage, source) in [
            ("Quokkafest Live", None, "stage-search-live"),
            (
                "Quokkafest Incoming",
                Some(INCOMING_STAGE),
                "stage-search-incoming",
            ),
            (
                "Quokkafest Curated",
                Some(CURATED_STAGE),
                "stage-search-curated",
            ),
        ] {
            fields["field_source_id"] = serde_json::json!(source);
            let item = host::create_conference(&pool, &items, title, stage, fields.clone()).await;
            ids.push(item.id);
        }
        let (live_id, curated_id) = (ids[0], ids[2]);
        // A session's CSRF token, from the kernel's own edit form for the Live
        // conference, which an editor, a publisher and an administrator may open.
        let edit_path = format!("/item/{live_id}/edit");
        // The fixture really is on three stages, and the tsvector trigger has
        // indexed all three: what search leaves out, it leaves out by stage.
        let indexed: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT stage_id) FROM item \
              WHERE title LIKE 'Quokkafest %' \
                AND search_vector @@ to_tsquery('english', 'quokkafest')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            indexed, 3,
            "the three fixtures are not indexed on three stages"
        );
        let live_only = vec!["Quokkafest Live".to_string()];
        let incoming_and_live = vec![
            "Quokkafest Incoming".to_string(),
            "Quokkafest Live".to_string(),
        ];
        let curated_and_live = vec![
            "Quokkafest Curated".to_string(),
            "Quokkafest Live".to_string(),
        ];

        // Anonymous: Live.
        assert_eq!(quokkafest_titles(app, "").await, live_only);

        // A member and a viewer: Live, and their switch is refused.
        let (member, _) = app.login_as_new_member(&[]).await;
        let (viewer, _) = app.login_as_new_member(&["viewer"]).await;
        for (who, cookies) in [("a member", &member), ("a viewer", &viewer)] {
            assert_eq!(quokkafest_titles(app, cookies).await, live_only, "{who}");
            let switch =
                switch_stage(app, cookies, "/search?q=quokkafest", Some(INCOMING_STAGE)).await;
            assert_eq!(
                switch.status, 403,
                "{who}'s stage switch was not refused: {}",
                switch.body
            );
            assert!(
                !switch.body.contains("CSRF"),
                "{who}'s switch failed on its token, which proves nothing: {}",
                switch.body
            );
            assert_eq!(
                quokkafest_titles(app, cookies).await,
                live_only,
                "{who} reached an editorial stage"
            );
        }

        // An editor: Live until they switch.
        let (editor, _) = app.login_as_new_member(&["editor"]).await;
        assert_eq!(quokkafest_titles(app, &editor).await, live_only);

        // On Incoming: Incoming and Live, never Curated.
        let switch = switch_stage(app, &editor, &edit_path, Some(INCOMING_STAGE)).await;
        assert_eq!(
            switch.status, 200,
            "an editor may not switch to Incoming: {}",
            switch.body
        );
        assert_eq!(quokkafest_titles(app, &editor).await, incoming_and_live);
        let page = app.get("/search?q=quokkafest", &editor).await;
        assert_eq!(page.status, 200, "{}", page.body);
        assert!(
            page.body.contains("Quokkafest Incoming")
                && page.body.contains("Quokkafest Live")
                && !page.body.contains("Quokkafest Curated"),
            "the search page does not show an editor on Incoming the Incoming and Live \
             conferences and only those"
        );

        // On Curated, which the editor role may edit: Curated and Live.
        let curated_edit = app.get(&format!("/item/{curated_id}/edit"), &editor).await;
        assert_eq!(
            curated_edit.status, 200,
            "the editor role may not edit the Curated conference, so it must not search Curated"
        );
        let switch = switch_stage(app, &editor, &edit_path, Some(CURATED_STAGE)).await;
        assert_eq!(switch.status, 200, "{}", switch.body);
        assert_eq!(quokkafest_titles(app, &editor).await, curated_and_live);

        // Back on Live: Live only.
        let switch = switch_stage(app, &editor, &edit_path, None).await;
        assert_eq!(switch.status, 200, "{}", switch.body);
        assert_eq!(quokkafest_titles(app, &editor).await, live_only);

        // A publisher on Incoming: Incoming and Live.
        let (publisher, _) = app.login_as_new_member(&["publisher"]).await;
        let switch = switch_stage(app, &publisher, &edit_path, Some(INCOMING_STAGE)).await;
        assert_eq!(switch.status, 200, "{}", switch.body);
        assert_eq!(quokkafest_titles(app, &publisher).await, incoming_and_live);

        // An administrator on Incoming sees Incoming and Live, never Curated.
        let admin = app.login_as_new_admin().await;
        let switch = switch_stage(app, &admin, &edit_path, Some(INCOMING_STAGE)).await;
        assert_eq!(switch.status, 200, "{}", switch.body);
        assert_eq!(quokkafest_titles(app, &admin).await, incoming_and_live);

        // And the anonymous answer did not change while others looked at an
        // editorial stage: the stage is per session, never shared.
        assert_eq!(quokkafest_titles(app, "").await, live_only);

        // Clean up: the three conferences and every account signed in above.
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&pool)
            .await
            .unwrap();
        let made: Vec<uuid::Uuid> =
            sqlx::query_scalar("SELECT id FROM users WHERE NOT (id = ANY($1))")
                .bind(&users_before)
                .fetch_all(&pool)
                .await
                .unwrap();
        sqlx::query("DELETE FROM user_roles WHERE user_id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE id = ANY($1)) \
                  + (SELECT count(*) FROM item_revision WHERE item_id = ANY($1)) \
                  + (SELECT count(*) FROM users WHERE NOT (id = ANY($2))) \
                  + (SELECT count(*) FROM user_roles WHERE user_id = ANY($3))",
        )
        .bind(&ids)
        .bind(&users_before)
        .bind(&made)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");
    });
}

/// What a page shows after each kind of write, read through the kernel's own
/// item route, which reads through `ItemService`'s in-process cache.
///
/// - **A kernel edit** (the edit form, as an editor) is on the page at once:
///   `ItemService::update` invalidates its own entry.
/// - **A stage move** on the kernel's content list, which is where a conference
///   leaves Live and comes back to it, is on the page at once too. The page is
///   read every 50 ms and has to change inside the kernel's own settle bound,
///   `cache::generation::SETTLE` (one second), against a default item cache
///   lifetime of 300 seconds that no setting here shortens. A plugin's raw SQL
///   write has the same bound, held by `ritrovo_importer`'s
///   `an_import_update_is_on_the_page_at_once`.
/// - **A write from outside the kernel and every plugin** (`psql`, here
///   `sqlx`) still waits for the cache: nothing bumps a generation for it
///   (`trovato cache clear --kind items` is the operator's way to clear it). It
///   is the control, made immediately before the move, so the test
///   knows the entry the move is measured against really is cached;
///   when the move has gone through, the page carries the control's
///   title too, so it was the whole cached entry that was cleared.
/// - **An editor's view of a Curated conference never reaches an anonymous
///   visitor.** The cache holds Items, not pages, and the access check runs on
///   every request after the cache is read, so an editor loading the Curated
///   item (and so caching it) changes nothing for the next anonymous request.
///   There is no page cache for it to leak through: the kernel caches no
///   rendered HTML (docs/CACHING.md).
///
/// Every account the test signs in and both conferences are deleted before it
/// ends, and a leftover count proves it.
#[test]
fn a_kernel_edit_and_a_stage_move_show_at_once_and_no_view_leaks() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;
        let users_before: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM users")
            .fetch_all(&pool)
            .await
            .unwrap();

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        let mut fields = conference_fields(&pool).await;
        fields["field_source_id"] = serde_json::json!("cache-live");
        let live =
            host::create_conference(&pool, &items, "Wombatcon Original", None, fields.clone())
                .await;
        fields["field_source_id"] = serde_json::json!("cache-curated");
        let curated = host::create_conference(
            &pool,
            &items,
            "Wombatcon Curated Secret",
            Some(CURATED_STAGE),
            fields.clone(),
        )
        .await;
        let page = format!("/item/{}", live.id);

        // Warm the cache.
        let first = app.get(&page, "").await;
        assert_eq!(first.status, 200, "{}", first.body);
        assert!(first.body.contains("Wombatcon Original"));

        // A kernel edit: through the edit form, as an editor.
        let (editor, _) = app.login_as_new_member(&["editor"]).await;
        let edit = format!("/item/{}/edit", live.id);
        let form = app.get(&edit, &editor).await;
        assert_eq!(form.status, 200, "{}", form.body);
        let body = [
            form_tokens(&form.body),
            "title=Wombatcon+Edited".to_string(),
            "status=1".to_string(),
            "field_start_date=2027-05-01".to_string(),
            // Required on the type, and the kernel's form pipeline validates it
            // now (it used to save whatever arrived).
            "field_end_date=2027-05-03".to_string(),
            "field_source_id=cache-live".to_string(),
        ]
        .join("&");
        let saved = app.post_form(&edit, &body, &editor).await;
        assert_saved_to_item(&pool, &saved, live.id).await;
        // The edit also bumps the item cache's generation, and the watcher
        // clears the whole kind up to 250 ms later. Let that land before the
        // read below warms the entry the move is measured against.
        host::settle_cache_generations().await;
        let after_edit = app.get(&page, "").await;
        assert!(
            after_edit.body.contains("Wombatcon Edited")
                && !after_edit.body.contains("Wombatcon Original"),
            "a kernel edit did not reach the page at once"
        );

        // The publisher who will move the conference, signed in first so
        // nothing between the control below and that move touches the item.
        let (publisher, _) = app.login_as_new_member(&["publisher"]).await;

        // A write outside the kernel and every plugin: no generation is
        // bumped, so the cached entry is still served. This is the control,
        // made immediately before the move: the entry that move is
        // measured against is cached, and holds the old title.
        sqlx::query("UPDATE item SET title = 'Wombatcon Psql' WHERE id = $1")
            .bind(live.id)
            .execute(&pool)
            .await
            .unwrap();
        let after_psql = app.get(&page, "").await;
        assert!(
            after_psql.status == 200
                && after_psql.body.contains("Wombatcon Edited")
                && !after_psql.body.contains("Wombatcon Psql"),
            "a write from outside the kernel reached the page without any \
             invalidation, so the cache this test measures is not in play"
        );

        // The stage move: the publisher unpublishes the
        // conference to Curated on the kernel's content list.
        let live_stage = trovato_kernel::models::stage::LIVE_STAGE_ID.to_string();
        let all = "/admin/content?type=conference";
        let moved = move_on_content_list(app, &publisher, all, CURATED_STAGE, live.id).await;
        assert_eq!(
            stage_of(&pool, live.id).await,
            CURATED_STAGE,
            "the content list did not move the conference: {moved}"
        );
        // What an anonymous visitor gets for a conference that is not on Live
        // is a 404; any other answer (a 500 included) is not the refusal.
        let elapsed = until_page(app, &page, |r| {
            r.status == 404 && !r.body.contains("Wombatcon Psql")
        })
        .await
        .unwrap_or_else(|| {
            panic!(
                "a stage move that took a conference off Live was not on \
                 the page within the kernel's settle bound: an anonymous visitor \
                 still reads it from the item cache"
            )
        });
        eprintln!("unpublished, off the anonymous page after {elapsed:?}");

        // And back: the publisher publishes it again, and the anonymous page
        // has it as soon, with the title the uncached write above gave it:
        // the move cleared the cached entry, not only the stage.
        let moved = move_on_content_list(app, &publisher, all, &live_stage, live.id).await;
        assert_eq!(
            stage_of(&pool, live.id).await,
            live_stage,
            "the content list did not move the conference back: {moved}"
        );
        let elapsed = until_page(app, &page, |r| {
            r.status == 200
                && r.body.contains("Wombatcon Psql")
                && !r.body.contains("Wombatcon Edited")
        })
        .await
        .unwrap_or_else(|| {
            panic!(
                "a stage move that published a conference was not on the \
                 page within the kernel's settle bound"
            )
        });
        eprintln!("published, on the anonymous page after {elapsed:?}");

        // The editor reads the Curated conference, which caches it...
        let curated_page = format!("/item/{}", curated.id);
        let as_editor = app.get(&curated_page, &editor).await;
        assert_eq!(as_editor.status, 200, "{}", as_editor.body);
        assert!(as_editor.body.contains("Wombatcon Curated Secret"));
        // ...and an anonymous visitor straight after is refused it.
        let as_anonymous = app.get(&curated_page, "").await;
        assert_eq!(as_anonymous.status, 404, "{}", as_anonymous.body);
        assert!(
            !as_anonymous.body.contains("Wombatcon Curated Secret"),
            "an editor's view of a Curated conference reached an anonymous visitor"
        );

        // Clean up: both conferences and every account signed in above.
        let ids = vec![live.id, curated.id];
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&pool)
            .await
            .unwrap();
        let made: Vec<uuid::Uuid> =
            sqlx::query_scalar("SELECT id FROM users WHERE NOT (id = ANY($1))")
                .bind(&users_before)
                .fetch_all(&pool)
                .await
                .unwrap();
        sqlx::query("DELETE FROM user_roles WHERE user_id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE id = ANY($1)) \
                  + (SELECT count(*) FROM item_revision WHERE item_id = ANY($1)) \
                  + (SELECT count(*) FROM users WHERE NOT (id = ANY($2))) \
                  + (SELECT count(*) FROM user_roles WHERE user_id = ANY($3))",
        )
        .bind(&ids)
        .bind(&users_before)
        .bind(&made)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");
    });
}

/// Read `page` anonymously every 50 ms until `done` holds, for no longer than
/// the kernel's own bound on a cache generation reaching every server
/// (`trovato_kernel::cache::generation::SETTLE`, four 250 ms polls). How long
/// it took, or `None` if it never did.
async fn until_page(
    app: &host::App,
    page: &str,
    done: impl Fn(&host::Response) -> bool,
) -> Option<std::time::Duration> {
    until_within(
        trovato_kernel::cache::generation::SETTLE,
        || app.get(page, ""),
        done,
    )
    .await
}

/// Ask `probe` every 50 ms until an answer satisfies `done`, and say how long
/// that took: `Some` only when that answer had arrived within `bound`. An answer
/// that satisfies `done` but arrives late, because the request itself was slow,
/// is not inside the bound and counts as `None`.
async fn until_within<R, Fut>(
    bound: std::time::Duration,
    mut probe: impl FnMut() -> Fut,
    done: impl Fn(&R) -> bool,
) -> Option<std::time::Duration>
where
    Fut: std::future::Future<Output = R>,
{
    let start = std::time::Instant::now();
    loop {
        let answer = probe().await;
        let elapsed = start.elapsed();
        if elapsed > bound {
            return None;
        }
        if done(&answer) {
            return Some(elapsed);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// `until_within` times an answer when it arrives, not when it was asked
/// for: a right answer that comes back after the bound is a miss.
#[test]
fn an_answer_that_arrives_after_the_bound_does_not_count() {
    serial(async {
        let bound = std::time::Duration::from_millis(100);
        let late = until_within(
            bound,
            || async {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                true
            },
            |done: &bool| *done,
        )
        .await;
        assert_eq!(late, None, "a late answer was counted inside the bound");

        let prompt = until_within(bound, || async { true }, |done: &bool| *done).await;
        assert!(
            prompt.is_some_and(|elapsed| elapsed <= bound),
            "a prompt answer was not counted: {prompt:?}"
        );

        let mut asked = 0;
        let never = until_within(
            bound,
            || {
                asked += 1;
                async { false }
            },
            |done: &bool| *done,
        )
        .await;
        assert_eq!(never, None);
        assert!(asked > 1, "a wrong answer was not asked again");
    });
}

// ===========================================================================
// The AI surfaces a visitor and a member can reach (A9b, 31.1, 31.3, 31.4, 31.9)
// ===========================================================================
//
// The kernel's own chat, search and admin routes, served by the kernel's
// router over `demo/config`. Ritrovo's providers are pointed at the kernel's
// scripted provider (`tests/host/ai.rs`), so no model is called and every
// request that would have reached one is counted.

use trovato_kernel::services::ai_tools::scripted_provider::{self, Recorder, Scripted};

/// The app, `demo/config` imported, and Ritrovo's providers pointed at a fresh
/// scripted provider.
async fn ai_app() -> (&'static host::App, sqlx::PgPool, Recorder) {
    let (app, pool) = ai_app_before_providers().await;
    let (url, recorder) = scripted_provider::start().await;
    ai::point_providers_at(&pool, &url).await;
    (app, pool, recorder)
}

/// [`ai_app`] up to the point where it rewrites Ritrovo's provider settings, for
/// a test that has to read them as `demo/config` left them first.
async fn ai_app_before_providers() -> (&'static host::App, sqlx::PgPool) {
    let pool = host::fresh_pool().await;
    host::prepare_app_database(&pool, &[PLUGIN]).await;
    host::import_demo_config(&pool).await;
    let app = host::app().await;
    host::clear_rate_limits().await;
    // The search settings are read through the kernel's cache for five
    // minutes, and an import does not drop the cached copy
    // (`crates/kernel/src/search/settings.rs`). Drop it, as saving the settings
    // screen does, so the stages are the ones `demo/config` just imported and
    // not whatever an earlier run left in Redis.
    app.state
        .cache()
        .invalidate(trovato_kernel::search::settings::SETTINGS_CACHE_KEY)
        .await;
    (app, pool)
}

/// The session's CSRF token from a kernel page: the `csrf-token` meta tag the
/// base template renders, or a form's `_token`.
fn session_token(html: &str) -> String {
    for marker in [r#"name="csrf-token" content=""#, r#"name="_token" value=""#] {
        if let Some(start) = html.find(marker) {
            let rest = &html[start + marker.len()..];
            return rest[..rest.find('"').unwrap()].to_string();
        }
    }
    panic!("no CSRF token in: {html}")
}

/// POST a JSON body with the session's CSRF header, as the kernel's own
/// scripts do.
async fn post_json(
    app: &host::App,
    path: &str,
    body: serde_json::Value,
    cookies: &str,
    token: &str,
) -> host::Response {
    let mut request = axum::http::Request::post(path)
        .header("content-type", "application/json")
        .header("x-csrf-token", token);
    if !cookies.is_empty() {
        request = request.header(axum::http::header::COOKIE, cookies);
    }
    app.send(
        request
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

/// An anonymous session and its token, from the login form.
async fn anonymous_session(app: &host::App) -> (String, String) {
    let login = app.get("/user/login", "").await;
    assert_eq!(login.status, 200, "{}", login.body);
    (login.cookies.clone(), session_token(&login.body))
}

/// A member's session and token.
async fn member_session(app: &host::App) -> (String, String) {
    let (cookies, _) = app.login_as_new_member(&[]).await;
    let page = app.get("/user/profile", &cookies).await;
    assert_eq!(page.status, 200, "{}", page.body);
    (cookies.clone(), session_token(&page.body))
}

const SEARCH_AI: [&str; 3] = [
    "/api/v1/search/expand",
    "/api/v1/search/summarize",
    "/api/v1/search/followup",
];

/// The body each AI search endpoint takes. Since Trovato `797ae210` the
/// summary and the follow-up name the search results by URL and the kernel
/// reads them itself, with the caller's access; free text such as the old
/// `context` is refused with a 400 (`crates/kernel/src/routes/api_search.rs`,
/// `SummarizeRequest` and `FollowupRequest`). `result` is one result's URL.
fn search_ai_body(path: &str, result: &str) -> serde_json::Value {
    let query = "rust conferences in europe";
    let results = serde_json::json!([{ "url": result }]);
    match path {
        "/api/v1/search/expand" => serde_json::json!({ "query": query }),
        "/api/v1/search/summarize" => serde_json::json!({ "query": query, "results": results }),
        "/api/v1/search/followup" => serde_json::json!({
            "messages": [{"role": "user", "content": query}],
            "results": results,
        }),
        other => panic!("no AI search endpoint {other}"),
    }
}

/// Who holds which AI permission, as `demo/config` grants them: every signed-in
/// member `use ai` and `use ai chat`, the editorial roles `view ai usage` as
/// well, a visitor none of them. `configure ai` is the administrator's alone,
/// which the administrator flag carries.
#[test]
fn the_roles_grant_ai_to_members_usage_to_editors_and_nothing_to_visitors() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::import_demo_config(&pool).await;
        host::create_demo_users(&pool).await;
        for (name, usage) in [
            ("viewer_carol", false),
            ("editor_alice", true),
            ("publisher_bob", true),
        ] {
            let user = host::visitor_named(&pool, name).await;
            assert!(user.has_permission("use ai"), "{name}");
            assert!(user.has_permission("use ai chat"), "{name}");
            assert_eq!(user.has_permission("view ai usage"), usage, "{name}");
            assert!(!user.has_permission("configure ai"), "{name}");
        }
        let anonymous: Vec<String> = sqlx::query_scalar(
            "SELECT rp.permission FROM role_permissions rp JOIN roles r ON r.id = rp.role_id \
             WHERE r.machine_name = 'anonymous'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(
            !anonymous.iter().any(|p| p.contains("ai")),
            "the anonymous role holds an AI permission: {anonymous:?}"
        );
    });
}

/// A visitor without `use ai` gets the kernel's clean refusal from chat (401,
/// JSON, sign in) and from the three AI search endpoints (404: Ritrovo keeps
/// those stages off, because the kernel checks no permission and no budget on
/// them). No provider is asked. A member is refused by search AI the same way.
#[test]
fn chat_and_search_ai_refuse_a_visitor_without_use_ai_and_ask_no_provider() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        let [live, _, _] = wombat_conferences(&pool).await;
        let result = format!("/item/{}", live.id);
        recorder.push(Scripted::ok(ai::anthropic_reply("never", 1, 1)));

        let (anon, anon_token) = anonymous_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "What Rust conferences are in Europe?"}),
            &anon,
            &anon_token,
        )
        .await;
        assert_eq!(chat.status, 401, "{}", chat.body);
        assert!(chat.content_type.contains("json"), "{}", chat.content_type);

        let (member, member_token) = member_session(app).await;
        for (cookies, token) in [(&anon, &anon_token), (&member, &member_token)] {
            for path in SEARCH_AI {
                let refused =
                    post_json(app, path, search_ai_body(path, &result), cookies, token).await;
                assert_eq!(refused.status, 404, "{path}: {}", refused.body);
                assert!(
                    refused.body.contains("switched off"),
                    "{path}: {}",
                    refused.body
                );
            }
        }
        assert_eq!(recorder.request_count(), 0, "a provider was asked");
    });
}

/// With no key set, which is CI and any install that has not configured one,
/// every AI surface Ritrovo exposes answers without a 500 and without a word of
/// the provider's error, and the pages around them still render.
#[test]
fn with_no_key_every_ai_surface_answers_without_a_500_or_provider_text() {
    serial(async {
        ai::unset_keys();
        let (app, pool, recorder) = ai_app().await;
        let [live, _, _] = wombat_conferences(&pool).await;
        let result = format!("/item/{}", live.id);
        for _ in 0..4 {
            recorder.push(Scripted {
                status: 401,
                body: ai::anthropic_no_key(),
                delay: std::time::Duration::ZERO,
            });
        }
        let provider_text = ["authentication_error", "x-api-key"];

        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "What Rust conferences are in Europe?"}),
            &member,
            &token,
        )
        .await;
        assert_ne!(chat.status, 500, "{}", chat.body);
        assert_ne!(
            chat.status, 200,
            "chat claimed success with no key: {}",
            chat.body
        );
        for path in SEARCH_AI {
            let answer = post_json(app, path, search_ai_body(path, &result), &member, &token).await;
            assert_ne!(answer.status, 500, "{path}: {}", answer.body);
            for text in provider_text {
                assert!(!answer.body.contains(text), "{path}: {}", answer.body);
            }
        }
        for text in provider_text {
            assert!(!chat.body.contains(text), "chat: {}", chat.body);
        }

        let search = app.get("/search?q=rust", &member).await;
        assert_eq!(search.status, 200, "{}", search.body);
        // One engine per viewer since Trovato `5a2bcd0f` (B284b): a member
        // holds grants the anonymous role lacks (`use ai`), so the page is the
        // server's results and loads no Pagefind.
        assert!(
            search.body.contains("id=\"search-fallback\""),
            "{}",
            search.body
        );
        assert!(!search.body.contains("scolta-search"), "{}", search.body);

        let admin = app.login_as_new_admin().await;
        let providers = app.get("/admin/system/ai-providers", &admin).await;
        assert_eq!(providers.status, 200, "{}", providers.body);
        for env in [ai::ANTHROPIC_KEY_ENV, ai::OPENAI_KEY_ENV] {
            assert!(
                providers.body.contains(&format!("{env} (not set)")),
                "{env} is not shown as not set: {}",
                providers.body
            );
        }
        let budgets = app.get("/admin/system/ai-budgets", &admin).await;
        assert_eq!(budgets.status, 200, "{}", budgets.body);
    });
}

/// With a known fake key set, the value is in no page, no API answer, no
/// exported configuration, no stored row and no log line. The provider screen
/// shows the variable's name and "set".
///
/// The provider here answers as Anthropic does, without echoing the key. One
/// kernel path logs a provider's error body unredacted; what happens when a
/// provider does echo it is pinned by
/// `a_provider_error_that_echoes_the_key_reaches_the_log_through_the_chat_path`.
#[test]
fn the_key_value_appears_in_no_page_answer_export_stored_row_or_log_line() {
    serial(async {
        let log_before = ai::captured_log().len();
        let (app, pool, recorder) = ai_app().await;
        for _ in 0..4 {
            recorder.push(Scripted {
                status: 401,
                body: ai::anthropic_no_key(),
                delay: std::time::Duration::ZERO,
            });
        }
        ai::set_fake_keys();

        let mut seen = Vec::new();
        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "What Rust conferences are in Europe?"}),
            &member,
            &token,
        )
        .await;
        seen.push(format!("chat: {}", chat.body));

        let admin = app.login_as_new_admin().await;
        for path in ["/admin/system/ai-providers", "/admin/system/ai-budgets"] {
            let page = app.get(path, &admin).await;
            assert_eq!(page.status, 200, "{path}: {}", page.body);
            seen.push(format!("{path}: {}", page.body));
        }
        let providers = &seen[1];
        for env in [ai::ANTHROPIC_KEY_ENV, ai::OPENAI_KEY_ENV] {
            assert!(
                providers.contains(&format!("{env} (set)")),
                "{env} is not shown as set: {providers}"
            );
        }
        let test = app
            .post_form(
                &format!("/admin/system/ai-providers/{}/test", ai::ANTHROPIC_PROVIDER),
                &format!("_token={}", session_token(providers)),
                &admin,
            )
            .await;
        seen.push(format!("connection test: {}", test.body));

        let export = std::env::temp_dir().join(format!("ritrovo-ai-export-{}", host::now()));
        let storage = trovato_kernel::config_storage::DirectConfigStorage::new(pool.clone());
        trovato_kernel::config_storage::yaml::export_config(&storage, &pool, &export, true)
            .await
            .unwrap();
        let mut exported = String::new();
        for entry in std::fs::read_dir(&export).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                exported.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
        let _ = std::fs::remove_dir_all(&export);
        assert!(
            exported.contains(ai::ANTHROPIC_KEY_ENV),
            "the export does not carry the provider's key variable name"
        );
        seen.push(format!("export: {exported}"));
        ai::unset_keys();

        seen.push(format!("stored: {}", ai::stored_ai_text(&pool).await));
        seen.push(format!("log: {}", &ai::captured_log()[log_before..]));
        for text in &seen {
            for key in [ai::FAKE_ANTHROPIC_KEY, ai::FAKE_OPENAI_KEY] {
                assert!(
                    !text.contains(key),
                    "the key value is in {}",
                    text.split(':').next().unwrap_or("?")
                );
            }
        }
    });
}

/// The authenticated role, as `demo/config` identifies it. Every signed-in
/// member holds `use ai` and `use ai chat` through it.
const AUTHENTICATED_ROLE: &str = "00000000-0000-0000-0000-000000000002";

/// Take `permission` from the authenticated role, or give it back: the only
/// way to have a signed-in member without it. A member's permissions are
/// cached by user, so this must happen before that member signs in.
async fn set_authenticated_permission(pool: &sqlx::PgPool, permission: &str, granted: bool) {
    let role = uuid::Uuid::parse_str(AUTHENTICATED_ROLE).unwrap();
    let sql = if granted {
        "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM role_permissions WHERE role_id = $1 AND permission = $2"
    };
    sqlx::query(sql)
        .bind(role)
        .bind(permission)
        .execute(pool)
        .await
        .unwrap();
}

/// A signed-in member who lacks `use ai chat`, or `use ai`, is refused by chat
/// with a 403 before any provider is asked. The sign-in check alone is not
/// what keeps chat to the members Ritrovo grants it.
#[test]
fn chat_refuses_a_member_without_use_ai_or_use_ai_chat_and_asks_no_provider() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        recorder.push(Scripted::ok(ai::anthropic_reply("never", 1, 1)));
        for missing in ["use ai chat", "use ai"] {
            set_authenticated_permission(&pool, missing, false).await;
            let (member, token) = member_session(app).await;
            let chat = post_json(
                app,
                "/api/v1/chat",
                serde_json::json!({"message": "What Rust conferences are in Europe?"}),
                &member,
                &token,
            )
            .await;
            set_authenticated_permission(&pool, missing, true).await;
            assert_eq!(chat.status, 403, "without {missing}: {}", chat.body);
            assert_eq!(
                recorder.request_count(),
                0,
                "without {missing}, a provider was asked"
            );
        }
    });
}

/// With no key set, the kernel still sends a member's chat message to the
/// provider, without credentials, and the provider refuses it. The text leaves
/// the site even though nothing is spent. Pins `FRICTION.md`,
/// `G-AI-REQUESTS-SENT-WITHOUT-A-KEY`: when the kernel stops sending a request
/// it has no key for, this fails, and the entry and `docs/AI.md` change with it.
#[test]
fn with_no_key_the_kernel_still_sends_a_member_s_message_to_the_provider() {
    serial(async {
        ai::unset_keys();
        let (app, _pool, recorder) = ai_app().await;
        recorder.push(Scripted {
            status: 401,
            body: ai::anthropic_no_key(),
            delay: std::time::Duration::ZERO,
        });
        let probe = "no-key probe 4c1d9e";
        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": format!("{probe}: which Rust conferences are in Europe?")}),
            &member,
            &token,
        )
        .await;
        assert_eq!(chat.status, 503, "{}", chat.body);
        let sent = recorder.requests();
        assert_eq!(sent.len(), 1, "requests sent with no key: {sent:?}");
        assert!(
            sent[0].to_string().contains(probe),
            "the member's message did not reach the provider: {}",
            sent[0]
        );
    });
}

/// Every link to a conference or a speaker that a front end page builds goes to
/// the page in the visitor's language: on `/it/...`, an `/it/` address.
///
/// Three kinds of link, each from its own template, on real pages:
/// - the front page's conference cards, the `front_upcoming` tile, a kernel
///   `gather_query` tile whose rows carry the kernel's address in the page's
///   language (`row.url`). The tile is shown only on the front page; here its
///   path rule names the conference's page for the length of the test, and the
///   imported rule is put back after;
/// - a conference's speakers, `referenced_items`, and a speaker's conferences,
///   `reverse_references`, which carry no url (G-ITEM-REFERENCES-CARRY-NO-URL),
///   so the templates add the page's language prefix themselves;
/// - the listing cards, `conf-card.html`, on the upcoming-conferences gather.
///
/// In English the same links have no prefix.
#[test]
fn every_conference_and_speaker_link_keeps_the_visitor_s_language() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        // The app is built once per suite, and reads the site's languages when
        // it is built; Italian arrives with the import.
        app.state.reload_languages().await.unwrap();
        // A gather in Italian reads translations from `item_translation`, the
        // table of the kernel's `trovato_content_translation` plugin, which the
        // demo enables and this suite does not load. Its columns, as the
        // ritrovo_translate suite creates them from that plugin's migration;
        // dropped again at the end when this test made it.
        let made_translation_table =
            sqlx::query_scalar::<_, Option<String>>("SELECT to_regclass('item_translation')::text")
                .fetch_one(&pool)
                .await
                .unwrap()
                .is_none();
        if made_translation_table {
            sqlx::query(
                "CREATE TABLE item_translation ( \
                    item_id UUID NOT NULL, \
                    language VARCHAR(12) NOT NULL, \
                    title TEXT NOT NULL DEFAULT '', \
                    fields JSONB NOT NULL DEFAULT '{}', \
                    created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint, \
                    changed BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint, \
                    PRIMARY KEY (item_id, language))",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);

        let author = host::any_user(&pool).await;
        let speaker = items
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: "speaker".to_string(),
                    title: "Ada Link Probe".to_string(),
                    author_id: author,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({})),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &host::background(&pool).await,
            )
            .await
            .unwrap();
        // Today, and a title that sorts first, so the conference is among the
        // tile's six whatever else the database holds.
        let today: String = sqlx::query_scalar("SELECT to_char(current_date, 'YYYY-MM-DD')")
            .fetch_one(&pool)
            .await
            .unwrap();
        let conference = host::create_conference(
            &pool,
            &items,
            "AAA Link Probe Conf",
            None,
            serde_json::json!({
                "field_start_date": today,
                "field_speakers": [speaker.id.to_string()],
            }),
        )
        .await;
        let (conf, spk) = (conference.id, speaker.id);

        sqlx::query(
            "UPDATE tile SET visibility = jsonb_build_object('paths', jsonb_build_array($1::text)) \
              WHERE machine_name = 'front_upcoming'",
        )
        .bind(format!("/item/{conf}"))
        .execute(&pool)
        .await
        .unwrap();

        // The address the kernel gives each: pathauto writes an alias on save.
        let alias_of = |id: uuid::Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT alias FROM url_alias WHERE source = $1 \
                      ORDER BY (language = 'en') DESC, created DESC LIMIT 1",
                )
                .bind(format!("/item/{id}"))
                .fetch_optional(&pool)
                .await
                .unwrap()
                .unwrap_or_else(|| format!("/item/{id}"))
            }
        };
        let conf_url = alias_of(conf).await;

        // Tera writes `/` in an attribute as `&#x2F;`, which a browser reads as `/`.
        let card = |html: &str| -> Option<String> {
            let marker = r#"class="front-card__title"><a href=""#;
            let mut rest = html;
            while let Some(at) = rest.find(marker) {
                rest = &rest[at + marker.len()..];
                let href = rest[..rest.find('"')?].replace("&#x2F;", "/");
                if href.ends_with(&conf_url) {
                    return Some(href);
                }
            }
            None
        };

        let page = |path: String| async move {
            let mut response = app.get(&path, "").await;
            response.body = response.body.replace("&#x2F;", "/");
            response
        };
        let italian = page(format!("/it/item/{conf}")).await;
        let english = page(format!("/item/{conf}")).await;
        let italian_speaker = page(format!("/it/item/{spk}")).await;
        let italian_listing = page("/it/gather/ritrovo.upcoming_conferences".to_string()).await;
        let english_listing = page("/gather/ritrovo.upcoming_conferences".to_string()).await;

        // Put the imported tile back, and remove what this test made, before
        // asserting anything.
        host::import_demo_config(&pool).await;
        for id in [conf, spk] {
            sqlx::query("DELETE FROM url_alias WHERE source = $1")
                .bind(format!("/item/{id}"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        if made_translation_table {
            sqlx::query("DROP TABLE item_translation")
                .execute(&pool)
                .await
                .unwrap();
        }
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE id = ANY($1)) \
                  + (SELECT COUNT(*) FROM url_alias WHERE source = ANY($3)) \
                  + (SELECT COUNT(*) FROM tile WHERE machine_name = 'front_upcoming' \
                       AND visibility::text LIKE '%' || $2 || '%')",
        )
        .bind(vec![conf, spk])
        .bind(conf.to_string())
        .bind(vec![format!("/item/{conf}"), format!("/item/{spk}")])
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");

        for (name, page) in [
            ("the Italian conference page", &italian),
            ("the English conference page", &english),
            ("the Italian speaker page", &italian_speaker),
            ("the Italian listing", &italian_listing),
            ("the English listing", &english_listing),
        ] {
            assert_eq!(page.status, 200, "{name}: {}", page.body);
        }
        assert_eq!(
            card(&italian.body).as_deref(),
            Some(format!("/it{conf_url}").as_str()),
            "the front page card on an Italian page: {}",
            italian.body
        );
        assert_eq!(
            card(&english.body).as_deref(),
            Some(conf_url.as_str()),
            "the front page card on an English page: {}",
            english.body
        );
        assert!(
            italian.body.contains(&format!(r#"href="/it/item/{spk}""#)),
            "the speaker link on an Italian conference page: {}",
            italian.body
        );
        assert!(
            english.body.contains(&format!(r#"href="/item/{spk}""#)),
            "the speaker link on an English conference page: {}",
            english.body
        );
        assert!(
            italian_speaker
                .body
                .contains(&format!(r#"href="/it/item/{conf}""#)),
            "the conference link on an Italian speaker page: {}",
            italian_speaker.body
        );
        assert!(
            italian_listing.body.contains(&format!(
                r#"<a href="/it{conf_url}">AAA Link Probe Conf</a>"#
            )),
            "the listing card on an Italian page: {}",
            italian_listing.body
        );
        assert!(
            english_listing
                .body
                .contains(&format!(r#"<a href="{conf_url}">AAA Link Probe Conf</a>"#)),
            "the listing card on an English page: {}",
            english_listing.body
        );
    });
}

/// Ritrovo ships both providers switched off, so a demo started without keys
/// sends nothing to any provider: the kernel resolves no chat and no embedding
/// provider, and a member's chat message stays on the site.
///
/// The kernel itself sends a request to an enabled provider whose key is not
/// set (`G-AI-REQUESTS-SENT-WITHOUT-A-KEY`, pinned by
/// `with_no_key_the_kernel_still_sends_a_member_s_message_to_the_provider`), and
/// a provider entry has no "only when its key is set" setting
/// (`crates/kernel/src/services/ai_provider.rs:1114-1117` checks `enabled`
/// alone), so switching them off is what the configuration can do. The
/// providers are pointed at the scripted provider so that a request, had one
/// been sent, would be recorded rather than leave the machine.
#[test]
fn with_the_providers_as_shipped_no_ai_request_leaves_the_site() {
    serial(async {
        ai::unset_keys();
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        host::clear_rate_limits().await;
        let shipped = trovato_kernel::models::SiteConfig::get(&pool, "ai_providers")
            .await
            .unwrap()
            .expect("demo/config imported no ai_providers");
        let (url, recorder) = scripted_provider::start().await;
        ai::point_shipped_providers_at(&pool, &url).await;
        recorder.push(Scripted {
            status: 401,
            body: ai::anthropic_no_key(),
            delay: std::time::Duration::ZERO,
        });

        let providers = trovato_kernel::services::ai_provider::AiProviderService::new(pool.clone());
        let mut resolved = Vec::new();
        for op in [
            trovato_kernel::services::ai_provider::AiOperationType::Chat,
            trovato_kernel::services::ai_provider::AiOperationType::Embedding,
        ] {
            let provider = providers.resolve_provider(op, None).await.unwrap();
            resolved.push((op, provider.is_some()));
        }

        let probe = "no-provider probe 7e2a41";
        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": format!("{probe}: which Rust conferences are in Europe?")}),
            &member,
            &token,
        )
        .await;

        // Put the providers back as imported before anything can fail, so the
        // scripted provider's address is not left in the database.
        trovato_kernel::models::SiteConfig::set(&pool, "ai_providers", shipped.clone())
            .await
            .unwrap();
        let left = trovato_kernel::models::SiteConfig::get(&pool, "ai_providers")
            .await
            .unwrap();
        assert_eq!(
            left.as_ref(),
            Some(&shipped),
            "the test left the scripted provider in ai_providers"
        );

        for (op, found) in resolved {
            assert!(
                !found,
                "the shipped configuration resolves a {op:?} provider with no key set"
            );
        }
        assert_ne!(chat.status, 500, "{}", chat.body);
        assert_ne!(
            chat.status, 200,
            "chat answered with no provider: {}",
            chat.body
        );
        assert_eq!(
            recorder.request_count(),
            0,
            "a request left the site with the shipped providers: {:?}",
            recorder.requests()
        );
    });
}

/// A save queues no embedding job on a site without `trovato_semantic`.
///
/// Until Trovato 0.108 the kernel itself queued one on every save of an item
/// with text, whether or not a provider was usable, and this test pinned that
/// (`FRICTION.md`, `G-EMBED-JOB-QUEUED-WITH-NO-PROVIDER`). The embedding code
/// is now that optional plugin's, which these suites do not load, so nothing at
/// all may queue here. With the plugin on, as in the demo, a save queues one
/// job, and the worker drops it when no provider is configured.
#[test]
fn a_save_queues_no_embed_job_without_the_semantic_plugin() {
    serial(async {
        ai::unset_keys();
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        assert!(!app.state.is_plugin_enabled("trovato_semantic"));

        let item = app
            .state
            .items()
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: "conference".to_string(),
                    title: "Embed Queue Probe Conf".to_string(),
                    author_id: host::any_user(&pool).await,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({
                        "field_start_date": "2027-10-01",
                        "field_end_date": "2027-10-02",
                        "field_description": "A probe for the embedding queue.",
                    })),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &host::background(&pool).await,
            )
            .await
            .unwrap();

        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM plugin_queue WHERE payload->>'item_id' = $1")
                .bind(item.id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();

        sqlx::query("DELETE FROM plugin_queue WHERE payload->>'item_id' = $1")
            .bind(item.id.to_string())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item.id)
            .execute(&pool)
            .await
            .unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM plugin_queue WHERE payload->>'item_id' = $1) \
                  + (SELECT COUNT(*) FROM item WHERE id = $2)",
        )
        .bind(item.id.to_string())
        .bind(item.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");

        assert_eq!(queued, 0, "a save queued a job for the item");
    });
}

/// A provider error body that carries the key is logged with the key removed on
/// the chat path, and the member sees only the generic answer. The chat path used
/// to log the first 200 bytes of the body unredacted
/// (`G-AI-CHAT-ERROR-LOGS-THE-PROVIDER-BODY-UNREDACTED`); since Trovato a7e1d4f
/// every AI call leaves through one send path, which logs a provider's error
/// body through `provider_error_excerpt` (crates/kernel/src/services/
/// ai_provider.rs:1822), and that replaces the request's own key. The body
/// itself must still reach the log, redacted, or a clean log would prove only
/// that nothing was logged.
#[test]
fn a_provider_error_that_echoes_the_key_is_logged_with_the_key_redacted() {
    serial(async {
        let log_before = ai::captured_log().len();
        let (app, _pool, recorder) = ai_app().await;
        recorder.push(Scripted {
            status: 401,
            body: serde_json::json!({
                "type": "error",
                "error": {
                    "type": "authentication_error",
                    "message": format!("invalid x-api-key: {}", ai::FAKE_ANTHROPIC_KEY)
                }
            }),
            delay: std::time::Duration::ZERO,
        });
        ai::set_fake_keys();
        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "What Rust conferences are in Europe?"}),
            &member,
            &token,
        )
        .await;
        ai::unset_keys();
        assert_eq!(chat.status, 503, "{}", chat.body);
        assert!(!chat.body.contains(ai::FAKE_ANTHROPIC_KEY), "{}", chat.body);
        assert_eq!(recorder.request_count(), 1, "the chat request was not sent");
        let log = ai::captured_log()[log_before..].to_string();
        assert!(
            !log.contains(ai::FAKE_ANTHROPIC_KEY),
            "the key the provider echoed reached the log on the chat path"
        );
        assert!(
            log.contains("invalid x-api-key: [redacted]"),
            "the provider's error body did not reach the log, redacted: {log}"
        );
    });
}

/// Ritrovo's field rule (STATUS 31.5) is imported where the kernel's
/// `trovato_ai` plugin reads it, and the conference type declares its target
/// field. Since Trovato `6e0d11ee` (B374) the plugin reads its rules as its
/// plugin variable `field_rules`, which the kernel stores under
/// `plugin.trovato_ai.field_rules`; before it, the plugin queried `site_config`
/// by a column that does not exist and no rule ever loaded (`FRICTION.md`,
/// `G-AI-FIELD-RULES-NEVER-LOAD`). Both halves of the read are taken from the
/// kernel's own source at the pinned rev, so a kernel that moves the key again
/// fails this test. No file in the set imports the old key any more.
#[test]
fn trovato_ai_reads_ritrovo_s_field_rule_through_its_plugin_variable() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::import_demo_config(&pool).await;

        let plugin_source = std::fs::read_to_string(
            host::kernel_source_dir().join("plugins/trovato_ai/src/lib.rs"),
        )
        .unwrap();
        let at = plugin_source
            .find("fn load_field_rules")
            .expect("trovato_ai has no load_field_rules");
        let body = &plugin_source[at..at + plugin_source[at..].find("\n}").unwrap()];
        assert!(
            body.contains("host::variables_get(\"field_rules\""),
            "trovato_ai no longer reads its rules as the variable field_rules: {body}"
        );
        let host_source = std::fs::read_to_string(
            host::kernel_source_dir().join("crates/kernel/src/host/variables.rs"),
        )
        .unwrap();
        assert!(
            host_source.contains(r#"format!("plugin.{plugin_name}.{name}")"#),
            "the kernel no longer stores a plugin variable as plugin.<plugin>.<name>"
        );

        let stored =
            trovato_kernel::models::SiteConfig::get(&pool, "plugin.trovato_ai.field_rules")
                .await
                .unwrap()
                .expect("demo/config imported no plugin.trovato_ai.field_rules");
        let rules = stored["rules"].as_array().expect("no rules list");
        assert_eq!(rules.len(), 1, "{stored}");
        let rule = &rules[0];
        assert_eq!(rule["item_type"], "conference", "{stored}");
        assert_eq!(rule["source_field"], "field_description", "{stored}");
        assert_eq!(rule["target_field"], "field_summary", "{stored}");
        assert_eq!(rule["behavior"], "fill_if_empty", "{stored}");
        assert!(
            rule["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("{field_description}")),
            "{stored}"
        );
        // What the set imports, read from its files: a database an earlier
        // import wrote may still hold a row under the old key.
        for entry in std::fs::read_dir(host::repo_root().join("demo/config")).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(
                !text
                    .lines()
                    .any(|l| l.trim() == "key: trovato_ai.field_rules"),
                "{} still imports the key trovato_ai read before B374",
                path.display()
            );
        }

        let fields: serde_json::Value = sqlx::query_scalar(
            "SELECT settings->'fields' FROM item_type WHERE type = 'conference'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            fields
                .as_array()
                .is_some_and(|f| f.iter().any(|f| f["field_name"] == "field_summary")),
            "the conference type has no field_summary: {fields}"
        );
    });
}

/// Today's follow-up sentiment counters, satisfied, confused and unmet, after
/// the kernel has flushed what it holds in memory.
async fn sentiment_today(app: &host::App, pool: &sqlx::PgPool) -> (i64, i64, i64) {
    app.state.search().analytics().flush().await.unwrap();
    sqlx::query_as(
        "SELECT COALESCE(SUM(satisfied), 0)::bigint, COALESCE(SUM(confused), 0)::bigint, \
                COALESCE(SUM(unmet), 0)::bigint \
         FROM search_daily WHERE day = (now() AT TIME ZONE 'UTC')::date",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 30.6. A member's follow-up on the search page is answered, and then, off the
/// request path, classified and counted: the kernel's one worker sends the
/// visitor's message and the answer before it to Ritrovo's chat provider with
/// the classifier prompt (Trovato `bae2013`, B75.3,
/// `crates/kernel/src/search/sentiment.rs`), parses the one-word label and adds
/// it to today's counters, which the administrator's search report shows
/// (`/admin/reports/search`, "Follow-up sentiment").
///
/// The provider is the kernel's scripted provider (`tests/host/ai.rs`), so no
/// model is called. Ritrovo ships the follow-up stage off (STATUS 30.4 and
/// 30.5, `demo/config/variable.search.yml`) and sentiment off (the kernel's
/// default): this test switches follow-up, analytics and sentiment on for its
/// own run only, and puts the search settings, the provider settings and
/// today's counters back as it found them, which a last read proves.
#[test]
fn a_member_s_follow_up_is_classified_off_the_request_path_and_counted() {
    serial(async {
        let (app, pool) = ai_app_before_providers().await;
        let cache = app.state.cache();
        let keys = ["search", "ai_providers", "ai_defaults"];
        let saved: Vec<Option<serde_json::Value>> = {
            let mut saved = Vec::new();
            for key in keys {
                saved.push(
                    sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1")
                        .bind(key)
                        .fetch_optional(&pool)
                        .await
                        .unwrap(),
                );
            }
            saved
        };
        // Today's whole counter row, as it was.
        let today_row = "SELECT to_jsonb(d) FROM search_daily d \
                          WHERE day = (now() AT TIME ZONE 'UTC')::date";
        let day_row: Option<serde_json::Value> = sqlx::query_scalar(today_row)
            .fetch_optional(&pool)
            .await
            .unwrap();

        // Only now, with the provider settings read as they were, point the
        // providers at the scripted one.
        let (url, recorder) = scripted_provider::start().await;
        ai::point_providers_at(&pool, &url).await;

        let mut settings = trovato_kernel::search::SearchSettings::load(&pool, cache).await;
        settings.followup = true;
        settings.analytics_enabled = true;
        settings.sentiment_enabled = true;
        settings.save(&pool, cache).await.unwrap();
        ai::set_fake_keys();
        let before = sentiment_today(app, &pool).await;

        // The follow-up's answer, then the classifier's one word, held back for
        // two seconds: off the request path, the member has the answer long
        // before the classifier has replied.
        let held = std::time::Duration::from_secs(2);
        recorder.push(Scripted::ok(ai::anthropic_reply(
            "RustConf Europe is in Berlin, in September.",
            60,
            12,
        )));
        recorder.push(Scripted::ok(ai::anthropic_reply("satisfied", 30, 1)).after(held));
        let (member, member_id) = app.login_as_new_member(&[]).await;
        let profile = app.get("/user/profile", &member).await;
        assert_eq!(profile.status, 200, "{}", profile.body);
        let token = session_token(&profile.body);
        let asked = std::time::Instant::now();
        let answer = post_json(
            app,
            "/api/v1/search/followup",
            serde_json::json!({"messages": [
                {"role": "user", "content": "Search query: rust conferences in europe"},
                {"role": "assistant", "content": "RustConf Europe, Berlin."},
                {"role": "user", "content": "Great, when is it?"},
            ]}),
            &member,
            &token,
        )
        .await;
        let answered = asked.elapsed();
        assert_eq!(answer.status, 200, "{}", answer.body);
        assert!(answer.body.contains("in September"), "{}", answer.body);
        assert!(
            answered < held,
            "the follow-up took {answered:?}, as long as the classifier's held reply: \
             it was classified on the request path"
        );
        assert_eq!(
            sentiment_today(app, &pool).await,
            before,
            "the follow-up was counted before the classifier replied"
        );

        // Counted once the worker has its reply, up to ten seconds.
        let mut after = before;
        for _ in 0..100 {
            after = sentiment_today(app, &pool).await;
            if after != before {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let requests = recorder.requests();
        assert_eq!(
            after,
            (before.0 + 1, before.1, before.2),
            "the follow-up was not counted as satisfied; the provider saw {} request(s): {requests:?}",
            requests.len()
        );
        let classifier = requests[1].to_string();
        assert!(
            classifier.contains("satisfied")
                && classifier.contains("Great, when is it?")
                && classifier.contains("RustConf Europe, Berlin."),
            "the classifier was not sent the follow-up and the answer before it: {classifier}"
        );

        // Where it shows: the administrator's search report.
        let (admin, admin_id) = app.login_as_new_admin_with_id().await;
        let report = app.get("/admin/reports/search", &admin).await;
        assert_eq!(report.status, 200, "{}", report.body);
        let section = &report.body[report
            .body
            .find(r#"id="search-sentiment""#)
            .expect("the report has no sentiment section")..];
        assert!(
            section.contains(&format!(
                "<th scope=\"row\">Satisfied</th><td>{}</td>",
                after.0
            )),
            "the report does not show the count: {}",
            &section[..section.len().min(1200)]
        );

        // Put back what the test changed: the two accounts, the three settings,
        // today's counters.
        let made = vec![member_id, admin_id];
        sqlx::query("DELETE FROM user_roles WHERE user_id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await
            .unwrap();
        ai::unset_keys();
        for (key, value) in keys.iter().zip(&saved) {
            match value {
                Some(value) => {
                    sqlx::query("UPDATE site_config SET value = $2 WHERE key = $1")
                        .bind(key)
                        .bind(value)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                None => {
                    sqlx::query("DELETE FROM site_config WHERE key = $1")
                        .bind(key)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
            }
        }
        cache
            .invalidate(trovato_kernel::search::settings::SETTINGS_CACHE_KEY)
            .await;
        app.state.search().analytics().flush().await.unwrap();
        match &day_row {
            Some(row) => {
                sqlx::query(
                    "UPDATE search_daily d SET expansion_hits = r.expansion_hits, \
                            expansion_misses = r.expansion_misses, satisfied = r.satisfied, \
                            confused = r.confused, unmet = r.unmet \
                       FROM jsonb_populate_record(NULL::search_daily, $1) r \
                      WHERE d.day = r.day",
                )
                .bind(row)
                .execute(&pool)
                .await
                .unwrap();
            }
            None => {
                sqlx::query(
                    "DELETE FROM search_daily WHERE day = (now() AT TIME ZONE 'UTC')::date",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        let mut restored = Vec::new();
        for key in keys {
            restored.push(
                sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT value FROM site_config WHERE key = $1",
                )
                .bind(key)
                .fetch_optional(&pool)
                .await
                .unwrap(),
            );
        }
        assert_eq!(restored, saved, "the settings were not put back");
        let day_after: Option<serde_json::Value> = sqlx::query_scalar(today_row)
            .fetch_optional(&pool)
            .await
            .unwrap();
        assert_eq!(day_after, day_row, "today's counters were not put back");
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM users WHERE id = ANY($1)) \
                  + (SELECT count(*) FROM user_roles WHERE user_id = ANY($1))",
        )
        .bind(&made)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left its accounts behind");
    });
}

/// The search page's AI stages read the model's text past a thinking block.
/// Claude Haiku 5.5, Ritrovo's chat model, thinks by default, so the first
/// block of its answer is a thinking block with no text, and the kernel's
/// search AI used to read that block alone and answer no terms and an empty
/// summary after spending the tokens
/// (`G-SEARCH-AI-READS-ONLY-THE-FIRST-CONTENT-BLOCK`). Since Trovato a7e1d4f
/// search, assist and chat share one Anthropic parser
/// (`parse_chat_response`, crates/kernel/src/services/ai_tools.rs:150), which
/// joins the text blocks. The stages are switched on here, in the test
/// database, for this test alone; `demo/config` keeps them off.
#[test]
fn the_search_ai_stages_read_the_model_s_text_past_a_thinking_block() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        let [live, _, _] = wombat_conferences(&pool).await;
        let result = format!("/item/{}", live.id);
        let cache = app.state.cache();
        // The kernel caches a real expansion in Redis, keyed by the query and
        // the site's name and slogan (crates/kernel/src/routes/api_search.rs:
        // 153-222), so an earlier run's expansion of this query would answer
        // without reaching the scripted provider. This test is about a first
        // expansion reaching the provider, so it starts with none cached, as a
        // fresh site does.
        cache
            .invalidate_tag(trovato_kernel::routes::api_search::EXPANSION_CACHE_TAG)
            .await;
        let mut settings = trovato_kernel::search::SearchSettings::load(&pool, cache).await;
        settings.expand = true;
        settings.summarize = true;
        settings.save(&pool, cache).await.unwrap();
        ai::set_fake_keys();

        recorder.push(Scripted::ok(ai::anthropic_reply(
            r#"["rust meetup", "rustconf", "systems programming conference"]"#,
            40,
            20,
        )));
        recorder.push(Scripted::ok(ai::anthropic_reply(
            "RustConf Europe in Berlin is the closest match.",
            80,
            20,
        )));
        let (member, token) = member_session(app).await;
        let expand = post_json(
            app,
            "/api/v1/search/expand",
            search_ai_body("/api/v1/search/expand", &result),
            &member,
            &token,
        )
        .await;
        let summary = post_json(
            app,
            "/api/v1/search/summarize",
            search_ai_body("/api/v1/search/summarize", &result),
            &member,
            &token,
        )
        .await;
        ai::unset_keys();
        settings.expand = false;
        settings.summarize = false;
        settings.save(&pool, cache).await.unwrap();

        assert_eq!(
            recorder.request_count(),
            2,
            "the stages did not ask the provider"
        );
        assert_eq!(expand.status, 200, "{}", expand.body);
        let terms: serde_json::Value = serde_json::from_str(&expand.body).unwrap();
        assert_eq!(
            terms["terms"],
            serde_json::json!(["rust meetup", "rustconf", "systems programming conference"]),
            "expansion lost the model's terms behind its thinking block: {}",
            expand.body
        );
        assert_eq!(summary.status, 200, "{}", summary.body);
        let summary: serde_json::Value = serde_json::from_str(&summary.body).unwrap();
        assert_eq!(
            summary["summary"], "RustConf Europe in Berlin is the closest match.",
            "{summary}"
        );
    });
}

/// The similar-conferences gather (STATUS 31.11) ranks Live conferences by the
/// kernel's `semantic_similarity` operator on the `q` parameter, with no sort of
/// its own so the kernel's relevance order stands, and the Postgres it runs on
/// has pgvector, so the kernel made its embedding table. With no embedding it
/// can reach, which is CI and every keyless install, the page answers 200 with
/// no rows and no error. The ranking itself is `ritrovo_similar_host.rs`'s.
#[test]
fn similar_conferences_ranks_live_conferences_by_q_and_is_empty_without_embeddings() {
    serial(async {
        let (app, pool, _recorder) = ai_app().await;
        let definition: serde_json::Value = sqlx::query_scalar(
            "SELECT definition FROM gather_query WHERE query_id = 'ritrovo.similar_conferences'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap()
        .expect("demo/config imported no ritrovo.similar_conferences");
        assert_eq!(definition["item_type"], "conference", "{definition}");
        assert_eq!(definition["stage_aware"], true, "{definition}");
        assert_eq!(definition["sorts"], serde_json::json!([]), "{definition}");
        let filters = definition["filters"].as_array().unwrap();
        assert_eq!(filters.len(), 1, "{definition}");
        assert_eq!(
            filters[0]["operator"], "semantic_similarity",
            "{definition}"
        );
        assert_eq!(
            filters[0]["value"],
            serde_json::json!({"url_arg": "q"}),
            "{definition}"
        );

        let table: Option<String> =
            sqlx::query_scalar("SELECT to_regclass('item_embeddings')::text")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            table.as_deref(),
            Some("item_embeddings"),
            "no item_embeddings table: the test Postgres has no pgvector"
        );

        for query in ["?q=rust+conferences+in+europe", ""] {
            let page = app
                .get(&format!("/gather/ritrovo.similar_conferences{query}"), "")
                .await;
            assert_eq!(page.status, 200, "{query}: {}", page.body);
            assert!(
                page.body.contains("No similar conferences found."),
                "{query}: {}",
                page.body
            );
            assert!(!page.body.contains("card--conf"), "{query}: {}", page.body);
        }
    });
}

// ===========================================================================
// The chat tile and what its answers may read (A9b, 31.7)
// ===========================================================================

/// One Live, one Incoming and one Curated conference, all titled for the same
/// question, written through the kernel's item service.
async fn wombat_conferences(pool: &sqlx::PgPool) -> [trovato_kernel::models::Item; 3] {
    sqlx::query("DELETE FROM item WHERE type = 'conference' AND title LIKE 'Wombat Rust%'")
        .execute(pool)
        .await
        .unwrap();
    let disp = host::dispatcher(PLUGIN);
    let items = host::items(pool, &disp);
    let fields = serde_json::json!({
        "field_start_date": "2099-03-02",
        "field_end_date": "2099-03-04",
        "field_city": "Wombatville",
        "field_country": "Wombatland",
        "field_url": "https://wombat-rust.example",
    });
    let mut made = Vec::new();
    for (title, stage) in [
        ("Wombat Rust Days", None),
        ("Wombat Rust Incoming", Some(host::INCOMING_STAGE)),
        ("Wombat Rust Curated", Some(host::CURATED_STAGE)),
    ] {
        made.push(host::create_conference(pool, &items, title, stage, fields.clone()).await);
    }
    host::settle_cache_generations().await;
    made.try_into().unwrap()
}

/// `demo/config` places the kernel's chat widget in the sidebar for signed-in
/// members, and nowhere for an anonymous visitor.
#[test]
fn the_chat_tile_is_in_the_sidebar_for_a_member_and_absent_for_a_visitor() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        let [live, _, _] = wombat_conferences(&pool).await;
        let page = format!("/item/{}", live.id);

        let (member, _) = app.login_as_new_member(&[]).await;
        let as_member = app.get(&page, &member).await;
        assert_eq!(as_member.status, 200, "{}", as_member.body);
        assert!(
            as_member.body.contains(r#"id="chat-widget-ask_ritrovo""#),
            "no chat tile for a member: {}",
            as_member.body
        );
        assert!(as_member.body.contains("/static/js/chat-widget.js"));

        let as_visitor = app.get(&page, "").await;
        assert_eq!(as_visitor.status, 200, "{}", as_visitor.body);
        assert!(
            !as_visitor.body.contains("chat-widget"),
            "an anonymous visitor got the chat tile"
        );
        assert_eq!(
            recorder.request_count(),
            0,
            "rendering a page asked a model"
        );
    });
}

/// A member's question reaches the model with Ritrovo's system prompt and the
/// matching Live conference in its context, and never an Incoming or Curated
/// one, though all three match the question word for word. Read from the
/// request the kernel actually sent the provider.
///
/// The context names the conference and carries its own website, and no
/// address on this site: the kernel's context builder writes the title and the
/// item's text fields only (FRICTION.md, G-CHAT-CONTEXT-HAS-NO-ITEM-LINKS).
#[test]
fn the_chat_context_carries_live_conferences_and_never_an_incoming_or_curated_one() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        let [live, incoming, curated] = wombat_conferences(&pool).await;
        recorder.push(Scripted::ok(ai::anthropic_reply(
            "Wombat Rust Days.",
            50,
            5,
        )));

        ai::set_fake_keys();
        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "Wombat Rust"}),
            &member,
            &token,
        )
        .await;
        ai::unset_keys();
        assert_eq!(chat.status, 200, "{}", chat.body);

        let requests = recorder.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        let request = &requests[0];
        assert_eq!(request["model"], ai::CHAT_MODEL);
        assert!(request.get("temperature").is_none(), "{request}");
        let system = request["system"]
            .as_str()
            .unwrap_or_else(|| panic!("no system prompt: {request}"));

        assert!(
            system.contains("a directory of technology conferences"),
            "not Ritrovo's prompt: {system}"
        );
        assert!(system.contains("---BEGIN CONTEXT---"), "{system}");
        assert!(system.contains("Wombat Rust Days"), "{system}");
        assert!(
            system.contains("Url: https://wombat-rust.example"),
            "{system}"
        );
        for hidden in [&incoming, &curated] {
            assert!(
                !system.contains(&hidden.title),
                "{} reached the model: {system}",
                hidden.title
            );
        }
        // No address on this site for the conference, alias or item path.
        assert!(!system.contains(&live.id.to_string()), "{system}");
        assert!(!system.contains("/conferences/"), "{system}");
    });
}

// ===========================================================================
// The kernel's MCP server over Ritrovo (A9b, 31.10)
// ===========================================================================
//
// The site's own `/mcp`, over the router the rest of this suite requests pages
// from, with an MCP client's raw JSON-RPC in each POST and an API token in its
// `Authorization` header.

mod mcp {
    use super::host;

    /// A protocol revision with sessions, which this client keeps.
    const PROTOCOL: &str = "2025-11-25";

    /// An MCP session for one raw API token.
    pub struct Session {
        app: &'static host::App,
        token: String,
        id: String,
        next_id: u64,
    }

    impl Session {
        /// Initialize a session with `raw`, or the status that refused it.
        pub async fn open(app: &'static host::App, raw: &str) -> Result<Self, u16> {
            let initialize = serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL,
                    "capabilities": {},
                    "clientInfo": {"name": "ritrovo-host-test", "version": "0"}
                }
            });
            let (status, headers, body) = app.send_raw(request(raw, None, &initialize)).await;
            if status != 200 {
                return Err(status);
            }
            assert!(message_of(&body).get("result").is_some(), "{body}");
            let session = Self {
                app,
                token: raw.to_string(),
                id: headers["mcp-session-id"].to_str().unwrap().to_string(),
                next_id: 2,
            };
            let ready =
                serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            let (status, _, body) = app.send_raw(request(raw, Some(&session.id), &ready)).await;
            assert_eq!(status, 202, "{body}");
            Ok(session)
        }

        /// One JSON-RPC request and its response.
        pub async fn request(
            &mut self,
            method: &str,
            params: serde_json::Value,
        ) -> serde_json::Value {
            let id = self.next_id;
            self.next_id += 1;
            let message =
                serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            let (status, _, body) = self
                .app
                .send_raw(request(&self.token, Some(&self.id), &message))
                .await;
            assert_eq!(status, 200, "{method}: {body}");
            let answer = message_of(&body);
            assert_eq!(answer["id"], id, "{answer}");
            answer
        }

        /// `tools/call`, returning the whole response.
        pub async fn call(
            &mut self,
            tool: &str,
            arguments: serde_json::Value,
        ) -> serde_json::Value {
            self.request(
                "tools/call",
                serde_json::json!({"name": tool, "arguments": arguments}),
            )
            .await
        }
    }

    fn request(
        token: &str,
        session: Option<&str>,
        message: &serde_json::Value,
    ) -> axum::http::Request<axum::body::Body> {
        let mut request = axum::http::Request::post("/mcp")
            .header("host", "localhost")
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"));
        if let Some(session) = session {
            request = request
                .header("mcp-session-id", session)
                .header("mcp-protocol-version", PROTOCOL);
        }
        request
            .body(axum::body::Body::from(message.to_string()))
            .unwrap()
    }

    /// The JSON-RPC answer in a body that is plain JSON or an event stream.
    fn message_of(body: &str) -> serde_json::Value {
        if let Ok(value) = serde_json::from_str(body) {
            return value;
        }
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<serde_json::Value>(data.trim()).ok())
            .find(|v| v.get("result").is_some() || v.get("error").is_some())
            .unwrap_or_else(|| panic!("no JSON-RPC answer in {body:?}"))
    }
}

/// A raw API token for `user` that may do what the user may, as
/// `/api/v1/tokens` issues one.
async fn api_token(pool: &sqlx::PgPool, user: uuid::Uuid) -> String {
    let (_, raw) = trovato_kernel::models::api_token::ApiToken::create(
        pool,
        user,
        "mcp host test",
        &trovato_kernel::auth_scope::TokenGrant::full(),
    )
    .await
    .unwrap();
    raw
}

/// Remove members this test made. Their tokens go with them.
async fn remove_members(pool: &sqlx::PgPool, members: &[uuid::Uuid]) {
    sqlx::query("DELETE FROM users WHERE id = ANY($1)")
        .bind(members)
        .execute(pool)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM users WHERE id = ANY($1)) \
              + (SELECT COUNT(*) FROM api_tokens WHERE user_id = ANY($1))",
    )
    .bind(members)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(left, 0, "the test left members or tokens behind");
}

/// An editor's token lists conference content and reads a Curated conference;
/// a member's token lists the Live conference and cannot read the Curated one;
/// a token that is not one is refused before any session exists.
#[test]
fn the_site_s_mcp_serves_an_editor_s_token_hides_curated_from_a_member_and_refuses_a_bad_token() {
    serial(async {
        let (app, pool, _recorder) = ai_app().await;
        let [live, _incoming, curated] = wombat_conferences(&pool).await;
        let (_, editor) = app.login_as_new_member(&["editor"]).await;
        let (_, member) = app.login_as_new_member(&[]).await;

        let mut as_editor = mcp::Session::open(app, &api_token(&pool, editor).await)
            .await
            .unwrap();
        let tools = as_editor.request("tools/list", serde_json::json!({})).await;
        let mut names: Vec<String> = tools["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{tools}"))
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        names.sort();
        // The tools are the kernel's tool registry since Trovato `d22d9158`
        // (B419ab), named noun first; `b3b2c0c2` (B419b) added `proposal_get`,
        // and the registry carries the stage tools of `2a2a32f6` (B429), of
        // which an editor's token lists `stage_list`. The rest of the item
        // operations are the last part of the registry (`41f3d0ca`, B419h),
        // with `oauth_consent_revoke` (`7adc89e4`) and `theme_images_set`
        // (`ff0980e2`) after it. `ritrovo_access` declares none of its own.
        assert_eq!(
            names,
            [
                "category_list",
                "category_list_tags",
                "content_type_list",
                "gather_run",
                "item_bulk",
                "item_clone",
                "item_create",
                "item_delete",
                "item_get",
                "item_list",
                "item_revert",
                "item_revision_delete",
                "item_update",
                "oauth_consent_revoke",
                "proposal_get",
                "search_query",
                "stage_list",
                "theme_images_set",
            ]
        );

        let listed = as_editor
            .call(
                "item_list",
                serde_json::json!({"content_type": "conference", "per_page": 100}),
            )
            .await;
        assert_eq!(listed["result"]["isError"], false, "{listed}");
        let text = listed["result"]["content"].to_string();
        assert!(text.contains("Wombat Rust Days"), "{text}");

        let types = as_editor
            .call("content_type_list", serde_json::json!({}))
            .await;
        assert!(
            types["result"]["content"]
                .to_string()
                .contains("conference"),
            "{types}"
        );

        let editor_reads = as_editor
            .call(
                "item_get",
                serde_json::json!({"id": curated.id.to_string()}),
            )
            .await;
        assert!(
            editor_reads["result"]["content"]
                .to_string()
                .contains("Wombat Rust Curated"),
            "an editor could not read a Curated conference: {editor_reads}"
        );

        let mut as_member = mcp::Session::open(app, &api_token(&pool, member).await)
            .await
            .unwrap();
        let member_reads_live = as_member
            .call("item_get", serde_json::json!({"id": live.id.to_string()}))
            .await;
        assert!(
            member_reads_live["result"]["content"]
                .to_string()
                .contains("Wombat Rust Days"),
            "{member_reads_live}"
        );
        let member_reads_curated = as_member
            .call(
                "item_get",
                serde_json::json!({"id": curated.id.to_string()}),
            )
            .await;
        assert!(
            !member_reads_curated
                .to_string()
                .contains("Wombat Rust Curated"),
            "a member's token read a Curated conference: {member_reads_curated}"
        );
        assert!(
            member_reads_curated.get("error").is_some()
                || member_reads_curated["result"]["isError"] == true,
            "{member_reads_curated}"
        );

        for bad in ["", "not-a-token", &"0".repeat(64)] {
            assert_eq!(
                mcp::Session::open(app, bad).await.err(),
                Some(401),
                "the token {bad:?} was not refused"
            );
        }

        remove_members(&pool, &[editor, member]).await;
    });
}

/// `gather_run` (`run_gather` until Trovato `d22d9158`, B419ab) refuses every
/// one of Ritrovo's gathers, because their ids carry a dot and the tool takes
/// a bare machine name
/// (FRICTION.md, G-MCP-RUN-GATHER-REFUSES-DOTTED-QUERY-IDS). When this fails,
/// the kernel has fixed it: run `ritrovo.upcoming_conferences` here instead.
#[test]
fn the_site_s_mcp_cannot_run_ritrovo_upcoming_conferences_because_its_id_has_a_dot() {
    serial(async {
        let (app, pool, _recorder) = ai_app().await;
        let (_, editor) = app.login_as_new_member(&["editor"]).await;
        let mut session = mcp::Session::open(app, &api_token(&pool, editor).await)
            .await
            .unwrap();
        let ran = session
            .call(
                "gather_run",
                serde_json::json!({"query_id": "ritrovo.upcoming_conferences"}),
            )
            .await;
        assert_eq!(ran["error"]["code"], -32602, "{ran}");
        assert!(
            ran["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("invalid query_id")),
            "{ran}"
        );

        remove_members(&pool, &[editor]).await;
    });
}

/// The kernel's chat retrieval needs every word of the question in a
/// conference's indexed text, so a natural question finds nothing: the Live
/// conference matches "Wombat Rust" (above) and is not retrieved for "Wombat
/// Rust conferences", because a conference's text does not say "conferences".
/// The model is then asked with no context at all. FRICTION.md,
/// G-CHAT-RAG-REQUIRES-EVERY-WORD; when this fails, the kernel has fixed it.
#[test]
fn a_question_with_one_word_no_conference_contains_retrieves_no_context() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        wombat_conferences(&pool).await;
        recorder.push(Scripted::ok(ai::anthropic_reply("None.", 50, 5)));

        ai::set_fake_keys();
        let (member, token) = member_session(app).await;
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "Wombat Rust conferences"}),
            &member,
            &token,
        )
        .await;
        ai::unset_keys();
        assert_eq!(chat.status, 200, "{}", chat.body);

        let requests = recorder.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        let system = requests[0]["system"].as_str().unwrap_or_default();
        assert!(
            !system.contains("---BEGIN CONTEXT---"),
            "retrieval found a context for a question with a word no conference has: {system}"
        );
        assert!(!system.contains("Wombat Rust Days"), "{system}");
    });
}

// ===========================================================================
// AI Assist on the item forms (A9b, 31.6)
// ===========================================================================
//
// The buttons come from `trovato_ai`'s `tap_form_alter`, and `trovato_ai` is in
// the kernel image, not in the overlay these suites load. Whether they are on
// the conference edit form, and for whom, is checked on the demo
// (`scripts/verify-demo.sh`, "AI Assist"). What a button calls is the kernel's
// route, `POST /api/v1/ai/assist`, and that is served here.

/// A conference description, as an editor would shorten it.
const ASSIST_TEXT: &str = "Wombat Rust Days is a two-day community conference about Rust \
     in production: talks on async runtimes, embedded targets and WebAssembly, a workshop \
     day for newcomers, and an evening meetup for everyone who writes Rust or wants to.";

/// What the Shorten button posts for the field holding [`ASSIST_TEXT`].
fn shorten() -> serde_json::Value {
    serde_json::json!({"text": ASSIST_TEXT, "operation": "shorten"})
}

/// An Anthropic answer with a text block and no thinking block before it.
fn text_first_reply(text: &str, input_tokens: u64, output_tokens: u64) -> serde_json::Value {
    let mut reply = ai::anthropic_reply(text, input_tokens, output_tokens);
    reply["content"] = serde_json::json!([{"type": "text", "text": text}]);
    reply
}

/// A session with the given roles, its user id and its token.
async fn session_with(app: &host::App, roles: &[&str]) -> (String, uuid::Uuid, String) {
    let (cookies, id) = app.login_as_new_member(roles).await;
    let page = app.get("/user/profile", &cookies).await;
    assert_eq!(page.status, 200, "{}", page.body);
    let token = session_token(&page.body);
    (cookies, id, token)
}

/// Shorten as the button posts it: an editor gets the model's text back, and the
/// request carries the field's text under the kernel's shorten instruction, with
/// Ritrovo's chat model and no temperature. An anonymous visitor is refused and
/// no provider is asked.
#[test]
fn ai_assist_shortens_an_editor_s_text_with_ritrovo_s_model_and_refuses_a_visitor() {
    serial(async {
        let (app, _pool, recorder) = ai_app().await;
        let (anon, anon_token) = anonymous_session(app).await;
        let refused = post_json(app, "/api/v1/ai/assist", shorten(), &anon, &anon_token).await;
        assert_eq!(refused.status, 401, "{}", refused.body);
        assert_eq!(recorder.request_count(), 0, "a visitor reached a provider");

        let short = "Wombat Rust Days: two days on Rust in production, a newcomers' workshop \
                     and an evening meetup.";
        recorder.push(Scripted::ok(text_first_reply(short, 120, 30)));
        ai::set_fake_keys();
        let (editor, _, token) = session_with(app, &["editor"]).await;
        let answer = post_json(app, "/api/v1/ai/assist", shorten(), &editor, &token).await;
        ai::unset_keys();
        assert_eq!(answer.status, 200, "{}", answer.body);
        let body: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
        assert_eq!(body["result"], short, "{body}");

        let requests = recorder.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        let sent = &requests[0];
        assert_eq!(sent["model"], ai::CHAT_MODEL, "{sent}");
        assert!(sent.get("temperature").is_none(), "{sent}");
        let prompt = sent["messages"][0]["content"].as_str().unwrap_or_default();
        assert!(prompt.starts_with("Shorten the following text"), "{prompt}");
        assert!(prompt.contains(ASSIST_TEXT), "{prompt}");

        // The button sends the page's token every time, and the route spends
        // it and sends no new one, so the next press on the same page is
        // refused (`G-AI-ASSIST-WORKS-ONCE-PER-PAGE`). When the button can use a
        // fresh token, this fails: assert the second answer instead.
        ai::set_fake_keys();
        let again = post_json(app, "/api/v1/ai/assist", shorten(), &editor, &token).await;
        ai::unset_keys();
        assert_eq!(again.status, 403, "{}", again.body);
        assert_eq!(
            recorder.request_count(),
            1,
            "the refused press reached a provider"
        );
    });
}

/// AI Assist offers the model's text when the model thinks first, and records
/// the prompt and completion tokens the provider reported. The route used to
/// read the first content block only, so Claude Haiku 5.5's thinking block left
/// the editor an empty field after the tokens were spent
/// (`G-AI-ASSIST-READS-ONLY-THE-FIRST-CONTENT-BLOCK`), and it logged the whole
/// call as completion tokens. Since Trovato a7e1d4f it parses through the one
/// Anthropic parser (crates/kernel/src/services/ai_tools.rs:150) and records the
/// provider's usage.
#[test]
fn ai_assist_offers_the_model_s_text_past_a_thinking_block() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        recorder.push(Scripted::ok(ai::anthropic_reply(
            "A shorter description.",
            120,
            30,
        )));
        ai::set_fake_keys();
        let (editor, id, token) = session_with(app, &["editor"]).await;
        let answer = post_json(app, "/api/v1/ai/assist", shorten(), &editor, &token).await;
        ai::unset_keys();
        assert_eq!(answer.status, 200, "{}", answer.body);
        let body: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
        assert_eq!(body["result"], "A shorter description.", "{body}");
        assert_eq!(body["tokens_used"], 150, "{body}");
        assert_eq!(recorder.request_count(), 1);

        let logged: (String, i32, i32, i32) = sqlx::query_as(
            "SELECT plugin_name, prompt_tokens, completion_tokens, total_tokens \
             FROM ai_usage_log WHERE user_id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(logged, ("trovato_ai".to_string(), 120, 30, 150));
    });
}

/// A member who has spent the authenticated role's 20,000 tokens today is
/// refused by AI Assist as by chat, with a 429, and no provider is asked. The
/// route used to check no budget (`G-AI-ASSIST-CHECKS-NO-BUDGET`); since Trovato
/// f64be99 the budget is checked in the one send path every AI call leaves
/// through, before the request leaves.
#[test]
fn ai_assist_refuses_a_member_past_an_exhausted_budget_and_asks_no_provider() {
    serial(async {
        let (app, pool, recorder) = ai_app().await;
        let (member, id, token) = session_with(app, &[]).await;
        trovato_kernel::services::ai_token_budget::AiTokenBudgetService::new(pool.clone())
            .record_usage(
                &pool,
                trovato_kernel::services::ai_token_budget::UsageLogEntry {
                    user_id: Some(id),
                    plugin_name: "ritrovo-test-spend".to_string(),
                    provider_id: ai::ANTHROPIC_PROVIDER.to_string(),
                    operation: "Chat".to_string(),
                    model: ai::CHAT_MODEL.to_string(),
                    prompt_tokens: 20_000,
                    completion_tokens: 0,
                    total_tokens: 20_000,
                    latency_ms: 0,
                    cost_estimate: None,
                },
            )
            .await
            .unwrap();
        recorder.push(Scripted::ok(text_first_reply("Shorter.", 120, 30)));

        ai::set_fake_keys();
        let chat = post_json(
            app,
            "/api/v1/chat",
            serde_json::json!({"message": "Rust"}),
            &member,
            &token,
        )
        .await;
        assert_eq!(chat.status, 429, "{}", chat.body);
        assert_eq!(recorder.request_count(), 0, "chat passed the budget");

        let page = app.get("/user/profile", &member).await;
        let token = session_token(&page.body);
        let answer = post_json(app, "/api/v1/ai/assist", shorten(), &member, &token).await;
        ai::unset_keys();
        assert_eq!(answer.status, 429, "{}", answer.body);
        assert_eq!(
            recorder.request_count(),
            0,
            "AI Assist asked the provider past the member's budget"
        );

        let logged: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ai_usage_log \
             WHERE user_id = $1 AND plugin_name <> 'ritrovo-test-spend'",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(logged, 0, "a refused AI Assist call wrote a usage row");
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
