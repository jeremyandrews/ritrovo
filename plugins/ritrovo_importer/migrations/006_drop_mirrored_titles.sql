-- Remove the copy of the title this plugin kept in `fields` for search.
--
-- Its cron wrote `item.title` into `fields.title` on every conference and
-- speaker, because the kernel's Pagefind export left the title out of the text
-- it indexed. The export indexes the title itself now, so the copy is only a
-- second value to keep right. Neither type declares a field of that name.
--
-- Safe to replay: a second run finds nothing to do.

UPDATE item
SET fields = fields - 'title'
WHERE type IN ('conference', 'speaker')
  AND fields ? 'title';
