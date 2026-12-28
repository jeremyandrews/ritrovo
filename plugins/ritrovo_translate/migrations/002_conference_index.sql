-- Every conference, its title and when it starts, so the translation queue can find the
-- upcoming ones on the stages nobody but an editor sees, in order.
--
-- The kernel closed its own tables to plugins (Trovato e1ee4726), and the host
-- interface that lists content (`query`) reads only the stage a request or a
-- cron run is on. This plugin keeps the ids itself: `tap_item_insert` and
-- `tap_item_update` write them, the foreign key empties them, and this
-- statement fills the table once. Which of them somebody may see, and which are
-- translated, is asked of the kernel each time.
CREATE TABLE IF NOT EXISTS ritrovo_translate_conference (
    item_id UUID PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    start_date TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ritrovo_translate_conference_start
    ON ritrovo_translate_conference (start_date, title, item_id);

INSERT INTO ritrovo_translate_conference (item_id, title, start_date)
SELECT id, title, fields->>'field_start_date' FROM item
 WHERE type = 'conference' AND fields->>'field_start_date' IS NOT NULL
ON CONFLICT (item_id) DO UPDATE SET title = EXCLUDED.title, start_date = EXCLUDED.start_date;
