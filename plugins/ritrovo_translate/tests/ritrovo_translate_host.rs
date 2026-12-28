#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ritrovo_translate` on the real kernel: install (including the dependency
//! check), enable, the API check, language detection on save, the badge and
//! switcher on view, the translation queue over the kernel's own
//! `item_translation`, and the drafting cron job.
//!
//! The fixtures are `tests/fixtures/{italian,english}-conference.json`.
//!
//! Detection is asserted on what the kernel stores. It used to be asserted on
//! what `tap_item_insert` returned, and a second test pinned that the kernel
//! kept none of it (`G-ITEM-INSERT-OUTPUT-DISCARDED`); detection moved to
//! `tap_item_presave`, whose `fields` the kernel merges, so the stored item is
//! now the thing to check and the insert tap is gone.
//!
//! No model is called here. The drafting job is driven with the variable off
//! (it must do nothing) and on with no provider configured (it must store
//! nothing and say why); the drafting logic itself is unit-tested against a
//! mock provider in `src/assist.rs`.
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

use sqlx::PgPool;
use trovato_kernel::tap::UserContext;

use host::serial;

const PLUGIN: &str = "ritrovo_translate";

/// The kernel plugin `ritrovo_translate` declares as a dependency. It ships in
/// the Trovato image; this repository has no copy of its module.
const DEPENDENCY: &str = "trovato_content_translation";

struct Fixture {
    title: String,
    fields: serde_json::Value,
}

fn fixture(name: &str) -> Fixture {
    let path = host::repo_root().join(format!(
        "plugins/ritrovo_translate/tests/fixtures/{name}.json"
    ));
    let raw = std::fs::read_to_string(&path).unwrap();
    let value = host::json(&raw);
    Fixture {
        title: value["title"].as_str().unwrap().to_string(),
        fields: value["fields"].clone(),
    }
}

async fn clean_install(pool: &PgPool) {
    host::uninstall(pool, PLUGIN).await;
    trovato_kernel::plugin::status::install_plugin(pool, DEPENDENCY, "0.102.0")
        .await
        .unwrap();
    host::install_and_enable(pool, PLUGIN)
        .await
        .unwrap_or_else(|e| panic!("install {PLUGIN}: {e}"));
    host::import_demo_config(pool).await;
    sqlx::query("DELETE FROM item WHERE type = 'conference'")
        .execute(pool)
        .await
        .unwrap();
}

#[test]
fn the_kernel_refuses_the_install_until_its_dependency_is_installed() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::uninstall(&pool, PLUGIN).await;
        host::uninstall(&pool, DEPENDENCY).await;

        let refused = host::install_and_enable(&pool, PLUGIN).await;
        let error = refused.expect_err("installed without its dependency");
        assert!(
            error.contains(&format!("depends on '{DEPENDENCY}' which is not installed")),
            "{error}"
        );
        assert_eq!(host::plugin_status(&pool, PLUGIN).await, None);

        // The dependency's status row, as `trovato plugin install` leaves it on the
        // released image. Its module is the kernel's and is not in this overlay;
        // the dependency check reads the status table, not the search path.
        trovato_kernel::plugin::status::install_plugin(&pool, DEPENDENCY, "0.102.0")
            .await
            .unwrap();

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
    });
}

/// The kernel's `item_translation`, as its own `trovato_content_translation`
/// migration creates it.
///
/// That plugin ships in the kernel image and not in this overlay, so its
/// migration cannot be run here the way a Ritrovo plugin's is. The columns are
/// `plugins/trovato_content_translation/migrations/001_create_item_translation.sql`
/// at the pinned revision, verbatim; rows are written only through the kernel's
/// own `ItemService::save_translation`.
async fn kernel_translation_table(pool: &PgPool) {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS item_translation ( \
            item_id UUID NOT NULL, \
            language VARCHAR(12) NOT NULL, \
            title TEXT NOT NULL DEFAULT '', \
            fields JSONB NOT NULL DEFAULT '{}', \
            created BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint, \
            changed BIGINT NOT NULL DEFAULT EXTRACT(EPOCH FROM NOW())::bigint, \
            PRIMARY KEY (item_id, language))",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM item_translation")
        .execute(pool)
        .await
        .unwrap();
}

/// What `field_language` the kernel stored for each fixture, created through
/// `ItemService::create`, which dispatches the compiled `tap_item_presave` and
/// merges its `fields`.
#[test]
fn an_italian_conference_is_marked_for_translation_and_an_english_one_is_not() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);

        for (name, want) in [("italian-conference", "it"), ("english-conference", "en")] {
            let f = fixture(name);
            let item = host::create_conference(&pool, &items, &f.title, None, f.fields).await;
            let stored: Option<String> =
                sqlx::query_scalar("SELECT fields->>'field_language' FROM item WHERE id = $1")
                    .bind(item.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(stored.as_deref(), Some(want), "{name}");
            // Marked for translation means: the queue's target is the other
            // language. Italian goes to English, everything else to Italian.
            let target = if want == "it" { "en" } else { "it" };
            assert_ne!(stored.as_deref(), Some(target), "{name}");
        }
    });
}

/// A language someone chose is not second-guessed by the detector.
#[test]
fn a_chosen_language_survives_the_save() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);

        let f = fixture("italian-conference");
        let mut fields = f.fields.clone();
        fields["field_language"] = serde_json::json!("en");
        let item = host::create_conference(&pool, &items, &f.title, None, fields).await;
        let stored: Option<String> =
            sqlx::query_scalar("SELECT fields->>'field_language' FROM item WHERE id = $1")
                .bind(item.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored.as_deref(), Some("en"));
    });
}

/// `built` as the kernel's own `FormService::build` finishes it for a visitor
/// holding `permission`: altered by this plugin, then held to what the kernel
/// lets a plugin change.
async fn alter(
    pool: &PgPool,
    disp: &std::sync::Arc<trovato_kernel::tap::TapDispatcher>,
    built: &trovato_kernel::form::Form,
    permission: &str,
) -> trovato_kernel::form::Form {
    let theme = trovato_kernel::theme::ThemeEngine::new(
        &[host::kernel_source_dir().join("templates")],
        None,
        std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
    )
    .unwrap();
    let session = tower_sessions::Session::new(
        None,
        std::sync::Arc::new(tower_sessions::MemoryStore::default()),
        None,
    );
    let state = host::state_as(
        pool,
        disp,
        host::visitor(pool, &[permission]).await,
        host::offline_client(),
    );
    trovato_kernel::form::FormService::new(pool.clone(), disp.clone(), std::sync::Arc::new(theme))
        .build(
            built.clone(),
            &session,
            &state,
            trovato_kernel::form::FormState::new(&built.form_id, &built.form_build_id),
        )
        .await
        .unwrap()
}

/// P16. The conference edit form the kernel builds has a language selector,
/// and choosing a language on it writes `field_language`.
///
/// Driven through the kernel's own pieces in the order the edit route uses them:
/// the edit form `FormBuilder` builds from the real conference type, the
/// kernel's `FormService::build`, which dispatches `tap_form_alter` to this
/// plugin's compiled module and takes back what a plugin may not change
/// (`crates/kernel/src/form/alter_guard.rs`), the rendered inputs the kernel
/// saves as the form's state, and the kernel's submission builder
/// (`content::submission::build_item_fields`) over a plain urlencoded post, which
/// is what a browser without JavaScript sends. The suite cannot drive the
/// edit route itself: this plugin depends on `trovato_content_translation`,
/// which the overlay the suite loads does not have. `scripts/verify-demo.sh`
/// opens and saves the real page on the demo.
///
/// The conference it creates is deleted before it ends, and a leftover count
/// proves it.
#[test]
fn the_edit_form_offers_a_language_selector_and_saving_it_writes_field_language() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);

        let f = fixture("english-conference");
        let item = host::create_conference(&pool, &items, &f.title, None, f.fields).await;
        assert_eq!(item.fields["field_language"], "en");

        let registry = trovato_kernel::content::ContentTypeRegistry::new(
            pool.clone(),
            std::time::Duration::from_secs(60),
            std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
        );
        let conference = registry
            .get_or_load("conference")
            .await
            .unwrap()
            .expect("demo/config declares the conference type");
        let built = trovato_kernel::content::FormBuilder::new(conference.clone())
            .build_edit_form(&item, &format!("/item/{}/edit", item.id));
        assert!(
            built.elements.contains_key("field_language"),
            "the kernel's edit form has no field_language to alter"
        );

        let altered = alter(&pool, &disp, &built, "edit any content").await;
        let select = serde_json::to_value(&altered.elements["field_language"]).unwrap();
        assert_eq!(select["type"], "select", "{select}");
        assert_eq!(select["default_value"], "en", "{select}");
        assert_eq!(select["required"], true, "{select}");
        let codes: Vec<&str> = select["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o[0].as_str().unwrap())
            .collect();
        assert!(
            codes.starts_with(&["en", "it"]),
            "the selector does not offer the site's two languages first: {codes:?}"
        );
        assert_eq!(select["options"][1][1], "Italiano (it)");
        // Everything else the kernel built is as it built it.
        let before: Vec<String> = built.elements.keys().cloned().collect();
        let after: Vec<String> = altered.elements.keys().cloned().collect();
        assert_eq!(before, after, "the alter added or removed elements");
        let rendered = altered.rendered_inputs();
        assert!(
            rendered.contains(&"field_language".to_string()),
            "the saved form state would not list the selector: {rendered:?}"
        );

        // A browser without JavaScript posts the select's value as it posts any
        // input. Italian chosen: written. Left as it was: the stored value kept.
        let stored = item.fields.as_object().unwrap().clone();
        let post = |language: &str| {
            // The two required dates as the form showed them, then the choice.
            let shown = |name: &str| {
                stored
                    .get(name)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            trovato_kernel::content::submission::PostedForm(vec![
                ("title".to_string(), item.title.clone()),
                ("field_start_date".to_string(), shown("field_start_date")),
                ("field_end_date".to_string(), shown("field_end_date")),
                ("field_language".to_string(), language.to_string()),
            ])
        };
        let formats = vec!["plain_text".to_string()];
        let chosen = trovato_kernel::content::submission::build_item_fields(
            Some(&stored),
            &conference,
            &rendered,
            &post("it"),
            &formats,
        )
        .unwrap_or_else(|e| panic!("the kernel refused the post: {e:?}"));
        assert_eq!(chosen["field_language"], "it");
        let kept = trovato_kernel::content::submission::build_item_fields(
            Some(&stored),
            &conference,
            &rendered,
            &post("en"),
            &formats,
        )
        .unwrap_or_else(|e| panic!("the kernel refused the post: {e:?}"));
        assert_eq!(kept["field_language"], stored["field_language"]);

        // And the item service saves the chosen language; presave leaves it.
        let saved = items
            .update(
                item.id,
                trovato_kernel::models::UpdateItem {
                    title: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::Value::Object(chosen)),
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &host::background(&pool).await,
            )
            .await
            .unwrap()
            .expect("the conference exists");
        assert_eq!(saved.fields["field_language"], "it");

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item.id)
            .execute(&pool)
            .await
            .unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE id = $1) \
                  + (SELECT count(*) FROM item_revision WHERE item_id = $1)",
        )
        .bind(item.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");
    });
}

/// P16 on the add form. A new conference whose author leaves the language
/// selector alone has its language detected, as one created any other way does:
/// the selector starts on the kernel's "- Select -", which posts an empty value,
/// and `tap_item_presave` detects an empty language from the title and
/// description. An Italian conference saved through the untouched form is
/// stored as Italian, not as the site default.
///
/// Driven through the same kernel pieces as the edit form's test above: the add
/// form `FormBuilder` builds, `tap_form_alter`, the kernel's submission builder
/// over the post a browser sends, and the item service, which runs presave.
/// The conference it creates is deleted before it ends, and a leftover count
/// proves it.
#[test]
fn a_new_conference_left_on_the_selector_s_default_has_its_language_detected() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);

        let registry = trovato_kernel::content::ContentTypeRegistry::new(
            pool.clone(),
            std::time::Duration::from_secs(60),
            std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
        );
        let conference = registry
            .get_or_load("conference")
            .await
            .unwrap()
            .expect("demo/config declares the conference type");
        let built = trovato_kernel::content::FormBuilder::new(conference.clone())
            .build_add_form("/item/add/conference");
        assert!(
            built.elements.contains_key("field_language"),
            "the kernel's add form has no field_language to alter"
        );
        let altered = alter(&pool, &disp, &built, "create conference content").await;
        let select = serde_json::to_value(&altered.elements["field_language"]).unwrap();
        assert_eq!(select["type"], "select", "{select}");
        assert_eq!(select["default_value"], "", "{select}");
        assert_eq!(select["required"], false, "{select}");

        // The post a browser sends for the untouched selector: its first option,
        // the empty "- Select -". The fixture's title is Italian on its own; its
        // description is left out because the form takes it as block editor
        // data, not plain text.
        let f = fixture("italian-conference");
        let shown = |name: &str| f.fields[name].as_str().unwrap_or_default().to_string();
        let posted = trovato_kernel::content::submission::PostedForm(vec![
            ("title".to_string(), f.title.clone()),
            ("field_start_date".to_string(), shown("field_start_date")),
            ("field_end_date".to_string(), shown("field_end_date")),
            ("field_city".to_string(), shown("field_city")),
            ("field_country".to_string(), shown("field_country")),
            ("field_language".to_string(), String::new()),
        ]);
        let fields = trovato_kernel::content::submission::build_item_fields(
            None,
            &conference,
            &altered.rendered_inputs(),
            &posted,
            &["plain_text".to_string()],
        )
        .unwrap_or_else(|e| panic!("the kernel refused the post: {e:?}"));
        let item = host::create_conference(
            &pool,
            &items,
            &f.title,
            None,
            serde_json::Value::Object(fields),
        )
        .await;
        assert_eq!(
            item.fields["field_language"], "it",
            "an Italian conference saved through the untouched selector was not detected"
        );

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item.id)
            .execute(&pool)
            .await
            .unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM item WHERE id = $1) \
                  + (SELECT count(*) FROM item_revision WHERE item_id = $1)",
        )
        .bind(item.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "the test left rows behind");
    });
}

/// The view path renders the badge from the stored language and links both
/// languages at routes the kernel serves.
#[test]
fn each_conference_renders_its_language_badge_and_switcher() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let reader = host::visitor(&pool, &["access content"]).await;

        for (name, lang, label) in [
            ("italian-conference", "it", "Italiano"),
            ("english-conference", "en", "English"),
        ] {
            let f = fixture(name);
            let item = host::create_conference(&pool, &items, &f.title, None, f.fields).await;
            let (_, rendered) = items
                .load_for_view(item.id, &reader)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(rendered.len(), 1, "{name}: {rendered:?}");
            let html = &rendered[0];
            assert!(
                html.contains(&format!(
                    "<span class=\"lang-badge\" lang=\"{lang}\">{label}</span>"
                )),
                "{name}: {html}"
            );
            let id = item.id;
            assert!(
                html.contains(&format!("href=\"/item/{id}\"")),
                "{name}: {html}"
            );
            assert!(
                html.contains(&format!("href=\"/it/item/{id}\"")),
                "{name}: {html}"
            );
        }
    });
}

fn queue_request(page: usize) -> String {
    let page = page.to_string();
    serde_json::json!({
        "callback": "translation_queue",
        "method": "GET",
        "path": "/admin/content/ritrovo-translate/translations",
        "params": {},
        "query": {"page": page},
        "body": "",
        "user_id": "00000000-0000-0000-0000-000000000000",
        "authenticated": true,
        "csrf_token": "",
    })
    .to_string()
}

async fn queue_html(
    pool: &PgPool,
    disp: &std::sync::Arc<trovato_kernel::tap::TapDispatcher>,
) -> String {
    queue_page(pool, disp, 1).await
}

async fn queue_page(
    pool: &PgPool,
    disp: &std::sync::Arc<trovato_kernel::tap::TapDispatcher>,
    page: usize,
) -> String {
    let out = host::dispatch(
        pool,
        disp,
        PLUGIN,
        "tap_page",
        &queue_request(page),
        host::background(pool).await,
        host::offline_client(),
    )
    .await;
    let response = host::json(&out);
    assert_eq!(response["status"], 200, "{response}");
    response["body"].as_str().unwrap().to_string()
}

/// The queue lists upcoming conferences with no translation in the other
/// language, each linked to the kernel's translate screen in the right target,
/// and a translation saved through the kernel's own writer takes it off.
#[test]
fn the_queue_lists_what_needs_translating_and_drops_what_the_kernel_saved() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        kernel_translation_table(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);

        let f = fixture("english-conference");
        let english = host::create_conference(&pool, &items, &f.title, None, f.fields).await;
        let f = fixture("italian-conference");
        let italian = host::create_conference(&pool, &items, &f.title, None, f.fields).await;
        // The importer writes the item's own language column; ItemService::create
        // is handed none here, so set it the way the importer would.
        sqlx::query("UPDATE item SET language = 'it' WHERE id = $1")
            .bind(italian.id)
            .execute(&pool)
            .await
            .unwrap();
        let past = host::create_conference(
            &pool,
            &items,
            "Long Gone Conf",
            None,
            serde_json::json!({"field_start_date": "2001-01-01", "field_end_date": "2001-01-02"}),
        )
        .await;

        let html = queue_html(&pool, &disp).await;
        assert!(
            html.contains(&format!(
                "href=\"/admin/content/{}/translate/it\"",
                english.id
            )),
            "{html}"
        );
        assert!(
            html.contains(&format!(
                "href=\"/admin/content/{}/translate/en\"",
                italian.id
            )),
            "{html}"
        );
        assert!(
            !html.contains(&past.id.to_string()),
            "a past conference is queued: {html}"
        );
        assert!(html.contains("data-total=\"2\""), "{html}");

        items
            .save_translation(
                english.id,
                "it",
                "Giornata del software libero",
                &serde_json::json!({}),
                &host::background(&pool).await,
            )
            .await
            .unwrap();
        let html = queue_html(&pool, &disp).await;
        assert!(
            !html.contains(&english.id.to_string()),
            "still queued after saving: {html}"
        );
        assert!(html.contains(&italian.id.to_string()), "{html}");
        assert!(html.contains("data-total=\"1\""), "{html}");
    });
}

/// The conferences waiting for a translation as SQL over the kernel's tables has
/// them, which is what the queue read before those tables were closed: by start
/// date, then title as the database sorts it, then id.
const IN_ORDER: &str = "\
SELECT i.id::text, i.title FROM item i \
WHERE i.type = 'conference' \
  AND COALESCE(i.fields->>'field_start_date', '') >= to_char(now(), 'YYYY-MM-DD') \
  AND NOT EXISTS ( \
    SELECT 1 FROM item_translation t \
    WHERE t.item_id = i.id \
      AND t.language = CASE WHEN i.language = 'it' THEN 'en' ELSE 'it' END) \
  AND NOT EXISTS ( \
    SELECT 1 FROM ritrovo_translation_draft d \
    WHERE $1 AND d.item_id = i.id \
      AND d.language = CASE WHEN i.language = 'it' THEN 'en' ELSE 'it' END) \
ORDER BY i.fields->>'field_start_date', i.title, i.id";

async fn in_order(pool: &PgPool, undrafted_only: bool) -> Vec<(String, String)> {
    sqlx::query_as(IN_ORDER)
        .bind(undrafted_only)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Every page of the queue, and the conferences cron drafts next, are in the
/// database's own order whatever the titles hold, over more conferences on one
/// day than a page or a `query` call has. Some are ones no tap told the plugin
/// of, as `trovato config import` writes them.
#[test]
fn the_queue_and_the_drafts_follow_the_database_s_order() {
    serial(async {
        let pool = host::fresh_pool().await;
        let recorder = drafting_with_scripted_provider(&pool).await;
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let names = [
            "Zeta",
            "zeta",
            "\u{c9}cole",
            "ecole",
            "\u{d8}redev",
            "Oredev",
            "\u{141}\u{f3}d\u{17a} JUG",
            "Lodz",
            "C++ Days",
            "C Days",
            "c-days",
            ".NET Conf",
            "NET Conf",
            "3D Web",
            "30 Days",
            "@Scale",
            "Scale",
            "\u{df}eta",
            "ss eta",
            "\u{201c}Quoted\u{201d}",
            "Quoted",
            "O'Reilly",
            "OReilly",
            "a b",
            "ab",
            "\u{0434}\u{0435}\u{0432}",
            "\u{65e5}\u{672c}",
            "Zeta",
        ];
        // Made from the last title to the first, so the ids run against them.
        for n in (0..140).rev() {
            let name = names[n % names.len()];
            let title = if n < names.len() {
                name.to_string()
            } else {
                format!("{name} {}", n / 30)
            };
            let day = if n % 7 == 0 {
                "2099-02-01"
            } else {
                "2099-03-01"
            };
            let stage = (n % 3 == 0).then_some(host::INCOMING_STAGE);
            let fields = serde_json::json!({"field_start_date": day});
            host::create_conference(&pool, &items, &title, stage, fields).await;
        }
        let live: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE type = 'conference' AND stage_id::text = $1 ORDER BY id LIMIT 4",
        )
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID.to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
        // Unknown to the index; renamed and moved to another day behind its back.
        for (sql, id) in [
            (
                "DELETE FROM ritrovo_translate_conference WHERE item_id = $1",
                live[0],
            ),
            ("UPDATE item SET title = 'Aardvark' WHERE id = $1", live[1]),
            (
                "UPDATE item SET fields = fields || '{\"field_start_date\": \"2099-02-15\"}' WHERE id = $1",
                live[2],
            ),
        ] {
            sqlx::query(sql).bind(id).execute(&pool).await.unwrap();
        }

        let expected = in_order(&pool, false).await;
        assert_eq!(expected.len(), 141, "and the one the setup made");
        for (n, some) in expected.chunks(50).enumerate() {
            let html = queue_page(&pool, &disp, n + 1).await;
            assert!(html.contains("data-total=\"141\""), "{html}");
            let shown: Vec<&str> = html
                .split("<tr data-item=\"")
                .skip(1)
                .map(|row| row.split('"').next().unwrap())
                .collect();
            let ids: Vec<&str> = some.iter().map(|(id, _)| id.as_str()).collect();
            assert_eq!(shown, ids, "page {}", n + 1);
        }
        assert!(!queue_page(&pool, &disp, 4).await.contains("data-item"));

        // The first has a draft into its other language, the second only one into
        // a language it is not to be translated into.
        for (id, language) in [(&expected[0].0, "it"), (&expected[1].0, "en")] {
            sqlx::query(
                "INSERT INTO ritrovo_translation_draft (item_id, language, title, fields, model, created) \
                 VALUES ($1::uuid, $2, 'Bozza', '{}', 'm', 0)",
            )
            .bind(id)
            .bind(language)
            .execute(&pool)
            .await
            .unwrap();
        }
        let next = in_order(&pool, true).await;
        assert_eq!(next[0], expected[1]);
        for _ in 0..3 {
            recorder.push(
                trovato_kernel::services::ai_tools::scripted_provider::Scripted::ok(
                    ai::anthropic_reply(r#"{"title": "Bozza", "description": ""}"#, 10, 10),
                ),
            );
        }
        ai::set_fake_keys();
        let ran = cron_as(&pool, host::background(&pool).await).await;
        ai::unset_keys();
        switch_drafting_off(&pool).await;
        assert_eq!(ran["drafted"], 3, "{ran}");
        let left = in_order(&pool, true).await;
        assert_eq!(left, next[3..], "cron did not draft the first three");

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
    });
}

async fn cron(
    pool: &PgPool,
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

/// Off by default; on, with no provider configured, it stores nothing.
///
/// The second half is what an operator who flips the switch before configuring
/// a provider gets: a cycle that reports its failures and writes no draft. It
/// is also the proof that no test here reaches a model, because none exists.
#[test]
fn drafting_is_off_by_default_and_drafts_nothing_without_a_provider() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        kernel_translation_table(&pool).await;
        sqlx::query("DELETE FROM ritrovo_translation_draft")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "DELETE FROM site_config WHERE key = 'plugin.ritrovo_translate.assist_enabled'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let disp = host::dispatcher(PLUGIN);
        let items = host::items(&pool, &disp);
        let f = fixture("english-conference");
        host::create_conference(&pool, &items, &f.title, None, f.fields).await;

        assert_eq!(
            cron(&pool, &disp).await,
            serde_json::json!({"status": "off"})
        );

        sqlx::query(
            "INSERT INTO site_config (key, value) VALUES ('plugin.ritrovo_translate.assist_enabled', '\"1\"') \
             ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .execute(&pool)
        .await
        .unwrap();
        let ran = cron(&pool, &disp).await;
        sqlx::query(
            "DELETE FROM site_config WHERE key = 'plugin.ritrovo_translate.assist_enabled'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(ran["status"], "ran", "{ran}");
        assert_eq!(ran["drafted"], 0, "{ran}");
        assert_eq!(ran["failed"], 1, "{ran}");
        let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM ritrovo_translation_draft")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(drafts, 0);
    });
}

// ===========================================================================
// ai_request, through Ritrovo's own AI configuration (A9b, 31.2 to 31.4)
// ===========================================================================
//
// The drafting job is the one place Ritrovo's own code calls the kernel's
// `ai_request`. These tests run it against `demo/config`'s providers, defaults,
// budgets and prices, with the providers' `base_url` pointed at the kernel's
// scripted provider (`tests/host/ai.rs`), so no model is called and every
// request the kernel sent can be read back.
//
// `tap_cron` normally runs as the kernel's background principal. The refusal
// and budget tests dispatch it as a person instead, because that is the only
// way to put Ritrovo's one `ai_request` call in front of the per-person gate:
// the kernel chooses the gate by the principal (`authorize_ai_request`,
// `crates/kernel/src/host/ai.rs`), not by the tap.

/// A drafting setup: the plugin, the demo config, one upcoming English
/// conference with no draft, the switch on, and the scripted provider in place
/// of Ritrovo's two.
async fn drafting_with_scripted_provider(
    pool: &PgPool,
) -> trovato_kernel::services::ai_tools::scripted_provider::Recorder {
    clean_install(pool).await;
    kernel_translation_table(pool).await;
    for sql in [
        "DELETE FROM ritrovo_translation_draft",
        "DELETE FROM ai_usage_log",
        "INSERT INTO site_config (key, value) VALUES ('plugin.ritrovo_translate.assist_enabled', '\"1\"') \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
    let disp = host::dispatcher(PLUGIN);
    let f = fixture("english-conference");
    host::create_conference(pool, &host::items(pool, &disp), &f.title, None, f.fields).await;

    let (url, recorder) = trovato_kernel::services::ai_tools::scripted_provider::start().await;
    ai::point_providers_at(pool, &url).await;
    recorder
}

async fn switch_drafting_off(pool: &PgPool) {
    sqlx::query("DELETE FROM site_config WHERE key = 'plugin.ritrovo_translate.assist_enabled'")
        .execute(pool)
        .await
        .unwrap();
}

/// `tap_cron`, as `user`, with the kernel's AI services bound as a server
/// binds them.
async fn cron_as(pool: &PgPool, user: UserContext) -> serde_json::Value {
    let disp = host::dispatcher(PLUGIN);
    let state = trovato_kernel::tap::RequestState::new(user, ai::services(pool, &disp));
    let output = disp
        .dispatch_to_plugin(
            "tap_cron",
            &serde_json::json!({"timestamp": host::now()}).to_string(),
            PLUGIN,
            state,
        )
        .await
        .unwrap_or_else(|| panic!("{PLUGIN} did not answer tap_cron"))
        .output;
    host::json(&output)
}

async fn draft_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM ritrovo_translation_draft")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Anonymous, and a signed-in person without `use ai`, are refused by the
/// kernel before any provider is asked, and the job says so and stores nothing.
#[test]
fn ai_request_refuses_a_caller_without_use_ai_before_asking_any_provider() {
    serial(async {
        let pool = host::fresh_pool().await;
        let recorder = drafting_with_scripted_provider(&pool).await;
        recorder.push(
            trovato_kernel::services::ai_tools::scripted_provider::Scripted::ok(
                ai::anthropic_reply(r#"{"title": "never", "description": ""}"#, 1, 1),
            ),
        );

        // A visitor as the site has them: the job finds the conference by what its
        // caller may see, so one with no permission at all would find none to draft.
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let without_use_ai = [
            anonymous,
            host::visitor(&pool, &["access content", "use ai chat"]).await,
        ];
        let mut answers = Vec::new();
        for user in without_use_ai {
            answers.push(cron_as(&pool, user).await);
        }
        switch_drafting_off(&pool).await;

        for ran in answers {
            assert_eq!(ran["status"], "ran", "{ran}");
            assert_eq!(ran["drafted"], 0, "{ran}");
            assert_eq!(ran["failed"], 1, "{ran}");
        }
        assert_eq!(recorder.request_count(), 0, "a provider was asked");
        assert_eq!(draft_count(&pool).await, 0);
    });
}

/// The draft goes out through `ai_request` to Ritrovo's default chat provider
/// with Ritrovo's chat model and no `temperature` (the newest models refuse a
/// request that carries one), comes back as a stored draft, and lands in the
/// kernel's usage log with a price from `ai_pricing`. The fake key is set, and
/// appears in no draft, no log line and no stored row.
#[test]
fn a_draft_goes_through_ai_request_with_ritrovo_s_model_no_temperature_and_a_priced_usage_row() {
    serial(async {
        let log_before = ai::captured_log().len();
        let pool = host::fresh_pool().await;
        let recorder = drafting_with_scripted_provider(&pool).await;
        recorder.push(trovato_kernel::services::ai_tools::scripted_provider::Scripted::ok(
            ai::anthropic_reply(
                r#"{"title": "Giornata Open Source per la comunità italiana", "description": "Una giornata sul software libero."}"#,
                1200,
                80,
            ),
        ));
        ai::set_fake_keys();
        let ran = cron_as(&pool, host::background(&pool).await).await;
        ai::unset_keys();
        switch_drafting_off(&pool).await;

        assert_eq!(ran["drafted"], 1, "{ran}");
        let sent = recorder.requests();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["model"], ai::CHAT_MODEL, "{}", sent[0]);
        assert!(
            sent[0].get("temperature").is_none(),
            "the request carried a temperature: {}",
            sent[0]
        );

        let (title, model): (String, String) =
            sqlx::query_as("SELECT title, model FROM ritrovo_translation_draft")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(title, "Giornata Open Source per la comunità italiana");
        assert_eq!(model, ai::CHAT_MODEL);

        let (plugin, provider, total, cost): (String, String, i32, Option<f64>) = sqlx::query_as(
            "SELECT plugin_name, provider_id, total_tokens, cost_estimate FROM ai_usage_log",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(plugin, PLUGIN);
        assert_eq!(provider, ai::ANTHROPIC_PROVIDER);
        assert_eq!(total, 1280);
        let cost = cost.expect("the call was priced from ai_pricing");
        assert!(cost > 0.0 && cost < 0.01, "{cost}");

        let log = ai::captured_log()[log_before..].to_string();
        let stored = ai::stored_ai_text(&pool).await;
        for key in [ai::FAKE_ANTHROPIC_KEY, ai::FAKE_OPENAI_KEY] {
            assert!(!log.contains(key), "a log line carries the key");
            assert!(!stored.contains(key), "a stored row carries the key");
        }
    });
}

/// Ritrovo's daily budgets, in deny mode: a member who has spent the
/// authenticated role's 20,000 tokens on the chat provider today is refused
/// without a provider call; an editor with the same spend is under the editor
/// role's 100,000 and goes through.
#[test]
fn the_daily_budget_stops_a_member_at_20000_tokens_and_lets_an_editor_past_it() {
    serial(async {
        let pool = host::fresh_pool().await;
        let recorder = drafting_with_scripted_provider(&pool).await;
        host::create_demo_users(&pool).await;
        let budgets =
            trovato_kernel::services::ai_token_budget::AiTokenBudgetService::new(pool.clone());
        let mut users = Vec::new();
        for name in ["viewer_carol", "editor_alice"] {
            let user = host::visitor_named(&pool, name).await;
            assert!(
                user.has_permission("use ai") && user.has_permission("use ai chat"),
                "{name} does not hold use ai and use ai chat"
            );
            budgets
                .record_usage(
                    &pool,
                    trovato_kernel::services::ai_token_budget::UsageLogEntry {
                        user_id: Some(user.id),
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
            users.push(user);
        }
        recorder.push(
            trovato_kernel::services::ai_tools::scripted_provider::Scripted::ok(
                ai::anthropic_reply(r#"{"title": "Bozza", "description": ""}"#, 10, 5),
            ),
        );

        let member = cron_as(&pool, users[0].clone()).await;
        assert_eq!(member["failed"], 1, "{member}");
        assert_eq!(
            recorder.request_count(),
            0,
            "the member's call reached a provider"
        );

        let editor = cron_as(&pool, users[1].clone()).await;
        switch_drafting_off(&pool).await;
        assert_eq!(editor["drafted"], 1, "{editor}");
        assert_eq!(recorder.request_count(), 1);
    });
}
