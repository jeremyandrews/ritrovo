//! The translation queue: `/admin/content/ritrovo-translate/translations`.
//!
//! A list, not an editor. Each row is an upcoming conference with no translation
//! in the site's other language, linked to the kernel's own translate screen,
//! `/admin/content/{id}/translate/{lang}`, which is where the translation is
//! written: through `ItemService::save_translation` into `item_translation`,
//! with the kernel's permission check and CSRF token. This plugin keeps no copy
//! of a translation. What it keeps is a model's unreviewed draft, when the
//! assisted path is on ([`crate::assist`]), shown here beside the link for the
//! editor to read, correct and save through that screen.
//!
//! # Which conferences
//!
//! Upcoming ones, on any stage: an editor translates a conference before it is
//! published as readily as after, and a conference that has already happened
//! is not worth an editor's time. The target is [`crate::target_language`] of
//! the item's own `language` column, which is what the kernel's screen compares
//! against when it refuses a translation into an item's own language. The
//! selection is [`crate::waiting`]; this module cuts the page and draws it.

use trovato_sdk::host;
use trovato_sdk::prelude::*;

use crate::web::escape;

/// Where the queue is served.
///
/// The brief's address was `/admin/content/translations`. The kernel reserves
/// `/admin/content` and leaves a plugin only what is under a segment naming it
/// (Trovato's `crates/kernel/src/routes/plugin_api.rs`, `reserved_reason`).
pub const PATH: &str = "/admin/content/ritrovo-translate/translations";

/// The permission the kernel's translate screen checks, declared by the
/// kernel's `trovato_content_translation` plugin.
pub const PERMISSION: &str = "translate content";

/// Rows per page.
pub const PAGE_SIZE: usize = 50;

/// Stage uuids, as `demo/config/stage.*.yml` defines them, for the stage column.
const STAGES: &[(&str, &str)] = &[
    ("0193a5a0-0000-7000-8000-000000000001", "Live"),
    ("0193a5a0-0000-7000-8000-000000000002", "Incoming"),
    ("0193a5a0-0000-7000-8000-000000000003", "Curated"),
];

/// This plugin's own table of a model's drafts.
pub const DRAFTS: &str = "ritrovo_translation_draft";

/// One conference waiting for a translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub language: String,
    pub start_date: String,
    pub stage_id: String,
    pub draft: Option<Draft>,
}

/// A model's draft, as stored, for the editor to review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub title: String,
    pub description: String,
    pub model: String,
}

/// Read one page of the queue: the rows and the total across all pages.
///
/// The order is by start date, then title, then id; only the page's own
/// conferences are read.
pub fn load(page: usize) -> Result<(Vec<Row>, usize), i32> {
    let waiting = crate::waiting::all()?;
    let total = waiting.len();
    let shown = waiting
        .into_iter()
        .skip(page.saturating_sub(1).saturating_mul(PAGE_SIZE))
        .take(PAGE_SIZE);

    let mut rows = Vec::new();
    for one in shown {
        // Gone or withdrawn since the list was read: the next look has it right.
        let Some(item) = host::get_item(&one.id)? else {
            continue;
        };
        // Renamed where no tap told the index: the next look has it in its place.
        if item.title != one.title {
            crate::waiting::index(&item);
        }
        let language = crate::waiting::own_language(&item);
        rows.push(Row {
            draft: draft_of(&one.id, crate::target_language(&language))?,
            id: one.id,
            title: item.title,
            language,
            start_date: one.start_date,
            stage_id: item.stage_id.to_string(),
        });
    }
    Ok((rows, total))
}

/// The model's draft of one conference in one language, if there is one.
fn draft_of(id: &str, language: &str) -> Result<Option<Draft>, i32> {
    let rows = host::db::select(&serde_json::json!({
        "table": DRAFTS,
        "columns": ["title", "fields", "model"],
        "where": {"item_id": id, "language": language},
        "limit": 1,
    }))?;
    Ok(rows.first().map(draft))
}

/// A row of [`DRAFTS`] as the [`Draft`] it holds.
fn draft(row: &serde_json::Value) -> Draft {
    let text =
        |value: &serde_json::Value| -> String { value.as_str().unwrap_or_default().to_string() };
    Draft {
        title: text(&row["title"]),
        description: text(&row["fields"]["field_description"]),
        model: text(&row["model"]),
    }
}

/// Serve the queue.
pub fn page(request: &ApiRequest) -> ApiResponse {
    let page = request
        .query
        .get("page")
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    match load(page) {
        Ok((rows, total)) => ApiResponse::themed("Translations", render(&rows, total, page)),
        Err(code) => {
            host::log(
                "error",
                "ritrovo_translate",
                &format!("translation queue read failed: host error {code}"),
            );
            ApiResponse::themed_with_status(
                500,
                "Translations",
                "<p>The translation queue could not be read. The site log has the error.</p>",
            )
        }
    }
}

/// The queue's HTML. Pure, so the tests can read it without a database.
pub fn render(rows: &[Row], total: usize, page: usize) -> String {
    let mut html = String::new();
    html.push_str(
        "<section class=\"translation-queue\">\
         <p>Upcoming conferences with no translation in the site's other language. \
         Italian conferences are translated into English, every other one into Italian. \
         <strong>Translate</strong> opens the translate screen, which saves the translation.</p>",
    );
    html.push_str(&format!(
        "<p class=\"translation-queue__count\" data-total=\"{total}\">{total} waiting</p>"
    ));
    if rows.is_empty() {
        html.push_str("<p class=\"translation-queue__empty\">Nothing is waiting for a translation.</p></section>");
        return html;
    }
    html.push_str(
        "<table class=\"table translation-queue__table\"><thead><tr>\
         <th>Conference</th><th>Starts</th><th>Stage</th><th>Language</th>\
         <th>Translate into</th><th>Draft</th></tr></thead><tbody>",
    );
    for row in rows {
        let target = crate::target_language(&row.language);
        let stage = STAGES
            .iter()
            .find(|(uuid, _)| *uuid == row.stage_id)
            .map_or("Other", |(_, name)| name);
        let draft = row.draft.as_ref().map_or_else(
            || "<span class=\"translation-queue__no-draft\">none</span>".to_string(),
            |d| {
                format!(
                    "<details class=\"translation-queue__draft\"><summary lang=\"{target}\">{title}</summary>\
                     <div lang=\"{target}\">{description}</div>\
                     <p class=\"translation-queue__draft-model\">Drafted by {model}; not reviewed.</p></details>",
                    title = escape(&d.title),
                    description = escape(&d.description),
                    model = escape(&d.model),
                )
            },
        );
        html.push_str(&format!(
            "<tr data-item=\"{id}\"><td><a href=\"/item/{id}\">{title}</a></td><td>{start}</td>\
             <td>{stage}</td><td><code>{lang}</code></td>\
             <td><a class=\"translation-queue__translate\" \
                 href=\"/admin/content/{id}/translate/{target}\">Translate into <code>{target}</code></a></td>\
             <td>{draft}</td></tr>",
            id = escape(&row.id),
            title = escape(&row.title),
            start = escape(&row.start_date),
            lang = escape(&row.language),
        ));
    }
    html.push_str("</tbody></table>");
    let pages = total.div_ceil(PAGE_SIZE);
    if pages > 1 {
        html.push_str("<nav class=\"pager\">");
        if page > 1 {
            html.push_str(&format!(
                "<a href=\"{PATH}?page={}\">Previous</a> ",
                page - 1
            ));
        }
        html.push_str(&format!("Page {page} of {pages}"));
        if page < pages {
            html.push_str(&format!(" <a href=\"{PATH}?page={}\">Next</a>", page + 1));
        }
        html.push_str("</nav>");
    }
    html.push_str("</section>");
    html
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn row(id: &str, language: &str, draft: Option<Draft>) -> Row {
        Row {
            id: id.to_string(),
            title: "Festival <der> Zukunft".to_string(),
            language: language.to_string(),
            start_date: "2027-03-01".to_string(),
            stage_id: "0193a5a0-0000-7000-8000-000000000002".to_string(),
            draft,
        }
    }

    #[test]
    fn each_row_links_the_kernel_translate_screen_in_the_target_language() {
        let html = render(&[row("a", "de", None), row("b", "it", None)], 2, 1);
        assert!(
            html.contains("href=\"/admin/content/a/translate/it\""),
            "{html}"
        );
        assert!(
            html.contains("href=\"/admin/content/b/translate/en\""),
            "{html}"
        );
        assert!(html.contains("Incoming"), "{html}");
    }

    #[test]
    fn titles_and_drafts_are_escaped() {
        let draft = Draft {
            title: "Festival <script>".to_string(),
            description: "\"quoted\"".to_string(),
            model: "mock".to_string(),
        };
        let html = render(&[row("a", "de", Some(draft))], 1, 1);
        assert!(
            !html.contains("<der>") && !html.contains("<script>"),
            "{html}"
        );
        assert!(
            html.contains("&lt;der&gt;") && html.contains("&quot;quoted&quot;"),
            "{html}"
        );
        assert!(html.contains("Drafted by mock; not reviewed."), "{html}");
    }

    #[test]
    fn an_empty_queue_says_so() {
        let html = render(&[], 0, 1);
        assert!(html.contains("Nothing is waiting"), "{html}");
        assert!(html.contains("data-total=\"0\""), "{html}");
    }

    #[test]
    fn a_long_queue_pages() {
        let rows: Vec<Row> = (0..50).map(|n| row(&n.to_string(), "en", None)).collect();
        let html = render(&rows, 120, 2);
        assert!(html.contains("Page 2 of 3"), "{html}");
        assert!(
            html.contains("?page=1\">Previous") && html.contains("?page=3\">Next"),
            "{html}"
        );
    }

    #[test]
    fn a_draft_row_is_read_with_and_without_a_description() {
        let with = draft(&serde_json::json!({
            "title": "D", "fields": {"field_description": "x"}, "model": "m",
        }));
        assert_eq!(
            (&*with.title, &*with.description, &*with.model),
            ("D", "x", "m")
        );
        let without = draft(&serde_json::json!({"title": "D", "fields": {}, "model": "m"}));
        assert_eq!(without.description, "");
    }

    #[test]
    fn italian_goes_into_english_and_the_rest_into_italian() {
        assert_eq!(crate::target_language("it"), "en");
        assert_eq!(crate::target_language("xx"), "it");
    }
}
