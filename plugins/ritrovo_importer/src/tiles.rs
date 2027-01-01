//! Four of the sidebar tiles, rendered here from SQL.
//!
//! The brief's tiles are views of the conference data: CFPs closing soon,
//! conferences this month, a topic cloud with counts, recent comments, and the
//! front page's upcoming conferences. The last is a gather and a template
//! (`front_upcoming`). These four are not, because a gather cannot say them: two
//! need a date relative to today, one counts, and one reads comments and what
//! they are on.
//!
//! So this module keeps their bodies. On every cron call it runs one query per
//! tile, renders the rows to HTML here, escaping every value, and writes the body
//! to this plugin's own table, `ritrovo_importer_tile`, when it changed. The
//! kernel draws it: the manifest declares the table as the record type
//! `ritrovo_sidebar_tile`, the gather `ritrovo.sidebar_tiles` lists it, and each
//! tile is a `gather_query` tile over that gather whose template
//! (`elements/tile--gather_query--{machine_name}.html`) prints its own row. The
//! tiles are still the kernel's: placed, weighted and shown or hidden by role and
//! path through its visibility rules in `demo/config/tile.*.yml`, and editable at
//! `/admin/structure/tiles`. What this module owns is the content, which is stale
//! by at most one cron period (a minute on the demo).
//!
//! Until Trovato `e1ee4726` closed the kernel's tables to plugins, this wrote the
//! kernel's `tile` table itself.
//!
//! Two windows are the brief's own and are exact here, where the gathers behind
//! `/cfps/closing-soon` and `/conferences/this-month` can only count: a gather
//! can say "today" and nothing relative to it (G-NO-RELATIVE-DATE-FILTER-VALUES),
//! and SQL can say `current_date + 14`.
//!
//! What cannot be done this way is anything per viewer: a tile body is one
//! string for everybody, which is why My Subscriptions is `ritrovo_notify`'s
//! view tap output on the front page and not a tile here. Nor anything per
//! language: the same body is served on `/` and `/it/`, so these tiles link
//! `/item/{id}`, the English page.

use trovato_sdk::host;

/// The Live stage, which is all a tile shows: a tile is rendered for whoever is
/// looking, so it may only carry what an anonymous visitor may see.
const LIVE: &str = "0193a5a0-0000-7000-8000-000000000001";

/// Escape text for HTML element content and double-quoted attributes.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// A uuid as it may appear in a URL: 36 hex digits and dashes, or nothing. The
/// value comes out of the database as text and goes into an `href`.
fn uuid(s: &str) -> Option<&str> {
    (s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then_some(s)
}

fn text(row: &serde_json::Value, key: &str) -> String {
    match row.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn int(row: &serde_json::Value, key: &str) -> i64 {
    match row.get(key) {
        Some(serde_json::Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn rows(sql: &str, params: &[serde_json::Value]) -> Option<Vec<serde_json::Value>> {
    let raw = host::query_raw(sql, params).ok()?;
    serde_json::from_str(&raw).ok()
}

/// A short list of conferences, each a link with one line of detail under it,
/// and a link to the full listing.
fn conference_list(
    rows: &[serde_json::Value],
    detail: impl Fn(&serde_json::Value) -> String,
    empty: &str,
    more: (&str, &str),
) -> String {
    let mut html = String::new();
    if rows.is_empty() {
        html.push_str(&format!("<p class=\"tile-list__empty\">{}</p>", esc(empty)));
    } else {
        html.push_str("<ul class=\"tile-list\">");
        for row in rows {
            let id = text(row, "id");
            let Some(id) = uuid(&id) else { continue };
            html.push_str(&format!(
                "<li class=\"tile-list__item\"><a href=\"/item/{id}\">{}</a><span class=\"tile-list__detail\">{}</span></li>",
                esc(&text(row, "title")),
                detail(row)
            ));
        }
        html.push_str("</ul>");
    }
    html.push_str(&format!(
        "<p class=\"tile-more\"><a href=\"{}\">{} &rarr;</a></p>",
        more.0,
        esc(more.1)
    ));
    html
}

fn place(row: &serde_json::Value) -> String {
    let city = text(row, "city");
    let country = text(row, "country");
    match (city.is_empty(), country.is_empty()) {
        (false, false) => format!("{city}, {country}"),
        (false, true) => city,
        (true, false) => country,
        (true, true) => String::new(),
    }
}

/// The brief's "CFPs Closing Soon": calls for papers closing today or in the next
/// fourteen days, with a submission link, soonest first, five at most.
fn cfps_closing_soon() -> Option<String> {
    let sql = format!(
        "SELECT id::text AS id, title, fields->>'field_cfp_end_date' AS closes, \
                (to_date(fields->>'field_cfp_end_date', 'YYYY-MM-DD') - current_date) AS days \
           FROM item \
          WHERE type = 'conference' AND status = 1 AND stage_id = '{LIVE}' \
            AND fields->>'field_cfp_end_date' ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}$' \
            AND fields->>'field_cfp_end_date' BETWEEN to_char(current_date, 'YYYY-MM-DD') \
                                                  AND to_char(current_date + 14, 'YYYY-MM-DD') \
            AND COALESCE(fields->>'field_cfp_url', '') <> '' \
          ORDER BY fields->>'field_cfp_end_date', title LIMIT 5"
    );
    let found = rows(&sql, &[])?;
    Some(conference_list(
        &found,
        |row| {
            let days = int(row, "days");
            let when = match days {
                0 => "closes today".to_string(),
                1 => "closes tomorrow".to_string(),
                n => format!("{n} days left"),
            };
            format!("{} &middot; {}", esc(&text(row, "closes")), esc(&when))
        },
        "No calls for papers close in the next two weeks.",
        ("/cfps", "All open calls for papers"),
    ))
}

/// The brief's "Conferences This Month": starting from the first of this
/// calendar month to the first of the next, earliest first, five at most.
fn conferences_this_month() -> Option<String> {
    let sql = format!(
        "SELECT id::text AS id, title, fields->>'field_start_date' AS starts, \
                fields->>'field_city' AS city, fields->>'field_country' AS country \
           FROM item \
          WHERE type = 'conference' AND status = 1 AND stage_id = '{LIVE}' \
            AND fields->>'field_start_date' >= to_char(date_trunc('month', current_date), 'YYYY-MM-DD') \
            AND fields->>'field_start_date' <  to_char(date_trunc('month', current_date) + interval '1 month', 'YYYY-MM-DD') \
          ORDER BY fields->>'field_start_date', title LIMIT 5"
    );
    let found = rows(&sql, &[])?;
    Some(conference_list(
        &found,
        |row| {
            let place = place(row);
            if place.is_empty() {
                esc(&text(row, "starts"))
            } else {
                format!("{} &middot; {}", esc(&text(row, "starts")), esc(&place))
            }
        },
        "Nothing on the calendar for the rest of this month.",
        ("/conferences/this-month", "This month"),
    ))
}

/// The brief's "Topic Cloud": every topic with at least one upcoming Live
/// conference, sized by how many, each linked to its listing. A gather cannot
/// count (no aggregation in a gather definition), which is why this one is code
/// even where the other tiles could have been a gather.
///
/// `edges` is the topic tree (see [`crate::topics::edges`]) as JSON, which has one row
/// for each parent of a term.
fn topic_cloud(edges: &str) -> Option<String> {
    let sql = format!(
        "SELECT c.slug, c.title AS label, count(DISTINCT i.id) AS n \
           FROM item i \
           CROSS JOIN LATERAL jsonb_array_elements_text( \
                CASE WHEN jsonb_typeof(i.fields->'field_topics') = 'array' \
                     THEN i.fields->'field_topics' ELSE '[]'::jsonb END) AS t(value) \
           JOIN (SELECT DISTINCT id, title, slug FROM jsonb_to_recordset($1::jsonb) \
                   AS e(id text, title text, slug text)) c ON c.id = t.value \
          WHERE i.type = 'conference' AND i.status = 1 AND i.stage_id = '{LIVE}' \
            AND i.fields->>'field_start_date' >= to_char(current_date, 'YYYY-MM-DD') \
            AND c.slug IS NOT NULL \
          GROUP BY c.slug, c.title ORDER BY c.title"
    );
    let found = rows(&sql, &[serde_json::json!(edges)])?;
    let max = found.iter().map(|r| int(r, "n")).max().unwrap_or(0).max(1);
    let mut html = String::new();
    if found.is_empty() {
        html.push_str("<p class=\"tile-list__empty\">No upcoming conference is tagged yet.</p>");
    } else {
        html.push_str("<ul class=\"topic-cloud\">");
        for row in &found {
            let n = int(row, "n");
            // Five sizes, by share of the busiest topic.
            let size = 1 + (n * 4) / max;
            let slug = text(row, "slug");
            if !slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                continue;
            }
            html.push_str(&format!(
                "<li><a class=\"topic-cloud__term topic-cloud__term--{size}\" href=\"/topics/{slug}\">{} <span class=\"topic-cloud__count\">{n}</span></a></li>",
                esc(&text(row, "label"))
            ));
        }
        html.push_str("</ul>");
    }
    html.push_str("<p class=\"tile-more\"><a href=\"/topics\">The whole topic tree &rarr;</a></p>");
    Some(html)
}

/// The brief's "Recent Comments": the five newest published comments on Live
/// items, with who wrote them and where, linked to the comment itself. Markup
/// in a comment body is stripped, then the text escaped; a tile is no place for
/// a commenter's formatting.
///
/// A comment is an item of kind 1 on the item `host_id` names, its place in the
/// thread in `thread`, where a reply's key starts with its parent's. A reply under
/// a comment that is not published is not shown on the page, so it is not shown
/// here; nor is what stands in for an erased comment, which has no words.
///
/// The authors' names come from the kernel's user directory
/// (`host::load_users`, the manifest's `user_directory`): `users` is a table no
/// plugin may read since the kernel's 0.107 line, which is right, and the
/// directory answers a name without anything else about the account.
fn recent_comments() -> Option<String> {
    let sql = format!(
        "SELECT c.id::text AS id, c.host_id::text AS item_id, i.title, \
                c.author_id::text AS author_id, \
                left(regexp_replace(COALESCE(c.fields->'body'->>'value', ''), '<[^>]*>', '', 'g'), 140) AS excerpt \
           FROM item c \
           JOIN item i ON i.id = c.host_id \
          WHERE c.kind = 1 AND c.status = 1 AND i.status = 1 AND i.stage_id = '{LIVE}' \
            AND COALESCE(c.fields->>'tombstone', '') <> 'true' \
            AND NOT EXISTS (SELECT 1 FROM item above \
                 WHERE above.host_id = c.host_id AND above.kind = 1 AND above.status <> 1 \
                   AND starts_with(c.thread, above.thread || '.')) \
          ORDER BY c.created DESC, c.id LIMIT 5"
    );
    let found = rows(&sql, &[])?;
    let author_ids: Vec<String> = found.iter().map(|row| text(row, "author_id")).collect();
    let author_refs: Vec<&str> = author_ids
        .iter()
        .map(String::as_str)
        .filter(|id| uuid(id).is_some())
        .collect();
    let authors: std::collections::HashMap<String, String> = if author_refs.is_empty() {
        std::collections::HashMap::new()
    } else {
        host::load_users(&author_refs)
            .ok()?
            .into_iter()
            .map(|user| (user.id, user.name))
            .collect()
    };
    let mut html = String::new();
    if found.is_empty() {
        html.push_str("<p class=\"tile-list__empty\">No comments yet.</p>");
        return Some(html);
    }
    html.push_str("<ul class=\"tile-list tile-list--comments\">");
    for row in &found {
        let (id, item) = (text(row, "id"), text(row, "item_id"));
        let (Some(id), Some(item)) = (uuid(&id), uuid(&item)) else {
            continue;
        };
        html.push_str(&format!(
            "<li class=\"tile-list__item\"><a href=\"/item/{item}#comment-{id}\">{}</a>\
             <span class=\"tile-list__detail\">{} on {}</span></li>",
            esc(text(row, "excerpt").trim()),
            esc(authors
                .get(&text(row, "author_id"))
                .map_or("Anonymous", String::as_str)),
            esc(&text(row, "title")),
        ));
    }
    html.push_str("</ul>");
    Some(html)
}

/// Write one tile's body if it changed. Returns whether a row was written.
fn store(machine_name: &str, body: &str) -> Result<bool, i32> {
    host::execute_raw(
        "INSERT INTO ritrovo_importer_tile AS kept (name, body, created, changed) \
         VALUES ($1, $2, EXTRACT(EPOCH FROM NOW())::bigint, EXTRACT(EPOCH FROM NOW())::bigint) \
         ON CONFLICT (name) DO UPDATE SET body = EXCLUDED.body, changed = EXCLUDED.changed \
          WHERE kept.body IS DISTINCT FROM EXCLUDED.body",
        &[serde_json::json!(machine_name), serde_json::json!(body)],
    )
    .map(|n| n > 0)
}

/// The tiles this module keeps, by the machine names `demo/config/tile.*.yml`
/// gives them.
///
/// Not `front_upcoming`, the front page's conference cards: that is a gather of
/// the conferences themselves, rendered per request in the page's language with
/// the kernel's own address for each card (`demo/config/tile.*-000000000006.yml`).
pub const TILES: [&str; 4] = [
    "cfps_closing_soon",
    "conferences_this_month",
    "topic_cloud",
    "recent_comments",
];

/// Re-render every tile. Reports, per tile, `"written"`, `"unchanged"`,
/// `"query failed"` or `"write failed"`; a failure leaves that tile's last body in place.
/// `edges` is `None` where the topic tree could not be read, which fails the topic
/// cloud alone.
pub fn refresh(edges: Option<&str>) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for name in TILES {
        let body = match name {
            "cfps_closing_soon" => cfps_closing_soon(),
            "conferences_this_month" => conferences_this_month(),
            "topic_cloud" => edges.and_then(topic_cloud),
            _ => recent_comments(),
        };
        let state = match body.map(|body| store(name, &body)) {
            Some(Ok(true)) => "written",
            Some(Ok(false)) => "unchanged",
            Some(Err(_)) => "write failed",
            None => "query failed",
        };
        out.insert(name.to_string(), serde_json::json!(state));
    }
    serde_json::Value::Object(out)
}

/// Whether every tile [`refresh`] reports on is up to date.
pub fn succeeded(answer: &serde_json::Value) -> bool {
    TILES
        .iter()
        .all(|name| matches!(answer[*name].as_str(), Some("written" | "unchanged")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_escaped_for_content_and_attributes() {
        assert_eq!(
            esc(r#"<b>"Rust" & 'Go'</b>"#),
            "&lt;b&gt;&quot;Rust&quot; &amp; &#39;Go&#39;&lt;/b&gt;"
        );
    }

    #[test]
    fn only_a_uuid_reaches_an_href() {
        assert!(uuid("0193a5a0-0000-7000-8000-000000000001").is_some());
        assert!(uuid("javascript:alert(1)//aaaaaaaaaaaaaaaaaaaaaaaa").is_none());
        assert!(uuid("\"><script>").is_none());
    }

    #[test]
    fn a_list_escapes_titles_and_skips_rows_without_a_real_id() {
        let rows = vec![
            serde_json::json!({"id": "0193a5a0-0000-7000-8000-000000000001", "title": "<i>Conf</i>"}),
            serde_json::json!({"id": "not-an-id", "title": "Dropped"}),
        ];
        let html = conference_list(&rows, |_| String::new(), "none", ("/x", "More"));
        assert!(html.contains("&lt;i&gt;Conf&lt;/i&gt;"));
        assert!(!html.contains("Dropped"));
        assert!(!html.contains("<i>"));
    }

    #[test]
    fn an_empty_list_says_so_and_still_links_onward() {
        let html = conference_list(&[], |_| String::new(), "Nothing here.", ("/cfps", "All"));
        assert!(html.contains("Nothing here."));
        assert!(html.contains("href=\"/cfps\""));
    }

    #[test]
    fn refresh_reports_every_tile() {
        let out = refresh(Some("[]"));
        for name in TILES {
            assert!(out.get(name).is_some(), "{name} missing from {out}");
        }
    }
}
