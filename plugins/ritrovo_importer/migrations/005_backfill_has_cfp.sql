-- Tick `field_has_cfp` on every conference that already holds CFP information.
--
-- `field_has_cfp` is the Boolean the conference edit form shows
-- `field_cfp_url` and `field_cfp_end_date` by (their `settings.visible_when`
-- in demo/config/item_type.conference.yml, STATUS 36.3, A12a). A conference
-- imported or submitted before it existed has CFP values and no switch, so its
-- edit form would hide them. The importer sets it from now on; this sets it on
-- the rows written before.
--
-- Only ever sets it to true, and only where it is absent: a conference an
-- editor has already switched off keeps its `false`. Safe to replay: a second
-- run finds nothing to do.

UPDATE item
SET fields = fields || '{"field_has_cfp": true}'::jsonb
WHERE type = 'conference'
  AND NOT (fields ? 'field_has_cfp')
  AND (COALESCE(fields->>'field_cfp_url', '') <> ''
       OR COALESCE(fields->>'field_cfp_end_date', '') <> '');
