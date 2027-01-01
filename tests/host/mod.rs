//! The host every Ritrovo host-in-the-loop suite runs its plugin on.
//!
//! Each `plugins/<name>/tests/<name>_host.rs` includes this file with
//! `#[path = "../../../tests/host/mod.rs"] mod host;`. It is not a crate: the
//! suites need exactly one kernel dev-dependency each, pinned to the SDK's rev in
//! the workspace manifest, and a shared crate would be one more workspace member
//! that `cargo build --target wasm32-wasip1` would try, and fail, to compile.
//!
//! What it provides is the kernel, not a model of it:
//!
//! - the **compiled** module, loaded from the assembled overlay
//!   (`scripts/assemble-overlay.sh`), never from a copy the test keeps;
//! - the kernel's own install, enable, API-version and migration code
//!   (`trovato_kernel::plugin::cli`, `plugin::migration`);
//! - the real `TapDispatcher`, `ItemService` and `CronService`;
//! - a real Postgres, and for the one suite that serves HTTP, a real `AppState`
//!   with its Redis-backed sessions;
//! - an HTTPS fixture server for anything a plugin fetches, so no test ever
//!   reaches the network (see [`FixtureServer`]).
//!
//! Every suite runs its tests one at a time ([`serial`]): they share one database,
//! and a test that truncates the queue under another test's drain is a flake.
//! Cargo runs the six test binaries one after another, never in parallel, so the
//! database is only ever in one suite's hands at a time.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use trovato_kernel::content::ItemService;
use trovato_kernel::gather::{
    CategoryService, GatherAccessConfig, GatherConfig, GatherExtensionRegistry, GatherService,
};
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};

/// The two internal editorial stages, as `demo/config/stage.*.yml` identifies
/// them. See [`import_demo_config`].
pub const INCOMING_STAGE: &str = "0193a5a0-0000-7000-8000-000000000002";

/// The Live stage, which a visitor reads.
pub const LIVE_STAGE: &str = "0193a5a0-0000-7000-8000-000000000001";
pub const CURATED_STAGE: &str = "0193a5a0-0000-7000-8000-000000000003";

// ===========================================================================
// Runtime and database
// ===========================================================================

static SERIAL: Mutex<()> = Mutex::new(());

/// One runtime for the whole binary. Pool connections and the `AppState`'s Redis
/// connections are bound to the runtime that opened them, so a runtime per test
/// would leave the next test holding connections to a dead reactor.
static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build test runtime")
});

/// Run one test body, alone, on the shared runtime.
pub fn serial<F: std::future::Future<Output = ()>>(body: F) {
    let _guard = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
    RT.block_on(body);
}

pub fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://trovato:trovato@localhost:5432/trovato".to_string())
}

pub fn redis_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string())
}

/// A pool on a database the kernel's own migrations have been run against.
///
/// No fallback and no skip: without a database this panics, and CI asserts the
/// suites ran, so a missing service is a red build rather than a quiet one.
pub async fn fresh_pool() -> PgPool {
    let url = database_url();
    let pool = PgPool::connect(&url)
        .await
        .unwrap_or_else(|e| panic!("connect to {url}: {e}. These tests need Postgres."));
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("run kernel migrations");
    pool
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_secs() as i64
}

/// Any user id, for a column that only has to satisfy a foreign key.
pub async fn any_user(pool: &PgPool) -> Uuid {
    sqlx::query_scalar("SELECT id FROM users ORDER BY created LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("the kernel migrations seed at least one user")
}

// ===========================================================================
// The overlay and the plugin lifecycle
// ===========================================================================

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("CARGO_MANIFEST_DIR is <root>/plugins/<name>")
}

/// The search path entry a deployment appends to `PLUGINS_DIR`.
///
/// The overlay rather than `plugins/<name>/`, because that is where the module
/// and its manifest sit side by side, which is what the kernel loads. It is also
/// what makes these tests meet the module CI just built: nothing here keeps a
/// `.wasm` of its own that could go stale.
pub fn overlay_plugins() -> PathBuf {
    repo_root().join("overlay/plugins")
}

pub fn plugin_dir(name: &str) -> PathBuf {
    let dir = overlay_plugins().join(name);
    assert!(
        dir.join(format!("{name}.wasm")).is_file(),
        "{} has no {name}.wasm; build and assemble the overlay first:\n  \
         cargo build --target wasm32-wasip1 --release && scripts/assemble-overlay.sh",
        dir.display()
    );
    dir
}

/// Forget everything the kernel knows about a plugin being installed, so the
/// next install is a first install. Its own tables are the suite's to reset.
pub async fn uninstall(pool: &PgPool, name: &str) {
    for sql in [
        "DELETE FROM plugin_status WHERE name = $1",
        "DELETE FROM plugin_migration WHERE plugin = $1",
    ] {
        sqlx::query(sql).bind(name).execute(pool).await.unwrap();
    }
}

/// `trovato plugin install <name>` then `trovato plugin enable <name>`, through
/// the kernel's own CLI functions, against the overlay.
///
/// Install is where the kernel checks `api_version`, checks dependencies and runs
/// the manifest's migrations; enable checks `api_version` again. Both are the
/// code an operator's command runs, so a manifest that an operator could not
/// install fails here the same way.
///
/// **`tap_install` is recorded as done, never run, for a plugin that has one.**
/// The first enable dispatches it on the kernel's own outbound client, which
/// reaches the real network, and `ritrovo_importer`'s fetches years of
/// conferences. Its suite dispatches the tap itself, on a client that resolves
/// to fixtures. The claim is the kernel's own (`claim_tap_install`), taken on
/// the status row a server's first start leaves for a plugin it found.
pub async fn install_and_enable(pool: &PgPool, name: &str) -> Result<(), String> {
    use trovato_kernel::plugin::status;

    let state = cli_state(pool).await;
    let info = trovato_kernel::plugin::PluginInfo::parse(
        &plugin_dir(name).join(format!("{name}.info.toml")),
    )
    .map_err(|e| format!("{e:#}"))?;
    if info.taps.implements.iter().any(|tap| tap == "tap_install")
        && !status::is_installed(pool, name).await.unwrap()
    {
        assert!(
            info.dependencies.is_empty(),
            "{name} has dependencies, whose check a row written here would skip"
        );
        status::auto_install_new_plugins(pool, &[(name, info.version.as_str(), true)])
            .await
            .unwrap();
        assert!(status::claim_tap_install(pool, name).await.unwrap());
        status::set_status(pool, name, status::STATUS_DISABLED)
            .await
            .unwrap();
    }
    trovato_kernel::plugin::cli::cmd_plugin_install(state, name)
        .await
        .map_err(|e| format!("{e:#}"))?;
    trovato_kernel::plugin::cli::cmd_plugin_enable(state, name)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// The state the kernel's plugin commands take, as `trovato plugin install`
/// builds it: `AppState::for_inspection` over the overlay, which writes nothing.
///
/// Built once per binary, before any Ritrovo plugin is enabled: what the
/// commands need of it is the database, the search path and an engine to
/// compile with, and a plugin another suite left enabled may depend on one the
/// overlay does not carry (see [`prepare_app_database`]).
async fn cli_state(pool: &PgPool) -> &'static trovato_kernel::AppState {
    static STATE: OnceLock<trovato_kernel::AppState> = OnceLock::new();
    if let Some(state) = STATE.get() {
        return state;
    }
    disable_ritrovo_plugins_except(pool, &[]).await;
    let state = trovato_kernel::AppState::for_inspection(&config())
        .await
        .unwrap_or_else(|e| {
            panic!("AppState::for_inspection: {e:#}. These tests need Postgres and Redis.")
        });
    let _ = STATE.set(state);
    STATE.get().expect("state just set")
}

/// The configuration the suites run the kernel with: this database and Redis,
/// the overlay's plugins, and the demo's template search path.
fn config() -> trovato_kernel::Config {
    let mut config = trovato_kernel::Config::from_env().expect("load kernel config");
    config.database_url = database_url();
    config.redis_url = redis_url();
    config.plugins_dirs = vec![overlay_plugins()];
    // The kernel's own templates, then Ritrovo's, as the demo's TEMPLATES_DIR
    // orders them. The kernel refuses to start without the templates its page
    // builder components name, and the image ships them in /app/templates.
    config.templates_dirs = vec![
        kernel_source_dir().join("templates"),
        repo_root().join("docs/tutorial/templates"),
    ];
    config.trusted_proxies = trovato_kernel::client_addr::TrustedProxies::parse("127.0.0.1")
        .expect("parse trusted proxies");
    config
}

/// The kernel's background principal, as cron and the queue worker carry it:
/// the `system` account with what its role grants.
pub async fn background(pool: &PgPool) -> UserContext {
    trovato_kernel::services::system_account::context(pool)
        .await
        .expect("load the system account")
}

pub async fn plugin_status(pool: &PgPool, name: &str) -> Option<i16> {
    sqlx::query_scalar("SELECT status FROM plugin_status WHERE name = $1")
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// Migration file names the kernel has recorded as applied for a plugin.
///
/// The kernel reads them on one connection rather than the pool since its BG10
/// change (trovato 99f7a68), because the migration runner holds an advisory lock
/// on that connection for the whole run; a test asks on a connection of its own.
pub async fn applied_migrations(pool: &PgPool, name: &str) -> Vec<String> {
    let mut conn = pool.acquire().await.unwrap();
    trovato_kernel::plugin::migration::get_applied_migrations(&mut conn, name)
        .await
        .unwrap()
}

/// Run the kernel's migration runner for one plugin, as the server does at start.
pub async fn run_migrations(pool: &PgPool, name: &str) -> Vec<String> {
    let dir = plugin_dir(name);
    let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{name}.info.toml")))
        .expect("parse manifest");
    trovato_kernel::plugin::migration::run_plugin_migrations(pool, name, &info, &dir)
        .await
        .unwrap_or_else(|e| panic!("migrations for {name}: {e:#}"))
}

/// Execute every migration file again, directly, in manifest order.
///
/// The runner never reruns a recorded migration, so this is not something the
/// kernel does. It is what an operator does when they replay a file by hand, and
/// a migration that punishes that is one that also breaks on a half-applied
/// install.
pub async fn replay_migrations_raw(pool: &PgPool, name: &str) {
    let dir = plugin_dir(name);
    let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{name}.info.toml")))
        .expect("parse manifest");
    for file in &info.migrations.files {
        let sql = std::fs::read_to_string(dir.join(file)).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(pool)
            .await
            .unwrap_or_else(|e| panic!("replaying {name}/{file} failed: {e}"));
    }
}

static DISPATCHER: OnceLock<(&'static str, Arc<TapDispatcher>)> = OnceLock::new();

/// A dispatcher over exactly one compiled plugin, loaded from the overlay.
///
/// One per binary: each wasmtime runtime reserves a large slab of address space,
/// and a runtime per test would exhaust it long before it exhausted anything else.
pub fn dispatcher(name: &'static str) -> Arc<TapDispatcher> {
    let (loaded, disp) = DISPATCHER.get_or_init(|| {
        let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
        runtime
            .load_plugin(&plugin_dir(name))
            .unwrap_or_else(|e| panic!("the kernel refused to load {name}: {e:#}"));
        let runtime = Arc::new(runtime);
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        (name, Arc::new(TapDispatcher::new(runtime, registry)))
    });
    assert_eq!(*loaded, name, "one plugin per test binary");
    disp.clone()
}

/// Request services with the given outbound client. The client is the test's
/// choice, which is what lets [`FixtureServer`] stand in for the internet.
///
/// They carry an item service and a gather service, as every tap the kernel
/// dispatches has (`crates/kernel/src/cron/mod.rs`, `background_services`), so a
/// plugin's `item-api` and `query` calls work here as they do there.
pub fn services(
    pool: &PgPool,
    disp: &Arc<TapDispatcher>,
    http: reqwest::Client,
) -> RequestServices {
    let services = services_without_items(pool, disp, http);
    services.set_item_service(&background_items(pool, disp));
    services.set_gather_service(&background_gather(pool, disp));
    services
}

/// The gather service background work lists with. One per binary, for the same
/// reason as [`background_items`].
pub fn background_gather(pool: &PgPool, disp: &Arc<TapDispatcher>) -> Arc<GatherService> {
    static GATHER: OnceLock<Arc<GatherService>> = OnceLock::new();
    GATHER
        .get_or_init(|| {
            let ttl = Duration::from_secs(60);
            let metrics = Arc::new(trovato_kernel::metrics::Metrics::new());
            let gather = GatherService::new(
                pool.clone(),
                CategoryService::new(pool.clone(), ttl, metrics.clone()),
                Arc::new(GatherExtensionRegistry::new()),
                GatherConfig {
                    ttl,
                    max_page_size: 100,
                    access: GatherAccessConfig::default(),
                },
                None,
                metrics,
            );
            gather.set_item_service(background_items(pool, disp));
            // The kernel's own `category_term`, which lists a category's terms.
            let (records, _) = trovato_kernel::content::RecordTypeRegistry::build(
                [],
                &std::collections::HashSet::new(),
            );
            gather.set_record_types(Arc::new(records.with_builtin(
                trovato_kernel::content::category_term_record_type(),
                &std::collections::HashSet::new(),
            )));
            gather
        })
        .clone()
}

fn services_without_items(
    pool: &PgPool,
    disp: &Arc<TapDispatcher>,
    http: reqwest::Client,
) -> RequestServices {
    RequestServices::for_background(pool.clone(), None, None, http)
        .with_plugin_runtime(disp.runtime().clone())
}

/// The item service background work writes through. One per binary, kept here
/// because the services that name it hold it weakly.
pub fn background_items(pool: &PgPool, disp: &Arc<TapDispatcher>) -> Arc<ItemService> {
    static ITEMS: OnceLock<Arc<ItemService>> = OnceLock::new();
    ITEMS
        .get_or_init(|| {
            let services = services_without_items(pool, disp, offline_client());
            let items = Arc::new(ItemService::new(
                pool.clone(),
                disp.clone(),
                services.clone(),
                Duration::from_secs(60),
                Arc::new(trovato_kernel::metrics::Metrics::new()),
            ));
            services.set_item_service(&items);
            items
        })
        .clone()
}

/// An outbound client that cannot reach anything: every connection is refused.
///
/// The default for taps that have no business making a request. `reqwest`'s own
/// default client would go to the real network if a plugin tried.
pub fn offline_client() -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all("http://127.0.0.1:9").expect("proxy url"))
        .build()
        .expect("build offline client")
}

pub fn state_as(
    pool: &PgPool,
    disp: &Arc<TapDispatcher>,
    user: UserContext,
    http: reqwest::Client,
) -> RequestState {
    RequestState::new(user, services(pool, disp, http))
}

/// Dispatch a tap to this binary's plugin and return its raw output.
pub async fn dispatch(
    pool: &PgPool,
    disp: &Arc<TapDispatcher>,
    plugin: &str,
    tap: &str,
    input: &str,
    user: UserContext,
    http: reqwest::Client,
) -> String {
    disp.dispatch_to_plugin(tap, input, plugin, state_as(pool, disp, user, http))
        .await
        .unwrap_or_else(|| panic!("{plugin} did not answer {tap}"))
        .output
}

/// The kernel's comment service, over an item service with no plugin loaded: a
/// comment made here is stored as any comment is and tells no plugin, so a test
/// that hands the plugin its `tap_comment_insert` itself is the only one that does.
pub fn quiet_comments(pool: &PgPool) -> trovato_kernel::services::comment::CommentService {
    static ITEMS: OnceLock<(Arc<ItemService>, RequestServices)> = OnceLock::new();
    let (_, services) = ITEMS.get_or_init(|| {
        let runtime =
            Arc::new(PluginRuntime::new(&PluginConfig::default()).expect("create runtime"));
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let none = Arc::new(TapDispatcher::new(runtime, registry));
        let services = services_without_items(pool, &none, offline_client());
        let items = Arc::new(ItemService::new(
            pool.clone(),
            none,
            services.clone(),
            Duration::from_secs(60),
            Arc::new(trovato_kernel::metrics::Metrics::new()),
        ));
        services.set_item_service(&items);
        (items, services)
    });
    trovato_kernel::services::comment::CommentService::new(pool.clone(), services.clone())
}

/// An `ItemService` wired to the plugin's dispatcher, so creating, viewing and
/// access-checking an Item fires the plugin's taps exactly as the routes do.
pub fn items(pool: &PgPool, disp: &Arc<TapDispatcher>) -> ItemService {
    ItemService::new(
        pool.clone(),
        disp.clone(),
        services(pool, disp, offline_client()),
        Duration::from_secs(60),
        std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
    )
}

/// Import Ritrovo's configuration set, through the kernel's own config importer.
///
/// `demo/config/` is the set itself, not a copy of one: the `topics` category and
/// its terms (which `ritrovo_importer` resolves by label), the `conference` and
/// `speaker` types (which every Item's `type` is a foreign key onto), the four
/// editorial stages (which `ritrovo_access` gates on), the gathers, roles, tiles,
/// menu links and aliases. The demo imports this same directory.
///
/// It used to be `tests/host/tutorial-config/`, a hand-picked subset of the
/// kernel image's copy that CI diffed against the release. That existed because
/// the model was Trovato's; it is Ritrovo's now, so the tests read the real thing
/// and there is no subset to drift.
///
/// The whole set imports or none of it does — references resolve across the
/// directory and then the database, and one unresolved reference fails the import
/// with nothing written — so a test that needs any of it gets all of it.
///
/// Idempotent: the importer upserts.
///
/// A plugin this binary has loaded is told of the category terms it writes, as
/// `trovato config import` tells the enabled ones.
pub async fn import_demo_config(pool: &PgPool) {
    if let Some((_, disp)) = DISPATCHER.get() {
        trovato_kernel::gather::term_taps::connect(
            disp.clone(),
            services(pool, disp, offline_client()),
        );
    }
    // In the place of a boot with `trovato_comments` enabled, which every real import of
    // the roles has first. It cannot be enabled here: the overlay has no module for it,
    // and the kernel withholds every item's fields while an enabled plugin is missing.
    register_declared_permissions(pool).await;

    let storage = trovato_kernel::config_storage::DirectConfigStorage::new(pool.clone());
    let dir = repo_root().join("demo/config");
    trovato_kernel::config_storage::yaml::import_config(&storage, pool, &dir, false)
        .await
        .unwrap_or_else(|e| panic!("import {}: {e:#}", dir.display()));
}

/// Switch the kernel's comment system on for this `AppState`.
///
/// Comments are kernel code — the table is a kernel migration, the service and
/// the routes are in the kernel — behind a feature flag named after the
/// `trovato_comments` plugin: the routes are gated on it and `render_thread`
/// asks `comments_if_enabled` before it renders anything. That plugin is in the
/// kernel image, not in the Ritrovo overlay these suites load, so it cannot be
/// installed here the way a Ritrovo plugin is.
///
/// This is the same two steps the kernel's own comment suites take
/// (`ensure_plugin_enabled` in its test harness): record it installed, and put
/// it in the state's enabled set, which also late-initializes the comment
/// service. Nothing is faked — the code under test is the kernel's real comment
/// service and its real routes.
///
/// What this cannot cover is the permission declaration: `trovato_comments`
/// declares `administer comments` through `tap_perm` and no module is loaded
/// here to answer. [`register_declared_permissions`] stands in for that, and
/// the demo is where both are proved together.
pub async fn enable_comments(state: &trovato_kernel::AppState, pool: &PgPool) {
    trovato_kernel::plugin::status::install_plugin(pool, "trovato_comments", "1.0.0")
        .await
        .expect("record trovato_comments installed");
    state.set_plugin_enabled("trovato_comments", true);
}

/// Register the plugin permissions `demo/config` grants, the way a boot does.
///
/// **Why this exists.** Since Trovato 0.103.0 a role file may name a permission
/// a plugin declared: the kernel dispatches `tap_perm` at boot, writes what it
/// collects to `plugin_permission`, and config-import validation reads that
/// table (`validate_role_permissions`). `demo/config` uses that, and grants
/// `post comments` and `edit own comments` to the authenticated role,
/// `administer comments` to the editorial ones, and `translate content` (declared
/// by the kernel's `trovato_content_translation`) to the editor.
///
/// Import is all-or-nothing, so on a database where nothing has declared those
/// three names every one of the set's files fails and nothing is written. On a
/// real site the boot dispatch is what puts them there, and
/// `scripts/demo-bootstrap.sh` boots once with the plugins enabled before it
/// imports for exactly this reason.
///
/// These suites cannot do that. Each test binary's [`dispatcher`] loads exactly
/// one compiled plugin, so the suite for `ritrovo_notify` has no way to ask
/// `ritrovo_access` what it declares — and `trovato_comments` and
/// `trovato_content_translation` are kernel plugins that are not in the Ritrovo
/// overlay at all, so no suite can load them.
///
/// So the declarations are handed to the kernel's own parser and its own
/// writer, in the shape `tap_perm` returns. Nothing here writes
/// `plugin_permission` directly and nothing grants anything: `persist` is the
/// function boot calls, and the table is a cache of declarations, never a grant.
/// `role_permissions` is still written only by the import under test.
///
/// The cost of the shortcut is stated plainly: this asserts that the three
/// names are declarable, not that those two plugins really declare them. The
/// demo is what proves that, and `scripts/verify-demo.sh` checks it there.
pub async fn register_declared_permissions(pool: &PgPool) {
    use trovato_kernel::plugin::permission_registry::{PluginPermissionRegistry, persist};

    // Exactly what each plugin's `tap_perm` returns for the names `demo/config`
    // grants. Kept to those names: a permission no role file mentions has no
    // business being registered by a test harness.
    let declarations = vec![
        (
            "ritrovo_access".to_string(),
            serde_json::json!([
                {"name": "view incoming conferences", "description": "View incoming (unreviewed) conferences"},
                {"name": "view curated conferences", "description": "View curated (reviewed) conferences"},
                {"name": "edit conferences", "description": "Edit conference content"},
            ])
            .to_string(),
        ),
        (
            "trovato_comments".to_string(),
            serde_json::json!([
                {"name": "administer comments", "description": "Administer comments"},
                {"name": "post comments", "description": "Post comments"},
                {"name": "edit own comments", "description": "Edit own comments"},
            ])
            .to_string(),
        ),
        (
            "trovato_content_translation".to_string(),
            serde_json::json!([
                {"name": "translate content", "description": "Translate content"},
            ])
            .to_string(),
        ),
        (
            "trovato_media".to_string(),
            serde_json::json!([
                {"name": "access media overview", "description": "Access media overview"},
            ])
            .to_string(),
        ),
        // The kernel derives these two from content types that plugins of the
        // kernel image declare, and this overlay does not carry those plugins.
        (
            "trovato_blog".to_string(),
            serde_json::json!([
                {"name": "create blog content", "description": "Create blog posts"},
            ])
            .to_string(),
        ),
        (
            "trovato_page_builder".to_string(),
            serde_json::json!([
                {"name": "create landing_page content", "description": "Create landing pages"},
            ])
            .to_string(),
        ),
        (
            "ritrovo_notify".to_string(),
            serde_json::json!([
                {
                    "name": "manage own subscriptions",
                    "description": "Subscribe to conferences, and see your own subscriptions",
                },
            ])
            .to_string(),
        ),
    ];

    let registry = PluginPermissionRegistry::from_tap_results(declarations);
    persist(pool, &registry)
        .await
        .expect("store the declared plugin permissions demo/config grants");
}

/// The id of a `topics` term, by the label `demo/config` gives it.
pub async fn topic_term(pool: &PgPool, label: &str) -> String {
    sqlx::query_scalar(
        "SELECT id::text FROM category_tag_rows WHERE category_id = 'topics' AND label = $1",
    )
    .bind(label)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("no topics term labelled {label}: {e}"))
}

// ===========================================================================
// HTTPS fixtures
// ===========================================================================

/// An HTTPS server on loopback that answers as a named public host, from files.
///
/// The kernel's `http` host refuses loopback and private addresses **by URL**
/// before it sends anything, and resolves hostnames through a resolver that
/// refuses private answers. Neither can be switched off, and neither should be:
/// they are the SSRF fence. What the kernel does not choose is the
/// `reqwest::Client` a test hands `RequestServices`. So the plugin keeps asking
/// for its real `https://raw.githubusercontent.com/...` URL, the URL passes the
/// fence because it is a public name, and the test's client resolves that one
/// name to this server, which presents a certificate for it signed by a CA only
/// that client trusts.
///
/// The plugin is not modified, not configured, and cannot tell. Any other host
/// it asked for would resolve normally, which is why [`Self::requests`] records
/// every path served: a suite asserts the plugin asked for nothing it did not
/// expect.
pub struct FixtureServer {
    host: String,
    addr: SocketAddr,
    ca_pem: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FixtureServer {
    /// Serve `root/<url path minus prefix>` for `https://<host><prefix>/...`.
    /// Anything without a file answers 404, which is what GitHub answers too.
    pub async fn start(host: &str, prefix: &str, root: PathBuf) -> Self {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Ritrovo test fixtures CA");
        let ca = ca_params.self_signed(&ca_key).unwrap();

        let leaf_key = KeyPair::generate().unwrap();
        let leaf_params = CertificateParams::new(vec![host.to_string()]).unwrap();
        let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));

        let prefix = prefix.to_string();
        let log = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let root = root.clone();
                let prefix = prefix.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).to_string();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    log.lock().unwrap().push(path.clone());

                    let file = path
                        .strip_prefix(&prefix)
                        .filter(|rest| !rest.contains(".."))
                        .map(|rest| root.join(rest.trim_start_matches('/')));
                    let response = match file.and_then(|f| std::fs::read(f).ok()) {
                        Some(body) => {
                            let etag = format!("\"fixture-{}\"", body.len());
                            let mut r = format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\n\
                                 etag: {etag}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                body.len()
                            )
                            .into_bytes();
                            r.extend_from_slice(&body);
                            r
                        }
                        None => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_vec(),
                    };
                    let _ = tls.write_all(&response).await;
                    let _ = tls.shutdown().await;
                });
            }
        });

        Self {
            host: host.to_string(),
            addr,
            ca_pem: ca.pem(),
            requests,
        }
    }

    /// The client a plugin's requests should go out on: the one public host
    /// resolved to this server, and this server's CA trusted.
    pub fn client(&self) -> reqwest::Client {
        reqwest::Client::builder()
            .resolve(&self.host, self.addr)
            .add_root_certificate(reqwest::Certificate::from_pem(self.ca_pem.as_bytes()).unwrap())
            .build()
            .expect("build fixture client")
    }

    /// Every request path served so far, in arrival order.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

// ===========================================================================
// The HTTP app, for the suites that assert on routes
// ===========================================================================

pub struct App {
    pub state: trovato_kernel::AppState,
    router: axum::Router,
    /// The kernel's own routes alone, with no live routes behind them, and a
    /// fallback that says so in [`UNMATCHED_BY_THE_KERNEL`]. Used by
    /// [`App::assert_every_plugin_menu_page_is_reached`] to show that no
    /// kernel route claims a plugin's page before the live routes are tried.
    kernel_only: axum::Router,
}

/// The header the [`App`]'s kernel-only router sets when no kernel route
/// matched the request, which is when the server would try the live routes.
const UNMATCHED_BY_THE_KERNEL: &str = "x-ritrovo-harness-unmatched";

/// The kernel's `AppState` over the overlay, and a router carrying the kernel's
/// own routes with every plugin route behind them, as the server has it.
///
/// Built once per binary, on the shared runtime, for the same address-space
/// reason as [`dispatcher`]. The middleware is the subset of the kernel's
/// production stack these routes read from: the peer address `resolve_client_ip`
/// needs, the client IP the login rate limiter needs, and the Redis session.
///
/// **Call [`prepare_app_database`] first.** `AppState::new` dispatches
/// `tap_install` to any enabled plugin that has not had it, on the kernel's own
/// outbound client, which reaches the real network.
pub async fn app() -> &'static App {
    static APP: OnceLock<App> = OnceLock::new();
    if let Some(app) = APP.get() {
        return app;
    }
    let config = config();
    let state = trovato_kernel::AppState::new(&config)
        .await
        .unwrap_or_else(|e| panic!("AppState::new: {e:#}. These tests need Postgres and Redis."));

    let session_layer = trovato_kernel::session::create_session_layer(
        &config.redis_url,
        tower_sessions::cookie::SameSite::Strict,
        config.runtime.cookie_secure,
    )
    .await
    .expect("create session layer");

    // Every route the kernel itself answers, from the function the server
    // mounts them with, `/mcp` and the tools endpoints among them.
    let routes = trovato_kernel::routes::kernel_router(&state);
    // Plugin routes are NOT merged here. The server serves them from its live
    // routes, which its router reaches only as a fallback, after every kernel
    // route has had its chance (crates/kernel/src/main.rs,
    // `routes::live`): a kernel route that matches a path wins over a plugin
    // route at the same path. Merging them into one router instead lets
    // axum's static-over-parameter rule pick the plugin's `/user/bio` over the
    // kernel's `/user/{id}` (which `auth::router()` carries), so this harness
    // once served a page the real server never reached. The same fallback
    // then resolves URL aliases, and routes again after `negotiate_language`
    // has taken a language prefix off; `Router::layer` middleware runs after
    // route matching, so without it `/it/item/{id}` matches nothing.
    let live = trovato_kernel::routes::live::LiveRoutes::install(
        &state,
        routes.clone().with_state(state.clone()),
        true,
    )
    .expect("build the live plugin, gather and feed routes");
    let kernel_only = routes
        .clone()
        .fallback(|| async {
            (
                axum::http::StatusCode::NOT_FOUND,
                [(UNMATCHED_BY_THE_KERNEL, "1")],
            )
        })
        .with_state(state.clone());
    let router = routes
        .fallback(move |request: axum::extract::Request| {
            trovato_kernel::routes::live::dispatch(live.clone(), request)
        })
        // The item routes read a `ResolvedLanguage` extension and answer 500
        // without it, so a suite that GETs an item page has to layer the
        // kernel's own language middleware. It must sit INSIDE the session
        // layer — it takes a `Session` extractor, and a layer added after the
        // session layer wraps it from the outside, where there is no session to
        // extract. That mistake reads as "Can't extract session" on every route
        // rather than as an ordering problem.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::negotiate_language,
        ))
        // An `Authorization: Bearer` API token signs its request in, as the
        // server's stack does it: inside the session layer, outside the routes.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::authenticate_api_token,
        ))
        // Each request's theme, CSRF, flash and language scopes, inside the
        // session layer as the server has it (crates/kernel/src/main.rs,
        // `scope_theme`). Without it the language negotiation records has
        // nowhere to go, and a link the kernel writes on an Italian page, a
        // gather row's `url` among them, loses its `/it` prefix.
        .layer(axum::middleware::from_fn(
            trovato_kernel::middleware::scope_theme,
        ))
        .layer(session_layer)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trovato_kernel::middleware::resolve_client_ip,
        ))
        .layer(axum::middleware::from_fn(
            |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                req.extensions_mut()
                    .insert(axum::extract::ConnectInfo(SocketAddr::from((
                        [127, 0, 0, 1],
                        0,
                    ))));
                next.run(req).await
            },
        ))
        .with_state(state.clone());

    let _ = APP.set(App {
        state,
        router,
        kernel_only,
    });
    APP.get().expect("app just set")
}

/// Mark every Ritrovo plugin but those in `keep` disabled, where installed.
async fn disable_ritrovo_plugins_except(pool: &PgPool, keep: &[&str]) {
    for name in [
        "ritrovo_importer",
        "ritrovo_access",
        "ritrovo_cfp",
        "ritrovo_forms",
        "ritrovo_notify",
        "ritrovo_translate",
        // The kernel's own, which only the similar-conferences suite enables.
        "trovato_semantic",
    ] {
        if !keep.contains(&name) {
            let _ = trovato_kernel::plugin::status::set_status(
                pool,
                name,
                trovato_kernel::plugin::status::STATUS_DISABLED,
            )
            .await;
        }
    }
}

/// Install and enable the named plugins and record their `tap_install` as done,
/// so building the `AppState` loads them without firing any install tap.
pub async fn prepare_app_database(pool: &PgPool, plugins: &[&'static str]) {
    // Disable every Ritrovo plugin this app does not ask for, FIRST.
    //
    // `app()` builds a real AppState, which runs the migrations of whatever the
    // database says is enabled. The database is shared by every test binary and
    // cargo runs those binaries in parallel, so "whatever is enabled" includes
    // anything another suite switched on and has not switched off. That bites on
    // one plugin in particular: ritrovo_translate declares a dependency on the
    // kernel's trovato_content_translation, which is not in the overlay these
    // tests load, so an AppState built while translate happens to be enabled
    // fails with "depends on 'trovato_content_translation' which is not in the
    // enabled plugin set" — in a suite that has nothing to do with translation.
    //
    // Naming the set positively rather than hoping the database is clean.
    disable_ritrovo_plugins_except(pool, plugins).await;
    if let [only] = plugins {
        // Loaded before anything is imported, so it hears of the terms.
        dispatcher(only);
    }
    for name in plugins {
        install_and_enable(pool, name)
            .await
            .unwrap_or_else(|e| panic!("install {name}: {e}"));
        trovato_kernel::plugin::status::claim_tap_install(pool, name)
            .await
            .unwrap();
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub cookies: String,
    /// The `Location` header, empty when there is none: where a redirect
    /// sends the browser, which for a form post is often the only statement of
    /// the outcome.
    pub location: String,
    pub body: String,
}

impl App {
    pub async fn get(&self, path: &str, cookies: &str) -> Response {
        let mut req = axum::http::Request::get(path);
        if !cookies.is_empty() {
            req = req.header(axum::http::header::COOKIE, cookies);
        }
        self.send(req.body(axum::body::Body::empty()).unwrap())
            .await
    }

    pub async fn send(&self, request: axum::http::Request<axum::body::Body>) -> Response {
        use tower::ServiceExt;
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let header = |name| {
            response
                .headers()
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let content_type = header(axum::http::header::CONTENT_TYPE).join(", ");
        let cookies = header(axum::http::header::SET_COOKIE)
            .iter()
            .filter_map(|c| c.split(';').next().map(str::to_string))
            .collect::<Vec<_>>()
            .join("; ");
        let location = header(axum::http::header::LOCATION).join(", ");
        let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        Response {
            status,
            content_type,
            cookies,
            location,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// [`Self::send`], with the answer's headers whole: its status, headers
    /// and body.
    pub async fn send_raw(
        &self,
        request: axum::http::Request<axum::body::Body>,
    ) -> (u16, axum::http::HeaderMap, String) {
        use tower::ServiceExt;
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 16 * 1024 * 1024).await.unwrap();
        (
            parts.status.as_u16(),
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    /// Every visible plugin page in the menu registry (each `GET` entry a
    /// plugin shows in a menu) is answered by its plugin through this router,
    /// as the server's router answers it.
    ///
    /// First, the kernel dropped nothing any plugin declared: no skipped route,
    /// no refused menu entry, no refused tool and no refused assistant scope. A
    /// dropped declaration leaves no trace in the registry the pages below are
    /// read from, so without this a page the kernel stopped serving would leave
    /// the check instead of failing it.
    ///
    /// Then two things, for each page. No kernel route matches the path, so the
    /// server's router falls through to the live routes rather than answering
    /// itself (a kernel `/user/{id}` once took `/user/bio` that way, and the
    /// demo's account menu linked to a 404). And a signed-in administrator who
    /// requests it through [`App::get`] gets 200 from the plugin. A `{name}` or
    /// `:name` segment is the administrator's own id, which is what a page
    /// under `/user/{uid}` serves to its owner.
    ///
    /// A visible entry that is a plain link (`handler_type` `page`) names a
    /// page the plugin does not serve, so it is the other way round: a kernel
    /// route has to match it, and answer the administrator 200.
    ///
    /// Returns how many pages it checked, so a caller can say it checked some.
    /// Deletes the administrator it signs in as.
    pub async fn assert_every_plugin_menu_page_is_reached(&self) -> usize {
        use tower::ServiceExt;
        let dropped = self.dropped_declarations();
        assert!(
            dropped.is_empty(),
            "the kernel dropped what a plugin declares:\n{}",
            dropped.join("\n")
        );
        let (admin, admin_id) = self.login_as_new_admin_with_id().await;
        let uid = admin_id.to_string();
        let pages: Vec<(String, String, String, bool)> = self
            .state
            .menu_registry()
            .all()
            .filter(|menu| {
                menu.visible
                    && matches!(menu.handler_type.as_str(), "route" | "page")
                    && menu.method.eq_ignore_ascii_case("GET")
            })
            .map(|menu| {
                (
                    menu.plugin.clone(),
                    menu.path.clone(),
                    menu.title.clone(),
                    menu.handler_type == "route",
                )
            })
            .collect();
        for (plugin, pattern, title, served_by_plugin) in &pages {
            let path = pattern
                .split('/')
                .map(|segment| {
                    if segment.starts_with(':')
                        || (segment.starts_with('{') && segment.ends_with('}'))
                    {
                        uid.as_str()
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/");

            let kernel = self
                .kernel_only
                .clone()
                .oneshot(
                    axum::http::Request::get(path.as_str())
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let unmatched = kernel.headers().contains_key(UNMATCHED_BY_THE_KERNEL);
            assert!(
                *served_by_plugin || !unmatched,
                "{plugin}'s \"{title}\" link goes to {path}, which no kernel route answers"
            );
            assert!(
                !*served_by_plugin || unmatched,
                "a kernel route answers {path}, {plugin}'s \"{title}\" page ({pattern}), \
                 so the server never reaches the plugin's route: the kernel said {}",
                kernel.status()
            );

            let page = self.get(&path, &admin).await;
            assert_eq!(
                page.status, 200,
                "{plugin}'s \"{title}\" page at {path} ({pattern}) did not answer: {}",
                page.body
            );
        }
        sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
            .bind(admin_id)
            .execute(self.state.db())
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(admin_id)
            .execute(self.state.db())
            .await
            .unwrap();
        pages.len()
    }

    /// Every declaration of a loaded plugin the kernel did not take, one line
    /// each: what `trovato plugin list` and `/admin/plugins` report. The suites
    /// load Ritrovo's plugins and no others, so each is one of Ritrovo's.
    pub fn dropped_declarations(&self) -> Vec<String> {
        let skips = self.state.plugin_route_skips();
        let mut dropped: Vec<String> = skips
            .shared
            .iter()
            .chain(skips.sites.values().flatten())
            .map(|s| format!("{}: route {} {}: {}", s.plugin, s.method, s.path, s.reason))
            .collect();
        dropped.extend(
            self.state
                .menu_registry()
                .rejections()
                .iter()
                .map(|r| format!("{}: menu entry {}: {}", r.plugin, r.path, r.reason)),
        );
        dropped.extend(
            self.state
                .plugin_tools()
                .rejections()
                .iter()
                .map(|r| format!("{}: tool {}: {}", r.plugin, r.tool, r.reason)),
        );
        dropped.extend(
            self.state
                .assistant_scopes()
                .rejections()
                .iter()
                .map(|r| format!("{}: assistant scope {}: {}", r.plugin, r.scope, r.reason)),
        );
        dropped
    }

    /// Create an ordinary member holding the named demo roles, and log in.
    ///
    /// Returns the session cookie and the new user's id, because a test that
    /// posts a form usually also has to read back the row the post wrote.
    ///
    /// **Not an administrator.** That is the whole point of it beside
    /// [`Self::login_as_new_admin`]: the administrator flag bypasses access
    /// checks and half the kernel's screens are gated on it, so a test that only
    /// ever logs in as an administrator cannot tell a working permission from a
    /// bypassed one. Every authenticated user additionally holds whatever the
    /// `authenticated` role grants, which is where `view own profile` and
    /// `create conference content` come from; `demo/config` has to be imported for those to
    /// exist.
    ///
    /// Roles are named as `demo/config` names them: `"editor"`, `"publisher"`,
    /// `"viewer"`. An unknown name panics rather than silently producing a user
    /// with fewer permissions than the test believes it asked for.
    pub async fn login_as_new_member(&self, roles: &[&str]) -> (String, Uuid) {
        let id = Uuid::now_v7();
        let name = format!("ritrovo-test-member-{}", id.simple());
        let cookies = self.create_and_log_in(id, &name, false).await;

        for role in roles {
            let role_id: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE machine_name = $1")
                .bind(role)
                .fetch_optional(self.state.db())
                .await
                .unwrap()
                .unwrap_or_else(|| {
                    panic!("no role named {role}; import demo/config before asking for it")
                });
            sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
                .bind(id)
                .bind(role_id)
                .execute(self.state.db())
                .await
                .unwrap();
        }

        // The role was granted after the session was established, and the
        // permission service caches per user. Log in again so the session's
        // context carries the roles this test just asked for.
        if roles.is_empty() {
            (cookies, id)
        } else {
            (self.log_in(&name).await, id)
        }
    }

    /// Create a site administrator and log in through `/user/login/json`,
    /// returning the session cookie.
    pub async fn login_as_new_admin(&self) -> String {
        let id = Uuid::now_v7();
        let name = format!("ritrovo-test-admin-{}", id.simple());
        self.create_and_log_in(id, &name, true).await
    }

    /// [`Self::login_as_new_admin`], with the administrator's id, for a test
    /// that deletes the account when it is done.
    pub async fn login_as_new_admin_with_id(&self) -> (String, Uuid) {
        let id = Uuid::now_v7();
        let name = format!("ritrovo-test-admin-{}", id.simple());
        (self.create_and_log_in(id, &name, true).await, id)
    }

    /// POST a form-urlencoded body, the way a browser submits a `<form>`.
    ///
    /// `application/x-www-form-urlencoded` and no `X-CSRF-Token` header, because
    /// that is what a plain HTML form sends and the no-JavaScript claim is only
    /// worth anything if the tests submit the way a browser does. A token
    /// travels in the body under `_token`, for a plugin-served route and a kernel
    /// one alike.
    pub async fn post_form(&self, path: &str, body: &str, cookies: &str) -> Response {
        let mut request = axum::http::Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded");
        if !cookies.is_empty() {
            request = request.header(axum::http::header::COOKIE, cookies);
        }
        self.send(
            request
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    /// Insert a user with a known password, then log in as them.
    async fn create_and_log_in(&self, id: Uuid, name: &str, is_admin: bool) -> String {
        use argon2::password_hash::{PasswordHasher, SaltString, rand_core::OsRng};

        let hash = argon2::Argon2::default()
            .hash_password(TEST_PASSWORD.as_bytes(), &SaltString::generate(&mut OsRng))
            .unwrap()
            .to_string();
        sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, $3, $4, 1)")
            .bind(id)
            .bind(name)
            .bind(&hash)
            .bind(format!("{name}@example.test"))
            .execute(self.state.db())
            .await
            .unwrap();
        if is_admin {
            // An administrator is whoever holds a role with `is_admin`.
            let granted = sqlx::query(
                "INSERT INTO user_roles (user_id, role_id) \
                 SELECT $1, id FROM roles WHERE is_admin AND tenant_id IS NULL LIMIT 1",
            )
            .bind(id)
            .execute(self.state.db())
            .await
            .unwrap();
            assert_eq!(granted.rows_affected(), 1, "no role makes an administrator");
        }

        self.log_in(name).await
    }

    /// Log in an existing test user, returning the session cookie.
    async fn log_in(&self, name: &str) -> String {
        clear_rate_limits().await;
        let response = self
            .send(
                axum::http::Request::post("/user/login/json")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({ "username": name, "password": TEST_PASSWORD })
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status, 200, "login failed: {}", response.body);
        assert!(!response.cookies.is_empty(), "login set no session cookie");
        response.cookies
    }
}

/// The password every user these suites create is given.
const TEST_PASSWORD: &str = "correct horse battery staple";

/// Wait until the cache generations this test's kernel writes bumped have been
/// seen and cleared.
///
/// Since Trovato `1dc0467` a kernel write bumps its cache kind in Redis from a
/// background task, and every server's watcher, this one included, clears that
/// whole kind on its next 250 ms poll. A test that warms a cache after a kernel
/// write and then measures the next request has to let that clear land first,
/// or it can arrive in between and empty the entry the test just warmed. The
/// kernel's own tests wait the same 750 ms (`settle_cache_generations`,
/// `crates/kernel/tests/common/mod.rs`).
pub async fn settle_cache_generations() {
    tokio::time::sleep(std::time::Duration::from_millis(750)).await;
}

/// Forget every rate-limit counter in Redis.
///
/// **Not a workaround for the limiter; test isolation from it.** The kernel
/// limits logins per client IP, and it is right to: a handful of attempts a
/// minute from one address is what a person does and a lot more is what a
/// password guesser does. But every request in these suites arrives from
/// 127.0.0.1, and a suite that signs a fresh user in for each of its tests
/// spends that budget in seconds — so without this the first few tests pass and
/// the rest fail with 429, in an order that depends on how fast the machine is.
/// That is a flake, and it hides real failures behind a fake one.
///
/// It clears counters rather than raising limits, so the limiter that ships is
/// the limiter under test everywhere else, and a suite that wants to prove the
/// limit works can still spend it deliberately.
///
/// Redis failures are ignored: the kernel's own limiter fails open on a Redis
/// error, so a test run against a Redis that cannot be reached is one where
/// nothing was counted in the first place.
pub async fn clear_rate_limits() {
    let Ok(client) = redis::Client::open(redis_url()) else {
        return;
    };
    let Ok(mut conn) = client.get_multiplexed_async_connection().await else {
        return;
    };
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("rate:*")
        .query_async(&mut conn)
        .await
        .unwrap_or_default();
    for key in keys {
        let _: Result<i64, _> = redis::cmd("DEL").arg(&key).query_async(&mut conn).await;
    }
}

/// The root of the Trovato checkout cargo resolved the pinned kernel from.
///
/// The kernel's `templates/` belongs to that checkout, at the pinned rev, and
/// nothing else on disk has the same files. Asked of cargo rather than guessed
/// from `CARGO_HOME`, whose checkout directory names are cargo's own business.
pub fn kernel_source_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let output = std::process::Command::new(env!("CARGO"))
            .args(["metadata", "--format-version", "1"])
            .current_dir(repo_root())
            .output()
            .expect("run cargo metadata");
        assert!(output.status.success(), "cargo metadata failed");
        let metadata: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON");
        let manifest = metadata["packages"]
            .as_array()
            .and_then(|packages| {
                packages
                    .iter()
                    .find(|p| p["name"] == "trovato-kernel")
                    .and_then(|p| p["manifest_path"].as_str())
            })
            .expect("cargo metadata names trovato-kernel");
        // <checkout>/crates/kernel/Cargo.toml
        PathBuf::from(manifest)
            .ancestors()
            .nth(3)
            .expect("the kernel manifest sits three levels under its checkout")
            .to_path_buf()
    })
    .clone()
}

/// Parse a tap or route body as JSON, naming the body when it is not.
pub fn json(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|e| panic!("not JSON ({e}): {raw}"))
}

/// Create a published `conference` Item through `ItemService::create`, which is
/// what fires `tap_item_presave` and `tap_item_insert`, as the author the kernel
/// migrations seed.
///
/// Written as an administrator. A person creating a published item needs
/// `publish content`, and placing it on a stage other than the default needs a
/// workflow transition; the kernel's background principal, which wrote these
/// until Trovato 0.108, now holds what its role grants and neither of those.
/// Neither is what these fixtures are about, and the suites that test who may
/// move what do it explicitly.
///
/// The conference type requires a start and an end date, and the kernel holds
/// every write to that. A fixture that is about something else may leave them
/// out: one with no start date starts on a fixed far day, and one with no end
/// date ends the day it starts.
pub async fn create_conference(
    pool: &PgPool,
    items: &ItemService,
    title: &str,
    stage: Option<&str>,
    mut fields: serde_json::Value,
) -> trovato_kernel::models::Item {
    if fields.get("field_start_date").is_none() {
        fields["field_start_date"] = serde_json::json!("2099-06-01");
    }
    if fields.get("field_end_date").is_none() {
        fields["field_end_date"] = fields["field_start_date"].clone();
    }
    let author = any_user(pool).await;
    items
        .create(
            trovato_kernel::models::CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(fields),
                stage_id: stage.map(|s| Uuid::parse_str(s).unwrap()),
                language: None,
                log: None,
            },
            &UserContext::administrator(author, Vec::new()),
        )
        .await
        .unwrap_or_else(|e| panic!("create conference {title}: {e:#}"))
}

/// A signed-in visitor holding exactly these permissions.
///
/// Synthetic: the permission set is handed over rather than resolved, which is
/// right for testing a tap's own logic and wrong for testing whether anybody can
/// actually hold those permissions. For that, use [`visitor_named`].
pub async fn visitor(pool: &PgPool, permissions: &[&str]) -> UserContext {
    UserContext::authenticated(
        any_user(pool).await,
        permissions.iter().map(|p| (*p).to_string()).collect(),
    )
}

/// The demo's three editorial accounts, active, with their roles, as
/// `scripts/demo-bootstrap.sh` creates them: through the kernel's user and role
/// models, since no plugin may write `users` or `user_roles`. The passwords are
/// the published ones in `docs/EDITORIAL.md`. Idempotent.
pub async fn create_demo_users(pool: &PgPool) {
    use trovato_kernel::models::{CreateUser, Role, UpdateUser, User};
    for (name, role, password) in [
        ("editor_alice", "editor", "ritrovo-editor-demo"),
        ("publisher_bob", "publisher", "ritrovo-publisher-demo"),
        ("viewer_carol", "viewer", "ritrovo-viewer-demo"),
    ] {
        let user = match User::find_by_name(pool, name).await.unwrap() {
            Some(user) => user,
            None => User::create(
                pool,
                CreateUser {
                    name: name.to_string(),
                    password: password.to_string(),
                    mail: format!("{name}@ritrovo.example"),
                    display_name: String::new(),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("create {name}: {e:#}")),
        };
        User::update(
            pool,
            user.id,
            UpdateUser {
                status: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let role = Role::find_by_machine_name(pool, role)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no role {role}; import demo/config first"));
        Role::assign_to_user(pool, user.id, role.id).await.unwrap();
    }
}

/// A real user, with the permissions their real roles really grant.
///
/// The difference from [`visitor`] is the whole point of it. `visitor` proves a
/// tap decides correctly when handed a permission set; this proves the set a
/// signed-in person actually carries, resolved the way the kernel resolves it
/// for a request: `PermissionService::load_user_permissions` over the
/// `user_roles` join, then `context_from_permissions`, which is also what adds
/// the administrator marker.
///
/// So a test using this fails if `demo/config/role.*.yml` stops granting what
/// the plugin reads — which is exactly the failure that a synthetic context
/// cannot see, and the one that would take the demo's editorial workflow down.
pub async fn visitor_named(pool: &PgPool, username: &str) -> UserContext {
    let user = trovato_kernel::models::User::find_by_name(pool, username)
        .await
        .unwrap_or_else(|e| panic!("look up {username}: {e}"))
        .unwrap_or_else(|| panic!("no user named {username}"));

    let permissions = trovato_kernel::permissions::PermissionService::new(
        pool.clone(),
        Duration::from_secs(60),
        std::sync::Arc::new(trovato_kernel::metrics::Metrics::new()),
    )
    .load_user_permissions(&user)
    .await
    .unwrap_or_else(|e| panic!("load permissions for {username}: {e}"));

    // None of the accounts these suites look up by name is an administrator.
    trovato_kernel::permissions::context_from_permissions(&user, permissions, false)
}
