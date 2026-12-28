//! Which conferences wait for a translation.
//!
//! Upcoming ones, on any stage, with no translation into
//! [`crate::target_language`] of their own language, as whoever asks may see
//! them: the editor reading the queue, or the kernel's `system` account when
//! [`crate::assist`] looks for something to draft.
//!
//! # Where the answer comes from
//!
//! No one host interface has it, because `query` lists the stage a request is on
//! and Live beneath it, and a conference is translated before it is Live as
//! readily as after. So the ids come from two places: this plugin's own index of
//! conferences (`migrations/002_conference_index.sql`, kept by [`index`]), and
//! `query` over Live, which also has the conferences `trovato config import`
//! wrote, for which the kernel fires no item tap
//! (`crates/kernel/src/config_storage/direct.rs`, `save_item`). What Live says is
//! put into the index first, which holds each title too, so that the database
//! orders the whole list.
//!
//! Everything said about them is the kernel's own: `visible-items` drops what
//! the reader may not see, `list-translations` says what is translated and
//! `get-item` gives the title and language.

use std::collections::{HashMap, HashSet};

use trovato_sdk::host;
use trovato_sdk::host_errors;
use trovato_sdk::prelude::*;

/// This plugin's own table of conferences, their titles and when they start.
const INDEX: &str = "ritrovo_translate_conference";

/// The most rows one `query` call answers.
const QUERY_PAGE: u32 = 100;

/// The most ids one `visible_items` call takes.
const VISIBLE_AT_ONCE: usize = 1000;

/// The most items one `list_translations` call takes.
const TRANSLATIONS_AT_ONCE: usize = 100;

/// A conference waiting for a translation, by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub id: String,
    /// Its title, as the index has it.
    pub title: String,
    pub start_date: String,
}

/// Keep the index right for one item. A deleted item's row goes with it,
/// by the table's foreign key.
pub fn index(item: &Item) {
    if item.item_type != "conference" {
        return;
    }
    let id = item.id.to_string();
    let start = item
        .fields
        .get("field_start_date")
        .and_then(serde_json::Value::as_str);
    let kept = match start {
        Some(start) => keep(&id, &item.title, start),
        None => host::db::delete(INDEX, &serde_json::json!({"item_id": id})).map(|_| ()),
    };
    if let Err(code) = kept {
        host::log(
            "error",
            "ritrovo_translate",
            &format!("could not index {id} for the translation queue: host error {code}"),
        );
    }
}

fn keep(id: &str, title: &str, start: &str) -> Result<(), i32> {
    host::db::upsert(
        INDEX,
        &serde_json::json!({"item_id": id, "title": title, "start_date": start}),
        &serde_json::json!({"target": ["item_id"]}),
    )
    .map(|_| ())
}

/// Every upcoming conference: its id, title and start date, by start date, then
/// title, then id, as the database sorts text.
fn upcoming() -> Result<Vec<[String; 3]>, i32> {
    let mut ours = indexed()?;
    let known: HashMap<&str, (&str, &str)> = ours
        .iter()
        .map(|[id, title, start]| (id.as_str(), (title.as_str(), start.as_str())))
        .collect();
    let live = every_row(&serde_json::json!({
        "base_table": "item",
        "item_type": "conference",
        "fields": [
            {"field_name": "id"},
            {"field_name": "title"},
            {"field_name": "fields.field_start_date", "label": "start_date"},
        ],
        "filters": [from_today("fields.field_start_date")],
        "sorts": [{"field": "id", "direction": "asc"}],
    }))?;
    let mut behind = false;
    for row in &live {
        if let (Some(id), Some(title), Some(start)) =
            (text(row, "id"), text(row, "title"), text(row, "start_date"))
            && known.get(id.as_str()) != Some(&(title.as_str(), start.as_str()))
        {
            keep(&id, &title, &start)?;
            behind = true;
        }
    }
    if behind {
        ours = indexed()?;
    }
    Ok(ours)
}

/// What the index has of [`upcoming`].
fn indexed() -> Result<Vec<[String; 3]>, i32> {
    let rows = every_row(&serde_json::json!({
        "base_table": INDEX,
        "fields": [
            {"field_name": "item_id"}, {"field_name": "title"}, {"field_name": "start_date"},
        ],
        "filters": [from_today("start_date")],
        "sorts": [
            {"field": "start_date", "direction": "asc"},
            {"field": "title", "direction": "asc"},
            {"field": "item_id", "direction": "asc"},
        ],
    }))?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some([
                text(row, "item_id")?,
                text(row, "title")?,
                text(row, "start_date")?,
            ])
        })
        .collect())
}

/// Every conference waiting for a translation, in the order of [`upcoming`].
pub fn all() -> Result<Vec<Waiting>, i32> {
    let upcoming = upcoming()?;
    let ids: Vec<String> = upcoming.iter().map(|[id, _, _]| id.clone()).collect();
    let mut visible = HashSet::new();
    for some in ids.chunks(VISIBLE_AT_ONCE) {
        visible.extend(host::visible_items(some, "view")?);
    }

    let mut translated: HashMap<String, HashSet<String>> = HashMap::new();
    let seen: Vec<[String; 3]> = upcoming
        .into_iter()
        .filter(|[id, _, _]| visible.contains(id))
        .collect();
    let ids: Vec<String> = seen.iter().map(|[id, _, _]| id.clone()).collect();
    for some in ids.chunks(TRANSLATIONS_AT_ONCE) {
        translations(some, &mut translated)?;
    }

    let mut waiting = Vec::new();
    for [id, title, start_date] in seen {
        let into = translated.get(&id);
        let has = |language: &str| into.is_some_and(|into| into.contains(language));
        // Translated into Italian: done, because only an Italian conference is
        // translated into anything else and the kernel refuses a translation
        // into an item's own language. Translated into English alone: done when
        // it is Italian, and otherwise still waiting for its Italian.
        if has(crate::OTHER_LANGUAGE) {
            continue;
        }
        if has(crate::DEFAULT_LANGUAGE)
            && host::get_item(&id)?.is_none_or(|item| {
                crate::target_language(&own_language(&item)) == crate::DEFAULT_LANGUAGE
            })
        {
            continue;
        }
        waiting.push(Waiting {
            id,
            title,
            start_date,
        });
    }
    Ok(waiting)
}

/// The language an item is written in, as the kernel's `language` column has it.
pub fn own_language(item: &Item) -> String {
    item.language
        .clone()
        .unwrap_or_else(|| crate::DEFAULT_LANGUAGE.to_string())
}

/// The filter "today or later" on a date field.
fn from_today(field: &str) -> serde_json::Value {
    serde_json::json!({
        "field": field, "operator": "greater_or_equal", "value": "current_date",
    })
}

/// Every row of a definition whose ascending sorts end in an id, read page by
/// page by where the last one ended, so that a row written meanwhile moves none
/// past the reader.
pub fn every_row(definition: &serde_json::Value) -> Result<Vec<serde_json::Value>, i32> {
    let sorts: Vec<&str> = definition["sorts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sort| sort["field"].as_str())
        .collect();
    let ends_at = |rows: &[serde_json::Value]| -> Option<Vec<serde_json::Value>> {
        let last = rows.last()?;
        Some(sorts.iter().map(|field| last[*field].clone()).collect())
    };
    let mut rows: Vec<serde_json::Value> = Vec::new();
    loop {
        let before = ends_at(&rows);
        let mut definition = definition.clone();
        if let Some(last) = &before {
            definition["filter_groups"] = after(&sorts, last);
        }
        let page = host::query(&definition, &serde_json::json!({"per_page": QUERY_PAGE}))?;
        // The kernel stopped looking before the page was full: what is missing
        // must not read as "that is all of them".
        if page.access_capped {
            return Err(host_errors::ERR_QUERY_BOUND);
        }
        let stood_still = page.items.is_empty() || ends_at(&page.items) == before;
        rows.extend(page.items);
        if !page.has_next {
            return Ok(rows);
        }
        // A page that does not move past the last one would be asked for forever.
        if stood_still {
            return Err(host_errors::ERR_QUERY_BOUND);
        }
    }
}

/// The rows that sort after `last`, the values of `sorts` in the last row read:
/// for each of them, one that comes before it is greater, or it is no less, and
/// the last of all, the id, is greater.
fn after(sorts: &[&str], last: &[serde_json::Value]) -> serde_json::Value {
    let than = |n: usize, operator: &str| serde_json::json!({"field": sorts[n], "operator": operator, "value": last[n]});
    (0..sorts.len())
        .map(|n| {
            let mut any: Vec<serde_json::Value> = (0..n)
                .map(|earlier| than(earlier, "greater_than"))
                .collect();
            any.push(than(
                n,
                if n + 1 == sorts.len() {
                    "greater_than"
                } else {
                    "greater_or_equal"
                },
            ));
            serde_json::json!({"conjunction": "or", "filters": any})
        })
        .collect()
}

/// Note the languages each of `ids` is translated into. Translations carry their
/// words, so a full call can pass the size of one answer; it is then asked in
/// halves.
fn translations(
    ids: &[String],
    translated: &mut HashMap<String, HashSet<String>>,
) -> Result<(), i32> {
    let some: Vec<&str> = ids.iter().map(String::as_str).collect();
    match host::list_translations(&some) {
        Ok(rows) => {
            for row in rows {
                translated
                    .entry(row.item_id.to_string())
                    .or_default()
                    .insert(row.language);
            }
            Ok(())
        }
        Err(host_errors::ERR_SDK_OUTPUT_BUFFER_EXCEEDED | host_errors::ERR_PARAM2_OR_OUTPUT)
            if ids.len() > 1 =>
        {
            let (one, other) = ids.split_at(ids.len() / 2);
            translations(one, translated)?;
            translations(other, translated)
        }
        Err(code) => Err(code),
    }
}

/// A text column of a row.
fn text(row: &serde_json::Value, key: &str) -> Option<String> {
    row.get(key)?.as_str().map(str::to_string)
}
