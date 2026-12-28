-- The conferences on Incoming and when each starts, for the demo seed.
--
-- The kernel closed its own tables to plugins (Trovato e1ee4726), so the seed
-- can no longer ask `item` for the soonest conferences on Incoming, and no host
-- interface lists an internal stage from cron: `query` reads Live there. This
-- plugin keeps the answer itself. `tap_item_insert` and `tap_item_update` write
-- it, the foreign key empties it, and this statement fills it once for the
-- conferences that were there before the taps were.
CREATE TABLE IF NOT EXISTS ritrovo_access_incoming (
    item_id UUID PRIMARY KEY REFERENCES item(id) ON DELETE CASCADE,
    start_date TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ritrovo_access_incoming_start
    ON ritrovo_access_incoming (start_date, item_id);

INSERT INTO ritrovo_access_incoming (item_id, start_date)
SELECT id, fields->>'field_start_date' FROM item
 WHERE type = 'conference'
   AND stage_id = '0193a5a0-0000-7000-8000-000000000002'
   AND fields->>'field_start_date' IS NOT NULL
ON CONFLICT (item_id) DO UPDATE SET start_date = EXCLUDED.start_date;
