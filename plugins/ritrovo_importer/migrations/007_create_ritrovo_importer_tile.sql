-- The sidebar tiles this plugin renders, one row each, by the machine name
-- `demo/config/tile.*.yml` gives the tile. The kernel's own `tile` table is
-- closed to plugins (Trovato e1ee4726), so a tile reads its body from here,
-- through the record type `ritrovo_sidebar_tile` this plugin's manifest declares
-- and the gather `ritrovo.sidebar_tiles`.
--
-- A tile's body is what an anonymous visitor may see, and nothing else belongs
-- in this table: the gather serves it to anybody.
CREATE TABLE IF NOT EXISTS ritrovo_importer_tile (
    name TEXT PRIMARY KEY,
    body TEXT NOT NULL,
    created BIGINT NOT NULL,
    changed BIGINT NOT NULL
);
