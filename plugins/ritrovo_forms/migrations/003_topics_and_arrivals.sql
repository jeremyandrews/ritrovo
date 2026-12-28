-- The topics a submitter can tick, and the submissions on their way to review.
--
-- `ritrovo_forms_topic` is this plugin's copy of the `topics` category. The
-- kernel closed its own tag tables to plugins (Trovato e1ee4726) and no host
-- interface lists a category's terms, but every write to one is announced:
-- `tap_categories_term_insert` and `tap_categories_term_update` keep this table,
-- the foreign key empties it, and the insert below fills it once. `parents` is a
-- JSON array of tag ids, as the taps give them.
--
-- `ritrovo_forms_arrival` names each submission this plugin has still to move to
-- the Incoming stage. The row goes when the move is made.
CREATE TABLE IF NOT EXISTS ritrovo_forms_topic (
    id UUID PRIMARY KEY REFERENCES category_tag(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    parents JSONB NOT NULL DEFAULT '[]'
);

CREATE TABLE IF NOT EXISTS ritrovo_forms_arrival (
    item_id UUID PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE
);

INSERT INTO ritrovo_forms_topic (id, label, parents)
SELECT t.id, t.label,
       COALESCE((SELECT jsonb_agg(h.parent_id::text ORDER BY h.parent_id)
                 FROM category_tag_hierarchy h
                 WHERE h.tag_id = t.id AND h.parent_id IS NOT NULL), '[]'::jsonb)
  FROM category_tag t
 WHERE t.category_id = 'topics'
ON CONFLICT (id) DO UPDATE SET label = EXCLUDED.label, parents = EXCLUDED.parents;
