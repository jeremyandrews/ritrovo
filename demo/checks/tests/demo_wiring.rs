//! The demo's wiring, asserted.
//!
//! Each test here pins one thing that is invisible to the compiler and only
//! shows up as a broken demo: a plugin missing from the enable list, a search
//! path in the wrong order, the front-page config gone, one of the eleven places
//! the kernel-release generator owns left behind by a bump. All of them read the
//! real files.
//!
//! The release is the one case where this file is a generator's guard rather
//! than a hand-written expectation: `kernel-release.toml` authors it,
//! `scripts/sync-kernel-release.sh` writes it everywhere, and
//! `kernel_release_is_named_consistently` holds every one of those places to the
//! contract file. So no value here is a copy of the release.

// Test code may panic: a file that cannot be read or parsed IS the failure this
// test reports, so `unwrap` here is the assertion, not a shortcut.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use ritrovo_demo_checks::repo_root;

/// The compose file the demo is driven from.
const COMPOSE: &str = "docker-compose.demo.yml";

/// The image repository the demo's kernel comes from. Not a released value: the
/// tag is, and the tag is derived from `kernel-release.toml`.
const IMAGE_REPO: &str = "ghcr.io/jeremyandrews/trovato";

/// Every template on the demo's `TEMPLATES_DIR` search path.
///
/// Every one is Ritrovo's own: the kernel's tutorial mounts this repository's
/// `docs/tutorial/templates` (`TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates`
/// in its Part 2), so nothing flows from Trovato to here any more. This list is
/// what must EXIST: a gather whose template is missing falls back to the
/// kernel's generic table, which prints every column of every row including
/// `search_vector`.
const TUTORIAL_TEMPLATES: &[&str] = &[
    "page.html",
    "page--front.html",
    "page--item--7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06.html",
    "elements/item--conference.html",
    "elements/item--page.html",
    "elements/item--speaker.html",
    "elements/tile--gather_query--cfps_closing_soon.html",
    "elements/tile--gather_query--conferences_this_month.html",
    "elements/tile--gather_query--front_upcoming.html",
    "elements/tile--gather_query--recent_comments.html",
    "elements/tile--gather_query--topic_cloud.html",
    "form/container.html",
    "includes/sidebar-tile.html",
    "includes/topics.html",
    "gather/includes/conf-card.html",
    "gather/query--ritrovo.all_speakers.html",
    "gather/query--ritrovo.by_city.html",
    "gather/query--ritrovo.by_country.html",
    "gather/query--ritrovo.by_topic.html",
    "gather/query--ritrovo.cfps_closing_soon.html",
    "gather/query--ritrovo.similar_conferences.html",
    "gather/query--ritrovo.conferences_this_month.html",
    "gather/query--ritrovo.open_cfps.html",
    "gather/query--ritrovo.upcoming_conferences.html",
    "gather/query--upcoming_conferences.html",
];

/// Every gather that has a route of its own must have a template of its own.
///
/// The kernel falls back to a generic table that prints every column of every
/// row, `search_vector` included, which is what /location/Germany rendered before
/// this repository owned the location templates.
const ROUTED_GATHERS: &[&str] = &[
    "ritrovo.all_speakers",
    "ritrovo.by_city",
    "ritrovo.by_country",
    "ritrovo.by_topic",
    "ritrovo.cfps_closing_soon",
    "ritrovo.conferences_this_month",
    "ritrovo.open_cfps",
    "ritrovo.upcoming_conferences",
];

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// The one file that authors the pinned Trovato release.
const CONTRACT: &str = "kernel-release.toml";

/// The Trovato release this repository pins, read from [`CONTRACT`].
///
/// Everything else that names the release derives from these two fields, is
/// written by `scripts/sync-kernel-release.sh`, and is checked against this by
/// `kernel_release_is_named_consistently`. The point of reading it here rather
/// than declaring the values again is that this file is then a checker and not a
/// twelfth copy.
struct KernelRelease {
    version: String,
    rev: String,
    /// The nightly image tag, `nightly-<sha>`, when the pin is a kernel `main`
    /// commit rather than a release. `None` for a release pin.
    nightly_image: Option<String>,
    major: String,
    minor: String,
}

impl KernelRelease {
    fn read() -> Self {
        let body = read(CONTRACT);
        let version = contract_field(&body, "version");
        let rev = contract_field(&body, "rev");
        let nightly_image = contract_field_optional(&body, "image");

        let mut parts = version.split('.');
        let major = parts.next().unwrap_or_default().to_string();
        let minor = parts.next().unwrap_or_default().to_string();
        assert!(
            !major.is_empty() && !minor.is_empty() && parts.next().is_some(),
            "{CONTRACT} version {version:?} is not X.Y.Z"
        );
        assert!(
            rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()),
            "{CONTRACT} rev {rev:?} is not a 40-character commit id"
        );

        if let Some(image) = &nightly_image {
            let short = image
                .strip_prefix("nightly-")
                .unwrap_or_else(|| panic!("{CONTRACT} image {image:?} is not a nightly-<sha> tag"));
            assert!(
                short.len() >= 7 && rev.starts_with(short),
                "{CONTRACT} image {image:?} is not the nightly of rev {rev}"
            );
        }

        Self {
            version,
            rev,
            nightly_image,
            major,
            minor,
        }
    }

    /// The git ref the pin names: the release tag, `v` and the version, or for
    /// a nightly pin the commit itself, which has no tag.
    fn source(&self) -> String {
        if self.nightly_image.is_some() {
            self.rev.clone()
        } else {
            format!("v{}", self.version)
        }
    }

    /// What a plugin manifest declares: the version's major and minor.
    fn api(&self) -> String {
        format!("{}.{}", self.major, self.minor)
    }

    /// The kernel's own `KERNEL_API_VERSION`, as the docs write it.
    fn api_pair(&self) -> String {
        format!("({}, {})", self.major, self.minor)
    }

    /// The published kernel image the demo runs.
    fn image(&self) -> String {
        match &self.nightly_image {
            Some(tag) => format!("{IMAGE_REPO}:{tag}"),
            None => format!("{IMAGE_REPO}:{}", self.version),
        }
    }
}

/// An optional `key = "value"` line of the contract file.
fn contract_field_optional(body: &str, key: &str) -> Option<String> {
    let prefix = format!("{key} = \"");
    body.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|rest| rest.strip_suffix('"'))
        .map(str::to_string)
}

/// One `key = "value"` line of the contract file.
///
/// Anchored on the line start and on both quotes, matching the reader in
/// `scripts/sync-kernel-release.sh`. A narrow match is safe here and only here:
/// this file is written by that script and holds two keys, both always
/// double-quoted. It is not a TOML parser and must not be pointed at one.
fn contract_field(body: &str, key: &str) -> String {
    let prefix = format!("{key} = \"");
    body.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{CONTRACT} has no {key} = \"...\" line"))
        .to_string()
}

/// Everything between a named `kernel-release` marker pair, markers excluded.
///
/// The markers ride in whatever comment syntax the host file already uses, so
/// this matches on the marker text inside the line rather than on the whole line.
fn marker_block(body: &str, name: &str, whence: &str) -> String {
    let begin = format!("kernel-release:begin {name}");
    let end = format!("kernel-release:end {name}");
    let mut inside = false;
    let mut seen = false;
    let mut closed = false;
    let mut block = String::new();
    for line in body.lines() {
        if inside && line.contains(&end) {
            inside = false;
            closed = true;
        }
        if inside {
            block.push_str(line);
            block.push('\n');
        }
        if line.contains(&begin) {
            inside = true;
            seen = true;
        }
    }
    assert!(seen, "{whence} has no `{begin}` marker");
    assert!(closed, "the `{begin}` block in {whence} is never closed");
    block
}

/// The value of a `KEY: value` line in the compose file, with quotes stripped.
///
/// Deliberately a line scan rather than a YAML parse: the point is to assert on
/// what a reader sees in the file, and pulling a YAML crate into a workspace that
/// otherwise compiles to WASM buys nothing.
fn compose_env(key: &str) -> String {
    let compose = read(COMPOSE);
    let needle = format!("{key}:");
    let line = compose
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(&needle))
        .unwrap_or_else(|| panic!("{COMPOSE} has no {key} entry"));
    line[needle.len()..]
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_string()
}

/// Directory names under `plugins/`, which are also the plugin machine names.
fn workspace_plugins() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(repo_root().join("plugins"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn every_plugin_is_in_the_demo_enable_list() {
    let bootstrap = read("scripts/demo-bootstrap.sh");
    let plugins = workspace_plugins();
    assert_eq!(
        plugins.len(),
        6,
        "expected six Ritrovo plugins: {plugins:?}"
    );

    for name in plugins {
        assert!(
            bootstrap.contains(&name),
            "scripts/demo-bootstrap.sh never mentions '{name}', so the demo \
             installs a plugin it never enables"
        );
    }
}

/// The line number of the first line that RUNS the given trovato command text.
///
/// Commands only, never comments. The strings these tests match on appear both
/// in the script's header comment, which explains the ordering, and in the code
/// that implements it — and the header happens to mention them in the right
/// order, so a test that searched the whole file passed by reading prose rather
/// than by reading the script.
fn first_line_running(script: &str, needle: &str) -> usize {
    script
        .lines()
        .position(|line| {
            let line = line.trim_start();
            line.starts_with("./trovato") && line.contains(needle)
        })
        .unwrap_or_else(|| panic!("demo-bootstrap.sh never runs a line containing `{needle}`"))
}

#[test]
fn config_is_imported_before_any_plugin_with_an_install_tap_is_enabled() {
    // The install-order trap: ritrovo_importer resolves the topic taxonomy once,
    // in tap_install, and tap_install fires when the plugin is enabled and the
    // server next starts. Enable it before the taxonomy exists and it imports
    // every conference untagged, recoverable only by resetting
    // tap_install_called and restarting. Line order in the script is the fix, so
    // line order is what this pins.
    //
    // This used to say "before ANY plugin is enabled", which was the right rule
    // stated too broadly, and it stopped being true when the set began naming a
    // plugin's own permission: `manage own subscriptions` validates only if the
    // declaring plugin has been enabled AND the server booted once, because a
    // boot is the only thing that dispatches `tap_perm`. So ritrovo_notify is
    // enabled first, deliberately, and the rule is now stated as what it always
    // meant.
    let bootstrap = read("scripts/demo-bootstrap.sh");
    let import = first_line_running(&bootstrap, "config import");
    let bulk_enable = first_line_running(&bootstrap, r#"plugin enable "$plugin""#);
    assert!(
        import < bulk_enable,
        "demo-bootstrap.sh enables the plugin set (line {}) before `config import` \
         (line {}); the importer will find zero taxonomy terms",
        bulk_enable + 1,
        import + 1
    );
}

#[test]
fn the_only_plugin_enabled_before_the_import_has_no_install_tap() {
    // The exemption above is safe for exactly one reason: ritrovo_notify has no
    // tap_install, so enabling it early runs nothing that could depend on the
    // configuration set. If it ever grows one, this fails rather than the demo
    // silently importing a taxonomy-less site.
    let bootstrap = read("scripts/demo-bootstrap.sh");
    let import = first_line_running(&bootstrap, "config import");
    let early = first_line_running(&bootstrap, "plugin enable ritrovo_notify");
    assert!(
        early < import,
        "ritrovo_notify is no longer enabled before the import; the set names its \
         permission, so the import will fail with 'unknown permission'"
    );

    let manifest = read("plugins/ritrovo_notify/ritrovo_notify.info.toml");
    assert!(
        !manifest.contains("tap_install"),
        "ritrovo_notify now declares tap_install, and demo-bootstrap.sh enables it \
         before the config set is imported; move it back with the other five and \
         find another way to register its permission"
    );
}

#[test]
fn the_bootstrap_boots_once_between_enabling_notify_and_importing() {
    // Enabling the plugin is half of it. `plugin enable` on the CLI does not
    // dispatch tap_perm; only a boot does, and only a boot writes
    // plugin_permission, which is the table config-import validation reads. Skip
    // the boot and the import fails on one line and writes nothing.
    let bootstrap = read("scripts/demo-bootstrap.sh");
    let early = first_line_running(&bootstrap, "plugin enable ritrovo_notify");
    let import = first_line_running(&bootstrap, "config import");
    let serve = bootstrap
        .lines()
        .enumerate()
        .filter(|(_, line)| line.trim_start().starts_with("./trovato serve"))
        .map(|(i, _)| i)
        .find(|&i| i > early)
        .expect("demo-bootstrap.sh never boots after enabling ritrovo_notify");
    assert!(
        serve < import,
        "demo-bootstrap.sh does not boot between enabling ritrovo_notify (line {}) \
         and importing the config set (line {}), so tap_perm is never dispatched \
         and 'manage own subscriptions' is an unknown permission",
        early + 1,
        import + 1
    );
}

#[test]
fn the_bootstrap_imports_ritrovos_own_configuration_set() {
    // The set used to come from the kernel image's tutorial directory. It is this
    // repository's now, and the demo has to be reading the copy that the model is
    // built in rather than the one the image still ships.
    let bootstrap = read("scripts/demo-bootstrap.sh");
    assert!(
        bootstrap.contains("RITROVO_CONFIG_DIR:-/ritrovo/demo/config"),
        "demo-bootstrap.sh does not default its config directory to demo/config"
    );
    assert!(
        !bootstrap.contains("/app/docs/tutorial/config"),
        "demo-bootstrap.sh still reads the config set out of the kernel image"
    );
    let compose = read(COMPOSE);
    assert!(
        compose.contains("RITROVO_CONFIG_DIR: /ritrovo/demo/config"),
        "{COMPOSE} does not point the kernel at demo/config"
    );
}

#[test]
fn every_routed_gather_has_a_template_of_its_own() {
    for query_id in ROUTED_GATHERS {
        let config: PathBuf = repo_root()
            .join("demo/config")
            .join(format!("gather_query.{query_id}.yml"));
        assert!(
            config.is_file(),
            "{} is routed but has no gather definition",
            config.display()
        );
        let template: PathBuf = repo_root()
            .join("docs/tutorial/templates/gather")
            .join(format!("query--{query_id}.html"));
        assert!(
            template.is_file(),
            "gather {query_id} has no template, so its route renders the kernel's \
             generic table: every column of every row, search_vector included"
        );
    }
}

#[test]
fn the_conference_type_declares_the_fields_the_templates_and_importer_use() {
    // The type, the templates and the importer have to agree on field names.
    // A rename that reaches two of the three is invisible until a page renders
    // blank, which is how field_venue_photo and field_photo survived a model
    // change in the first place.
    let conference = read("demo/config/item_type.conference.yml");
    for field in [
        "field_url",
        "field_start_date",
        "field_end_date",
        "field_city",
        "field_country",
        "field_online",
        "field_has_cfp",
        "field_cfp_url",
        "field_cfp_end_date",
        "field_description",
        "field_logo",
        "field_venue_photos",
        "field_schedule_pdf",
        "field_speakers",
        "field_topics",
        "field_language",
        "field_source_id",
        "field_editor_notes",
    ] {
        assert!(
            conference.contains(&format!("field_name: {field}")),
            "the conference type does not declare {field}"
        );
    }
    // Topics are a reference to the `topics` category (STATUS 29.1), the kind
    // whose value is the uuid array the importer, the seeds and the gathers
    // already use. Declared as anything else, a form save would write a
    // string over the array.
    assert!(
        conference.contains(
            "field_name: field_topics\n      field_type:\n        CategoryReference: topics\n"
        ),
        "field_topics must be a CategoryReference to the topics category"
    );

    let speaker = read("demo/config/item_type.speaker.yml");
    for field in ["field_bio", "field_headshot", "field_website"] {
        assert!(
            speaker.contains(field),
            "the speaker type does not declare {field}"
        );
    }
    // The declaration, not the word: both type files explain in their comments
    // what they deliberately do NOT declare, and a bare substring match reads
    // those explanations as declarations.
    assert!(
        !speaker.contains("field_name: field_conferences"),
        "speaker must not hold a forward conference reference: the conference \
         holds field_speakers and the kernel computes the reverse"
    );
}

#[test]
fn ritrovo_overlay_wins_the_plugin_search_path() {
    let plugins_dir = compose_env("PLUGINS_DIR");
    let entries: Vec<&str> = plugins_dir.split(':').collect();
    assert!(
        entries.len() >= 2,
        "PLUGINS_DIR must append the Ritrovo overlay to the kernel's own \
         plugins dir, got {plugins_dir:?}"
    );
    assert_eq!(
        entries.first().copied(),
        Some("/app/plugins"),
        "the kernel's own plugins must come first in {plugins_dir:?}"
    );
    assert!(
        entries.last().unwrap().contains("overlay/plugins"),
        "the Ritrovo overlay must come last so it wins name collisions, \
         got {plugins_dir:?}"
    );
}

/// The kernel refuses `ritrovo_importer` and every `trovato_` name outside the first
/// directory of `PLUGINS_DIR` unless `PLUGIN_OVERRIDES` lists it, and then starts
/// without the plugin. So the demo lists what its own directory holds of them, no
/// more, and asks `trovato plugin check` before the first server starts.
#[test]
fn the_demo_names_the_kernel_names_it_overrides_and_checks_every_plugin_first() {
    let build = read("scripts/build-kernel-plugins.sh");
    let mut kept: Vec<String> = workspace_plugins()
        .into_iter()
        .filter(|name| name == "ritrovo_importer" || name.starts_with("trovato_"))
        .chain(
            build
                .lines()
                .filter_map(|line| line.strip_prefix("add "))
                .map(str::to_string),
        )
        .collect();
    kept.sort();
    assert_eq!(compose_env("PLUGIN_OVERRIDES"), kept.join(","));

    let bootstrap = read("scripts/demo-bootstrap.sh");
    let check = first_line_running(&bootstrap, "./trovato plugin check");
    let serve = first_line_running(&bootstrap, "./trovato serve");
    assert!(
        check < serve,
        "a server starts before the plugins are checked"
    );
}

#[test]
fn tutorial_templates_win_the_template_search_path() {
    let templates_dir = compose_env("TEMPLATES_DIR");
    let entries: Vec<&str> = templates_dir.split(':').collect();
    assert_eq!(
        entries.first().copied(),
        Some("/app/templates"),
        "the kernel's own templates must come first in {templates_dir:?}"
    );
    assert!(
        entries.last().unwrap().contains("docs/tutorial/templates"),
        "the tutorial templates must come last so page--front.html and the \
         gather templates override the kernel's, got {templates_dir:?}"
    );
}

/// The demo keeps the kernel's item cache lifetime (STATUS 39.1).
///
/// It used to set `CACHE_TTL_ITEMS: 10`, because a plugin's raw write could not
/// empty the item cache and a promoted conference stayed stale on its own page
/// for the cache's lifetime. Since Trovato `1dc0467` a plugin's raw write bumps
/// the item cache generation (`crates/kernel/src/host/db.rs:306`), and
/// `a_kernel_edit_and_a_plugin_s_raw_write_show_at_once_and_no_view_leaks` and
/// `scripts/verify-demo.sh` show the write on the page at once. A shortened
/// lifetime here would hide a regression of that, so none may come back.
#[test]
fn the_demo_keeps_the_kernel_s_item_cache_lifetime() {
    let compose = read(COMPOSE);
    let set = item_cache_lifetime_settings(&compose);
    assert!(
        set.is_empty(),
        "{COMPOSE} sets the item cache's lifetime, which would hide a plugin write \
         that does not reach the page: {set:?}"
    );
}

/// Every line of a Compose file that sets `CACHE_TTL_ITEMS`, in either form an
/// `environment:` block takes: a mapping (`CACHE_TTL_ITEMS: 10`) or a list
/// (`- CACHE_TTL_ITEMS=10`), quoted or not. A comment is not a setting, and
/// another cache's lifetime is not this one.
fn item_cache_lifetime_settings(compose: &str) -> Vec<&str> {
    compose
        .lines()
        .filter(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return false;
            }
            let entry = line.strip_prefix('-').map_or(line, str::trim_start);
            let entry = entry.trim_start_matches(['"', '\'']);
            entry
                .strip_prefix("CACHE_TTL_ITEMS")
                .is_some_and(|rest| rest.trim_start().starts_with([':', '=']))
        })
        .collect()
}

#[test]
fn an_item_cache_lifetime_is_found_in_either_compose_form_and_nothing_else_is() {
    let compose = "\
services:
  trovato:
    environment:
      # CACHE_TTL_ITEMS: 10 was the old setting
      CACHE_TTL_SESSIONS: 60
      CACHE_TTL_ITEMSET: 5
  a:
    environment:
      CACHE_TTL_ITEMS: ${CACHE_TTL_ITEMS:-10}
  b:
    environment:
      - CACHE_TTL_ITEMS=10
  c:
    environment:
      - \"CACHE_TTL_ITEMS=10\"
";
    assert_eq!(
        item_cache_lifetime_settings(compose),
        vec![
            "      CACHE_TTL_ITEMS: ${CACHE_TTL_ITEMS:-10}",
            "      - CACHE_TTL_ITEMS=10",
            "      - \"CACHE_TTL_ITEMS=10\"",
        ]
    );
}

#[test]
fn pagefind_index_dir_is_first_and_is_not_a_read_only_mount() {
    // The first STATIC_DIR entry receives the generated Pagefind index, so it has
    // to be writable. Both other entries are read-only mounts; putting either
    // first makes the index build fail at cron time and nowhere earlier.
    let static_dir = compose_env("STATIC_DIR");
    let entries: Vec<&str> = static_dir.split(':').collect();
    let first = entries.first().copied().unwrap_or_default();
    assert!(
        first.contains("index"),
        "the first STATIC_DIR entry receives the Pagefind index and must be the \
         writable volume, got {static_dir:?}"
    );
    assert!(
        !first.starts_with("/app/") && !first.contains("/ritrovo/docs"),
        "the first STATIC_DIR entry is a read-only path: {first}"
    );
}

#[test]
fn demo_config_sets_the_front_page_to_the_welcome_page_item() {
    // Setting the front page is the last step of the install, and the only one
    // the tutorial config set does not carry. It rides in as its own one-file
    // config set so the demo needs no admin form and no SQL.
    //
    // Until A9 this asserted /conferences, which the kernel answers with a 307
    // because it renders a front page in place only when it names an item. The
    // brief replaced the redirect with a rendered page--front.html, so the value
    // is now an item, and that item has to be one the demo seeds, in English
    // and with the Italian translation /it/ overlays.
    const WELCOME: &str = "7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06";
    let front_page = read("demo/config/variable.site_front_page.yml");
    assert!(
        front_page.contains("key: site_front_page"),
        "demo/config/variable.site_front_page.yml must set the \
         site_front_page variable, got:\n{front_page}"
    );
    assert!(
        front_page
            .lines()
            .any(|l| l.trim() == format!("value: /item/{WELCOME}")),
        "the demo front page must be /item/{WELCOME}, got:\n{front_page}"
    );
    let item = read(&format!("demo/config/seed-content/item.{WELCOME}.yml"));
    assert!(
        item.contains("type: page") && item.contains("status: 1"),
        "the front page item must be a published page"
    );
    let italian = read(&format!(
        "demo/config/seed-italian/item_translation.{WELCOME}.it.yml"
    ));
    assert!(
        italian.contains(&format!("item_id: {WELCOME}")) && italian.contains("language: it"),
        "the front page item has no Italian translation for /it/"
    );
}

#[test]
fn the_bootstrap_enables_the_plugin_that_builds_the_search_index() {
    // Without trovato_search nothing ever builds a Pagefind index, and /search
    // falls back to the server's search (it was blank until Trovato 5a2bcd0f,
    // G-SEARCH-PAGE-BLANK-WITHOUT-INDEX). The plugin ships in the image and
    // declares default_enabled = false, so the demo has to ask for it.
    //
    // It has to be asked for BEFORE the final serve, too: the kernel reads the
    // enabled set once when it builds its state, so enabling this on a running
    // server leaves the rebuild switched off until the next restart.
    let bootstrap = read("scripts/demo-bootstrap.sh");
    assert!(
        bootstrap.contains("trovato_search"),
        "scripts/demo-bootstrap.sh never enables trovato_search, so the demo's \
         search page has no index to load"
    );
    let enable = bootstrap
        .rfind("plugin enable")
        .expect("demo-bootstrap.sh never enables a plugin");
    let serve = bootstrap
        .rfind("exec ./trovato serve")
        .expect("demo-bootstrap.sh never execs the server");
    assert!(
        enable < serve,
        "demo-bootstrap.sh enables a plugin after the final serve, which the \
         kernel will not notice until the next restart"
    );
}

#[test]
fn the_demo_corrects_the_tutorials_call_for_papers_link() {
    // Trovato's tutorial set points the main menu's "Call for Papers" at
    // /open-cfps, which is not a route and not an alias: the gather is at /cfps.
    // The demo overrides the row by importing a same-uuid copy after the tutorial
    // set, so the id has to match and the path has to be the corrected one.
    let link = read("demo/config/menu_link.0193a5a0-0004-7000-8000-000000000003.yml");
    assert!(
        link.contains("id: 0193a5a0-0004-7000-8000-000000000003"),
        "the corrected menu link must carry the tutorial row's id, or it adds a \
         second link instead of replacing the broken one, got:\n{link}"
    );
    // The `path:` line, not the whole file: the comment above it names the broken
    // path on purpose, to say what is being corrected and why.
    let path_line = link
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("path:"))
        .unwrap_or_else(|| panic!("the corrected menu link declares no path:\n{link}"));
    assert_eq!(
        path_line, "path: /cfps",
        "the corrected menu link must point at /cfps, the gather's canonical url"
    );
}

#[test]
fn the_conference_template_renders_its_own_fields_and_not_the_kernels_dump() {
    // The kernel concatenates a generic `label: value` dump of every scalar field
    // and every plugin's tap_item_view output into one `children` string
    // (G-RENDER-CHILDREN-MIXES-FIELD-DUMP-AND-PLUGIN-OUTPUT). Rendering it printed
    // every conference field twice, internal ones included. This template renders
    // its fields in their own places instead, so it must not reach for `children`.
    let template = read("docs/tutorial/templates/elements/item--conference.html");
    assert!(
        !template.contains("{{ children"),
        "elements/item--conference.html renders `children`, which puts the \
         kernel's raw field dump back on the page"
    );
    for field in [
        "field_start_date",
        "field_end_date",
        "field_city",
        "field_country",
        "field_language",
    ] {
        assert!(
            template.contains(field),
            "elements/item--conference.html no longer renders {field}, which the \
             kernel's dump used to cover for"
        );
    }
}

#[test]
fn every_tutorial_template_the_demo_needs_is_vendored() {
    for name in TUTORIAL_TEMPLATES {
        let path: PathBuf = repo_root().join("docs/tutorial/templates").join(name);
        let body = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing vendored template {}: {e}", path.display()));
        assert!(
            !body.trim().is_empty(),
            "vendored template {} is empty",
            path.display()
        );
    }
}

#[test]
fn no_stray_files_in_the_vendored_template_tree() {
    // A file here that this list does not have would render in the demo and be
    // accounted for nowhere.
    let root = repo_root().join("docs/tutorial/templates");
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                found.push(relative);
            }
        }
    }
    found.sort();
    let mut expected: Vec<String> = TUTORIAL_TEMPLATES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    expected.sort();
    assert_eq!(found, expected);
}

#[test]
fn kernel_release_is_named_consistently() {
    let release = KernelRelease::read();
    let fix = "run scripts/sync-kernel-release.sh";

    // The demo's two kernel services. Asserted as "every image line naming the
    // Trovato repository carries the pinned tag", not as "the pinned tag appears
    // twice": a third service added later is then covered without editing this,
    // and one of the two left behind on the old tag still fails.
    let compose = read(COMPOSE);
    let images: Vec<&str> = compose
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("image:") && line.contains(IMAGE_REPO))
        .collect();
    assert_eq!(
        images.len(),
        2,
        "{COMPOSE} should run two kernel services, found {images:?}"
    );
    let expected_image = format!("image: {}", release.image());
    for line in images {
        assert_eq!(
            line, expected_image,
            "{COMPOSE} runs a kernel image that is not the pinned release; {fix}"
        );
    }

    // The three git dependencies. Cargo cannot read a `rev` out of another file, so
    // the literal sha in the manifest is unavoidable and this is the only thing
    // holding it to the contract file.
    let manifest = read("Cargo.toml");
    for dependency in ["trovato-sdk", "trovato-kernel"] {
        let line = manifest
            .lines()
            .find(|line| line.starts_with(&format!("{dependency} = ")))
            .unwrap_or_else(|| panic!("Cargo.toml has no {dependency} dependency"));
        let pinned = line
            .split("rev = \"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_else(|| panic!("Cargo.toml pins no rev for {dependency}: {line}"));
        assert_eq!(
            pinned, release.rev,
            "Cargo.toml pins {dependency} at a commit {CONTRACT} does not name; {fix}"
        );
    }

    // The pin recorded in the manifest's comment, which is what a reader of
    // Cargo.toml actually sees.
    let recorded = marker_block(&manifest, "pin", "Cargo.toml");
    for value in [
        release.source(),
        release.rev.clone(),
        release.version.clone(),
        release.api_pair(),
    ] {
        assert!(
            recorded.contains(&value),
            "the recorded pin in Cargo.toml does not name {value}; {fix}"
        );
    }

    // The five plugin manifests, which were not checked before this: each
    // declares the oldest kernel its plugin is promised to run on, and the honest
    // value is the contract it was compiled and tested against.
    let declaration = format!("api_version = \"{}\"", release.api());
    for plugin in workspace_plugins() {
        let path = format!("plugins/{plugin}/{plugin}.info.toml");
        assert!(
            read(&path).lines().any(|line| line.trim() == declaration),
            "{path} does not declare {declaration}; {fix}"
        );
    }

    // The documentation, block by block rather than "the string appears
    // somewhere in the file". A dated sentence about a release the pin has since
    // moved past is history and is correct forever; only what is inside the
    // markers is a live value, and only that is asserted.
    for (doc, block) in [("README.md", "pin"), ("docs/INSTALL.md", "api")] {
        let body = read(doc);
        let generated = marker_block(&body, block, doc);
        assert!(
            generated.contains(&release.version),
            "the kernel-release:{block} block in {doc} does not name Trovato {}; {fix}",
            release.version
        );
    }
    // The image block names the image, which for a nightly pin carries the
    // commit rather than the version.
    let image = marker_block(&read("docs/INSTALL.md"), "image", "docs/INSTALL.md");
    assert!(
        image.contains(&release.image()),
        "the kernel-release:image block in docs/INSTALL.md does not name {}; {fix}",
        release.image()
    );
    let pin = marker_block(&read("README.md"), "pin", "README.md");
    for value in [release.source(), release.rev.clone(), release.image()] {
        assert!(
            pin.contains(&value),
            "the kernel-release:pin block in README.md does not name {value}; {fix}"
        );
    }
}

#[test]
fn demo_scripts_are_executable() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for script in [
            "scripts/serve-demo.sh",
            "scripts/demo-bootstrap.sh",
            "scripts/demo-cron.sh",
            "scripts/verify-demo.sh",
        ] {
            let path = repo_root().join(script);
            let mode = fs::metadata(&path)
                .unwrap_or_else(|e| panic!("missing {script}: {e}"))
                .permissions()
                .mode();
            assert!(
                mode & 0o111 != 0,
                "{script} is not executable; compose runs it directly"
            );
        }
    }
}

#[test]
fn compose_runs_the_bootstrap_and_the_cron_poker() {
    let compose = read(COMPOSE);
    for script in ["demo-bootstrap.sh", "demo-cron.sh"] {
        assert!(compose.contains(script), "{COMPOSE} never runs {script}");
    }
}

/// The demo's plugin builder compiles from a copy of the sources, and that copy
/// carries the committed `Cargo.lock`. Without it Cargo resolves the newest
/// compatible version of every dependency on each fresh volume, so the demo
/// could run plugins built against versions CI never built or tested.
#[test]
fn the_demo_builds_the_plugins_from_the_committed_lockfile() {
    let compose = read(COMPOSE);
    let staging: Vec<&str> = compose
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("cp ") && line.ends_with("/build/src/"))
        .collect();
    assert_eq!(
        staging.len(),
        1,
        "{COMPOSE} should stage the sources into /build/src with one cp: {staging:?}"
    );
    assert!(
        staging[0]
            .split_whitespace()
            .any(|arg| arg == "/src/Cargo.lock"),
        "{COMPOSE} stages the sources without Cargo.lock: {}",
        staging[0]
    );
    assert!(
        compose.contains("cd /build/src && cargo build --target wasm32-wasip1 --release"),
        "{COMPOSE} no longer builds the plugins in the staged copy"
    );
    assert!(
        fs::metadata(repo_root().join("Cargo.lock")).is_ok(),
        "Cargo.lock is not committed"
    );
}

/// The contract names the API the pinned kernel actually serves, and the kernel
/// itself accepts every plugin manifest.
///
/// `kernel_release_is_named_consistently` holds every derived location to
/// `kernel-release.toml`, which only proves the repository agrees with itself.
/// This holds the contract to the kernel: the `trovato-kernel` crate compiled
/// here is the pinned rev, and its `KERNEL_API_VERSION` is derived from its own
/// workspace version. So a pin whose `version` was written by hand, or a kernel
/// whose version moved (it went from 0.107.0 back to 0.106.0 on `main`, and
/// then refused every Ritrovo plugin declaring 0.107 at load), fails here, at
/// `cargo test`, and not as a demo that never becomes healthy.
#[test]
fn the_pinned_kernel_accepts_every_plugin_manifest() {
    let release = KernelRelease::read();
    let fix = "run scripts/sync-kernel-release.sh";
    let (major, minor) = trovato_kernel::plugin::KERNEL_API_VERSION;
    assert_eq!(
        release.api_pair(),
        format!("({major}, {minor})"),
        "{CONTRACT} version {} is not the pinned kernel's KERNEL_API_VERSION; {fix}",
        release.version
    );

    for plugin in workspace_plugins() {
        let path = repo_root().join(format!("plugins/{plugin}/{plugin}.info.toml"));
        let info = trovato_kernel::plugin::PluginInfo::parse(&path)
            .unwrap_or_else(|e| panic!("the pinned kernel cannot parse {}: {e:#}", path.display()));
        if let Err(e) = info.check_api_compatibility() {
            panic!("the pinned kernel refuses {plugin} at load: {e:#}; {fix}");
        }
        assert_eq!(
            info.api_version,
            format!("{major}.{minor}"),
            "{plugin} declares an api_version older than the kernel it is built and \
             tested against; {fix}"
        );
    }
}

/// On `/it/`, the first upcoming conference card must link the Italian page of
/// the conference Postgres says comes first, not merely some `/it/` address
/// that answers 200: a card linking another conference, or `/it/` itself,
/// would pass a prefix test.
#[test]
fn verify_demo_ties_the_italian_front_card_to_the_first_conference() {
    let script = read("scripts/verify-demo.sh");
    let start = script
        .find("upcoming_ids=")
        .expect("no upcoming conferences check");
    let section = &script[start..];
    let section = &section[..section
        .find("check_list_tile()")
        .expect("no list tile checks after the upcoming conferences check")];
    assert!(
        section.contains("first_url_it=\"/it$(card_url it)\""),
        "the Italian card's expected address is not the first conference's Italian address:\n{section}"
    );
    assert!(
        section.contains("source='/item/$first'"),
        "the expected address is not looked up for the first conference:\n{section}"
    );
    assert!(
        section.contains("[ \"$href_it\" = \"$first_url_it\" ]"),
        "the Italian card's link is not compared with the expected address:\n{section}"
    );
    assert!(
        !section.contains("\"$href_it\" == /it/*"),
        "a prefix test passes a card that links the wrong conference:\n{section}"
    );
}

/// The demo's one block of a service, from its name to the next service.
fn compose_service(name: &str) -> String {
    let compose = read(COMPOSE);
    let header = format!("\n  {name}:\n");
    let start = compose
        .find(&header)
        .unwrap_or_else(|| panic!("{COMPOSE} has no {name} service"));
    let rest = &compose[start + header.len()..];
    // The next line indented by exactly two spaces opens the next service.
    let end = rest
        .lines()
        .scan(0usize, |offset, line| {
            let at = *offset;
            *offset += line.len() + 1;
            Some((at, line))
        })
        .find(|(_, line)| {
            line.starts_with("  ") && !line.starts_with("   ") && !line.trim().starts_with('#')
        })
        .map(|(at, _)| at)
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

/// The demo's mail catcher (A12b): Mailpit, pinned by the digest of its image
/// index so arm64 and amd64 run the same build, its web UI and API published on
/// the host's loopback interface only, and its SMTP port on the demo network
/// alone. A published SMTP port would make the demo an open relay sink for
/// the host's network; a tag alone would let the image change under the demo.
#[test]
fn mailpit_is_pinned_by_digest_with_only_its_ui_on_loopback() {
    let mailpit = compose_service("mailpit");
    let image = mailpit
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("image: "))
        .expect("the mailpit service names an image");
    assert!(
        image.starts_with("axllent/mailpit:") && image.contains("@sha256:"),
        "Mailpit must be pinned by digest, got {image}"
    );
    let digest = image.split("@sha256:").nth(1).unwrap();
    assert_eq!(digest.len(), 64, "{image}");
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()), "{image}");

    let ports: Vec<&str> = mailpit
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("- \""))
        .collect();
    assert_eq!(
        ports,
        ["- \"127.0.0.1:${RITROVO_MAILPIT_PORT:-8025}:8025\""],
        "only the web UI, and only on loopback"
    );
    assert!(
        !mailpit.contains("1025:"),
        "the SMTP port is published: {mailpit}"
    );
}

/// The kernel mails the demo's mail catcher and nothing else: no real relay,
/// no credentials, no encryption a catcher does not speak.
#[test]
fn the_kernel_mails_only_the_demo_mail_catcher() {
    assert_eq!(compose_env("SMTP_HOST"), "mailpit");
    assert_eq!(compose_env("SMTP_PORT"), "1025");
    assert_eq!(compose_env("SMTP_ENCRYPTION"), "none");
    let compose = read(COMPOSE);
    for secret in ["SMTP_USERNAME", "SMTP_PASSWORD"] {
        assert!(!compose.contains(secret), "{COMPOSE} configures {secret}");
    }
    let kernel = compose_service("trovato");
    assert!(
        kernel.contains("mailpit:\n        condition: service_healthy"),
        "the kernel starts before the mail catcher is ready:\n{kernel}"
    );
}

/// `ritrovo_notify` draws the My Subscriptions tile from the view tap of the
/// front page's item, which it names by id. That id has to be the one
/// `variable.site_front_page.yml` makes the front page, or the tile is drawn
/// on a page nobody sees as the front page.
#[test]
fn ritrovo_notify_draws_its_tile_on_the_configured_front_page() {
    let front_page = read("demo/config/variable.site_front_page.yml");
    let path = front_page
        .lines()
        .find_map(|l| l.trim().strip_prefix("value: /item/"))
        .expect("the front page is an item");
    let view = read("plugins/ritrovo_notify/src/view.rs");
    assert!(
        view.contains(&format!("pub const FRONT_PAGE_ITEM: &str = \"{path}\";")),
        "plugins/ritrovo_notify/src/view.rs names a front page item other than {path}"
    );
}

/// The links in `ritrovo_notify`'s mail start at the address the kernel's own
/// mail uses on the demo, `demo-bootstrap.sh`'s SITE_URL default.
#[test]
fn ritrovo_notify_s_site_url_is_the_demo_s() {
    let variable = read("demo/config/variable.plugin.ritrovo_notify.site_url.yml");
    assert!(
        variable.contains("key: plugin.ritrovo_notify.site_url"),
        "{variable}"
    );
    let bootstrap = read("scripts/demo-bootstrap.sh");
    assert!(
        bootstrap.contains("SITE_URL=\"${SITE_URL:-http://localhost:${SERVE_PORT}}\"")
            && bootstrap.contains("SERVE_PORT=\"${PORT:-3000}\""),
        "the kernel's SITE_URL default moved; move the plugin's with it"
    );
    assert!(
        variable.contains("value: http://localhost:3000"),
        "{variable}"
    );
    assert_eq!(compose_env("PORT"), "3000");
}
