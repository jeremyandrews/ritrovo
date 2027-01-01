//! The topic tree, as the kernel gives it to a plugin.
//!
//! The kernel's tags are items, and its tables are closed to plugins. `query`
//! reads the terms of one category through the built in `category_term` record
//! type, and may join `category_tag_hierarchy`, so a term's parents come with
//! it. `ritrovo_forms` compiles this same file in by path: the plugins share no
//! library.

use trovato_sdk::{host, host_errors};

/// The category the tree is read from.
const TOPICS: &str = "topics";

/// Rows one call returns, the most the kernel gives.
const PAGE: u32 = 100;

/// Far more pages than a topic tree has. Reaching it means the pages do not end.
const MOST_PAGES: u32 = 50;

/// Every edge of the tree, one row for each parent a term has and one with a
/// null `parent_id` for a term with none: `{"id", "title", "slug", "weight",
/// "parent_id"}`, in the order the vocabulary lists its terms: by weight, then
/// title, then id.
///
/// # Errors
///
/// The host's error code. An incomplete answer is an error too: a tree with some
/// of its terms missing must not be taken for the whole of it.
pub fn edges() -> Result<Vec<serde_json::Value>, i32> {
    let definition = serde_json::json!({
        "base_table": "item",
        "record_type": "category_term",
        "stage_aware": true,
        "fields": [
            {"field_name": "id"},
            {"field_name": "title"},
            {"field_name": "slug"},
            {"field_name": "weight"},
            {"field_name": "parent_id", "table_alias": "above", "label": "parent_id"},
        ],
        "relationships": [{
            "name": "above",
            "target_table": "category_tag_hierarchy",
            "join_type": "left",
            "local_field": "id",
            "foreign_field": "tag_id",
        }],
        "filters": [{"field": "category", "operator": "equals", "value": TOPICS}],
        "sorts": [
            {"field": "weight", "direction": "asc"},
            {"field": "title", "direction": "asc"},
            {"field": "id", "direction": "asc"},
            {"field": "parent_id", "table_alias": "above", "direction": "asc"},
        ],
    });
    let mut rows = Vec::new();
    for page in 1..=MOST_PAGES {
        let answer = host::query(
            &definition,
            &serde_json::json!({"page": page, "per_page": PAGE}),
        )?;
        if answer.access_capped {
            return Err(host_errors::ERR_QUERY_BOUND);
        }
        rows.extend(answer.items);
        if !answer.has_next {
            return Ok(rows);
        }
    }
    Err(host_errors::ERR_QUERY_BOUND)
}
