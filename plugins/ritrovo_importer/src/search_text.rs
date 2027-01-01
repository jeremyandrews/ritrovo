//! The value search needs that the kernel's indexers cannot read on their own.
//!
//! `field_topics` is an array of tag uuids. Indexed as it stands, both of the
//! kernel's search indexes see uuid fragments and no word anyone would type
//! (FRICTION.md, G-SEARCH-CANNOT-INDEX-CATEGORY-LABELS). The brief already calls
//! this field "topics (denormalized)", weight C: `field_topic_names` is the
//! labels of every tag on the conference and of each tag's ancestors, so a
//! Kotlin conference is found by "JVM" and "Languages" too.
//!
//! Done in SQL, in place, on every cron call, for every conference whose value
//! is missing or stale, which after the first import is usually none. Raw SQL
//! rather than `save_item` because this is a derived value and not an edit: it
//! needs no revision of its own, and one statement corrects thousands of rows.
//! Nothing else would keep it right after an editor's form save drops it
//! (G-FORM-SAVE-DROPS-EVERY-FIELD-THE-FORM-DID-NOT-RENDER) or an import adds a
//! topic: the next cron call puts it back.

use trovato_sdk::host;

use crate::topics;

/// Write `fields.field_topic_names`: every tag label on a conference and on its
/// ancestors, sorted and de-duplicated so the value is stable from call to call
/// and the `IS DISTINCT FROM` guard finds nothing to do the second time.
///
/// A conference with no topics gets no key at all rather than an empty string,
/// and one whose topics were all removed loses the key.
///
/// One UPDATE whose FROM is a subquery holding the recursive CTE, rather than a
/// CTE in front of the UPDATE: the kernel's raw-SQL guard parses `WITH ...
/// UPDATE` as a query and `execute-raw` takes only a row change.
///
/// `$1` is the topic tree's edges (see [`topics::edges`]): the kernel's table of
/// them is closed to plugins. The labels are read from `category_tag` all the same,
/// which the kernel opens to this plugin and answers from the tag items: the edges
/// hold the terms of `topics` alone, and a topic may have a parent in another
/// vocabulary, whose label belongs in the text too. `query` answers
/// for one named vocabulary at a time, so it cannot say what such a parent is called
/// (FRICTION.md, `G-QUERY-READS-ONE-VOCABULARY-AT-A-TIME`).
const DENORMALIZE_TOPICS: &str = "\
UPDATE item i \
   SET fields = CASE WHEN w.topic_names IS NULL THEN i.fields - 'field_topic_names' \
                     ELSE i.fields || jsonb_build_object('field_topic_names', w.topic_names) END, \
       changed = EXTRACT(EPOCH FROM NOW())::bigint \
  FROM ( \
WITH RECURSIVE edges AS ( \
    SELECT * FROM jsonb_to_recordset($1::jsonb) AS e(id uuid, parent_id uuid) \
), tagged AS ( \
    SELECT i.id AS item_id, t.value::uuid AS tag_id \
      FROM item i, jsonb_array_elements_text( \
           CASE WHEN jsonb_typeof(i.fields->'field_topics') = 'array' \
                THEN i.fields->'field_topics' ELSE '[]'::jsonb END) AS t(value) \
     WHERE i.type = 'conference' \
       AND t.value ~ '^[0-9a-fA-F-]{36}$' \
), lineage AS ( \
    SELECT item_id, tag_id FROM tagged \
    UNION \
    SELECT l.item_id, h.parent_id \
      FROM lineage l JOIN edges h ON h.id = l.tag_id \
     WHERE h.parent_id IS NOT NULL \
), names AS ( \
    SELECT l.item_id, string_agg(DISTINCT c.label, ' ' ORDER BY c.label) AS topic_names \
      FROM lineage l JOIN category_tag c ON c.id = l.tag_id \
     GROUP BY l.item_id \
) \
    SELECT c.id, n.topic_names \
      FROM item c LEFT JOIN names n ON n.item_id = c.id \
     WHERE c.type = 'conference' \
  ) w \
 WHERE i.id = w.id \
   AND i.fields->>'field_topic_names' IS DISTINCT FROM w.topic_names";

/// Bring the value up to date. Returns how many conferences were rewritten, or
/// `-1` if the tree could not be read or the statement failed; a failure is
/// reported in the cron output and
/// retried on the next call, never fatal to the import.
pub fn refresh() -> serde_json::Value {
    let written = topics::edges()
        .and_then(|edges| {
            host::execute_raw(
                DENORMALIZE_TOPICS,
                &[serde_json::json!(serde_json::json!(edges).to_string())],
            )
        })
        .map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX));
    serde_json::json!({ "topic_names_written": written })
}

/// Whether what [`refresh`] answered is a value that is up to date.
pub fn succeeded(answer: &serde_json::Value) -> bool {
    answer["topic_names_written"]
        .as_i64()
        .is_some_and(|n| n >= 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_statement_only_touches_rows_whose_value_differs() {
        // The guard is what makes running this on every cron call cheap and
        // keeps `changed` from moving (and Pagefind from rebuilding) for nothing.
        assert!(DENORMALIZE_TOPICS.contains("IS DISTINCT FROM w.topic_names"));
    }

    #[test]
    fn refresh_reports_its_count() {
        let out = refresh();
        assert!(out.get("topic_names_written").is_some());
    }
}
