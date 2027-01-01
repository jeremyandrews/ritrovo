//! No plugin of this repository names a table the kernel closed to it, in its
//! manifest or in SQL. The kernel does not load a plugin whose manifest does, and
//! refuses the statement at run time (`docs/plugin-capabilities.md` in the kernel,
//! "Kernel tables"), and both are quiet: the site comes up without the plugin.
//!
//! The rules are the pinned kernel's own code, not a copy: which tables are its
//! own (`plugin/kernel_tables.rs`, read from its migrations), which plugin has an
//! exception (`plugin/db_policy.rs`, `EXCEPTIONS`), and what a raw statement may
//! say (`host/sql_guard.rs`), the functions it may call included. So a new pin
//! brings its new tables here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use trovato_kernel::host::sql_guard::{check_execute_raw, check_query_raw};
use trovato_kernel::plugin::db_policy::TableAccess;
use trovato_kernel::plugin::{DbPolicy, PluginInfo};

const PLUGINS: [&str; 6] = [
    "ritrovo_access",
    "ritrovo_cfp",
    "ritrovo_forms",
    "ritrovo_importer",
    "ritrovo_notify",
    "ritrovo_translate",
];

fn plugin_dir(plugin: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins")
        .join(plugin)
}

/// Every `.rs` and `.sql` file of a plugin that is the plugin's own code: not its
/// tests, nor its migrations, which the kernel runs as itself. Most is under
/// `src`, and a file kept beside it can be compiled in as well.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if !["migrations", "tests", "target"]
                .iter()
                .any(|not| path.ends_with(not))
            {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs" || e == "sql") {
            out.push(path);
        }
    }
}

/// The files `file` names by a path of its own (`include_str!`, `#[path]`) that
/// are there and were not found yet.
fn included(file: &Path, plugin: &Path, known: &[PathBuf]) -> Vec<PathBuf> {
    if file.extension().is_none_or(|e| e != "rs") {
        return Vec::new();
    }
    strings(&fs::read_to_string(file).unwrap())
        .iter()
        .filter(|name| name.ends_with(".sql") || name.ends_with(".rs"))
        // `concat!(env!("CARGO_MANIFEST_DIR"), "/queries/x.sql")` is one too.
        .flat_map(|name| {
            [
                file.parent().unwrap().join(name),
                plugin.join(name.trim_start_matches('/')),
            ]
        })
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| !known.contains(path))
        .collect()
}

/// The text of each string literal in Rust source, comments left out and a
/// backslash at a line's end joined as Rust does.
fn strings(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        let raw = rest
            .strip_prefix('r')
            .map(|r| r.len() - r.trim_start_matches('#').len());
        let len = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if let Some(n) = raw.filter(|n| rest[1 + n..].starts_with('"')) {
            let body = &rest[n + 2..];
            let end = body
                .find(&format!("\"{}", "#".repeat(n)))
                .unwrap_or(body.len());
            out.push(body[..end].to_string());
            (n + 2 + end + 1 + n).min(rest.len())
        } else if rest.starts_with("'\"'") || rest.starts_with("'\\\"'") {
            rest[1..].find('\'').map_or(rest.len(), |i| i + 2)
        } else if c == '"' {
            let mut text = String::new();
            let mut chars = rest[1..].char_indices().peekable();
            let mut end = rest.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = i + 2;
                        break;
                    }
                    '\\' => match chars.next() {
                        // A joined line: its indentation goes with it.
                        Some((_, '\n')) => {
                            while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
                        }
                        Some((_, 'n')) => text.push('\n'),
                        Some((_, 't')) => text.push(' '),
                        Some((_, c)) => text.push(c),
                        None => {}
                    },
                    c => text.push(c),
                }
            }
            out.push(text);
            end
        } else {
            c.len_utf8()
        };
        rest = &rest[len..];
    }
    out
}

/// A `format!` string with a value in each of its places. A place that stands
/// for a table's name cannot be judged and must not be: the test says so.
fn filled(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if (c == '{' || c == '}') && chars.next_if_eq(&c).is_some() {
            out.push(c);
        } else if c == '{' {
            for inner in chars.by_ref() {
                if inner == '}' {
                    break;
                }
            }
            out.push('1');
        } else {
            out.push(c);
        }
    }
    out
}

/// SQL without what it opens with that says nothing: space, comments, brackets.
fn bare(mut text: &str) -> &str {
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
        let end = if text.starts_with("--") {
            text.find('\n')
        } else if text.starts_with("/*") {
            text.find("*/").map(|at| at + 2)
        } else {
            return text;
        };
        text = &text[end.unwrap_or(text.len())..];
    }
}

/// Whether a string is a statement: it begins as one, and is not a sentence that
/// happens to ("Select a topic"), which no parser takes for SQL.
fn is_statement(text: &str) -> bool {
    let words: Vec<&str> = bare(text).split_whitespace().collect();
    let Some(first) = words.first() else {
        return false;
    };
    let verbs = [
        "SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "MERGE", "TABLE", "VALUES",
    ];
    verbs.contains(first)
        || verbs.contains(&first.to_ascii_uppercase().as_str())
            && words
                .iter()
                .any(|word| ["from", "into", "set"].contains(&word.to_lowercase().as_str()))
}

/// What the kernel would say to this statement from this plugin, as the host
/// call that takes such a statement: `query-raw` a read, `execute-raw` a row
/// change.
fn refusal(sql: &str, policy: &DbPolicy) -> Option<String> {
    if let Err(why) = policy.check_raw_sql() {
        return Some(why);
    }
    let read = check_query_raw(sql, policy);
    let result = if matches!(
        read,
        Err(trovato_kernel::host::sql_guard::RawSqlReject::NotAQuery)
    ) {
        check_execute_raw(sql, policy)
    } else {
        read
    };
    result.err().map(|why| why.to_string())
}

/// Every statement of one source file the kernel would refuse, and how many it
/// holds.
fn refusals(path: &Path, policy: &DbPolicy) -> (usize, Vec<String>) {
    let text = fs::read_to_string(path).unwrap();
    let statements: Vec<String> = if path.extension().is_some_and(|e| e == "sql") {
        vec![text]
    } else {
        strings(&text)
            .into_iter()
            .filter(|s| is_statement(s))
            .map(|s| {
                if check_query_raw(&s, policy).is_ok() {
                    s
                } else {
                    filled(&s)
                }
            })
            .collect()
    };
    let refused = statements
        .iter()
        .filter_map(|sql| {
            let why = refusal(sql, policy)?;
            Some(format!("{}: {why}\n    {sql}", path.display()))
        })
        .collect();
    (statements.len(), refused)
}

#[test]
fn no_plugin_names_a_table_the_kernel_closed_to_it() {
    let mut found = Vec::new();
    let mut statements = 0;
    let mut on_disk: Vec<String> = fs::read_dir(plugin_dir(""))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    on_disk.sort();
    assert_eq!(on_disk, PLUGINS, "a plugin this test does not read");

    for plugin in PLUGINS {
        let dir = plugin_dir(plugin);
        // The kernel's own loading rule: a manifest that names a closed table does
        // not parse.
        let info = match PluginInfo::parse(&dir.join(format!("{plugin}.info.toml"))) {
            Ok(info) => info,
            Err(e) => {
                found.push(format!("{e:#}"));
                continue;
            }
        };
        let policy = DbPolicy::derive(&info, &dir);
        for record in &info.record_types {
            if let Err(why) = policy.check_record_table(&record.table) {
                found.push(format!("{plugin}, record type {}: {why}", record.name));
            }
        }
        let mut files = Vec::new();
        let dir = dir.canonicalize().unwrap();
        sources(&dir, &mut files);
        assert!(!files.is_empty(), "{plugin} has no source");
        let mut next = 0;
        while let Some(file) = files.get(next).cloned() {
            next += 1;
            files.extend(included(&file, &dir, &files));
            let (read, refused) = refusals(&file, &policy);
            statements += read;
            found.extend(refused);
        }
    }
    assert!(found.is_empty(), "closed to plugins:\n{}", found.join("\n"));
    // The strings are found: a reader that stopped seeing SQL would pass anything.
    assert!(statements > 25, "only {statements} statements read");
}

/// The importer has the exceptions the kernel gives it and nothing more, and no
/// other plugin has any. Every plugin may read `item_translation`, the one view
/// the kernel opens to all.
#[test]
fn only_the_importer_reaches_a_kernel_table() {
    let kernels = trovato_kernel::plugin::kernel_tables::kernel_tables();
    assert!(kernels.len() > 100, "{} kernel tables", kernels.len());
    for plugin in PLUGINS {
        let dir = plugin_dir(plugin);
        let info = PluginInfo::parse(&dir.join(format!("{plugin}.info.toml"))).unwrap();
        let policy = DbPolicy::derive(&info, &dir);
        let mut open: Vec<String> = kernels
            .iter()
            .filter(|table| !policy.is_closed(table, TableAccess::Read))
            .map(|table| {
                let writes = !policy.is_closed(table, TableAccess::Write);
                format!("{table}{}", if writes { " (write)" } else { "" })
            })
            .collect();
        open.sort();
        let expected: &[&str] = if plugin == "ritrovo_importer" {
            &[
                "category_tag",
                "item (write)",
                "item_translation",
                "plugin_queue",
            ]
        } else {
            &["item_translation"]
        };
        assert_eq!(open, expected, "{plugin}");
    }
}

/// SQL kept in a file is read wherever the plugin keeps it: beside `src`, or
/// outside the plugin and named by a path.
#[test]
fn a_statement_in_a_file_of_its_own_is_read() {
    let root = std::env::temp_dir().join(format!("closed-tables-{}", std::process::id()));
    let plugin = root.join("plugin");
    for dir in ["src", "queries", "migrations", "tests"] {
        fs::create_dir_all(plugin.join(dir)).unwrap();
    }
    for (file, text) in [
        (
            "plugin/src/lib.rs",
            r#"const A: &str = include_str!("../../shared.sql"); // "../../unused.sql""#,
        ),
        ("plugin/queries/beside.sql", "SELECT 1"),
        ("plugin/migrations/001.sql", "SELECT 1"),
        ("plugin/tests/host.rs", ""),
        ("shared.sql", "SELECT 1"),
        ("unused.sql", "SELECT 1"),
    ] {
        fs::write(root.join(file), text).unwrap();
    }
    let root = root.canonicalize().unwrap();
    let plugin = root.join("plugin");
    let mut files = Vec::new();
    sources(&plugin, &mut files);
    files.sort();
    let lib = plugin.join("src/lib.rs");
    assert_eq!(files, [plugin.join("queries/beside.sql"), lib.clone()]);
    assert_eq!(included(&lib, &plugin, &files), [root.join("shared.sql")]);
    fs::remove_dir_all(&root).unwrap();
}

/// The check fails on what it is there for.
#[test]
fn the_check_sees_what_the_kernel_refuses() {
    let old = r#"
name = "ritrovo_notify"
description = "the manifest this plugin had"
version = "1.2.0"
api_version = "0.108"
default_enabled = false
dependencies = []

[taps]
implements = ["tap_cron"]

[capabilities]
host_interfaces = ["db"]
db_tables = ["user_subscriptions"]
raw_sql = true
"#;
    let path = Path::new("ritrovo_notify.info.toml");
    let refused = PluginInfo::parse_str(old, path).unwrap_err();
    assert!(
        format!("{refused:#}").contains("'user_subscriptions'"),
        "{refused:#}"
    );

    let own = old.replace("\"user_subscriptions\"", "");
    let info = PluginInfo::parse_str(&own, path).unwrap();
    let policy = DbPolicy::derive(&info, Path::new("."));
    let source = r##"
        // "SELECT id FROM users"
        let a = "SELECT id FROM own \
                 JOIN item g ON true";
        let b = r#"with x as (select 1) select * from "comment""#;
        let c = format!("UPDATE own SET a = '{}' WHERE id IN (SELECT id FROM tile_placement)", x);
        let d = "SELECT lo_import('x')";
        let e = "Select a topic from the list"; let f = "SELECT id FROM own";
        let g = json!({"base_table": "item"}); let h = '"';
        let i = "
            -- which languages
            select id
              from language
        ";
        let j = "/* one */ -- two\n update url_alias\n set x = 1";
    "##;
    let refused: Vec<String> = strings(source)
        .iter()
        .filter(|s| is_statement(s))
        .filter_map(|s| refusal(&filled(s), &policy))
        .collect();
    for (at, named) in [
        "item",
        "comment",
        "tile_placement",
        "lo_import",
        "language",
        "url_alias",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            refused.get(at).is_some_and(|why| why.contains(named)),
            "{named}: {refused:?}"
        );
    }

    assert_eq!(refused.len(), 6, "{refused:?}");

    let no_raw_sql = own.replace("raw_sql = true", "");
    let info = PluginInfo::parse_str(&no_raw_sql, path).unwrap();
    let policy = DbPolicy::derive(&info, Path::new("."));
    assert!(refusal("SELECT id FROM own", &policy).is_some());
}
