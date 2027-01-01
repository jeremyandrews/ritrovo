#!/usr/bin/env bash
#
# Stand Ritrovo up on the released Trovato, from nothing, in one command.
#
#   scripts/serve-demo.sh
#
# What that gets you: Postgres and Redis, the six Ritrovo plugins compiled to
# WebAssembly in a throwaway container, the published Trovato image with the
# Ritrovo overlay appended to its three search paths, the installer completed, the
# tutorial config set imported, the plugins enabled in the order that matters, the
# conference import queue drained, the Italian seed content loaded, the search
# index built over everything on Live, and the front page pointed at
# /conferences. Then it checks all of that and tells you what it saw.
#
# Requires Docker and nothing else. No Trovato checkout, no Rust toolchain, no
# credentials — which is the claim this script exists to keep honest: Ritrovo is
# an overlay on a stock release, so a stranger has to be able to see it work
# without building the kernel.
#
# The compose file is the demo; this is a wrapper that waits for it and reports.
# `docker compose -f docker-compose.demo.yml up` on its own reaches the same site,
# it just does not tell you when it is finished.
#
# Usage:
#   scripts/serve-demo.sh [--fresh] [--no-verify] [--no-wait]
#   scripts/serve-demo.sh --down
#
#   --fresh       throw away the existing database and volumes first
#   --no-verify   bring it up, skip the checks
#   --no-wait     do not wait for the import queue to drain or the index
#   --down        stop everything and delete its volumes
#
# Environment:
#   RITROVO_DEMO_PORT   host port to publish on           (3000)
#   DRAIN_TIMEOUT       seconds to wait for the import     (1200)
#   INDEX_TIMEOUT       seconds to wait for the search index (420)
#   TILE_TIMEOUT        seconds to wait for the importer's cron to render the tiles (180)
#   DEMO_ADMIN_USER / DEMO_ADMIN_PASSWORD                  (admin / ritrovo-demo-password)

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.demo.yml}"
PORT="${RITROVO_DEMO_PORT:-3000}"
BASE="http://localhost:$PORT"
DRAIN_TIMEOUT="${DRAIN_TIMEOUT:-1200}"
INDEX_TIMEOUT="${INDEX_TIMEOUT:-420}"
TILE_TIMEOUT="${TILE_TIMEOUT:-180}"

FRESH=0
VERIFY=1
WAIT=1
DOWN=0
for arg in "$@"; do
    case "$arg" in
        --fresh)     FRESH=1 ;;
        --no-verify) VERIFY=0 ;;
        --no-wait)   WAIT=0 ;;
        --down)      DOWN=1 ;;
        # Print this file's header comment, which IS the usage text. Bounded by
        # the first line of code rather than a line number, so editing the header
        # cannot make --help start printing the script.
        -h|--help)   sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed '$d'; exit 0 ;;
        *) echo "error: unknown argument $arg" >&2; exit 1 ;;
    esac
done

cd "$ROOT"
compose() { docker compose -f "$COMPOSE_FILE" "$@"; }

if ! docker info >/dev/null 2>&1; then
    echo "error: Docker is not running, and it is the only thing this demo needs" >&2
    exit 1
fi

if [ "$DOWN" = "1" ]; then
    echo "==> tearing the demo down, volumes and all"
    compose down -v
    exit 0
fi

if [ "$FRESH" = "1" ]; then
    echo "==> discarding the previous demo"
    compose down -v
fi

echo "==> building the plugins and starting the stack"
echo "    (first run compiles five WASM modules and pulls four images)"
compose up -d

echo "==> waiting for the kernel on $BASE"
deadline=$((SECONDS + 300))
until curl -fsS "$BASE/health" >/dev/null 2>&1; do
    # The bootstrap stops the container when a step fails, a plugin the kernel
    # refuses among them, and its last lines say why.
    if [ -n "$(compose ps -aq --status exited trovato)" ]; then
        echo "error: the kernel container stopped; last 40 lines of its log:" >&2
        compose logs --tail 40 trovato >&2
        exit 1
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
        echo "error: the kernel never became healthy; last 40 lines of its log:" >&2
        compose logs --tail 40 trovato >&2
        exit 1
    fi
    sleep 2
done
echo "    up"

# A plugin the kernel refuses to load does not stop the site: it comes up without
# it, and says so in its log. A demo without one of its plugins is not the demo,
# and neither is one that cannot say which it has.
if ! plugins="$(compose exec -T trovato ./trovato plugin list 2>/dev/null | "$ROOT/scripts/ritrovo-plugins.sh")"; then
    echo "error: not every Ritrovo plugin is enabled and loaded:" >&2
    printf '%s\n' "${plugins:-no answer from trovato plugin list}" >&2
    compose logs trovato 2>&1 | grep -i "plugin 'ritrovo_\|failed to load plugin" | tail -10 >&2 || true
    exit 1
fi

if [ "$WAIT" = "1" ]; then
    # ritrovo_importer's tap_install, run by the bootstrap, fetches every confs.tech topic/year file from
    # 2015 to now and queues a batch each; the cron service drains them. This is
    # the slow part of the demo, and the site is already browsable while it runs —
    # it just has fewer conferences in it than it will have.
    echo "==> waiting for the conference import to drain (up to ${DRAIN_TIMEOUT}s)"
    deadline=$((SECONDS + DRAIN_TIMEOUT))
    last=""
    # The cron service's log is the progress bar. Read it into a variable once per
    # pass and match against that: with `pipefail` set, `docker compose logs | grep`
    # reports the pipeline as failed both when grep finds nothing AND when grep
    # exits first and `logs` takes a SIGPIPE, so neither status means what it looks
    # like it means. Every grep below is therefore `|| true`, and the status this
    # loop turns on is the presence of a string, not an exit code.
    while true; do
        log="$(compose logs --tail 500 cron 2>/dev/null || true)"
        drained="$(printf '%s\n' "$log" | grep 'import queue drained' | tail -n 1 || true)"
        if [ -n "$drained" ]; then
            printf '%s\n' "$drained" | sed 's/^cron-1  *| *\[cron\] /    /'
            break
        fi
        if [ "$SECONDS" -ge "$deadline" ]; then
            echo "    still importing after ${DRAIN_TIMEOUT}s; carrying on anyway"
            break
        fi
        progress="$(printf '%s\n' "$log" | grep -o '[0-9]\+ so far' | tail -n 1 || true)"
        if [ -n "$progress" ] && [ "$progress" != "$last" ]; then
            echo "    imported $progress"
            last="$progress"
        fi
        sleep 5
    done
fi

if [ "$WAIT" = "1" ]; then
    # One full cron call from ritrovo_importer after the server started.
    #
    # The bootstrap imports the configuration on every start, and that import
    # puts each seeded conference's fields back to the file's, without the search
    # text (plugins/ritrovo_importer/src/search_text.rs). The importer's tap_cron
    # rewrites it and then renders the tiles, in one call, and last of all writes
    # down when that call began. So one that began after this point means the front
    # page, the sidebar and the search vectors are what verify-demo.sh expects. Up
    # to two cron periods: the call already running now may have read the old rows,
    # so it does not count.
    echo "==> waiting for the importer's cron to render the tiles (up to ${TILE_TIMEOUT}s)"
    tile_deadline=$((SECONDS + TILE_TIMEOUT))
    since="$(compose exec -T postgres date +%s | tr -d '[:space:]')"
    while true; do
        rendered="$(compose exec -T postgres psql -U trovato -d ritrovo -tAc \
            "select count(*) from ritrovo_state where name = 'tiles_rendered' and value::bigint > $since" 2>/dev/null | tr -d '[:space:]')"
        if [ "$rendered" = "1" ]; then
            echo "    every tile is rendered"
            break
        fi
        if [ "$SECONDS" -ge "$tile_deadline" ]; then
            echo "error: the importer's cron has not rendered the tiles after ${TILE_TIMEOUT}s; is the cron service running?" >&2
            exit 1
        fi
        sleep 5
    done
fi

if [ "$WAIT" = "1" ]; then
    # The search index, built before this script says the site is ready.
    #
    # /search is the kernel's Pagefind page: it hands the query to the browser,
    # which reads a static index, and a missing or partial index is a page with
    # no results on it (FRICTION.md, G-SEARCH-PAGE-BLANK-WITHOUT-INDEX). The
    # index is built by cron, from Live items only, when trovato_search sees
    # content newer than its last build. That is eventually right and not right
    # NOW: the import, the demo seed's promotions and ritrovo_importer's search
    # text all land in the minutes before this point, and a build that started
    # in the same second as the last of them can miss it for good, because the
    # plugin compares `changed > last_indexed_at` strictly.
    #
    # So: ask for a build through the kernel's own signal row, wait for cron to
    # run it, and compare what the index says it holds with what is on Live.
    # Pagefind's entry file carries a page count, and one page is one item.
    echo "==> building the search index (up to ${INDEX_TIMEOUT}s)"
    psql_demo() {
        compose exec -T postgres psql -U trovato -d ritrovo -tAc "$1" 2>/dev/null | tr -d '[:space:]'
    }
    deadline=$((SECONDS + INDEX_TIMEOUT))
    asked_at=-1000
    while true; do
        live="$(psql_demo "select count(*) from item where status = 1 and kind = 0 and stage_id = '0193a5a0-0000-7000-8000-000000000001'")"
        pages="$(curl -fsS "$BASE/static/pagefind/pagefind-entry.json" 2>/dev/null \
            | grep -o '"page_count":[0-9]*' | cut -d: -f2 | awk '{ n += $1 } END { print n + 0 }')"
        pending="$(psql_demo "select rebuild_requested from pagefind_index_status where id = 1")"
        if [ -n "$live" ] && [ "${pages:-0}" = "$live" ] && [ "$pending" = "f" ]; then
            echo "    the index holds all $live Live items"
            break
        fi
        if [ "$SECONDS" -ge "$deadline" ]; then
            echo "error: the search index holds ${pages:-no} page(s) for ${live:-?} Live item(s) after ${INDEX_TIMEOUT}s" >&2
            psql_demo "select coalesce(last_error, 'no error recorded') from pagefind_index_status where id = 1" >&2 || true
            exit 1
        fi
        # One request per cron period: asking again while a build is pending or
        # running changes nothing.
        if [ "$pending" != "t" ] && [ $((SECONDS - asked_at)) -ge 75 ]; then
            psql_demo "update pagefind_index_status set rebuild_requested = true where id = 1" >/dev/null || true
            asked_at=$SECONDS
            echo "    index has ${pages:-0} of ${live:-?} Live items; rebuild requested"
        fi
        sleep 5
    done
fi

if [ "$VERIFY" = "1" ]; then
    echo "==> checking the site"
    COMPOSE_FILE="$COMPOSE_FILE" "$ROOT/scripts/verify-demo.sh" "$BASE"
fi

cat <<EOF

Ritrovo is serving on $BASE

  $BASE/                        the front page: upcoming conferences, CFPs closing soon, topics
  $BASE/it/                     the same in Italian
  $BASE/conferences             upcoming conferences, filterable
  $BASE/speakers                speakers
  $BASE/cfps                    open calls for papers
  $BASE/it/conferenze           the same listing in Italian
  $BASE/search?q=rust           search
  $BASE/admin/content/ritrovo-importer/conferences   what the importer has landed
  $BASE/admin/config/ritrovo-importer               the importer's own state

  log in as ${DEMO_ADMIN_USER:-admin} / ${DEMO_ADMIN_PASSWORD:-ritrovo-demo-password}

  logs:  docker compose -f $COMPOSE_FILE logs -f trovato
  stop:  scripts/serve-demo.sh --down
EOF
