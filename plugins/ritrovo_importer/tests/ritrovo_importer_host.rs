#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ritrovo_importer` on the real kernel, end to end, without the internet.
//!
//! The unit tests in `src/lib.rs` settle validation, slugs and HTML escaping. What
//! is asserted here only shows up with a host involved:
//!
//! - the kernel installs and enables the module and accepts its `api_version`;
//! - its migrations apply through the kernel's runner, and again as a no-op;
//! - `tap_install` resolves the topic taxonomy, fetches confs.tech and queues the
//!   batches, through the kernel's `http` and `queue` host functions;
//! - the kernel's queue drain runs `tap_queue_worker` over those batches and the
//!   conferences land, with a second topic merged into a conference two topic
//!   files both list;
//! - replaying the import changes nothing;
//! - the two admin screens answer 401 to an anonymous visitor and 200, with the
//!   HTML they say they serve, to an administrator, through the kernel's router.
//!
//! confs.tech is served from `tests/fixtures/confs-tech/` by
//! [`host::FixtureServer`]; see there for how the unmodified plugin's real URL
//! reaches a local file.
//!
//! Needs Postgres (`DATABASE_URL`), Redis (`REDIS_URL`, for the admin-screen
//! sessions) and the assembled overlay:
//!
//! ```text
//! cargo build --target wasm32-wasip1 --release && scripts/assemble-overlay.sh
//! ```

#[path = "../../../tests/host/mod.rs"]
mod host;

use std::sync::Arc;

use sqlx::PgPool;
use trovato_kernel::cron::CronService;
use trovato_kernel::models::{CreateTag, Tag};

use host::{FixtureServer, serial};

const PLUGIN: &str = "ritrovo_importer";

/// The host and path prefix the plugin's `DATA_BASE_URL` names.
const UPSTREAM_HOST: &str = "raw.githubusercontent.com";
const UPSTREAM_PREFIX: &str = "/tech-conferences/conference-data/main/conferences";

/// The 25 confs.tech topics the plugin walks, per year.
const TOPIC_COUNT: usize = 25;

/// How many of the 25 confs.tech feeds `data/confs-tech-topics.json` points at a
/// term in Ritrovo's topic tree. Three do not: the brief's tree has no General,
/// Open Source or Testing term. `tap_install` resolves one term per mapped feed,
/// counting the two that both point at Mobile separately, so it reports 22.
const MAPPED_TERMS: i64 = 22;

/// What the fixture files hold. `rust.json` and `data.json` are upstream
/// verbatim; `css.json` repeats one `rust.json` conference and adds one the
/// importer must reject. See `tests/fixtures/confs-tech/README.md`.
const RUST_CONFERENCES: i64 = 5;
const DATA_CONFERENCES: i64 = 98;
const DISTINCT_VALID_CONFERENCES: i64 = RUST_CONFERENCES + DATA_CONFERENCES;
/// `rust.json` is one batch, `data.json` two (50 per batch), `css.json` one.
const FIXTURE_BATCHES: i64 = 4;

async fn fixtures() -> FixtureServer {
    FixtureServer::start(
        UPSTREAM_HOST,
        UPSTREAM_PREFIX,
        host::repo_root().join("plugins/ritrovo_importer/tests/fixtures/confs-tech"),
    )
    .await
}

/// The importer installed, and none of its work left over from a previous test.
async fn clean_install(pool: &PgPool) {
    host::install_and_enable(pool, PLUGIN)
        .await
        .unwrap_or_else(|e| panic!("install {PLUGIN}: {e}"));
    for sql in [
        "DELETE FROM item WHERE type = 'conference'",
        "DELETE FROM ritrovo_state",
        "DELETE FROM plugin_queue WHERE plugin_name = 'ritrovo_importer'",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
    // Before `tap_install`, as in the demo: the plugin resolves the topic terms
    // by label once, at install, and caches the ids.
    host::import_demo_config(pool).await;
}

async fn run_tap_install(pool: &PgPool, server: &FixtureServer) -> serde_json::Value {
    let disp = host::dispatcher(PLUGIN);
    host::json(
        &host::dispatch(
            pool,
            &disp,
            PLUGIN,
            "tap_install",
            "{}",
            host::background(pool).await,
            server.client(),
        )
        .await,
    )
}

/// Drain the plugin queue the way the cron route does, until nothing is left
/// to claim, and return the totals.
async fn drain(pool: &PgPool) -> trovato_kernel::cron::QueueDrainStats {
    // The drain itself never touches Redis; `CronService` holds a client for the
    // kernel's other queues, and opening one does not connect.
    let redis = redis::Client::open(host::redis_url()).unwrap();
    let mut cron = CronService::new(redis, pool.clone());
    cron.set_tap_dispatcher(host::dispatcher(PLUGIN));
    cron.set_item_service(host::background_items(pool, &host::dispatcher(PLUGIN)));
    cron.set_gather_service(host::background_gather(pool, &host::dispatcher(PLUGIN)));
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

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

async fn queued(pool: &PgPool) -> i64 {
    count(
        pool,
        "SELECT count(*) FROM plugin_queue WHERE plugin_name = 'ritrovo_importer'",
    )
    .await
}

async fn conferences(pool: &PgPool) -> i64 {
    count(pool, "SELECT count(*) FROM item WHERE type = 'conference'").await
}

async fn topics_of(pool: &PgPool, title: &str) -> Vec<String> {
    let topics: serde_json::Value = sqlx::query_scalar(
        "SELECT fields->'field_topics' FROM item WHERE type = 'conference' AND title = $1",
    )
    .bind(title)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("no conference titled {title}: {e}"));
    let mut topics: Vec<String> = topics
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect();
    topics.sort();
    topics
}

// ===========================================================================
// Install, enable, migrations
// ===========================================================================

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

        // Loading is where the kernel compiles the module and checks its imports
        // against `[capabilities] host_interfaces`, in both directions.
        let disp = host::dispatcher(PLUGIN);
        let compiled = disp.runtime().get_plugin(PLUGIN).unwrap();
        compiled
            .info
            .check_api_compatibility()
            .unwrap_or_else(|e| panic!("{e:#}"));
        for tap in [
            "tap_install",
            "tap_perm",
            "tap_menu",
            "tap_page",
            "tap_cron",
            "tap_queue_info",
            "tap_queue_worker",
        ] {
            assert!(
                disp.registry()
                    .get_handlers(tap)
                    .iter()
                    .any(|h| h.plugin.info.name == PLUGIN),
                "{tap} is not registered"
            );
        }
    });
}

#[test]
fn the_migrations_apply_and_apply_again_as_a_no_op() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::uninstall(&pool, PLUGIN).await;
        sqlx::raw_sql(
            "DROP TABLE IF EXISTS ritrovo_state; \
             DROP TABLE IF EXISTS ritrovo_importer_tile; \
             DROP INDEX IF EXISTS uniq_item_conference_source_id;",
        )
        .execute(&pool)
        .await
        .unwrap();

        let first = host::run_migrations(&pool, PLUGIN).await;
        assert_eq!(
            first,
            [
                "migrations/001_create_ritrovo_state.sql",
                "migrations/002_dedup_conferences.sql",
                "migrations/003_remove_conferences_alias.sql",
                "migrations/004_restore_blanked_source_ids.sql",
                "migrations/005_backfill_has_cfp.sql",
                "migrations/006_drop_mirrored_titles.sql",
                "migrations/007_create_ritrovo_importer_tile.sql",
            ]
        );
        assert_eq!(host::applied_migrations(&pool, PLUGIN).await, first);

        assert!(
            host::run_migrations(&pool, PLUGIN).await.is_empty(),
            "the runner re-applied a recorded migration"
        );
        host::replay_migrations_raw(&pool, PLUGIN).await;

        // The index is what turns concurrent inserts of one conference into an
        // ON CONFLICT merge rather than a duplicate; without it the worker's
        // upsert is a SQL error.
        let index = count(
            &pool,
            "SELECT count(*) FROM pg_indexes WHERE indexname = 'uniq_item_conference_source_id'",
        )
        .await;
        assert_eq!(index, 1);
    });
}

// ===========================================================================
// The import
// ===========================================================================

#[test]
fn tap_install_resolves_the_taxonomy_fetches_confs_tech_and_queues_the_batches() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;

        let report = run_tap_install(&pool, &server).await;

        assert_eq!(report["status"], "ok", "{report}");
        assert_eq!(report["errors"], 0, "{report}");
        assert_eq!(report["queued"], FIXTURE_BATCHES, "{report}");
        assert_eq!(report["discovered_terms"], MAPPED_TERMS, "{report}");
        assert_eq!(queued(&pool).await, FIXTURE_BATCHES);

        // Every request went to the one upstream path, once per topic per year
        // from 2015 through the current year, and nowhere else.
        let current_year: i64 = count(&pool, "SELECT EXTRACT(YEAR FROM now())::bigint").await;
        let requests = server.requests();
        assert_eq!(
            requests.len() as i64,
            (current_year - 2015 + 1) * TOPIC_COUNT as i64,
            "unexpected request count: {requests:?}"
        );
        assert!(
            requests.iter().all(|p| p.starts_with(UPSTREAM_PREFIX)),
            "a request left the upstream path: {requests:?}"
        );
        assert!(requests.contains(&format!("{UPSTREAM_PREFIX}/2026/rust.json")));

        // ETags are kept for the files that existed, so cron can ask for changes
        // only; and the resolved term ids are cached for the worker.
        let etags = count(
            &pool,
            "SELECT count(*) FROM ritrovo_state WHERE name LIKE 'etag.%.2026'",
        )
        .await;
        assert_eq!(etags, 3);
        let rust_term: String =
            sqlx::query_scalar("SELECT value FROM ritrovo_state WHERE name = 'topic_term.rust'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(rust_term, host::topic_term(&pool, "Rust").await);
    });
}

#[test]
fn the_queue_worker_drains_the_fixture_batches_into_conferences() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;

        let stats = drain(&pool).await;

        assert_eq!(stats.succeeded, FIXTURE_BATCHES as u64, "{stats:?}");
        assert_eq!(stats.retried, 0, "{stats:?}");
        assert_eq!(stats.dead_lettered, 0, "{stats:?}");
        assert_eq!(queued(&pool).await, 0, "the queue did not drain");

        // Every valid conference, once. The backwards-dated entry is rejected.
        assert_eq!(conferences(&pool).await, DISTINCT_VALID_CONFERENCES);
        assert_eq!(
            count(
                &pool,
                "SELECT count(*) FROM item WHERE type = 'conference' AND title LIKE 'Backwards%'"
            )
            .await,
            0
        );

        // TokioConf is in rust.json and css.json: one Item, both topics.
        assert_eq!(
            count(
                &pool,
                "SELECT count(*) FROM item WHERE type = 'conference' AND title = 'TokioConf'"
            )
            .await,
            1
        );
        let mut both = vec![
            host::topic_term(&pool, "Rust").await,
            host::topic_term(&pool, "CSS").await,
        ];
        both.sort();
        assert_eq!(topics_of(&pool, "TokioConf").await, both);

        // What an imported conference looks like: published, on Live, with the
        // source fields and a stable source id.
        let row: (i16, String, serde_json::Value) = sqlx::query_as(
            "SELECT status, stage_id::text, fields FROM item \
             WHERE type = 'conference' AND title = 'TokioConf'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.0, 1);
        // Incoming, not Live: an import is unreviewed by definition, and the
        // brief's pipeline starts there. The stage uuid is Ritrovo's own, from
        // demo/config/stage.*.yml, because the SDK exports only Live.
        assert_eq!(row.1, "0193a5a0-0000-7000-8000-000000000002");
        assert_eq!(row.2["field_start_date"], "2026-04-20");
        assert_eq!(row.2["field_cfp_end_date"], "2025-12-08");
        assert_eq!(row.2["field_city"], "Portland, OR");
        assert_eq!(row.2["field_source_id"], "tokioconf-2026-04-20-portland-or");

        // Every one was created through the item service: by the kernel's
        // `system` account, on Incoming, with a first revision.
        let created: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
             WHERE i.type = 'conference' AND i.author_id = $1 AND i.stage_id = $2::uuid \
               AND r.log = 'Imported from confs.tech'",
        )
        .bind(host::background(&pool).await.id)
        .bind(host::INCOMING_STAGE)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(created, DISTINCT_VALID_CONFERENCES);
    });
}

/// A failed read of the topics at install costs no conference its topic: a batch
/// whose term is not known yet reads them itself, and while it cannot it is retried
/// whole. Importing it untagged would leave it so, since a file that does not change
/// upstream is not fetched again.
#[test]
fn a_batch_that_cannot_read_the_topics_is_retried_and_then_tags_its_conferences() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;

        sqlx::query("ALTER VIEW category_tag_hierarchy RENAME TO category_tag_hierarchy_away")
            .execute(&pool)
            .await
            .unwrap();
        let report = run_tap_install(&pool, &server).await;
        let stats = drain(&pool).await;
        sqlx::query("ALTER VIEW category_tag_hierarchy_away RENAME TO category_tag_hierarchy")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(report["discovered_terms"], 0, "{report}");
        assert_eq!(report["queued"], FIXTURE_BATCHES, "{report}");
        assert_eq!(
            (stats.succeeded, stats.retried),
            (0, FIXTURE_BATCHES as u64),
            "{stats:?}"
        );
        assert_eq!(conferences(&pool).await, 0);
        let reason: String =
            sqlx::query_scalar("SELECT value FROM ritrovo_state WHERE name = 'failed.rust.2026'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(reason.contains("topics_unreadable"), "{reason}");

        // The kernel waits before a retry; the test does not.
        sqlx::query(
            "UPDATE plugin_queue SET next_attempt_at = 0 WHERE plugin_name = 'ritrovo_importer'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let stats = drain(&pool).await;
        assert_eq!(stats.succeeded, FIXTURE_BATCHES as u64, "{stats:?}");
        assert_eq!(conferences(&pool).await, DISTINCT_VALID_CONFERENCES);
        let untagged = count(
            &pool,
            "SELECT count(*) FROM item WHERE type = 'conference' \
             AND jsonb_array_length(fields->'field_topics') = 0",
        )
        .await;
        assert_eq!(untagged, 0, "a conference was imported without its topic");
        let rust = host::topic_term(&pool, "Rust").await;
        assert!(topics_of(&pool, "RustConf").await.contains(&rust));
    });
}

/// A batch that cannot read the site's languages is retried whole. Importing it
/// anyway would store its Italian conference as an English record for good.
#[test]
fn a_batch_that_cannot_read_the_languages_is_retried_and_then_records_them() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ('ritrovo_importer', 'ritrovo_import', $1, $2)",
        )
        .bind(serde_json::json!({
            "topic": "rust",
            "year": 2027,
            "conferences": serde_json::json!([{
                "name": "Giornata Quoll",
                "url": "https://giornata-quoll.example",
                "startDate": "2027-03-01",
                "endDate": "2027-03-02",
                "city": "Torino",
                "country": "Italy",
                "locales": "IT",
            }]).to_string(),
        }))
        .bind(host::now())
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query("ALTER TABLE language RENAME TO language_away")
            .execute(&pool)
            .await
            .unwrap();
        let stats = drain(&pool).await;
        sqlx::query("ALTER TABLE language_away RENAME TO language")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!((stats.succeeded, stats.retried), (0, 1), "{stats:?}");
        assert_eq!(conferences(&pool).await, 0);

        // The kernel waits before a retry; the test does not.
        sqlx::query(
            "UPDATE plugin_queue SET next_attempt_at = 0 WHERE plugin_name = 'ritrovo_importer'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let stats = drain(&pool).await;
        assert_eq!(stats.succeeded, 1, "{stats:?}");
        let language: String =
            sqlx::query_scalar("SELECT language FROM item WHERE title = 'Giornata Quoll'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(language, "it");

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(conferences(&pool).await, 0, "the test left rows behind");
        assert_eq!(queued(&pool).await, 0, "the test left a job behind");
    });
}

#[test]
fn replaying_the_import_adds_no_conference_and_no_duplicate() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;
        drain(&pool).await;
        let before: Vec<(String, String)> = sqlx::query_as(
            "SELECT id::text, fields->>'field_source_id' FROM item \
             WHERE type = 'conference' ORDER BY 2",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(before.len() as i64, DISTINCT_VALID_CONFERENCES);

        // The whole install again, twice: every file fetched and queued, every
        // batch worked. Twice because one replay only updates; it is the replay
        // after an update that finds out whether the update kept the dedup key.
        for _ in 0..2 {
            let report = run_tap_install(&pool, &server).await;
            assert_eq!(report["queued"], FIXTURE_BATCHES, "{report}");
            let stats = drain(&pool).await;
            assert_eq!(stats.succeeded, FIXTURE_BATCHES as u64, "{stats:?}");
        }

        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT id::text, fields->>'field_source_id' FROM item \
             WHERE type = 'conference' ORDER BY 2",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            after, before,
            "a replay changed the set of conference Items"
        );
        let mut both = vec![
            host::topic_term(&pool, "Rust").await,
            host::topic_term(&pool, "CSS").await,
        ];
        both.sort();
        assert_eq!(topics_of(&pool, "TokioConf").await, both);
    });
}

/// The conference update merges `field_topics` with what the row holds when it
/// runs, not with what the batch read before it started.
///
/// Two batches for different topics of the same conference run at once, each
/// with the topics it read at its start. Here the row already holds A and B,
/// and the update arrives with A and C, as a batch that read only A and adds C
/// would send it. Writing that list as it stands would drop B. The statement is
/// the file the plugin runs, so this is the plugin's own update, and it has to
/// pass the kernel's raw-SQL guard as well as run.
#[test]
fn a_conference_update_keeps_topics_another_batch_added_since_it_read_them() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;

        const UPDATE_CONFERENCE_SQL: &str = include_str!("../src/update_conference.sql");
        let disp = host::dispatcher(PLUGIN);
        let policy = trovato_kernel::plugin::DbPolicy::derive(
            &disp.runtime().get_plugin(PLUGIN).unwrap().info,
            &host::plugin_dir(PLUGIN),
        );
        trovato_kernel::host::sql_guard::check_execute_raw(UPDATE_CONFERENCE_SQL, &policy)
            .unwrap_or_else(|e| panic!("the kernel's guard refuses the update: {e:?}"));

        let a = "0193a5a0-0001-7000-8000-00000000000a";
        let b = "0193a5a0-0001-7000-8000-00000000000b";
        let c = "0193a5a0-0001-7000-8000-00000000000c";
        let id = uuid::Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, stage_id, created, changed, fields, language) \
             VALUES ($1, 'conference', 'Topic Race Conf', 1, \
                     '00000000-0000-0000-0000-000000000000'::uuid, \
                     '0193a5a0-0000-7000-8000-000000000002'::uuid, $2, $2, $3, 'en')",
        )
        .bind(id)
        .bind(host::now())
        .bind(serde_json::json!({
            "field_source_id": "topic-race-conf-2027-03-01-online",
            "field_topics": [b, a],
        }))
        .execute(&pool)
        .await
        .unwrap();

        let stale = serde_json::json!({
            "field_source_id": "topic-race-conf-2027-03-01-online",
            "field_topics": [a, c],
        });
        let updated = sqlx::query(UPDATE_CONFERENCE_SQL)
            .bind("Topic Race Conf")
            .bind(host::now())
            .bind(stale.to_string())
            .bind(id.to_string())
            .bind("en")
            .bind("en")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(updated.rows_affected(), 1);

        let topics: serde_json::Value =
            sqlx::query_scalar("SELECT fields->'field_topics' FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            topics,
            serde_json::json!([a, b, c]),
            "the update lost a topic it had not read, or did not sort them"
        );

        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// A conference the batch did not know about, inserted by someone else before
/// this batch's own insert, is counted as updated and not as imported.
///
/// The batch carries the same conference twice. Neither copy is in the
/// conferences the worker read at its start, so it inserts the first, and the
/// unique index refuses the second, which the worker then finds and updates.
/// That is the path another worker's concurrent insert takes. One conference
/// exists afterwards, and the batch's report has to say one imported and one
/// updated, or the import's totals overstate what it added.
#[test]
fn a_conference_inserted_first_by_someone_else_is_counted_as_updated() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;

        let conference = serde_json::json!({
            "name": "Counted Once Conf",
            "url": "https://counted-once.example",
            "startDate": "2027-03-01",
            "endDate": "2027-03-02",
            "city": "Utrecht",
            "country": "Netherlands",
            "online": false,
        });
        let payload = serde_json::json!({
            "topic": "rust",
            "year": 2027,
            "conferences": serde_json::json!([conference, conference]).to_string(),
        });

        let disp = host::dispatcher(PLUGIN);
        let report = host::json(
            &host::dispatch(
                &pool,
                &disp,
                PLUGIN,
                "tap_queue_worker",
                &payload.to_string(),
                host::background(&pool).await,
                host::offline_client(),
            )
            .await,
        );

        assert_eq!(conferences(&pool).await, 1, "{report}");
        assert_eq!(report["imported"], 1, "{report}");
        assert_eq!(report["updated"], 1, "{report}");
        assert_eq!(report["invalid"], 0, "{report}");

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// An import that updates a conference is on that conference's page at once.
///
/// The update is a raw `UPDATE item` through `host::execute_raw`
/// (`update_conference.sql`), run by the queue worker the way cron drains it.
/// Since Trovato `1dc0467` (B95) that host call bumps the item cache's
/// generation (`crates/kernel/src/host/db.rs`), and every server clears the
/// item cache on its next 250 ms poll. The page is warmed first, and a write
/// from outside the kernel and every plugin, which bumps nothing, is the
/// control that shows the page really is served from the cache.
#[test]
fn an_import_update_is_on_the_page_at_once() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        clean_install(&pool).await;
        let app = host::app().await;

        let batch = |country: &str| {
            serde_json::json!({
                "topic": "rust",
                "year": 2027,
                "conferences": serde_json::json!([{
                    "name": "Cached Conf",
                    "url": "https://cached.example",
                    "startDate": "2027-03-01",
                    "endDate": "2027-03-02",
                    // The city is part of the dedup key, so what changes here is
                    // the country.
                    "city": "Utrecht",
                    "country": country,
                }]).to_string(),
            })
        };
        let import = |payload: serde_json::Value| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
                     VALUES ('ritrovo_importer', 'ritrovo_import', $1, $2)",
                )
                .bind(payload)
                .bind(host::now())
                .execute(&pool)
                .await
                .unwrap();
                let stats = app.state.cron().drain_plugin_queues().await.unwrap();
                assert_eq!(stats.succeeded, 1, "{stats:?}");
            }
        };
        import(batch("Firstland")).await;
        let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = 'Cached Conf'")
            .fetch_one(&pool)
            .await
            .unwrap();
        // Onto Live, where a visitor may read it.
        sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
            .bind(id)
            .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
            .execute(&pool)
            .await
            .unwrap();
        host::settle_cache_generations().await;

        let page = format!("/item/{id}");
        let warm = app.get(&page, "").await;
        assert_eq!(warm.status, 200, "{}", warm.body);
        assert!(warm.body.contains("Firstland"), "{}", warm.body);
        sqlx::query(
            "UPDATE item SET fields = fields || '{\"field_country\": \"Psqlland\"}' WHERE id = $1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        let cached = app.get(&page, "").await;
        assert!(
            cached.body.contains("Firstland"),
            "the page is not served from the cache, so this measures nothing"
        );

        import(batch("Secondland")).await;
        let start = std::time::Instant::now();
        loop {
            let read = app.get(&page, "").await;
            let elapsed = start.elapsed();
            assert!(
                elapsed <= trovato_kernel::cache::generation::SETTLE,
                "the import's update was not on the page within the kernel's settle bound"
            );
            if read.status == 200 && read.body.contains("Secondland") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(conferences(&pool).await, 0, "the test left rows behind");
        assert_eq!(queued(&pool).await, 0, "the test left a job behind");
    });
}

/// One batch with these conferences in it, through the real queue worker.
async fn import_batch(pool: &PgPool, conferences: serde_json::Value) -> serde_json::Value {
    let payload = serde_json::json!({
        "topic": "rust",
        "year": 2027,
        "conferences": conferences.to_string(),
    });
    host::json(
        &host::dispatch(
            pool,
            &host::dispatcher(PLUGIN),
            PLUGIN,
            "tap_queue_worker",
            &payload.to_string(),
            host::background(pool).await,
            host::offline_client(),
        )
        .await,
    )
}

async fn run_cron(pool: &PgPool) -> serde_json::Value {
    host::json(
        &host::dispatch(
            pool,
            &host::dispatcher(PLUGIN),
            PLUGIN,
            "tap_cron",
            &serde_json::json!({"timestamp": host::now()}).to_string(),
            host::background(pool).await,
            host::offline_client(),
        )
        .await,
    )
}

/// An item's own language is the one its conference is held in when the site has
/// that language, and the site's default when it has not, on a new conference and
/// on one imported again. The plugin cannot read which languages the site has, so
/// it finds out by saving.
#[test]
fn a_conference_is_recorded_in_its_language_only_if_the_site_has_it() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let german: i64 = count(&pool, "SELECT count(*) FROM language WHERE id = 'de'").await;
        assert_eq!(german, 0, "the demo's site has no German");

        let conference = |name: &str, locales: &str| {
            serde_json::json!({
                "name": name,
                "url": "https://lingua-quoll.example",
                "startDate": "2027-03-01",
                "endDate": "2027-03-02",
                "city": "Bolzano",
                "country": "Italy",
                "locales": locales,
            })
        };
        let languages = |title: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, String)>(
                    "SELECT language, fields->>'field_language' FROM item WHERE title = $1",
                )
                .bind(title)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let is = |own: &str, held: &str| (own.to_string(), held.to_string());

        // New ones, then the same again, which updates them.
        for (imported, updated) in [(3, 0), (0, 3)] {
            let report = import_batch(
                &pool,
                serde_json::json!([
                    conference("Quoll Eins", "DE"),
                    conference("Quoll Zwei", "DE"),
                    conference("Quoll Tre", "IT"),
                ]),
            )
            .await;
            assert_eq!(report["imported"], imported, "{report}");
            assert_eq!(report["updated"], updated, "{report}");
            assert_eq!(languages("Quoll Eins").await, is("en", "de"));
            assert_eq!(languages("Quoll Zwei").await, is("en", "de"));
            assert_eq!(languages("Quoll Tre").await, is("it", "it"));
        }

        // The feed corrects a language: to one the site has not, and back. The
        // second is tried on an update alone, with the site's default language not
        // written down: the other two say what it is.
        sqlx::query("DELETE FROM ritrovo_state WHERE name = 'default_language'")
            .execute(&pool)
            .await
            .unwrap();
        for (locales, own) in [("DE", "en"), ("IT", "it"), ("DE", "en")] {
            let report =
                import_batch(&pool, serde_json::json!([conference("Quoll Tre", locales)])).await;
            assert_eq!(report["updated"], 1, "{report}");
            assert_eq!(
                languages("Quoll Tre").await,
                is(own, &locales.to_lowercase())
            );
        }

        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// A site's languages change, and a write can fail for reasons of its own, so
/// no failure is taken for "the site has not that language": the batch is tried
/// again, and then stores it. Nor does what a batch was told outlive it: a language added to the site reaches the
/// conferences already there when they are next imported, with no new one needed.
#[test]
fn a_language_is_asked_of_the_site_again_by_every_batch() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let own = async |title: &str| -> String {
            sqlx::query_scalar("SELECT language FROM item WHERE title = $1")
                .bind(title)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let import = async |conferences: serde_json::Value| {
            let report = import_batch(&pool, conferences).await;
            assert_eq!(report["status"], "ok", "{report}");
        };
        import(serde_json::json!([
            held_in("Quoll Uno", "EN"),
            held_in("Quoll Due", "EN"),
            held_in("Quoll Drei", "DE"),
        ]))
        .await;

        // The feed now says Italian, and the first write of all fails.
        for sql in [
            "CREATE SEQUENCE quoll_writes",
            "CREATE FUNCTION quoll_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
               IF nextval('quoll_writes') = 1 THEN \
                 RAISE EXCEPTION 'a passing failure'; \
               END IF; \
               RETURN NEW; END $$",
            "CREATE TRIGGER quoll_fails BEFORE UPDATE ON item \
               FOR EACH ROW EXECUTE FUNCTION quoll_fails()",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ('ritrovo_importer', 'ritrovo_import', $1, $2)",
        )
        .bind(serde_json::json!({
            "topic": "rust",
            "year": 2027,
            "conferences": serde_json::json!([
                held_in("Quoll Uno", "IT"),
                held_in("Quoll Due", "IT"),
            ])
            .to_string(),
        }))
        .bind(host::now())
        .execute(&pool)
        .await
        .unwrap();
        let stats = drain(&pool).await;
        for sql in [
            "DROP TRIGGER quoll_fails ON item",
            "DROP FUNCTION quoll_fails()",
            "DROP SEQUENCE quoll_writes",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        assert_eq!((stats.succeeded, stats.retried), (0, 1), "{stats:?}");
        assert_eq!(own("Quoll Uno").await, "en", "its write failed");
        assert_eq!(own("Quoll Due").await, "it", "one failure decided for both");
        // The kernel waits before a retry; the test does not.
        sqlx::query(
            "UPDATE plugin_queue SET next_attempt_at = 0 WHERE plugin_name = 'ritrovo_importer'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let stats = drain(&pool).await;
        assert_eq!(stats.succeeded, 1, "{stats:?}");
        assert_eq!(own("Quoll Uno").await, "it");

        assert_eq!(own("Quoll Drei").await, "en", "the site has no German");
        sqlx::query("INSERT INTO language (id, label) VALUES ('de', 'Deutsch')")
            .execute(&pool)
            .await
            .unwrap();
        import(serde_json::json!([held_in("Quoll Drei", "DE")])).await;
        assert_eq!(own("Quoll Drei").await, "de");
        assert_eq!(
            conferences(&pool).await,
            3,
            "asking about a language stored something"
        );

        for sql in [
            "DELETE FROM item WHERE type = 'conference'",
            "DELETE FROM language WHERE id = 'de'",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
    });
}

/// What a conference falls back to is the site's own default language, whatever
/// it is: a site need not have English.
#[test]
fn a_conference_in_no_site_language_is_in_the_site_s_default() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let default_is = async |code: &str| {
            for sql in [
                "UPDATE language SET is_default = false WHERE is_default",
                "UPDATE language SET is_default = true WHERE id = $1",
            ] {
                let query = sqlx::query(sql);
                let query = if sql.contains("$1") {
                    query.bind(code)
                } else {
                    query
                };
                query.execute(&pool).await.unwrap();
            }
        };
        let own = async || -> String {
            sqlx::query_scalar("SELECT language FROM item WHERE title = 'Quoll Uno'")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let import = async |name: &str, held: &str| {
            let report = import_batch(&pool, serde_json::json!([held_in(name, held)])).await;
            assert_eq!(report["status"], "ok", "{report}");
        };
        default_is("it").await;

        // With nothing to say what the default is, the item keeps a language the
        // site has.
        import("Quoll Uno", "EN").await;
        assert_eq!(own().await, "en");
        import("Quoll Uno", "DE").await;
        assert_eq!(own().await, "en");

        // A new conference in no site language gets the default, and with it known
        // an existing one goes there too.
        import("Quoll Nuovo", "DE").await;
        let fresh: String =
            sqlx::query_scalar("SELECT language FROM item WHERE title = 'Quoll Nuovo'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(fresh, "it");
        import("Quoll Uno", "EN").await;
        import("Quoll Uno", "DE").await;
        assert_eq!(own().await, "it");

        default_is("en").await;
        sqlx::query("DELETE FROM item WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// A conference of the feed, held in the language `locales` names.
fn held_in(name: &str, locales: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "url": "https://lingua-quoll.example",
        "startDate": "2027-03-01",
        "endDate": "2027-03-02",
        "city": "Bolzano",
        "country": "Italy",
        "locales": locales,
    })
}

/// `tiles_rendered` is what the demo waits for before it is called ready, so it
/// is written only by a cron call that stored every tile and the topic names
/// search reads. One that could not leaves the last mark where it was.
#[test]
fn a_cron_call_that_could_not_render_everything_does_not_say_it_did() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let marked = async || {
            count(
                &pool,
                "SELECT count(*) FROM ritrovo_state WHERE name = 'tiles_rendered'",
            )
            .await
        };
        // Not a day since the last import, so cron fetches nothing.
        sqlx::query(
            "INSERT INTO ritrovo_state (name, value) \
             VALUES ('last_import', EXTRACT(EPOCH FROM NOW())::bigint::text)",
        )
        .execute(&pool)
        .await
        .unwrap();
        // Each breaks one thing alone: only Recent Comments reads `thread`, and only
        // the statement that writes the topic names sets `changed`.
        for (what, broken, mended) in [
            (
                "a tile's query",
                "ALTER TABLE item RENAME COLUMN thread TO thread_away",
                "ALTER TABLE item RENAME COLUMN thread_away TO thread",
            ),
            (
                "a tile's write",
                "ALTER TABLE ritrovo_importer_tile RENAME TO ritrovo_importer_tile_away",
                "ALTER TABLE ritrovo_importer_tile_away RENAME TO ritrovo_importer_tile",
            ),
            (
                "the topic names",
                "ALTER TABLE item RENAME COLUMN changed TO changed_away",
                "ALTER TABLE item RENAME COLUMN changed_away TO changed",
            ),
        ] {
            sqlx::query(broken).execute(&pool).await.unwrap();
            let report = run_cron(&pool).await;
            sqlx::query(mended).execute(&pool).await.unwrap();
            assert_eq!(marked().await, 0, "{what} failed: {report}");
        }
        let report = run_cron(&pool).await;
        assert_eq!(marked().await, 1, "{report}");
    });
}

/// `historical_import_landed`, which `ritrovo_access`'s seed waits for, is
/// written once the whole historical import was queued and none of it is left to
/// run, and not before. A job that died waits for an operator and holds nothing
/// up.
#[test]
fn cron_says_when_the_historical_import_has_landed() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let landed = || {
            count(
                &pool,
                "SELECT count(*) FROM ritrovo_state WHERE name = 'historical_import_landed'",
            )
        };
        // Not a day since the last import, so cron fetches nothing.
        for sql in [
            "INSERT INTO ritrovo_state (name, value) \
             VALUES ('last_import', EXTRACT(EPOCH FROM NOW())::bigint::text)",
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at, status) \
             VALUES ('ritrovo_importer', 'ritrovo_import', '{}', 0, 'dead')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        run_cron(&pool).await;
        assert_eq!(landed().await, 0, "nothing was queued yet");

        for sql in [
            "INSERT INTO ritrovo_state (name, value) VALUES ('historical_import_queued', '1')",
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ('ritrovo_importer', 'ritrovo_import', '{}', 0)",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        run_cron(&pool).await;
        assert_eq!(landed().await, 0, "a batch is still waiting");

        sqlx::query(
            "DELETE FROM plugin_queue WHERE plugin_name = 'ritrovo_importer' AND status <> 'dead'",
        )
        .execute(&pool)
        .await
        .unwrap();
        run_cron(&pool).await;
        assert_eq!(landed().await, 1);

        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = 'ritrovo_importer'")
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// The four sidebar tiles reach an anonymous visitor's page through the kernel's
/// own tile rendering, and Recent Comments shows only what that visitor may read:
/// a published comment on a published Live conference, and no reply under a
/// comment that is not published.
#[test]
fn cron_renders_the_tiles_and_a_visitor_s_page_shows_them() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;
        clean_install(&pool).await;
        let app = host::app().await;
        let author = host::any_user(&pool).await;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(author)
            .fetch_one(&pool)
            .await
            .unwrap();

        let rust = host::topic_term(&pool, "Rust").await;
        let mut made = Vec::new();
        for (title, stage) in [
            ("Tile <Quoll> Conf", host::LIVE_STAGE),
            ("Hidden Quoll Conf", host::INCOMING_STAGE),
        ] {
            let id: uuid::Uuid = sqlx::query_scalar(
                "INSERT INTO item (id, type, title, status, author_id, stage_id, created, changed, \
                                   fields, language) \
                 SELECT gen_random_uuid(), 'conference', $1, 1, $2, $3::uuid, $4, $4, \
                        jsonb_build_object( \
                          'field_start_date', to_char(current_date, 'YYYY-MM-DD'), \
                          'field_end_date', to_char(current_date + 20, 'YYYY-MM-DD'), \
                          'field_cfp_end_date', to_char(current_date + 3, 'YYYY-MM-DD'), \
                          'field_cfp_url', 'https://quoll.example/cfp', \
                          'field_city', 'Torino', \
                          'field_topics', jsonb_build_array($5::text)), 'en' \
                 RETURNING id",
            )
            .bind(title)
            .bind(author)
            .bind(stage)
            .bind(host::now())
            .bind(&rust)
            .fetch_one(&pool)
            .await
            .unwrap();
            made.push(id);
        }
        let live = made[0];

        let comments = host::quiet_comments(&pool);
        let say = async |parent: Option<uuid::Uuid>, body: &str, status: i16| {
            comments
                .create(
                    trovato_kernel::models::CreateComment {
                        item_id: live,
                        parent_id: parent,
                        author_id: author,
                        subject: None,
                        body: body.to_string(),
                        body_format: Some("plain_text".to_string()),
                        status: Some(status),
                    },
                    &host::background(&pool).await,
                )
                .await
                .unwrap()
                .id
        };
        let shown = say(None, "Quoll <b>words</b> & more", 1).await;
        let parent = say(None, "Quoll parent", 1).await;
        say(Some(parent), "Quoll reply", 1).await;
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(parent)
            .execute(&pool)
            .await
            .unwrap();

        let report = run_cron(&pool).await;
        for tile in [
            "cfps_closing_soon",
            "conferences_this_month",
            "topic_cloud",
            "recent_comments",
        ] {
            assert_eq!(report["tiles"][tile], "written", "{report}");
        }

        host::settle_cache_generations().await;
        let page = app.get(&format!("/item/{live}"), "").await;
        assert_eq!(page.status, 200, "{}", page.body);
        let link = format!("<a href=\"/item/{live}\">Tile &lt;Quoll&gt; Conf</a>");
        assert_eq!(
            page.body.matches(&link).count(),
            2,
            "Conferences This Month and CFPs Closing Soon each link it: {}",
            page.body
        );
        assert!(page.body.contains("3 days left"), "{}", page.body);
        assert!(!page.body.contains("Hidden Quoll"), "{}", page.body);
        assert!(
            page.body.contains(&format!(
                "<a href=\"/item/{live}#comment-{shown}\">Quoll words &amp; more</a>"
            )),
            "{}",
            page.body
        );
        assert!(
            page.body
                .contains(&format!("{name} on Tile &lt;Quoll&gt; Conf")),
            "{}",
            page.body
        );
        for hidden in ["Quoll parent", "Quoll reply"] {
            assert!(!page.body.contains(hidden), "{hidden}: {}", page.body);
        }
        // The cloud is on the listings, not on a conference.
        assert!(!page.body.contains("topic-cloud"), "{}", page.body);
        let listing = app.get("/conferences", "").await;
        assert!(
            listing.body.contains(
                "href=\"/topics/rust\">Rust <span class=\"topic-cloud__count\">1</span></a>"
            ),
            "{}",
            listing.body
        );

        let again = run_cron(&pool).await;
        for (tile, state) in again["tiles"].as_object().unwrap() {
            assert_eq!(state, "unchanged", "{tile}: {again}");
        }

        for id in made {
            sqlx::query("DELETE FROM item WHERE host_id = $1 OR id = $1")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
    });
}

// ===========================================================================
// The admin screens
// ===========================================================================

/// Whether `html` is one whole document in the admin layout, headed `title`.
fn is_admin_page(html: &str, title: &str) -> bool {
    html.to_lowercase().matches("<!doctype html>").count() == 1
        && html.contains("admin-sidebar")
        && html.split("<h1").skip(1).any(|rest| {
            rest.split_once('>')
                .and_then(|(_, rest)| rest.split_once("</h1>"))
                .is_some_and(|(heading, _)| heading.trim() == title)
        })
}

#[test]
fn the_admin_screens_are_401_anonymous_and_200_html_for_an_administrator() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;
        drain(&pool).await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;

        let app = host::app().await;
        assert!(app.state.is_plugin_enabled(PLUGIN));
        let admin = app.login_as_new_admin().await;

        for path in [
            "/admin/content/ritrovo-importer/conferences",
            "/admin/config/ritrovo-importer",
        ] {
            let anonymous = app.get(path, "").await;
            assert_eq!(
                anonymous.status, 401,
                "{path} anonymous: {}",
                anonymous.body
            );
            assert_eq!(host::json(&anonymous.body)["error"], "Access denied");
        }

        let list = app
            .get("/admin/content/ritrovo-importer/conferences", &admin)
            .await;
        assert_eq!(list.status, 200, "{}", list.body);
        assert!(
            list.content_type.starts_with("text/html"),
            "{}",
            list.content_type
        );
        // In the admin layout, which draws the page's heading.
        assert!(is_admin_page(&list.body, "Conferences"), "{}", list.body);
        assert!(
            list.body.contains(&format!(
                "<p>{DISTINCT_VALID_CONFERENCES} conference(s) imported.</p>"
            )),
            "{}",
            list.body
        );
        // Newest first, so page one holds the autumn conferences.
        assert!(list.body.contains("<td>RustConf</td>"), "{}", list.body);
        assert!(list.body.contains("Page 1 of 3."), "{}", list.body);

        let page_three = app
            .get("/admin/content/ritrovo-importer/conferences?page=3", &admin)
            .await;
        assert_eq!(page_three.status, 200);
        assert!(
            page_three.body.contains("Page 3 of 3."),
            "{}",
            page_three.body
        );

        let status = app.get("/admin/config/ritrovo-importer", &admin).await;
        assert_eq!(status.status, 200, "{}", status.body);
        assert!(
            status.content_type.starts_with("text/html"),
            "{}",
            status.content_type
        );
        assert!(
            is_admin_page(&status.body, "Conference Import"),
            "{}",
            status.body
        );
        assert!(
            status.body.contains("<h2>Import status</h2>"),
            "{}",
            status.body
        );
        // Terms, not feeds: 22 feeds map to 21 distinct terms, because android
        // and ios both mean Mobile, and three feeds mean no term at all.
        assert!(
            status
                .body
                .contains("<dt>Resolved topic terms</dt><dd>21 of 21</dd>"),
            "{}",
            status.body
        );
        assert!(
            status.body.contains("<dt>Cached ETags</dt><dd>3</dd>"),
            "{}",
            status.body
        );
        assert!(
            status
                .body
                .contains("<dt>Jobs waiting in the import queue</dt><dd>0</dd>"),
            "{}",
            status.body
        );
        assert!(
            status.body.contains(
                "<dt>Feeds with no topic term</dt><dd>3 (general, opensource, testing)</dd>"
            ),
            "the screen should name the feeds that import untagged: {}",
            status.body
        );
        assert!(
            status.body.contains("<dt>Failed batches</dt><dd>none</dd>"),
            "{}",
            status.body
        );
    });
}

// ===========================================================================
// The two tools
// ===========================================================================

const CONFERENCE_TOOL: &str = "/api/v1/tools/ritrovo_importer_conference_get";
const TOPICS_TOOL: &str = "/api/v1/tools/ritrovo_importer_topics_list";

/// Who is calling a tool: nobody, a browser's session, or an API token.
enum Caller {
    Anonymous,
    Session(String),
    Token(String),
}

async fn call_tool(
    app: &host::App,
    caller: &Caller,
    tool: &str,
    input: serde_json::Value,
) -> host::Response {
    let mut request = axum::http::Request::post(tool).header("content-type", "application/json");
    match caller {
        Caller::Anonymous => {}
        Caller::Session(cookies) => {
            let page = app.get("/user/profile", cookies).await;
            let marker = r#"name="csrf-token" content=""#;
            let from = page.body.find(marker).expect("no CSRF meta tag") + marker.len();
            let token = &page.body[from..from + page.body[from..].find('"').unwrap()];
            request = request
                .header(axum::http::header::COOKIE, cookies)
                .header("x-csrf-token", token);
        }
        Caller::Token(raw) => {
            request = request.header("authorization", format!("Bearer {raw}"));
        }
    }
    app.send(
        request
            .body(axum::body::Body::from(input.to_string()))
            .unwrap(),
    )
    .await
}

/// `ritrovo_importer_conference_get` answers a Live, published conference with
/// only its public fields, and one identical "not found" for a conference on any
/// other stage, an id that does not exist and an id that is no id.
/// `ritrovo_importer_topics_list` answers the topic tags as a tree.
///
/// Both by a signed in member's session and by the member's API token holding
/// `content:read` alone. A caller
/// with neither is refused, although the anonymous role holds the tools'
/// permission: the kernel's tools endpoint asks for a login first
/// (`crates/kernel/src/routes/api_tools.rs`, `principal`). The `/api/v1` routes
/// these tools replaced answered an anonymous caller.
#[test]
fn the_tools_serve_live_conferences_only_and_the_topic_tree() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;
        drain(&pool).await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;

        // The importer lands everything on Incoming. Publish one conference to
        // Live with an editor's note on it, and leave another where it landed.
        let live: String = sqlx::query_scalar(
            "UPDATE item SET stage_id = '0193a5a0-0000-7000-8000-000000000001', status = 1, \
                    fields = fields || '{\"field_editor_notes\": \"internal only\"}'::jsonb \
             WHERE id = (SELECT id FROM item WHERE type = 'conference' AND title = 'RustConf' \
                         ORDER BY fields->>'field_start_date' DESC LIMIT 1) \
             RETURNING id::text",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let incoming: String = sqlx::query_scalar(
            "SELECT id::text FROM item WHERE type = 'conference' \
               AND stage_id = '0193a5a0-0000-7000-8000-000000000002' LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        let app = host::app().await;
        let (cookies, member) = app.login_as_new_member(&[]).await;
        let (_, raw) = trovato_kernel::models::api_token::ApiToken::create(
            &pool,
            member,
            "importer host test",
            // The least a token needs, as docs/API.md and docs/AI.md say.
            &trovato_kernel::auth_scope::TokenGrant::new(&[
                trovato_kernel::auth_scope::Scope::ContentRead,
            ]),
        )
        .await
        .unwrap();

        for (tool, input) in [
            (CONFERENCE_TOOL, serde_json::json!({"id": live})),
            (TOPICS_TOOL, serde_json::json!({})),
        ] {
            let refused = call_tool(app, &Caller::Anonymous, tool, input).await;
            assert_eq!(refused.status, 401, "{tool} anonymous: {}", refused.body);
        }

        let tags: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM category_tag_rows WHERE category_id = 'topics'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        for caller in [Caller::Session(cookies), Caller::Token(raw)] {
            let found = call_tool(
                app,
                &caller,
                CONFERENCE_TOOL,
                serde_json::json!({"id": live}),
            )
            .await;
            assert_eq!(found.status, 200, "{}", found.body);
            assert!(
                found.content_type.starts_with("application/json"),
                "{}",
                found.content_type
            );
            let body = host::json(&found.body);
            assert_eq!(body["id"], live.as_str(), "{body}");
            assert_eq!(body["title"], "RustConf");
            assert_eq!(body["stage"], "live");
            assert!(body["fields"]["field_start_date"].is_string(), "{body}");
            assert!(
                body["fields"].get("field_editor_notes").is_none(),
                "an editor's note reached a member: {body}"
            );
            assert!(
                body["fields"].get("field_source_id").is_none(),
                "an internal field reached a member: {body}"
            );

            let mut refusals = Vec::new();
            for (what, id) in [
                ("an Incoming conference", incoming.as_str()),
                (
                    "an id that does not exist",
                    "00000000-0000-0000-0000-00000000dead",
                ),
                ("an id that is not a uuid", "rustconf"),
            ] {
                let missing =
                    call_tool(app, &caller, CONFERENCE_TOOL, serde_json::json!({"id": id})).await;
                assert_eq!(missing.status, 404, "{what}: {}", missing.body);
                assert!(
                    missing.body.contains("not found"),
                    "{what}: {}",
                    missing.body
                );
                // The kernel stamps every refusal with a fresh `request_id`,
                // which names the request and not the conference.
                let mut refusal = host::json(&missing.body);
                let request_id = refusal.as_object_mut().unwrap().remove("request_id");
                assert!(request_id.is_some(), "{what}: {}", missing.body);
                refusals.push(refusal);
            }
            assert!(
                refusals.iter().all(|body| *body == refusals[0]),
                "the refusals differ, so they say which it was: {refusals:?}"
            );

            let topics = call_tool(app, &caller, TOPICS_TOOL, serde_json::json!({})).await;
            assert_eq!(topics.status, 200, "{}", topics.body);
            let tree = host::json(&topics.body);
            assert_eq!(tree["total"], tags, "{tree}");
            let roots = tree["data"].as_array().unwrap();
            assert!(!roots.is_empty(), "{tree}");
            // The vocabulary's own order, and each term as it is stored.
            let listed: Vec<(String, String, i64)> = roots
                .iter()
                .map(|root| {
                    (
                        root["label"].as_str().unwrap().to_string(),
                        root["slug"].as_str().unwrap().to_string(),
                        root["weight"].as_i64().unwrap(),
                    )
                })
                .collect();
            let stored: Vec<(String, String, i64)> = sqlx::query_as(
                "SELECT t.label, t.slug, t.weight::bigint FROM category_tag_rows t \
                  WHERE t.category_id = 'topics' AND NOT EXISTS ( \
                    SELECT 1 FROM category_tag_hierarchy h \
                     WHERE h.tag_id = t.id AND h.parent_id IS NOT NULL) \
                  ORDER BY t.weight, t.label, t.id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(listed, stored);
            let nested = roots
                .iter()
                .any(|root| !root["children"].as_array().unwrap().is_empty());
            assert!(nested, "no topic has a child; the tree is flat: {tree}");
            assert!(roots.len() < usize::try_from(tags).unwrap(), "{tree}");
        }

        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(member)
            .execute(&pool)
            .await
            .unwrap();
    });
}

/// One term of the tree as the kernel's own rows give it, with everything below it,
/// in the vocabulary's order: what the topic tool must answer.
fn stored_node(
    id: &str,
    terms: &[(String, String, String, i64)],
    edges: &[(String, Option<String>)],
) -> serde_json::Value {
    let (_, label, slug, weight) = terms.iter().find(|term| term.0 == id).unwrap();
    let children: Vec<serde_json::Value> = terms
        .iter()
        .filter(|term| {
            edges
                .iter()
                .any(|(child, parent)| *child == term.0 && parent.as_deref() == Some(id))
        })
        .map(|term| stored_node(&term.0, terms, edges))
        .collect();
    serde_json::json!({
        "id": id, "label": label, "slug": slug, "weight": weight,
        "url": format!("/topics/{slug}"), "children": children,
    })
}

/// The whole tree, in order, when it is longer than the 100 rows one host call
/// returns: 150 more terms, most of them with two parents, so that terms and the
/// rows of one term fall on both sides of a page's end.
#[test]
fn the_topic_tree_is_whole_and_in_order_across_host_pages() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        host::prepare_app_database(&pool, &[PLUGIN]).await;

        let mut added: Vec<uuid::Uuid> = Vec::new();
        for n in 0..150_i16 {
            // The first ten are roots. The rest are under one of them, and two in
            // three are under a second. Neither weight nor label follows the order
            // they are made in.
            let parent_ids = match n {
                0..10 => None,
                _ if n % 3 == 0 => Some(vec![added[usize::from(n.unsigned_abs()) % 10]]),
                _ => Some(vec![
                    added[usize::from(n.unsigned_abs()) % 10],
                    added[usize::from(n.unsigned_abs() + 3) % 10],
                ]),
            };
            let term = Tag::create(
                &pool,
                CreateTag {
                    category_id: "topics".to_string(),
                    label: format!("Paged {:03}", (n * 37) % 150),
                    description: None,
                    slug: Some(format!("paged-{n}")),
                    weight: Some(n % 4),
                    parent_ids,
                },
            )
            .await
            .unwrap();
            added.push(term.id);
        }
        let terms: Vec<(String, String, String, i64)> = sqlx::query_as(
            "SELECT id::text, label, slug, weight::bigint FROM category_tag_rows \
              WHERE category_id = 'topics' ORDER BY weight, label, id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let edges: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT h.tag_id::text, h.parent_id::text FROM category_tag_hierarchy h \
               JOIN category_tag_rows t ON t.id = h.tag_id WHERE t.category_id = 'topics'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();

        let app = host::app().await;
        let (cookies, member) = app.login_as_new_member(&[]).await;
        let answer = call_tool(
            app,
            &Caller::Session(cookies),
            TOPICS_TOOL,
            serde_json::json!({}),
        )
        .await;

        for id in added {
            Tag::delete(&pool, id).await.unwrap();
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(member)
            .execute(&pool)
            .await
            .unwrap();

        assert!(
            edges.len() > 200,
            "{} rows are not three pages",
            edges.len()
        );
        assert_eq!(answer.status, 200, "{}", answer.body);
        let tree = host::json(&answer.body);
        assert_eq!(tree["total"], terms.len(), "terms are missing");
        let stored: Vec<serde_json::Value> = terms
            .iter()
            .filter(|term| edges.iter().any(|(id, up)| *id == term.0 && up.is_none()))
            .map(|term| stored_node(&term.0, &terms, &edges))
            .collect();
        assert_eq!(tree["data"], serde_json::json!(stored));
    });
}

// ===========================================================================
// What search reads
// ===========================================================================

/// `tap_cron` writes the one value the kernel's indexers cannot derive:
/// `field_topic_names`, the labels of the conference's topics and their
/// ancestors, because the tag uuids in `field_topics` are not words
/// (G-SEARCH-CANNOT-INDEX-CATEGORY-LABELS).
///
/// Driven through the real dispatcher against the kernel's real search trigger
/// and the demo's real `search_field_config`, so the weights asserted are the
/// ones a search ranks by: title A, topics C. The second call is the guard that
/// makes running it every minute cheap: nothing to rewrite.
#[test]
fn cron_writes_the_topic_labels_search_reads_at_the_brief_s_weights() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;
        drain(&pool).await;

        let disp = host::dispatcher(PLUGIN);
        let cron = |ts: i64| {
            let pool = pool.clone();
            let disp = disp.clone();
            let client = server.client();
            async move {
                host::json(
                    &host::dispatch(
                        &pool,
                        &disp,
                        PLUGIN,
                        "tap_cron",
                        &format!("{{\"timestamp\": {ts}}}"),
                        host::background(&pool).await,
                        client,
                    )
                    .await,
                )
            }
        };

        let first = cron(host::now()).await;
        let written = first["search_text"]["topic_names_written"]
            .as_i64()
            .unwrap();
        let tagged = count(
            &pool,
            "SELECT count(*) FROM item WHERE type = 'conference' \
             AND jsonb_array_length(fields->'field_topics') > 0",
        )
        .await;
        assert!(tagged > 0, "the fixtures tag no conference");
        assert_eq!(
            written, tagged,
            "the first cron call should write every tagged conference's labels: {first}"
        );

        let (title, names, weighted): (Option<String>, Option<String>, bool) = sqlx::query_as(
            "SELECT fields->>'title', fields->>'field_topic_names', \
                    search_vector @@ to_tsquery('english', 'rustconf:A & languages:C & systems:C') \
               FROM item WHERE type = 'conference' AND title = 'RustConf' \
              ORDER BY fields->>'field_start_date' DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(title, None, "a copy of the title is in fields");
        let names = names.expect("RustConf has topics, so it has topic names");
        for want in ["Rust", "Systems", "Languages"] {
            assert!(
                names.split(' ').any(|n| n == want),
                "{want} missing from {names:?}: the term and both its ancestors belong there"
            );
        }
        assert!(
            weighted,
            "RustConf is not indexed with its title at A and its topic lineage at C"
        );

        let second = cron(host::now()).await;
        assert_eq!(
            second["search_text"],
            serde_json::json!({"topic_names_written": 0}),
            "a second call rewrote rows that were already right: {second}"
        );
    });
}

/// Search finds a conference and a speaker by name with nothing written into
/// `fields` for it: the kernel's search vector weights the title column A, and
/// its Pagefind export puts the title inside the indexed body at the weight of
/// an A (`crates/kernel/src/cron/pagefind.rs`, `render_fragment`).
#[test]
fn both_search_indexes_read_the_title_column_at_the_brief_s_weight() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        sqlx::query("DELETE FROM item WHERE title LIKE 'Quollsearch%'")
            .execute(&pool)
            .await
            .unwrap();
        let author = host::any_user(&pool).await;
        let items = host::items(&pool, &host::dispatcher(PLUGIN));
        for (item_type, title, fields) in [
            (
                "conference",
                "Quollsearch Conf",
                serde_json::json!({
                    "field_start_date": "2099-06-01",
                    "field_end_date": "2099-06-02",
                }),
            ),
            ("speaker", "Quollsearch Rossi", serde_json::json!({})),
        ] {
            let made = items
                .create(
                    trovato_kernel::models::CreateItem {
                        item_type: item_type.to_string(),
                        title: title.to_string(),
                        author_id: author,
                        status: Some(1),
                        promote: None,
                        sticky: None,
                        fields: Some(fields),
                        stage_id: None,
                        language: None,
                        log: None,
                    },
                    &trovato_kernel::tap::UserContext::administrator(author, Vec::new()),
                )
                .await
                .unwrap_or_else(|e| panic!("create {title}: {e:#}"));

            let (mirrored, weighted): (bool, bool) = sqlx::query_as(
                "SELECT fields ? 'title', search_vector @@ to_tsquery('english', 'quollsearch:A') \
                   FROM item WHERE id = $1",
            )
            .bind(made.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(!mirrored, "{title} carries a copy of its title in fields");
            assert!(weighted, "{title} is not in the search vector at A");

            let documents =
                trovato_kernel::cron::indexable_documents_for(&pool, &items, Some(&[made.id]))
                    .await
                    .unwrap();
            assert_eq!(documents.len(), 1, "{title} is not in the Pagefind export");
            let page = trovato_kernel::cron::render_fragment(&documents[0]);
            let body = &page[page.find("data-pagefind-body").expect("an indexed body")..];
            // 10.0 is Pagefind's highest weight, the kernel's for an A.
            assert!(
                body.contains(&format!("data-pagefind-weight=\"10.0\">{title}</h1>")),
                "{title} is not in the indexed body at A: {page}"
            );

            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(made.id)
                .execute(&pool)
                .await
                .unwrap();
        }
        assert_eq!(
            count(
                &pool,
                "SELECT count(*) FROM item WHERE title LIKE 'Quollsearch%'"
            )
            .await,
            0,
            "the test left rows behind"
        );
    });
}

// ===========================================================================
// Repairing what the source-id bug left behind
// ===========================================================================

/// `004_restore_blanked_source_ids.sql` against the state the old
/// `update_conference` left: every updated conference's key blanked, and a
/// second Item for each one the next import saw again.
#[test]
fn migration_004_restores_blanked_keys_and_merges_the_duplicates_they_let_in() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;
        drain(&pool).await;

        let keys = |pool: PgPool| async move {
            sqlx::query_as::<_, (String, String)>(
                "SELECT id::text, fields->>'field_source_id' FROM item \
                 WHERE type = 'conference' ORDER BY 2",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let good = keys(pool.clone()).await;
        let rust = host::topic_term(&pool, "Rust").await;
        let data = host::topic_term(&pool, "Data Engineering").await;

        // The damage: blank every key, then add a later copy of RustConf under a
        // second topic, as the next import did.
        sqlx::query(
            "UPDATE item SET fields = fields || '{\"field_source_id\": \"\"}'::jsonb \
             WHERE type = 'conference'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, stage_id, created, changed, fields) \
             SELECT gen_random_uuid(), type, title, status, author_id, stage_id, created + 60, \
                    changed + 60, fields || jsonb_build_object( \
                        'field_source_id', 'rustconf-2026-09-08-montreal', \
                        'field_topics', jsonb_build_array($1::text)) \
             FROM item WHERE type = 'conference' AND title = 'RustConf'",
        )
        .bind(&data)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(conferences(&pool).await, DISTINCT_VALID_CONFERENCES + 1);

        let sql = std::fs::read_to_string(
            host::plugin_dir(PLUGIN).join("migrations/004_restore_blanked_source_ids.sql"),
        )
        .unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
            .execute(&pool)
            .await
            .unwrap();

        // Every key back exactly as the plugin computed it, on the original Item.
        assert_eq!(keys(pool.clone()).await, good);
        let mut merged = vec![rust, data];
        merged.sort();
        assert_eq!(topics_of(&pool, "RustConf").await, merged);

        // And replaying the repair is a no-op.
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(keys(pool.clone()).await, good);
    });
}

/// The CFP switch (STATUS 36.3): the importer ticks `field_has_cfp` on every
/// conference the feed gives a CFP, and `005_backfill_has_cfp.sql` ticks it on
/// conferences written before it existed, leaving an editor's `false` alone.
///
/// The edit form shows `field_cfp_url` and `field_cfp_end_date` only while it is
/// ticked, so a conference holding a CFP with the switch off would hide its CFP
/// from the editor.
#[test]
fn the_import_and_migration_005_tick_has_cfp_where_a_cfp_is_held() {
    serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;
        let server = fixtures().await;
        run_tap_install(&pool, &server).await;
        drain(&pool).await;

        let with_cfp = count(
            &pool,
            "SELECT count(*) FROM item WHERE type = 'conference' \
             AND COALESCE(fields->>'field_cfp_url', '') <> ''",
        )
        .await;
        assert!(with_cfp > 0, "the fixtures carry no conference with a CFP");
        let ticked = || async {
            count(
                &pool,
                "SELECT count(*) FROM item WHERE type = 'conference' \
                 AND fields->'field_has_cfp' = 'true'::jsonb",
            )
            .await
        };
        // The import: every conference with a CFP is ticked, and only those.
        assert_eq!(
            ticked().await,
            with_cfp,
            "the import did not tick every CFP"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT count(*) FROM item WHERE type = 'conference' \
                 AND fields ? 'field_has_cfp' \
                 AND COALESCE(fields->>'field_cfp_url', '') = ''",
            )
            .await,
            0,
            "the import wrote the switch on a conference with no CFP"
        );

        // The state before the switch existed: no conference has it. Then an
        // editor switches one off.
        sqlx::query("UPDATE item SET fields = fields - 'field_has_cfp' WHERE type = 'conference'")
            .execute(&pool)
            .await
            .unwrap();
        let switched_off: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM item WHERE type = 'conference' \
             AND COALESCE(fields->>'field_cfp_url', '') <> '' ORDER BY id LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE item SET fields = fields || '{\"field_has_cfp\": false}'::jsonb WHERE id = $1",
        )
        .bind(switched_off)
        .execute(&pool)
        .await
        .unwrap();

        let sql = std::fs::read_to_string(
            host::plugin_dir(PLUGIN).join("migrations/005_backfill_has_cfp.sql"),
        )
        .unwrap();
        for _ in 0..2 {
            // Twice: replaying it changes nothing.
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(ticked().await, with_cfp - 1);
            let kept: serde_json::Value =
                sqlx::query_scalar("SELECT fields->'field_has_cfp' FROM item WHERE id = $1")
                    .bind(switched_off)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                kept,
                serde_json::json!(false),
                "the backfill overrode an editor"
            );
        }

        // Leave nothing behind: the conferences this test imported, and the
        // importer's state, as `clean_install` would remove them.
        for sql in [
            "DELETE FROM item WHERE type = 'conference'",
            "DELETE FROM ritrovo_state",
            "DELETE FROM plugin_queue WHERE plugin_name = 'ritrovo_importer'",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        assert_eq!(
            conferences(&pool).await,
            0,
            "the test left conferences behind"
        );
        assert_eq!(
            queued(&pool).await,
            0,
            "the test left queued batches behind"
        );
    });
}

/// A batch the worker cannot process is retried and then dead-lettered, and the
/// reason it failed is still readable afterwards.
///
/// This is the half of the brief's "bad data is logged and skipped, not silently
/// dropped" that used to be false. The worker was a `#[plugin_tap]` returning
/// `{"status": "error"}`, and the kernel counts any returned output as success
/// (G-QUEUE-WORKER-ERROR-IS-SUCCESS), so a malformed batch had its job deleted on
/// the first pass: no retry, no dead letter, no row to find afterwards. It is now
/// a `#[plugin_tap_result]`, so an Err reaches the kernel's retry-and-dead-letter
/// path, which already existed and was simply never reachable from here.
///
/// Time is moved rather than waited for: a failed job is rescheduled with
/// exponential backoff, so the test clears `next_attempt_at` between drains to
/// stand in for the minutes passing.
#[test]
fn a_batch_that_cannot_be_processed_retries_then_dead_letters_with_its_reason() {
    host::serial(async {
        let pool = host::fresh_pool().await;
        clean_install(&pool).await;

        // One job whose `conferences` payload is not JSON. Everything else about
        // it is well formed, so it is the worker that rejects it, not the drain.
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ('ritrovo_importer', 'ritrovo_import', $1, $2)",
        )
        .bind(serde_json::json!({
            "topic": "rust",
            "year": 2026,
            "conferences": "{ this is not the JSON array the worker expects",
        }))
        .bind(host::now())
        .execute(&pool)
        .await
        .unwrap();

        let max_attempts: i32 = sqlx::query_scalar("SELECT max_attempts FROM plugin_queue LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(max_attempts > 1, "a single attempt is not a retry policy");

        // Drain once per attempt, releasing the backoff each time.
        let mut retried = 0u64;
        let mut dead = 0u64;
        for _ in 0..max_attempts {
            let stats = drain(&pool).await;
            retried += stats.retried;
            dead += stats.dead_lettered;
            assert_eq!(stats.succeeded, 0, "a malformed batch must not succeed");
            sqlx::query("UPDATE plugin_queue SET next_attempt_at = 0 WHERE status = 'ready'")
                .execute(&pool)
                .await
                .unwrap();
        }

        assert_eq!(
            retried,
            (max_attempts - 1) as u64,
            "the job should have been retried up to its limit before dying"
        );
        assert_eq!(
            dead, 1,
            "the job should have been dead-lettered exactly once"
        );

        // The row is still there, marked dead, with its attempts spent. Never
        // deleted: a job that vanishes is the thing this test exists to prevent.
        let (status, attempts, last_error): (String, i32, Option<String>) = sqlx::query_as(
            "SELECT status, attempts, last_error FROM plugin_queue \
             WHERE plugin_name = 'ritrovo_importer'",
        )
        .fetch_one(&pool)
        .await
        .expect("the dead-lettered job must still be on the queue");
        assert_eq!(status, "dead");
        assert_eq!(attempts, max_attempts);
        assert!(
            last_error.is_some(),
            "a dead job with no error is not a report"
        );

        // The importer's admin screen reads the reason from the plugin's own
        // state, per topic and year, which is what it writes on the way out.
        let reason: String =
            sqlx::query_scalar("SELECT value FROM ritrovo_state WHERE name = 'failed.rust.2026'")
                .fetch_optional(&pool)
                .await
                .unwrap()
                .expect("the importer must record why the batch failed");
        assert!(
            reason.contains("parse_error"),
            "the recorded reason should say what went wrong, got: {reason}"
        );

        // And nothing was imported from it.
        assert_eq!(conferences(&pool).await, 0);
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
