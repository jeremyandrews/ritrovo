# Caching on the Ritrovo demo

What is cached when a page is served, what empties each cache, and the commands
that show a hit and a miss. Everything here was checked against Trovato 0.103.0,
re-checked on Trovato `main` `81290cc` (A11) and again at the pin `a611404`
(A12c), with the changes marked. Every claim about invalidation is also asserted:

- by `scripts/verify-demo.sh`, section "search and the cache, by stage";
- by the host test
  `a_kernel_edit_and_a_plugin_s_raw_write_show_at_once_and_no_view_leaks`
  in `plugins/ritrovo_access/tests/ritrovo_access_host.rs`;
- by `the_demo_keeps_the_kernel_s_item_cache_lifetime` in
  `demo/checks/tests/demo_wiring.rs`, which keeps a shortened lifetime out of
  the demo.

The commands assume the demo is running from `scripts/serve-demo.sh` on
`http://localhost:3000`; set `BASE` for another port.

```sh
BASE=http://localhost:3000
psql_demo() { docker compose -f docker-compose.demo.yml exec -T postgres psql -U trovato -d ritrovo -tAc "$1"; }
```

## What is cached

| Cache | Where | Keyed by | Lifetime | Emptied by |
| :- | :- | :- | :- | :- |
| **Item cache** | in process, `ItemService` (`crates/kernel/src/content/item_service.rs:323-331`) | item uuid | `CACHE_TTL_ITEMS`: 300 s by default, on the demo too (A12c; it was 10 s) | `ItemService::update` and `delete`; a plugin's raw SQL write, through the item cache generation (`crates/kernel/src/host/db.rs:306`, every server within its 250 ms poll); `trovato cache clear --kind items`; expiry. Not by a write from outside the kernel and every plugin (`psql`). |
| Cache layer | L1 in process, L2 Redis (`crates/kernel/src/cache/mod.rs`) | string key, with tags | per entry | tag and stage invalidation. Ritrovo reads nothing through it; the kernel's only reader on this site is AI search expansion, which is off. |
| Static files | the browser | URL | `Cache-Control: public, max-age=86400` on `/static/*`, including the Pagefind index | a new deployment of the file. The index is rebuilt by cron when Live content is newer than the last build. |
| Rendered pages | **none** | | | Every page, gather listing and tile is rendered per request. No HTML is cached on the server, and a page carries no `Cache-Control`. |

The item cache holds **Items, not pages, and not decisions about who may see
them**. The access check (`tap_item_access`, which is how `ritrovo_access` keeps
Incoming and Curated from visitors) runs on every request after the cache is
read. So one viewer's read can never reach another viewer. Nothing rendered is
shared, and the cached item is checked again for each viewer.

## A hit and a miss, by hand

A hit shows as an answer the database no longer agrees with, and a miss as the
database's answer. Since A11 the counters show it too (below).

```sh
ID=$(psql_demo "select id from item where type='conference' and status=1 and stage_id='0193a5a0-0000-7000-8000-000000000001' order by title limit 1")
TITLE=$(psql_demo "select title from item where id='$ID'")

curl -s "$BASE/item/$ID" -o /dev/null                    # MISS: loads the item and caches it
psql_demo "update item set title = title || ' (raw)' where id='$ID'"
curl -s "$BASE/item/$ID" | grep -c "(raw)"               # HIT: 0, the cached title
docker compose -f docker-compose.demo.yml exec -T trovato ./trovato cache clear --kind items
curl -s "$BASE/item/$ID" | grep -c "(raw)"               # MISS: 1, reloaded from the database
psql_demo "update item set title = '$TITLE' where id='$ID'"
docker compose -f docker-compose.demo.yml exec -T trovato ./trovato cache clear --kind items
```

`psql` is the one writer nothing tells the cache about, which is what makes it
the way to see a hit. Without the `cache clear`, the miss comes when the entry
expires, up to `CACHE_TTL_ITEMS` (300 s) later.

And the counters, labelled per cache since Trovato `ff0257a`. At 0.103.0 nothing
incremented them (`G-CACHE-METRICS-NEVER-COUNT`, fixed). `verify-demo.sh` asserts the
item cache's hits are above zero:

```sh
curl -s "$BASE/metrics" | grep '^cache_hits_total{cache="item"}'
# cache_hits_total{cache="item"} 336
```

## After a kernel edit, and after an importer update

**A kernel edit is on the page at once.** The edit form at `/item/{id}/edit`,
the admin content form and `ItemService` in general invalidate the item's entry
when they write. Edit a Live conference's title as `admin` and reload its page:
the new title is there on the first request.

**So is an importer update, since Trovato `1dc0467` (A12c).** `ritrovo_importer`
updates conferences with raw SQL through `host::execute_raw`, and so do
`ritrovo_forms`' submission form and `ritrovo_importer`'s search text and tiles. That host call now bumps the cache
generation of every cache holding rows of a table the statement names
(`crates/kernel/src/host/db.rs:306`; `item` is the item cache,
`crates/kernel/src/cache/generation.rs`), and every server, the one that ran the
plugin included, clears that whole cache on its next 250 ms poll. Measured:

- `an_import_update_is_on_the_page_at_once`
  (`plugins/ritrovo_importer/tests/ritrovo_importer_host.rs`) updates a Live
  conference through the importer's queue worker and finds the new title on its
  page within the kernel's one-second settle bound, on the default 300-second
  lifetime;
- `a_kernel_edit_and_a_stage_move_show_at_once_and_no_view_leaks` does the same
  for an edit on the kernel's form and for a move off Live and back on the
  kernel's content list, neither of which is a plugin's raw write;
- `scripts/verify-demo.sh` puts one batch on the importer's own queue that
  carries a Live conference with its name upper-cased, pokes cron, and finds the
  new title on the conference's page within a second; then it puts the row back
  exactly.

**What is left of the old gap.** A write from outside the kernel and every
plugin (`psql`, a migration, a script) still bumps nothing, and its row is
stale on its own page until the entry expires or an operator runs
`trovato cache clear --kind items`. Both checks above make such a write first,
as the control that shows the entry is really cached.

**History.** Until Trovato `1dc0467` no host call reached the item cache, and a
plugin's cache keys were namespaced under the plugin's own name, so an importer
update or a promotion on the editorial screen was invisible on the item's own
page for up to five minutes (FRICTION.md,
`G-PLUGIN-CANNOT-INVALIDATE-THE-ITEM-CACHE`, now fixed). The demo set
`CACHE_TTL_ITEMS: 10` to bound that at ten seconds. A12c measured the fix
through a plugin and removed the setting (**behavior change**: the demo's item
cache lives 300 seconds again).

## An editor's view never reaches a visitor

```sh
CURATED=$(psql_demo "select id from item where type='conference' and stage_id='0193a5a0-0000-7000-8000-000000000003' order by title limit 1")
curl -s -c /tmp/editor -X POST "$BASE/user/login/json" -H 'Content-Type: application/json' \
     -d '{"username":"editor_alice","password":"ritrovo-editor-demo"}' >/dev/null
curl -s -o /dev/null -w '%{http_code}\n' -b /tmp/editor "$BASE/item/$CURATED"   # 200, and now cached
curl -s -o /dev/null -w '%{http_code}\n' "$BASE/item/$CURATED"                   # 403 or 404, never 200
```

## What a request profile shows

Every response carries `Server-Timing: total;dur=<ms>`. The kernel layers
`track_request_timing` outermost (`crates/kernel/src/main.rs:410-415`), and it logs
a request slower than the configured threshold.

```sh
curl -sI "$BASE/conferences" | grep -i server-timing
```

A visitor's header carries one number. An administrator's also counts queries,
cache gets, misses and sets, plugin calls and renders, with the time each took
(`crates/kernel/src/middleware/query_profiler.rs:101-129`; `SERVER_TIMING` says who
sees it, and the default is `admin`). Nothing is called Gander, but this is the
profiler the brief's cache walkthrough asks for (`G-NO-REQUEST-PROFILER`, fixed).

The cache layer does log at debug level. Restart the demo with

```sh
RUST_LOG='info,sqlx=warn,tower_http=warn,trovato_kernel::cache=debug' scripts/serve-demo.sh
docker compose -f docker-compose.demo.yml logs -f trovato | grep -E 'cache (L1|L2) hit|cache set|invalidated'
```

On this site that stream stays quiet apart from stage invalidations, because
nothing Ritrovo serves goes through that layer. That is itself a finding: the
page a visitor loads is never served from a cache that could be inspected.
