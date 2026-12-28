//! `scripts/plugin-state.sh` reads a plugin's state off `trovato plugin list`,
//! and `verify-demo.sh` fails unless `trovato_ai` reads `enabled`.
//!
//! The list is a table: name, version, status ("enabled", "disabled" or "not
//! installed"), auto-enable, migrations. A substring test is not enough:
//! "disabled" contains "enabled", and a list that does not name the plugin at
//! all is a failure, not a reason to skip. Only no list at all, which is what a
//! run without the Compose stack gets, is "unknown".

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::process::{Command, Stdio};

use ritrovo_demo_checks::repo_root;

const HEADER: &str = "PLUGIN               VERSION      STATUS         AUTO-ENABLE   MIGRATIONS\n\
-----------------------------------------------------------------------\n";

fn row(name: &str, status: &str) -> String {
    format!("{name:<20} {:<12} {status:<14} {:<13} 0\n", "1.0.0", "no")
}

fn state(list: &str) -> String {
    let (passed, out) = run("plugin-state.sh", &["trovato_ai"], list);
    assert!(passed, "plugin-state.sh failed");
    out
}

/// What a script of `scripts/` says to a plugin list, and whether it passed.
fn run(script: &str, args: &[&str], list: &str) -> (bool, String) {
    let mut child = Command::new("bash")
        .arg(repo_root().join("scripts").join(script))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(list.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    (out.status.success(), said.trim_end().to_string())
}

#[test]
fn an_enabled_plugin_reads_enabled() {
    let list = format!(
        "{HEADER}{}{}",
        row("trovato_search", "enabled"),
        row("trovato_ai", "enabled")
    );
    assert_eq!(state(&list), "enabled");
}

#[test]
fn a_disabled_plugin_reads_disabled_not_enabled() {
    let list = format!(
        "{HEADER}{}{}",
        row("trovato_ai_extra", "enabled"),
        row("trovato_ai", "disabled")
    );
    assert_eq!(state(&list), "disabled");
}

#[test]
fn a_plugin_on_disk_but_never_installed_reads_not_installed() {
    let list = format!("{HEADER}{}", row("trovato_ai", "not installed"));
    assert_eq!(state(&list), "not installed");
}

#[test]
fn a_list_that_does_not_name_the_plugin_reads_absent() {
    let list = format!("{HEADER}{}", row("trovato_search", "enabled"));
    assert_eq!(state(&list), "absent");
    assert_eq!(state("No plugins found.\n"), "absent");
}

#[test]
fn no_list_at_all_reads_unknown() {
    assert_eq!(state(""), "unknown");
    assert_eq!(
        state("Error: could not connect to the database\n"),
        "unknown"
    );
}

/// The kernel lists a plugin it refused to load as enabled, with this at the end.
fn refused_row(name: &str) -> String {
    format!(
        "{name:<20} {:<12} {:<14} {:<13} ? (not on disk)\n",
        "1.0.0", "enabled", "?"
    )
}

#[test]
fn a_plugin_the_kernel_did_not_load_does_not_read_enabled() {
    assert_eq!(
        state(&format!("{HEADER}{}", refused_row("trovato_ai"))),
        "not on disk"
    );
}

const RITROVO: [&str; 6] = [
    "ritrovo_access",
    "ritrovo_cfp",
    "ritrovo_forms",
    "ritrovo_importer",
    "ritrovo_notify",
    "ritrovo_translate",
];

/// All six have to be there: one left out, switched off, never installed or
/// refused by the kernel fails, and so does no list at all.
#[test]
fn the_demo_s_plugins_pass_only_when_all_six_are_enabled_and_loaded() {
    let with = |last: &str| -> String {
        let rows: String = RITROVO[..5]
            .iter()
            .map(|name| row(name, "enabled"))
            .collect();
        format!("{HEADER}{rows}{last}")
    };
    let last = RITROVO[5];
    let (passed, said) = run("ritrovo-plugins.sh", &[], &with(&row(last, "enabled")));
    assert!(passed, "{said}");
    let expected: Vec<String> = RITROVO
        .iter()
        .map(|name| format!("{name}: enabled"))
        .collect();
    assert_eq!(said, expected.join("\n"));

    for (row, state) in [
        (row(last, "disabled"), "disabled"),
        (row(last, "not installed"), "not installed"),
        (refused_row(last), "not on disk"),
        (String::new(), "absent"),
    ] {
        let (passed, said) = run("ritrovo-plugins.sh", &[], &with(&row));
        assert!(!passed, "{state} passed");
        assert!(said.ends_with(&format!("{last}: {state}")), "{said}");
    }
    let (passed, said) = run("ritrovo-plugins.sh", &[], "Error: no database\n");
    assert!(!passed, "no list passed: {said}");
}

/// Both demo scripts ask it, and neither takes a list that did not come for a
/// pass.
#[test]
fn the_demo_scripts_ask_for_all_six() {
    let read =
        |name: &str| std::fs::read_to_string(repo_root().join("scripts").join(name)).unwrap();
    let serve = read("serve-demo.sh");
    assert!(
        serve.contains("if ! plugins=\"$(compose exec -T trovato ./trovato plugin list 2>/dev/null | \"$ROOT/scripts/ritrovo-plugins.sh\")\"; then"),
        "serve-demo.sh does not stop on a plugin that is not there"
    );
    let verify = read("verify-demo.sh");
    let section = &verify[verify.find("head_ \"plugins\"").unwrap()..];
    let section = &section[..section.find("head_ \"front page\"").unwrap()];
    assert!(
        section.contains("ps -q trovato") && section.contains("scripts/ritrovo-plugins.sh\")"),
        "{section}"
    );
}

/// `verify-demo.sh` reads the state through the script, and skips only on
/// "unknown".
#[test]
fn verify_demo_fails_unless_trovato_ai_reads_enabled() {
    let script = std::fs::read_to_string(repo_root().join("scripts/verify-demo.sh")).unwrap();
    let section = &script[script.find("head_ \"AI\"").expect("no AI section")..];
    let check = &section[..section.find("for path in").expect("no screen checks")];
    assert!(
        check.contains("scripts/plugin-state.sh\" trovato_ai"),
        "the AI section does not read trovato_ai's state through plugin-state.sh:\n{check}"
    );
    assert!(
        check.contains("enabled) ok")
            && check.contains("unknown) note")
            && check.contains("*) bad"),
        "the AI section must pass only on enabled, skip only on unknown and fail on the rest:\n{check}"
    );
    assert!(
        !check.contains("*enabled*"),
        "a substring test passes \"disabled\":\n{check}"
    );
}
