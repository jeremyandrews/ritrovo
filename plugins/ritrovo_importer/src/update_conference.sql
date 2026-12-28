UPDATE item SET
  title = $1,
  changed = $2,
  fields = fields || $3::jsonb || jsonb_build_object('field_topics', (
    SELECT COALESCE(jsonb_agg(t ORDER BY t), '[]'::jsonb)
    FROM (
      SELECT jsonb_array_elements_text(COALESCE(item.fields->'field_topics', '[]'::jsonb))
      UNION
      SELECT jsonb_array_elements_text(COALESCE($3::jsonb->'field_topics', '[]'::jsonb))
    ) AS u(t)
  )),
  language = CASE
    WHEN $5::text IS NOT NULL THEN $5::text
    WHEN language = fields->>'field_language'
     AND language <> $3::jsonb->>'field_language' THEN COALESCE($6::text, language)
    ELSE language
  END
WHERE id = $4::uuid
