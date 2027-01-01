#!/usr/bin/env bash
#
# Check that the running demo is actually a populated Ritrovo site.
#
# WHY THIS IS NOT THE HEALTH CHECK
# /health answers 200 from a kernel with no plugins, no content and no config. So
# does a kernel that is redirecting every path to its own installer. Everything
# this demo is for lives past that point, so each check below asks for something
# that only exists when one specific part of the install worked, and prints what
# it saw rather than a bare pass.
#
# Usage: scripts/verify-demo.sh [base-url]        (default http://localhost:3000)
#
# Environment:
#   DEMO_ADMIN_USER / DEMO_ADMIN_PASSWORD   the account demo-bootstrap.sh created
#   COMPOSE_FILE                            for the counts read out of Postgres
#
# Exits non-zero on the first failed check, and says which.

set -uo pipefail

BASE="${1:-http://localhost:3000}"
DEMO_ADMIN_USER="${DEMO_ADMIN_USER:-admin}"
DEMO_ADMIN_PASSWORD="${DEMO_ADMIN_PASSWORD:-ritrovo-demo-password}"
COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.demo.yml}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
JAR="$(mktemp)"
trap 'rm -f "$JAR"' EXIT
# shellcheck source=scripts/json-string.sh
. "$ROOT/scripts/json-string.sh"

failures=0

# What this run writes carries this tag, and the cleanup deletes the rows it
# recorded the ids of, and nothing else: not a conference someone else gave the
# same title, not another run's comments, which a second run against the same
# demo would otherwise delete in the middle of its checks.
RUN_TAG="$(date +%s)-$$"
NO_UUID="00000000-0000-0000-0000-000000000000"
submitted_id=""
parent=""
reply_id=""

ok()   { printf '  ok    %s\n' "$*"; }
bad()  { printf '  FAIL  %s\n' "$*"; failures=$((failures + 1)); }
note() { printf '        %s\n' "$*"; }
head_() { printf '\n%s\n' "$*"; }

code() { curl -s -o /dev/null -w '%{http_code}' "$BASE$1"; }
code_as_admin() { curl -s -b "$JAR" -o /dev/null -w '%{http_code}' "$BASE$1"; }

# Numbers straight out of Postgres. Optional: the HTTP checks are the contract,
# these are the "how much of it is there" the report wants. Silent if the compose
# stack is not the one running.
sql() {
    (cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T postgres \
        psql -U trovato -d ritrovo -tAc "$1" 2>/dev/null | tr -d '[:space:]')
}

# The same, for values whose spaces matter. `sql` strips ALL whitespace, which is
# right for a count or a uuid and wrong for a title: it turned "Cloudconf Torino
# 2026" into "CloudconfTorino2026", which then matched nothing on the page.
sql_text() {
    (cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T postgres \
        psql -U trovato -d ritrovo -tAc "$1" 2>/dev/null | head -n 1 | sed 's/[[:space:]]*$//')
}

# The cache check's snapshot of the conference it changes (section "search and
# the cache, by stage"), put back and dropped if one is there.
restore_cache_snapshot() {
    [ "$(sql "select to_regclass('verify_demo_cache_snapshot') is not null")" = "t" ] || return 0
    sql "update item i set title = s.title, fields = s.fields, language = s.language, changed = s.changed from verify_demo_cache_snapshot s where i.id = s.id" >/dev/null
    sql "drop table verify_demo_cache_snapshot" >/dev/null
    (cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T trovato \
        ./trovato cache clear --kind items >/dev/null 2>&1) || true
}
# Milliseconds since the epoch: bash 3.2, which macOS ships, has no
# EPOCHREALTIME and BSD date has no %N.
now_ms() { perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'; }

head_ "kernel"
release="$(curl -s "$BASE/health" >/dev/null 2>&1 && echo up || echo down)"
if [ "$release" = "up" ]; then ok "/health answers"; else bad "/health does not answer at $BASE"; fi

head_ "plugins"
# `plugin list` reads the same plugin_status rows the kernel loads from, and it
# runs inside the container, so it sees the real search path — including whether
# the overlay won it. Only reachable through the compose stack, so a manual
# install gets a note here instead of six failures it cannot fix. With the stack
# running, a list that does not come is a failure of its own.
# It also names, under "Plugin routes not served", every plugin route the kernel
# skipped, and says "not checked" when it could not tell.
plugin_output="$(cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T trovato \
    ./trovato plugin list 2>&1)"
stack="$(cd "$ROOT" && docker compose -f "$COMPOSE_FILE" ps -q trovato 2>/dev/null)"
if [ -z "$stack" ]; then
    note "skipped: needs the $COMPOSE_FILE stack. Check by hand with"
    note "\`trovato plugin list | scripts/ritrovo-plugins.sh\`"
else
    while IFS=': ' read -r plugin state; do
        if [ "$state" = "enabled" ]; then
            ok "$plugin is enabled and loaded"
        else
            bad "$plugin is not enabled and loaded: $state"
        fi
    done < <(printf '%s\n' "$plugin_output" | "$ROOT/scripts/ritrovo-plugins.sh")
    skipped_routes="$(printf '%s\n' "$plugin_output" | grep -E '^ +ritrovo_.* skipped|^Plugin routes not checked')"
    if [ -z "$skipped_routes" ]; then
        ok "\`trovato plugin list\` shows no skipped route for a Ritrovo plugin"
    else
        bad "the kernel does not serve every Ritrovo route: $skipped_routes"
    fi
fi

head_ "front page"
# `/` used to answer 307 to /conferences, and this check asserted the redirect.
# A9 made the front page an item the kernel renders in place, through Ritrovo's
# page--front.html, so the check now asserts the opposite: 200, no Location. The
# tiles on it are checked under "the front page and its tiles", once the
# importer's cron has had a chance to fill them.
front="$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' "$BASE/")"
case "$front" in
    "200 ") ok "/ renders in place (200, no redirect)" ;;
    *) bad "/ answered '$front', expected 200 with no redirect" ;;
esac

head_ "content"
if [ "$(code /conferences)" = "200" ]; then
    cards="$(curl -s "$BASE/conferences" | grep -c 'card--conf')"
    ok "/conferences renders 200 with $cards conference cards on page one"
    [ "$cards" -gt 0 ] || bad "/conferences is empty; the import did not land"
else
    bad "/conferences answered $(code /conferences)"
fi
total="$(sql "select count(*) from item where type='conference'")"
upcoming="$(sql "select count(*) from item where type='conference' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD')")"
[ -n "$total" ] && note "conferences in the database: $total, of which $upcoming are upcoming"
queued="$(sql 'select count(*) from plugin_queue')"
if [ -n "$queued" ]; then
    if [ "$queued" = "0" ]; then ok "the import queue is empty"; else note "$queued job(s) still queued"; fi
fi

head_ "the importer's admin screens"
curl -s -c "$JAR" -o /dev/null -X POST "$BASE/user/login/json" \
    -H 'Content-Type: application/json' \
    -d "{\"username\":$(json_string "$DEMO_ADMIN_USER"),\"password\":$(json_string "$DEMO_ADMIN_PASSWORD")}"
for path in /admin/content/ritrovo-importer/conferences /admin/config/ritrovo-importer; do
    anon="$(code "$path")"
    admin="$(code_as_admin "$path")"
    if [ "$anon" = "401" ] && [ "$admin" = "200" ]; then
        ok "$path — anonymous $anon, administrator $admin"
    else
        bad "$path — anonymous $anon, administrator $admin (want 401 / 200)"
    fi
done

# What the kernel dropped at startup besides routes, a menu entry, a tool or an
# assistant scope, is on /admin/plugins, in a table that is there only when
# something was.
plugins_page="$(curl -s -b "$JAR" "$BASE/admin/plugins")"
dropped_rows="$(printf '%s\n' "$plugins_page" | sed -n '/id="plugin-dropped"/,/<\/table>/p' | grep 'ritrovo_')"
if [[ "$plugins_page" == *'id="plugin-ritrovo_access"'* ]] && [ -z "$dropped_rows" ]; then
    ok "/admin/plugins shows no dropped menu entry, tool or assistant scope for a Ritrovo plugin"
else
    bad "/admin/plugins shows dropped Ritrovo declarations, or not the plugins: ${dropped_rows:0:300}"
fi

# The kernel's search settings and search analytics screens (Trovato 0d81def and
# 6813241; STATUS 30.3 and 30.7, "kernel has it, Ritrovo does not use it"). A
# kernel page refuses an anonymous visitor with a 401, which a browser is shown
# as the access-denied page with the login form on it; it was a 303 to the bare
# login form until Trovato d88536f (B156).
for path in /admin/config/search /admin/reports/search; do
    anon="$(code "$path")"
    admin="$(code_as_admin "$path")"
    if [ "$anon" = "401" ] && [ "$admin" = "200" ]; then
        ok "$path — anonymous $anon, administrator $admin"
    else
        bad "$path — anonymous $anon, administrator $admin (want 401 / 200)"
    fi
done

head_ "search"
# Since Trovato 5a2bcd0f (B284b) /search runs one engine per request: an
# anonymous visitor gets the Pagefind page and the server runs no query, and
# engine=server, where the page's noscript refresh sends a browser without
# JavaScript, is the server's results. The server check asks for those.
results="$(curl -s "$BASE/search?q=rust&engine=server" | grep -o '[0-9]\+ results\? for' | head -n 1)"
if [ -n "$results" ]; then
    ok "/search?q=rust&engine=server returns $results \"rust\" in the server-rendered HTML"
else
    bad "/search?q=rust&engine=server returned no result count"
fi
anon_search="$(curl -s "$BASE/search?q=rust")"
if [[ "$anon_search" == *'id="scolta-search"'* ]] && [[ "$anon_search" != *'id="search-fallback"'* ]]; then
    ok "/search?q=rust is the Pagefind page for a visitor"
else
    bad "/search?q=rust is not the Pagefind page for a visitor"
fi
# What a visitor sees is the Pagefind index, so the check that matches the
# browser is whether the script the page asks for is actually there.
pagefind_js="$(code /static/pagefind/pagefind.js)"
if [ "$pagefind_js" = "200" ]; then
    ok "/static/pagefind/pagefind.js answers 200 — the search page has an index to load"
else
    bad "/static/pagefind/pagefind.js answered $pagefind_js — /search is blank in a browser"
fi
# ...and whether the index has the site's content in it rather than being an empty
# shell. Pagefind writes gzipped JSON fragments into the first STATIC_DIR entry,
# which is the writable volume; gzip reads the concatenation of them as one stream.
# INDEX_MARKER is a conference the Italian seed guarantees on any bootstrapped
# demo, so its absence means the index is stale or empty, not that data varies.
INDEX_MARKER="${INDEX_MARKER:-Codemotion Roma 2026}"
# The marker is counted INSIDE the container, so only a number crosses back: the
# fragments for 5,656 conferences are megabytes, and none of it is interesting
# here. It travels as an environment variable rather than interpolated into the
# shell string, so a marker with a quote in it cannot rewrite the command.
# No output at all means the compose stack is not the one running, which is a
# skip; "0" means the stack answered and the index does not have the conference.
indexed="$( (cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T \
    -e MARKER="$INDEX_MARKER" trovato sh -c \
    'cat /var/lib/ritrovo/index/pagefind/fragment/*.pf_fragment 2>/dev/null | gzip -dc 2>/dev/null | grep -c "$MARKER"') 2>/dev/null )"
if [ -z "$indexed" ]; then
    note "skipped the index content check: needs the $COMPOSE_FILE stack"
elif [ "$indexed" -gt 0 ]; then
    ok "the Pagefind index contains \"$INDEX_MARKER\""
else
    bad "the Pagefind index does not contain \"$INDEX_MARKER\" — it is empty or stale"
fi

# The index covers what is on Live, all of it: Pagefind's entry file counts the
# pages it holds, and one page is one item. serve-demo.sh waits for this before
# it reports ready, so a short index here means it was rebuilt since, wrongly.
live_items="$(sql "select count(*) from item where status = 1 and kind = 0 and stage_id = '0193a5a0-0000-7000-8000-000000000001'")"
index_pages="$(curl -s "$BASE/static/pagefind/pagefind-entry.json" \
    | grep -o '"page_count":[0-9]*' | cut -d: -f2 | awk '{ n += $1 } END { print n + 0 }')"
if [ -z "$live_items" ]; then
    note "skipped the index size check: needs the $COMPOSE_FILE stack"
elif [ "$index_pages" = "$live_items" ]; then
    ok "the Pagefind index holds $index_pages pages, one per Live item"
else
    bad "the Pagefind index holds ${index_pages:-no} pages for $live_items Live items"
fi

# What a visitor's browser gets back. The page hands the query to Pagefind, so
# the question is what Pagefind answers, asked through the same pagefind.js the
# page loads (scripts/pagefind-query.mjs).
#
# A conference by its title and a speaker by name, both seeded so the answer is
# fixed. Needs Node; without it the checks above are all there is.
SPEAKER_MARKER="${SPEAKER_MARKER:-Bruno Sala}"
if command -v node >/dev/null 2>&1; then
    for want in "$INDEX_MARKER" "$SPEAKER_MARKER"; do
        hits="$(node "$ROOT/scripts/pagefind-query.mjs" "$BASE" "$want" 2>&1)"
        hit="$(printf '%s\n' "$hits" | awk -F '\t' -v t="$want" '$1 == t { print; exit }')"
        if [ -n "$hit" ]; then
            ok "a Pagefind search for \"$want\" returns it ($(printf '%s' "$hits" | grep -c .) hit(s))"
        else
            bad "a Pagefind search for \"$want\" does not return it: $(printf '%s' "$hits" | head -c 160)"
            continue
        fi
        # Where the result links. The kernel picks one alias per item whatever
        # its language and drops the prefix, so a seeded conference with an
        # Italian alias can link to /conferenze/... with no /it/ in front, which
        # is 404 (G-PAGEFIND-RESULT-URL-IGNORES-ALIAS-LANGUAGE). Reported, not
        # failed: nothing in Ritrovo decides which alias the kernel picks.
        href="$(printf '%s' "$hit" | cut -f2)"
        href_code="$(code "$href")"
        if [ "$href_code" = "200" ]; then
            ok "  and links to $href, which is $href_code"
        else
            note "its result links to $href, which is $href_code (kernel: G-PAGEFIND-RESULT-URL-IGNORES-ALIAS-LANGUAGE)"
        fi
    done
else
    note "skipped the Pagefind queries: needs node to load pagefind.js"
fi
# The brief's weights, read back out of the tsvector the server ranks by: title
# A, description B, city and topics C. The topics are the denormalized labels
# ritrovo_importer writes (field_topic_names), because the tag uuids in
# field_topics are not words (G-SEARCH-CANNOT-INDEX-CATEGORY-LABELS). Codemotion
# Roma 2026 is seeded in Roma under Web Platform, so all three are fixed.
weighted="$(sql "select search_vector @@ to_tsquery('english', 'codemotion:A & roma:C & platform:C') from item where type = 'conference' and title = '$INDEX_MARKER'")"
if [ -z "$weighted" ]; then
    note "skipped the weight check: needs the $COMPOSE_FILE stack"
elif [ "$weighted" = "t" ]; then
    ok "\"$INDEX_MARKER\" is indexed with its title at A and its city and topic at C"
else
    bad "\"$INDEX_MARKER\" is not indexed with title A, city C and topic C"
fi
# The server's own search, the no-JavaScript half, finds the speaker too: the
# brief's search is across conferences and speakers.
server_speaker="$(curl -s -G "$BASE/search" --data-urlencode "q=$SPEAKER_MARKER" --data-urlencode "engine=server")"
if [[ "$server_speaker" == *">$SPEAKER_MARKER</a>"* ]]; then
    ok "/search?q=$SPEAKER_MARKER finds the speaker in the server-rendered results"
else
    bad "/search?q=$SPEAKER_MARKER does not find the speaker server-side"
fi

head_ "conference detail page"
# The seeded conference, so the name, dates and city are fixed rather than whatever
# confs.tech happened to return today.
conf_id="$(sql "select id from item where type='conference' and title='$INDEX_MARKER' limit 1")"
if [ -z "$conf_id" ]; then
    note "skipped: needs the $COMPOSE_FILE stack to find \"$INDEX_MARKER\""
else
    conf_page="$(curl -s "$BASE/item/$conf_id")"
    # The kernel renders every scalar field a second time as `label: value` inside
    # `children`, wrapped in this class. A template that renders its fields in
    # their own places must not also print that.
    if [[ "$conf_page" == *'field__label'* ]]; then
        bad "the conference page dumps its fields raw (found class=\"field__label\")"
    else
        ok "the conference page prints no raw field dump"
    fi
    for want in "$INDEX_MARKER" "2026-03-25" "Roma"; do
        if [[ "$conf_page" == *"$want"* ]]; then
            ok "the conference page shows \"$want\""
        else
            bad "the conference page does not show \"$want\""
        fi
    done
fi

# Topic pills, from the field: the kernel resolves field_topics, a
# CategoryReference since A12a (STATUS 29.1), into referenced_tags, and each
# pill links to its listing. Tera writes the link's slashes as &#x2F;. The
# marker is seeded under Web Platform.
if [ -n "$conf_id" ]; then
    pill_href="$(printf '%s' "$conf_page" | tr '\n' ' ' | grep -o 'class="topic-pill" href="[^"]*"' | head -n 1 | sed 's/.*href="//; s/"$//; s/&#x2F;/\//g')"
    if [ -z "$pill_href" ]; then
        bad "the conference page renders no topic pills"
    elif [ "$(code "$pill_href")" = "200" ]; then
        ok "the conference page renders topic pills; the first, $pill_href, is 200"
    else
        bad "the conference page's topic pill $pill_href answered $(code "$pill_href")"
    fi
fi
# The CFP badge, on a Live conference whose call for papers is still open. Drawn
# by the template from the same rule as ritrovo_cfp's, because the plugin's own
# badge arrives in the `children` string the template cannot render
# (G-RENDER-CHILDREN-MIXES-FIELD-DUMP-AND-PLUGIN-OUTPUT).
open_cfp_id="$(sql "select id from item where type='conference' and status = 1 \
    and stage_id = '0193a5a0-0000-7000-8000-000000000001' \
    and fields->>'field_cfp_end_date' >= to_char(now() at time zone 'utc', 'YYYY-MM-DD') \
    order by fields->>'field_cfp_end_date' limit 1")"
if [ -z "$open_cfp_id" ]; then
    note "skipped the CFP badge check: no Live conference has an open call for papers today"
else
    badge="$(curl -s "$BASE/item/$open_cfp_id" | grep -o '<span class="cfp-badge [^<]*' | head -n 1 | sed 's/<span class="//; s/">/: /')"
    if [ -n "$badge" ]; then
        ok "a Live conference with an open CFP shows its badge ($badge)"
    else
        bad "Live conference $open_cfp_id has an open CFP and shows no badge"
    fi
fi

head_ "the content model"
# A seeded conference: its editorial fields come from demo/config, so what it
# shows is fixed rather than whatever confs.tech returned today.
seeded_id="$(sql "select id from item where type='conference' and fields ? 'field_speakers' order by title limit 1")"
seeded_title="$(sql_text "select title from item where id='$seeded_id'")"
if [ -z "$seeded_id" ]; then
    note "skipped: needs the $COMPOSE_FILE stack to find a seeded conference"
else
    seeded_page="$(curl -s "$BASE/item/$seeded_id")"
    if [[ "$seeded_page" == *'conf-detail__speakers'* ]]; then
        ok "the seeded conference \"$seeded_title\" lists its speakers"
    else
        bad "the seeded conference \"$seeded_title\" shows no speakers"
    fi
    # Follow the first speaker it names back to their own page, which must list
    # this conference: the same one field, read forwards there and backwards here.
    speaker_id="$(printf '%s' "$seeded_page" | tr '\n' ' ' \
        | grep -o 'conf-detail__speaker-list.*' \
        | grep -o '/item/[0-9a-f-]\{36\}' | head -n 1 | cut -d/ -f3)"
    if [ -z "$speaker_id" ]; then
        bad "the seeded conference names no speaker to follow"
    else
        speaker_page="$(curl -s "$BASE/item/$speaker_id")"
        if [[ "$speaker_page" == *"$seeded_title"* ]]; then
            ok "that speaker's page lists \"$seeded_title\" back"
        else
            bad "that speaker's page does not list \"$seeded_title\""
        fi
        if [[ "$speaker_page" == *'field__label'* ]]; then
            bad "the speaker page dumps its fields raw"
        else
            ok "the speaker page prints no raw field dump"
        fi
    fi
fi
speakers_total="$(sql "select count(*) from item where type='speaker'")"
[ -n "$speakers_total" ] && note "speakers in the database: $speakers_total"
topic_terms="$(sql "select count(*) from category_tag_rows where category_id='topics'")"
[ -n "$topic_terms" ] && note "topic terms: $topic_terms"
# The tree is three levels deep and one term hangs off two parents.
depth3="$(sql "select count(*) from category_tag_hierarchy h join category_tag_hierarchy g on g.tag_id = h.parent_id")"
[ -n "$depth3" ] && [ "$depth3" != "0" ] && ok "the topic tree is three levels deep ($depth3 grandchild link(s))"
crosslisted="$(sql "select count(*) from (select tag_id from category_tag_hierarchy group by tag_id having count(*) > 1) t")"
if [ -n "$crosslisted" ]; then
    if [ "$crosslisted" -gt 0 ]; then ok "$crosslisted term(s) are cross-listed under two parents"; else bad "no term is cross-listed; Kotlin should be"; fi
fi
untagged_language="$(sql "select count(*) from item where type='conference' and not (fields ? 'field_language')")"
if [ -n "$untagged_language" ]; then
    if [ "$untagged_language" = "0" ]; then
        ok "every conference carries a language"
    else
        bad "$untagged_language conference(s) have no language, so the language filter hides them"
    fi
fi

head_ "the listings the model feeds"
for path in /conferences /speakers /cfps /topics /conferences/this-month /cfps/closing-soon; do
    status="$(code "$path")"
    if [ "$status" = "200" ]; then ok "$path renders $status"; else bad "$path answered $status"; fi
done
# The location pages had no template of their own and fell back to the kernel's
# generic table, which prints every column of every row including search_vector.
#
# The country is taken from what the listing can show: upcoming AND Live, because
# the gather behind /location/{country} is stage-aware and a visitor sees Live
# only. It used to be the busiest upcoming country on ANY stage, which named
# Germany in November 2026 while every German conference sat on Incoming, and so
# asked a correct page for cards it was right not to show. The demo seed puts
# conferences on Live, so a Live upcoming conference with a country is something
# the bootstrap guarantees, and its absence is a failure, not a skip.
# Space-free countries only: the value goes into a URL path unencoded.
LIVE_STAGE="0193a5a0-0000-7000-8000-000000000001"
live_upcoming="$(sql "select count(*) from item where type='conference' \
    and stage_id = '$LIVE_STAGE' \
    and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD')")"
country="$(sql "select fields->>'field_country' from item where type='conference' \
    and stage_id = '$LIVE_STAGE' \
    and fields->>'field_country' ~ '^[A-Za-z.-]+$' \
    and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') \
    group by 1 order by count(*) desc, 1 limit 1")"
if [ -z "$live_upcoming" ]; then
    :   # Postgres is not reachable through compose; the counts are optional.
elif [ "$live_upcoming" = "0" ] || [ -z "$country" ]; then
    bad "no upcoming Live conference has a country ($live_upcoming upcoming on Live), so the demo seed did not run"
else
    ok "$live_upcoming upcoming conference(s) on Live; checking /location/$country"
    location_page="$(curl -s "$BASE/location/$country")"
    if [[ "$location_page" == *'search_vector'* ]]; then
        bad "/location/$country dumps raw item columns"
    else
        ok "/location/$country renders without a raw column dump"
    fi
    if [[ "$location_page" == *'card--conf'* ]]; then
        ok "/location/$country renders conference cards"
    else
        bad "/location/$country renders no conference cards"
    fi
fi

head_ "navigation"
# Every link in the main and footer menus, followed as rendered. A link in the
# site chrome that 404s is the one defect a visitor meets before any content
# loads, and "Call for Papers", "About" and "Contact" all did. Read off the page
# rather than out of demo/config, so a link that renders and a link that is
# configured cannot disagree without this noticing; each menu must render at
# least the links the config names for it.
nav_page="$(curl -s "$BASE/conferences")"
menu_links() {
    # $1 is the nav's class. Prints "href<TAB>label" per link.
    printf '%s\n' "$nav_page" | tr '\n' ' ' \
        | grep -o "<nav class=\"$1\"[^>]*>.*" | sed 's#</nav>.*##' \
        | grep -o '<a href="[^"]*"[^>]*>[^<]*</a>' \
        | sed 's/<a href="\([^"]*\)"[^>]*>\([^<]*\)<\/a>/\1	\2/; s/&#x2F;/\//g'
}
# `user` is the account menu Ritrovo's page.html writes (Login and Register for a
# visitor), because a config menu link cannot say it is for visitors only;
# demo/config names none of its links.
for menu in main:site-nav user:user-nav footer:footer-nav; do
    menu_name="${menu%%:*}"
    nav_class="${menu#*:}"
    links="$(menu_links "$nav_class")"
    configured="$(grep -l "^menu_name: $menu_name\$" "$ROOT"/demo/config/menu_link.*.yml 2>/dev/null | wc -l | tr -d ' ')"
    rendered="$(printf '%s\n' "$links" | grep -c '^/' || true)"
    if [ "$rendered" -lt "$configured" ]; then
        bad "the $menu_name menu renders $rendered link(s); demo/config names $configured"
    fi
    if [ -z "$links" ]; then
        bad "no $menu_name-menu links rendered on /conferences"
        continue
    fi
    while IFS=$'\t' read -r href label; do
        [ -n "$href" ] || continue
        status="$(code "$href")"
        if [ "$status" = "200" ]; then
            ok "$menu_name menu \"$label\" -> $href is $status"
        else
            bad "$menu_name menu \"$label\" -> $href is $status"
        fi
    done <<< "$links"
done
# The static pages carry their own content, not an empty page shell.
for page in "/about:confs.tech" "/data-sources:confs.tech" "/privacy:cookie" "/contact:issues" "/api-docs:/api/v1/conferences"; do
    page_path="${page%%:*}"
    page_want="${page#*:}"
    page_body="$(curl -s "$BASE$page_path")"
    if [[ "$page_body" == *"$page_want"* ]] && [[ "$page_body" == *'item--page'* ]]; then
        ok "$page_path renders its page, mentioning \"$page_want\""
    else
        bad "$page_path does not render its page content (looked for \"$page_want\")"
    fi
done

head_ "the front page and its tiles"
# front_upcoming is a kernel gather_query tile, rendered per request in the
# page's language. The sidebar tiles are gather_query tiles too, whose rows are the
# bodies ritrovo_importer's cron renders (plugins/ritrovo_importer/src/tiles.rs).
# Each is held to the same query run here against Postgres: right rows, right
# count.
LIVE_STAGE="0193a5a0-0000-7000-8000-000000000001"
WELCOME="7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e06"
front_page="$(curl -s "$BASE/" | tr '\n' ' ')"
front_admin="$(curl -s -b "$JAR" "$BASE/" | tr '\n' ' ')"
# One tile's HTML: from its id to the next tile's.
tile_html() {
    printf '%s' "$2" | sed -n "s/.*id=\"tile-$1\"\(.*\)/\1/p" | sed 's/id="tile-.*//'
}
count_in() { printf '%s' "$2" | grep -o "$1" | wc -l | tr -d ' '; }

welcome_title="$(sql_text "select title from item where id='$WELCOME'")"
if [ -n "$welcome_title" ] && [[ "$front_page" == *"$welcome_title"* ]] && [[ "$front_page" == *'front__intro'* ]]; then
    ok "/ renders page--front.html with the welcome page \"$welcome_title\""
else
    bad "/ does not render the welcome page through page--front.html"
fi
italian_front="$(curl -s "$BASE/it/" | tr '\n' ' ')"
welcome_it="$(sql_text "select title from item_translation where item_id='$WELCOME' and language='it'")"
if [ -n "$welcome_it" ] && [[ "$italian_front" == *"$welcome_it"* ]] && [[ "$italian_front" == *'lang="it"'* ]] && [[ "$italian_front" == *'tile--front_upcoming'* ]]; then
    ok "/it/ renders the Italian welcome \"$welcome_it\" with the tiles"
else
    bad "/it/ does not render the Italian front page with its tiles"
fi

upcoming_ids="$(sql "select string_agg(id::text, ',' order by fields->>'field_start_date', title) from (select id, title, fields from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and fields->>'field_start_date' >= to_char(current_date,'YYYY-MM-DD') order by fields->>'field_start_date', title limit 6) s")"
upcoming_tile="$(tile_html front_upcoming "$front_page")"
upcoming_tile_it="$(tile_html front_upcoming "$italian_front")"
# The first card's link: the kernel's address for the item, which is the alias
# it prefers for the page's language (one in that language first, then the
# newest), else /item/{id}, and on /it/ that address with the /it prefix, so an
# Italian visitor lands on the Italian page of the same conference
# (crates/kernel/src/models/url_alias.rs, canonical_aliases_for_stages and
# canonical_urls_for_ids).
# The template writes each `/` in an attribute as `&#x2F;` (Tera's escaping),
# which a browser reads as `/`; so does this.
first_card_href() { printf '%s' "$1" | grep -o 'class="front-card__title"><a href="[^"]*"' | head -n 1 | sed -e 's/.*href="\([^"]*\)"/\1/' -e 's|&#x2F;|/|g'; }
if [ -n "$upcoming_ids" ]; then
    want="$(printf '%s' "$upcoming_ids" | tr ',' '\n' | grep -c .)"
    have="$(count_in 'class="front-card"' "$upcoming_tile")"
    have_it="$(count_in 'class="front-card"' "$upcoming_tile_it")"
    first="${upcoming_ids%%,*}"
    card_url() { sql "select coalesce((select alias from url_alias where source='/item/$first' and stage_id='$LIVE_STAGE' order by (language='$1') desc, created desc, id desc limit 1), '/item/$first')"; }
    first_url="$(card_url en)"
    first_url_it="/it$(card_url it)"
    href="$(first_card_href "$upcoming_tile")"
    href_it="$(first_card_href "$upcoming_tile_it")"
    if [ "$have" = "$want" ] && [ "$href" = "$first_url" ]; then
        ok "front page: upcoming conferences shows the next $have, starting with $first_url"
    else
        bad "front page: upcoming conferences shows $have card(s) starting with ${href:-nothing}, want $want starting with $first_url"
    fi
    if [ "$have_it" = "$want" ] && [ "$href_it" = "$first_url_it" ] && [ "$(code "$href_it")" = "200" ]; then
        ok "/it/: the upcoming conference cards link the Italian page, first $href_it"
    else
        bad "/it/: the first upcoming conference card links ${href_it:-nothing} ($have_it card(s)), want $want starting with $first_url_it"
    fi
else
    note "skipped the upcoming-conferences comparison: no database access"
fi

check_list_tile() {
    # $1 tile, $2 limit, $3 the WHERE clause that defines it
    want="$(sql "select least(count(*), $2) from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and $3")"
    first="$(sql "select id from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and $3 order by $4, title limit 1")"
    body="$(tile_html "$1" "$front_page")"
    have="$(count_in 'class="tile-list__item"' "$body")"
    if [ -z "$want" ]; then
        note "skipped the $1 comparison: no database access"
    elif [ "$have" = "$want" ] && { [ "$want" = "0" ] || [[ "$body" == *"/item/$first\""* ]]; }; then
        ok "front page: $1 lists $have conference(s), as Postgres does${first:+, first /item/$first}"
    else
        bad "front page: $1 lists $have, Postgres says $want${first:+ starting with /item/$first}"
    fi
}
check_list_tile cfps_closing_soon 5 "fields->>'field_cfp_end_date' ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}\$' and fields->>'field_cfp_end_date' between to_char(current_date,'YYYY-MM-DD') and to_char(current_date + 14,'YYYY-MM-DD') and coalesce(fields->>'field_cfp_url','') <> ''" "fields->>'field_cfp_end_date'"
check_list_tile conferences_this_month 5 "fields->>'field_start_date' >= to_char(date_trunc('month', current_date),'YYYY-MM-DD') and fields->>'field_start_date' < to_char(date_trunc('month', current_date) + interval '1 month','YYYY-MM-DD')" "fields->>'field_start_date'"

cloud="$(tile_html topic_cloud "$front_page")"
cloud_want="$(sql "select count(distinct t.value) from item i cross join lateral jsonb_array_elements_text(case when jsonb_typeof(i.fields->'field_topics')='array' then i.fields->'field_topics' else '[]'::jsonb end) t(value) join category_tag_rows c on c.id::text=t.value and c.category_id='topics' where i.type='conference' and i.status=1 and i.stage_id='$LIVE_STAGE' and i.fields->>'field_start_date' >= to_char(current_date,'YYYY-MM-DD')")"
cloud_top="$(sql_text "select c.slug || ' ' || count(distinct i.id) from item i cross join lateral jsonb_array_elements_text(case when jsonb_typeof(i.fields->'field_topics')='array' then i.fields->'field_topics' else '[]'::jsonb end) t(value) join category_tag_rows c on c.id::text=t.value and c.category_id='topics' where i.type='conference' and i.status=1 and i.stage_id='$LIVE_STAGE' and i.fields->>'field_start_date' >= to_char(current_date,'YYYY-MM-DD') group by c.slug order by count(distinct i.id) desc, c.slug limit 1")"
cloud_have="$(count_in 'class="topic-cloud__term' "$cloud")"
top_slug="${cloud_top% *}"
top_n="${cloud_top##* }"
if [ -z "$cloud_want" ]; then
    note "skipped the topic cloud comparison: no database access"
elif [ "$cloud_have" = "$cloud_want" ] && [ "$cloud_want" -gt 0 ] \
    && grep -q "href=\"/topics/$top_slug\"[^>]*>[^<]*<span class=\"topic-cloud__count\">$top_n</span>" <<<"$cloud"; then
    ok "front page: the topic cloud has $cloud_have topics with counts; the busiest, $top_slug, shows $top_n"
else
    bad "front page: the topic cloud has $cloud_have topics, Postgres $cloud_want (busiest $top_slug at $top_n)"
fi

comments_want="$(sql "select least(count(*), 5) from comment c join item i on i.id=c.item_id where c.status=1 and not c.tombstone and i.status=1 and i.stage_id='$LIVE_STAGE' and not exists (select 1 from item me join item above on above.host_id=me.host_id and above.kind=1 and above.status<>1 and starts_with(me.thread, above.thread || '.') where me.id=c.id)")"
comments_have="$(count_in 'class="tile-list__item"' "$(tile_html recent_comments "$front_page")")"
if [ -z "$comments_want" ]; then
    note "skipped the recent comments comparison: no database access"
elif [ "$comments_have" = "$comments_want" ]; then
    ok "front page: recent comments lists $comments_have, as Postgres does"
else
    bad "front page: recent comments lists $comments_have, Postgres says $comments_want"
fi

# The role-limited tile: My Subscriptions is for signed-in members only.
if [[ "$front_page" != *'tile--my_subscriptions'* ]] && [[ "$front_admin" == *'tile--my_subscriptions'* ]]; then
    ok "the My Subscriptions tile shows to a signed-in member and not to a visitor"
else
    bad "the My Subscriptions tile's role rule does not hold (visitor or member sees the wrong thing)"
fi

# The admin bar: the importer's two screens arrive through tap_menu as root
# entries and are shown to whoever may open them, and to nobody else.
admin_nav="$(printf '%s' "$front_admin" | grep -o '<nav class="container admin-nav"[^>]*>.*' | sed 's#</nav>.*##; s/&#x2F;/\//g')"
if [[ "$admin_nav" == *'href="/admin/content/ritrovo-importer/conferences"'* ]] && [[ "$admin_nav" == *'href="/admin/config/ritrovo-importer"'* ]] \
    && [[ "$admin_nav" != *':id'* ]] && [[ "$front_page" != *'admin-nav'* ]]; then
    ok "the admin menu carries the importer's tap_menu entries for an administrator, and is absent for a visitor"
else
    bad "the admin menu does not carry the importer's tap_menu entries, or shows to a visitor"
fi
user_nav_admin="$(printf '%s' "$front_admin" | grep -o '<nav class="user-nav"[^>]*>.*' | sed 's#</nav>.*##; s/&#x2F;/\//g')"
if [[ "$user_nav_admin" == *'href="/profile"'* ]] && [[ "$user_nav_admin" == *'/user/logout'* ]] \
    && [[ "$user_nav_admin" == *'href="/conferences/submit"'* ]]; then
    ok "the account menu offers Submit a Conference (ritrovo_forms' tap_menu), Your profile and Logout to a member"
else
    bad "the account menu is wrong for a signed-in member"
fi

# Every link the two signed-in menus render answers 200 to the member they are
# rendered for.
for nav in "$admin_nav" "$user_nav_admin"; do
    while IFS= read -r href; do
        [ -n "$href" ] || continue
        status="$(code_as_admin "$href")"
        if [ "$status" = "200" ]; then ok "signed-in menu link $href is $status"; else bad "signed-in menu link $href is $status"; fi
    done < <(printf '%s' "$nav" | grep -o '<a href="[^"]*"' | sed 's/<a href="\(.*\)"/\1/')
done

# Landmarks and labels: the kernel ships no accessibility check to run
# (G-NO-ACCESSIBILITY-CHECK), so the structure the theme promises is asserted.
landmarks_ok=1
for want in 'class="skip-link"' '<header class="header">' '<main id="main-content"' '<footer class="footer">' \
    'aria-label="Main"' 'aria-label="Account"' 'aria-label="Footer"' '/static/css/ritrovo.css'; do
    [[ "$front_page" == *"$want"* ]] || { landmarks_ok=0; bad "front page is missing $want"; }
done
[ "$landmarks_ok" = "1" ] && ok "front page keeps the skip link, header, main and footer landmarks and labels its navs"
css="$(curl -s "$BASE/static/css/ritrovo.css")"
css_ok=1
for want in 'prefers-color-scheme: dark' '.cfp-badge--urgent' '.cfp-badge--open' '.lang-badge' '--rt-accent' '@media (max-width: 600px)'; do
    [[ "$css" == *"$want"* ]] || { css_ok=0; bad "ritrovo.css has no $want"; }
done
[ "$css_ok" = "1" ] && ok "ritrovo.css is served with tokens, dark mode, badge styles and a phone layout"

# The breadcrumb from the topic tree, three levels: on a topic page and on a
# conference filed under a third-level topic.
trail_links() {
    printf '%s' "$1" | grep -o '<nav class="breadcrumb breadcrumb--topics".*' | sed 's#</nav>.*##' \
        | grep -o 'href="/topics/[^"]*"' | sed 's/href="\/topics\/\(.*\)"/\1/' | tr '\n' ' '
}
kotlin_trail="$(trail_links "$(curl -s "$BASE/topics/kotlin" | tr '\n' ' ')")"
if [ "$kotlin_trail" = "languages jvm kotlin " ]; then
    ok "/topics/kotlin has the three-level breadcrumb Languages > JVM > Kotlin"
else
    bad "/topics/kotlin breadcrumb is '$kotlin_trail', want 'languages jvm kotlin'"
fi
if grep -q '<nav class="breadcrumb" ' <<<"$(curl -s "$BASE/topics/kotlin")"; then
    bad "/topics/kotlin also renders the kernel's breadcrumb"
fi
deep_conf="$(sql "select i.id from item i join category_tag_hierarchy h1 on h1.tag_id::text = i.fields->'field_topics'->>0 join category_tag_hierarchy h2 on h2.tag_id = h1.parent_id where h2.parent_id is not null and i.type='conference' and i.status=1 and i.stage_id='$LIVE_STAGE' order by i.title limit 1")"
if [ -n "$deep_conf" ]; then
    conf_trail="$(trail_links "$(curl -s "$BASE/item/$deep_conf" | tr '\n' ' ')")"
    if [ "$(printf '%s' "$conf_trail" | wc -w | tr -d ' ')" = "3" ]; then
        ok "/item/$deep_conf has a three-level topic breadcrumb: $conf_trail"
    else
        bad "/item/$deep_conf topic breadcrumb is '$conf_trail', want three levels"
    fi
else
    note "skipped the conference breadcrumb: no database access, or no conference under a third-level topic"
fi

head_ "Italian"
for path in /it/conferenze /it/relatori /it/argomenti; do
    if [ "$(code "$path")" = "200" ]; then ok "$path renders 200"; else bad "$path answered $(code "$path")"; fi
done
# Match on the captured page, never `curl | grep -q`. With pipefail set, grep -q
# exits at the first match, near the top of the page, curl takes a SIGPIPE writing
# the rest, and the pipeline reports failure for a page that passed. It did, on
# roughly one run in eight.
italian_page="$(curl -s "$BASE/it/conferenze")"
if [[ "$italian_page" == *'lang="it"'* ]]; then
    ok '/it/conferenze renders with lang="it"'
else
    bad '/it/conferenze did not render in Italian'
fi
italian="$(sql "select count(*) from item where type='conference' and fields->>'field_language'='it'")"
[ -n "$italian" ] && note "conferences held in Italian: $italian"

head_ "the editorial workflow"

# The brief's pipeline, checked as a visitor and as each of the three editorial
# users. The queue is the kernel's content list, filtered to conferences changed
# in one stage, with its bulk action "Move selected to stage"; the workflow in
# demo/config/variable.workflow.editorial.yml says who may make which move.
INCOMING_STAGE="0193a5a0-0000-7000-8000-000000000002"
CURATED_STAGE="0193a5a0-0000-7000-8000-000000000003"
EDITORIAL_PATH="/admin/content?type=conference&changed_in=$INCOMING_STAGE"

# One jar per user, because a session is what carries the role.
editor_jar="$(mktemp)"
publisher_jar="$(mktemp)"
viewer_jar="$(mktemp)"
# A cache check that stops part way (an interrupt, a failed command) leaves the
# conference it changed in its snapshot table; put it back on the way out.
trap 'restore_cache_snapshot; rm -f "$JAR" "$editor_jar" "$publisher_jar" "$viewer_jar"' EXIT

# Log in, retrying past the rate limiter: the kernel admits a few logins a
# minute from one address, and this script makes several. Retrying is what makes
# these checks about the editorial workflow rather than about the rate limiter.
login_as() {
    jar="$1"
    username="$2"
    password="$3"
    attempt=0
    while [ "$attempt" -lt 10 ]; do
        if curl -s -c "$jar" -X POST "$BASE/user/login/json" \
            -H 'Content-Type: application/json' \
            -d "{\"username\":\"$username\",\"password\":\"$password\"}" \
            | grep -q '"success":true'; then
            return 0
        fi
        attempt=$((attempt + 1))
        sleep 10
    done
    return 1
}

code_with() { curl -s -b "$1" -o /dev/null -w '%{http_code}' "$BASE$2"; }

for account in \
    "editor_alice:ritrovo-editor-demo:$editor_jar" \
    "publisher_bob:ritrovo-publisher-demo:$publisher_jar" \
    "viewer_carol:ritrovo-viewer-demo:$viewer_jar"; do
    name="${account%%:*}"
    rest="${account#*:}"
    password="${rest%%:*}"
    jar="${rest#*:}"
    if login_as "$jar" "$name" "$password"; then
        ok "$name can log in"
    else
        bad "$name could not log in (the account, or its password, is wrong)"
    fi
done

# 36.7: ritrovo_forms' member profile is at /profile, off /user, which is the
# kernel's (its /user/{id} answers /user/bio first at the pin,
# G-KERNEL-USER-ROUTE-SHADOWS-PLUGIN-ROUTES, and Trovato 97e1962d skips every
# plugin route under /user). viewer_carol, a member, finds "Your profile" in her
# account menu and is served the form there; a visitor is refused 401 by the
# kernel's permission check before the plugin runs, and gets no form.
carol_profile_nav="$(curl -s -b "$viewer_jar" "$BASE/conferences" | tr '\n' ' ' | grep -o '<nav class="user-nav"[^>]*>.*' | sed 's#</nav>.*##; s/&#x2F;/\//g')"
carol_profile="$(curl -s -b "$viewer_jar" -w '\n%{http_code}' "$BASE/profile")"
anon_profile="$(curl -s -w '\n%{http_code}' "$BASE/profile")"
if [[ "$carol_profile_nav" == *'<a href="/profile"'*'>Your profile</a>'* ]] \
    && [ "${carol_profile##*$'\n'}" = "200" ] && [[ "$carol_profile" == *'name="bio"'* ]] \
    && [ "${anon_profile##*$'\n'}" = "401" ] && [[ "$anon_profile" != *'name="bio"'* ]]; then
    ok "viewer_carol's account menu links Your profile -> /profile and it serves her the bio form (200); a visitor gets 401 and no form"
else
    bad "/profile: viewer_carol's menu link $( [[ "$carol_profile_nav" == *'href="/profile"'* ]] && echo present || echo missing ), member ${carol_profile##*$'\n'}, visitor ${anon_profile##*$'\n'} (want present, 200 with the form, 401)"
fi

# D18: a plugin menu entry with a parent. ritrovo_notify's "Your subscriptions"
# is registered under /user with a {uid} path; the kernel hands a page every
# entry under a parent as menus_by_parent, filtered to the viewer and with {uid}
# made the viewer's own id (Trovato 0c0f5a2), and Ritrovo's page.html draws
# menus_by_parent["/user"] in the account menu. As viewer_carol, a member: the
# link is hers, and it opens. A visitor's account menu has no such link.
carol_menu_uid="$(sql "SELECT id FROM users WHERE name = 'viewer_carol'")"
carol_nav="$(curl -s -b "$viewer_jar" "$BASE/conferences" | tr '\n' ' ' | grep -o '<nav class="user-nav"[^>]*>.*' | sed 's#</nav>.*##; s/&#x2F;/\//g')"
carol_subs_link="$(printf '%s' "$carol_nav" | grep -o '<a href="[^"]*"[^>]*>Your subscriptions</a>' | sed 's/<a href="\([^"]*\)".*/\1/')"
anon_nav="$(curl -s "$BASE/conferences" | tr '\n' ' ' | grep -o '<nav class="user-nav"[^>]*>.*' | sed 's#</nav>.*##')"
if [ -n "$carol_menu_uid" ] && [ "$carol_subs_link" = "/subscriptions/$carol_menu_uid" ]; then
    carol_subs_code="$(code_with "$viewer_jar" "$carol_subs_link")"
    if [ "$carol_subs_code" = "200" ]; then
        ok "viewer_carol's account menu has Your subscriptions -> $carol_subs_link (ritrovo_notify's tap_menu, parent /user, {uid} resolved), and it is 200"
    else
        bad "viewer_carol's Your subscriptions link $carol_subs_link answered $carol_subs_code"
    fi
else
    bad "viewer_carol's account menu has no Your subscriptions link to her own list (found '${carol_subs_link:-none}')"
fi
if [[ "$anon_nav" != *"subscriptions"* ]]; then
    ok "a visitor's account menu has no Your subscriptions link"
else
    bad "a visitor's account menu offers subscriptions"
fi
# And the entries under /admin/content in the admin bar: ritrovo_access's
# Editorial queue for editor_alice, who may open it, followed to 200 (by the
# check of EDITORIAL_PATH below); none for viewer_carol, who may not. The page
# writes the address's & as an entity.
alice_bar="$(curl -s -b "$editor_jar" "$BASE/conferences" | tr '\n' ' ' | grep -o '<nav class="container admin-nav"[^>]*>.*' | sed 's#</nav>.*##; s/&#x2F;/\//g')"
carol_bar="$(curl -s -b "$viewer_jar" "$BASE/conferences" | tr '\n' ' ' | grep -o '<nav class="container admin-nav"[^>]*>.*' | sed 's#</nav>.*##; s/&#x2F;/\//g')"
queue_href="$(printf '%s' "$alice_bar" | grep -o '<a href="[^"]*"[^>]*>Editorial queue</a>' | sed 's/<a href="\([^"]*\)".*/\1/; s/&amp;/\&/g')"
if [ "$queue_href" = "$EDITORIAL_PATH" ] && [ "$(code_with "$editor_jar" "$queue_href")" = "200" ] \
    && [[ "$carol_bar" != *'Editorial queue'* ]]; then
    ok "editor_alice's admin bar has Editorial queue (ritrovo_access's tap_menu, parent /admin/content), and it is 200; viewer_carol's has none"
else
    bad "the Editorial queue entry is missing from editor_alice's admin bar, does not open, or shows to viewer_carol"
fi

# The Incoming listing: refused to a visitor, refused to a signed-in reader,
# served to an editor.
#
# Anonymous is 401 and not 403 on purpose: the kernel answers UNAUTHORIZED to a
# caller with no session and FORBIDDEN to one that is signed in and lacks the
# permission (crates/kernel/src/routes/helpers.rs:143,199). Both are checked,
# because "refused" that cannot tell those two apart would pass while signed-in
# readers were being let in.
anon_code="$(code "$EDITORIAL_PATH")"
viewer_code="$(code_with "$viewer_jar" "$EDITORIAL_PATH")"
editor_code="$(code_with "$editor_jar" "$EDITORIAL_PATH")"
if [ "$anon_code" = "401" ] && [ "$viewer_code" = "403" ] && [ "$editor_code" = "200" ]; then
    ok "$EDITORIAL_PATH — anonymous $anon_code, viewer $viewer_code, editor $editor_code"
else
    bad "$EDITORIAL_PATH — anonymous $anon_code, viewer $viewer_code, editor $editor_code (want 401 / 403 / 200)"
fi

# A conference on Incoming: invisible to a visitor, visible to an editor.
#
# This is the access tap doing its job, not the screen's permission gate: the
# kernel asks ritrovo_access before it will render an item on an internal stage,
# and a Deny becomes the absence a 404 is built from.
incoming_id="$(sql "select id from item where type='conference' and stage_id='0193a5a0-0000-7000-8000-000000000002' limit 1")"
if [ -n "$incoming_id" ]; then
    anon_item="$(code "/item/$incoming_id")"
    viewer_item="$(code_with "$viewer_jar" "/item/$incoming_id")"
    editor_item="$(code_with "$editor_jar" "/item/$incoming_id")"
    if [ "$anon_item" = "404" ] && [ "$viewer_item" = "404" ] && [ "$editor_item" = "200" ]; then
        ok "a conference on Incoming — anonymous $anon_item, viewer $viewer_item, editor $editor_item"
    else
        bad "a conference on Incoming — anonymous $anon_item, viewer $viewer_item, editor $editor_item (want 404 / 404 / 200)"
    fi
else
    note "skipped the Incoming item check: nothing is on the Incoming stage"
fi

# The site's files, which an editor browses: the kernel's media library, linked from
# the admin menu. A seeded image is in it, and nobody below an editor opens it. The
# link is looked for in the menu alone: the page may name its own address elsewhere.
MEDIA_PATH="/admin/content/media"
media_anon="$(code "$MEDIA_PATH")"
media_viewer="$(code_with "$viewer_jar" "$MEDIA_PATH")"
media_page="$(curl -s -b "$editor_jar" "$BASE$MEDIA_PATH")"
media_menu="$(awk '/<nav[^>]*id="admin-nav"/ { menu = 1 } menu; /<\/nav>/ { menu = 0 }' <<<"${media_page//&#x2F;//}")"
if [ "$media_anon" = "401" ] && [ "$media_viewer" = "403" ] \
    && grep -q 'bruno-sala-headshot' <<<"$media_page" \
    && grep -q "href=\"$MEDIA_PATH\"" <<<"$media_menu"; then
    ok "$MEDIA_PATH lists the site's files for an editor, who has it in the admin menu; anonymous $media_anon, viewer $media_viewer"
else
    bad "$MEDIA_PATH: anonymous $media_anon, viewer $media_viewer (want 401 / 403), or an editor does not see the files or the menu entry"
fi

# Publishing is the publisher's, not the editor's.
#
# "Move selected to stage" offers only the stages the viewer may move something
# to, by the rule that then decides each move, so this asserts the visible half
# of a gate the item service enforces.
move_targets() {
    curl -s -b "$1" "$BASE/admin/content?type=conference&changed_in=$CURATED_STAGE" | tr '\n' ' ' \
        | grep -o '<select[^>]*name="stage".*' | sed 's#</select>.*##'
}
publisher_targets="$(move_targets "$publisher_jar")"
editor_targets="$(move_targets "$editor_jar")"
if [[ "$publisher_targets" != *"value=\"$LIVE_STAGE\""* ]]; then
    bad "the publisher is not offered a move to Live on the Curated queue"
elif [[ "$editor_targets" != *"value=\"$INCOMING_STAGE\""* ]]; then
    bad "the editor is not offered a move back to Incoming on the Curated queue"
elif [[ "$editor_targets" == *"value=\"$LIVE_STAGE\""* ]]; then
    bad "the editor is offered a move to Live, which is the publisher's transition"
else
    ok "a move to Live is offered to the publisher and not to the editor"
fi

for stage_name in incoming curated live; do
    stage_uuid=""
    case "$stage_name" in
        incoming) stage_uuid="$INCOMING_STAGE" ;;
        curated)  stage_uuid="$CURATED_STAGE" ;;
        live)     stage_uuid="$LIVE_STAGE" ;;
    esac
    count="$(sql "select count(*) from item where type='conference' and stage_id='$stage_uuid'")"
    [ -n "$count" ] && note "conferences on $stage_name: $count"
done

# The importer lands on Incoming, which is the change that makes the pipeline
# real: before it, every import went straight to Live and nothing was ever
# reviewed.
live_only="$(sql "select count(*) from item where type='conference' and stage_id='0193a5a0-0000-7000-8000-000000000002'")"
if [ -n "$live_only" ] && [ "$live_only" != "0" ]; then
    ok "the importer lands conferences on Incoming"
else
    bad "nothing is on Incoming; the importer is landing conferences somewhere else"
fi

# The import and the demo seed write through the kernel's item service, so other
# plugins' item taps fire on their writes. trovato_semantic shows it: its tap on
# a saved item stamps the item's row in item_embed_state. Its own cron sweep
# looks at Live items only, so an Incoming or a Curated row is the tap's work.
imported_with="exists (select 1 from item_revision r where r.item_id = i.id and r.log = 'Imported from confs.tech')"
tapped="$(sql "select count(*) || '/' || count(s.item_key) from item i left join item_embed_state s on s.item_key = i.id::text where i.type='conference' and i.stage_id='$INCOMING_STAGE' and $imported_with")"
if [ "${tapped%%/*}" -gt 0 ] 2>/dev/null && [ "${tapped%%/*}" = "${tapped##*/}" ]; then
    ok "another plugin's item tap fired for each of the ${tapped%%/*} imported conferences on Incoming"
else
    bad "another plugin's item tap did not fire for every import (imported/tapped: ${tapped:-nothing})"
fi
seed_tapped="$(sql "select count(*) || '/' || count(*) filter (where s.updated_at >= r.created and r.created > i.created) from item i join item_revision r on r.item_id = i.id and r.log = 'Demo seed: moved to curated' left join item_embed_state s on s.item_key = i.id::text where i.type='conference' and i.stage_id='$CURATED_STAGE'")"
if [ "${seed_tapped%%/*}" -gt 0 ] 2>/dev/null && [ "${seed_tapped%%/*}" = "${seed_tapped##*/}" ]; then
    ok "and again when the demo seed moved a conference to Curated (${seed_tapped%%/*} there)"
else
    bad "another plugin's item tap did not fire for the demo seed's moves (moved/tapped: ${seed_tapped:-nothing})"
fi

head_ "topics, shipped files and the conference form (A12a)"

# STATUS 29.1, 34.2, D1, 36.3 and D23, each against the seeded conference whose
# fields demo/config fixes: DevSecOps Day Milano 2026, which seed-italian gives
# two topics, two speakers, and the logo, venue photo and schedule shipped in
# seed-content/files. Its speaker Bruno Sala carries the shipped headshot.
FILES_CONF="4080cf55-0af4-47a7-a5c5-5ace536149c4"
FILES_SPEAKER="0201cb8e-7b4d-590f-9193-a303d9514f35"
SHIPPED="$ROOT/demo/config/seed-content/files"
sha_of() { shasum -a 256 | cut -d' ' -f1; }

# 29.1: field_topics is a CategoryReference to `topics`. Every stored value,
# whoever wrote it (the importer, the seeds, the submission form, an editor),
# is an array of tags of that category, which is what the kernel's value check
# demands of any new write.
bad_topics="$(sql "select count(*) from item where type='conference' and fields ? 'field_topics' and (jsonb_typeof(fields->'field_topics') <> 'array' or exists (select 1 from jsonb_array_elements_text(fields->'field_topics') v where not exists (select 1 from category_tag_rows t where t.category_id = 'topics' and t.id::text = v)))")"
if [ -z "$bad_topics" ]; then
    note "skipped the stored topic shape check: no database access"
elif [ "$bad_topics" = "0" ]; then
    ok "every conference's field_topics is an array of topics tags (29.1)"
else
    bad "$bad_topics conference(s) hold a field_topics that is not an array of topics tags"
fi

# The pills come from the field: the kernel's referenced_tags, one per stored
# tag, labelled as the tag is.
files_page="$(curl -s "$BASE/item/$FILES_CONF")"
want_labels="$(sql_text "select string_agg(t.label, '|' order by t.label) from item i cross join jsonb_array_elements_text(i.fields->'field_topics') v join category_tag_rows t on t.id::text = v where i.id = '$FILES_CONF'")"
pills="$(printf '%s' "$files_page" | tr '\n' ' ' | grep -o '<ul class="topic-pills".*</ul>' | grep -o 'class="topic-pill" href="[^"]*">[^<]*' | sed 's/.*">//' | sort | paste -sd'|' -)"
if [ -n "$want_labels" ] && [ "$pills" = "$want_labels" ]; then
    ok "DevSecOps Day Milano shows its topics as pills from the field: $pills (29.1)"
else
    bad "DevSecOps Day Milano's pills are '${pills:-none}', its field_topics name '${want_labels:-nothing}'"
fi

# 34.2 and D1: the four shipped files are in file_managed under their declared
# ids, Permanent (status 1), so the cron's temporary-file sweep never removes
# them; they survived the bootstrap's config import.
permanent="$(sql "select count(*) from file_managed where id in ('0193a5a0-0007-7000-8000-000000000001','0193a5a0-0007-7000-8000-000000000002','0193a5a0-0007-7000-8000-000000000003','0193a5a0-0007-7000-8000-000000000004') and status = 1")"
if [ "$permanent" = "4" ]; then
    ok "the four shipped files are imported and Permanent (34.2)"
else
    bad "${permanent:-no} of the four shipped files are in file_managed as Permanent"
fi

# A shipped JPEG as the kernel stores it. Since Trovato 499d1a05 (B380a) an
# image's metadata is stripped on the way in by default, losslessly: every APPn
# segment but APP2 ICC and APP14 Adobe, and every COM, goes
# (crates/kernel/src/file/metadata.rs). Only the segments before the first scan
# are walked; one with an EXIF block, which the kernel may rewrite to keep its
# orientation, prints nothing, so the check fails rather than guess.
jpeg_as_stored() {
    perl -e '
        local $/; binmode STDIN; binmode STDOUT; my $d = <STDIN>;
        exit 1 unless substr($d, 0, 2) eq "\xFF\xD8";
        my ($i, $out) = (2, "\xFF\xD8");
        while ($i + 4 <= length $d) {
            my $m = ord substr($d, $i + 1, 1);
            last if $m == 0xDA;
            my $len = unpack("n", substr($d, $i + 2, 2));
            my $seg = substr($d, $i, 2 + $len);
            my $payload = substr($seg, 4);
            exit 1 if $m == 0xE1 && substr($payload, 0, 6) eq "Exif\0\0";
            my $keep = !(($m >= 0xE0 && $m <= 0xEF) || $m == 0xFE)
                || ($m == 0xE2 && substr($payload, 0, 12) eq "ICC_PROFILE\0")
                || ($m == 0xEE && substr($payload, 0, 5) eq "Adobe");
            $out .= $seg if $keep;
            $i += 2 + $len;
        }
        print $out, substr($d, $i);
    '
}

# Each renders where its template draws it, from referenced_files, and the URL
# serves exactly the bytes the repository ships, a JPEG as the kernel stores it.
served_file() {
    # $1 label, $2 page html, $3 grep pattern for the URL, $4 shipped file, $5 type
    local url got_type got_sha want_sha
    url="$(printf '%s' "$2" | tr '\n' ' ' | grep -o "$3" | head -n 1 | sed -E 's/.*(src|href)="//; s/"$//; s/&#x2F;/\//g')"
    if [ -z "$url" ]; then
        bad "$1: not on the page"
        return
    fi
    got_type="$(curl -s -o /dev/null -w '%{http_code} %{content_type}' "$BASE$url")"
    got_sha="$(curl -s "$BASE$url" | sha_of)"
    if [ "$5" = "image/jpeg" ]; then
        want_sha="$(jpeg_as_stored <"$SHIPPED/$4" | sha_of)"
    else
        want_sha="$(sha_of <"$SHIPPED/$4")"
    fi
    if [[ "$got_type" == "200 $5"* ]] && [ "$got_sha" = "$want_sha" ]; then
        ok "$1: $url serves the shipped $4 ($5)"
    else
        bad "$1: $url answered '$got_type', sha ${got_sha:0:12} (want 200 $5, ${want_sha:0:12})"
    fi
}
served_file "the conference logo" "$files_page" 'conf-detail__logo"> *<img src="[^"]*"' devsecops-day-milano-logo.png image/png
served_file "the venue photo" "$files_page" 'conf-detail__gallery"> *<img src="[^"]*"' devsecops-day-milano-venue.jpg image/jpeg
served_file "the schedule link" "$files_page" 'conf-detail__schedule"> *<a href="[^"]*"' devsecops-day-milano-schedule.pdf application/pdf
speaker_files_page="$(curl -s "$BASE/item/$FILES_SPEAKER")"
served_file "Bruno Sala's headshot" "$speaker_files_page" 'speaker-detail__photo"> *<img src="[^"]*"' bruno-sala-headshot.jpg image/jpeg

# Upload validation, once, through the kernel's own upload route as an editor:
# a text file renamed to .png and declared image/png is refused by the magic
# byte check with 415, the answer for content that is not what it claims, and
# nothing under this upload's own file name is written. A missing route (404),
# a refused method (405) or any other refusal is not this check passing.
upload_dir="$(mktemp -d)"
upload_name="not-an-image-$$-$RANDOM.png"
printf 'This is plain text, not a PNG.\n' >"$upload_dir/$upload_name"
upload_token="$(curl -s -b "$editor_jar" "$BASE/user/profile" | sed -n 's/.*name="csrf-token" content="\([^"]*\)".*/\1/p' | head -1)"
upload="$(curl -s -b "$editor_jar" -w ' %{http_code}' -X POST "$BASE/file/upload" \
    -H "X-CSRF-Token: $upload_token" \
    -F "file=@$upload_dir/$upload_name;type=image/png")"
rm -rf "$upload_dir"
upload_code="${upload##* }"
upload_rows="$(sql "select count(*) from file_managed where filename = '$upload_name' or uri like '%$upload_name'")"
if [ "$upload_code" = "415" ] && [ "$upload_rows" = "0" ]; then
    ok "a renamed non-image uploaded as image/png by editor_alice is refused (415) and stores nothing (34.2)"
else
    bad "the renamed non-image upload answered $upload_code (want 415) and left ${upload_rows:-?} file row(s): ${upload% *}"
fi

# 36.3 and D23, on the edit form as editor_alice, an editor and not an
# administrator.
files_form="$(curl -s -b "$editor_jar" "$BASE/item/$FILES_CONF/edit")"
cfp_wrappers="$(printf '%s' "$files_form" | tr '\n' ' ' | grep -o '<div[^>]*id="field_cfp_[a-z_]*--when-wrapper"[^>]*>')"
if [ "$(printf '%s\n' "$cfp_wrappers" | grep -c 'data-visible-when-field="field_has_cfp"')" = "2" ] \
    && [ "$(printf '%s\n' "$cfp_wrappers" | grep -c 'hidden')" = "2" ] \
    && grep -q 'name="field_has_cfp"' <<<"$files_form" \
    && grep -q 'form-states.js' <<<"$files_form"; then
    ok "editor_alice's edit form hides the two CFP fields behind the \"has a call for papers\" switch (36.3)"
else
    bad "editor_alice's edit form does not put the CFP fields behind field_has_cfp: ${cfp_wrappers:-no wrappers}"
fi
# Every conference that holds a CFP has the switch on, so no editor opens a
# form with a CFP hidden from them: the importer sets it, migration 005 set it
# on the rows written before.
hidden_cfps="$(sql "select count(*) from item where type='conference' and coalesce(fields->>'field_cfp_url','') <> '' and not coalesce((fields->>'field_has_cfp')::boolean, false)")"
with_cfps="$(sql "select count(*) from item where type='conference' and coalesce(fields->>'field_cfp_url','') <> ''")"
if [ "$hidden_cfps" = "0" ] && [ "${with_cfps:-0}" -gt 0 ]; then
    ok "all $with_cfps conferences with a CFP have the switch on, so their CFP fields show"
else
    bad "${hidden_cfps:-?} of ${with_cfps:-?} conferences with a CFP have the switch off"
fi
if grep -q 'data-ajax-trigger="add_field_speakers"' <<<"$files_form" \
    && grep -q '>Add another speaker</button>' <<<"$files_form" \
    && grep -q 'name="field_speakers\[2\]"' <<<"$files_form"; then
    ok "the speakers field has \"Add another speaker\", and an empty slot for a browser without JavaScript"
else
    bad "the speakers field has no \"Add another speaker\" button or no empty slot"
fi
# One click, as trovato.js posts it: the server answers with the next slot.
ajax_token="$(printf '%s' "$files_form" | sed -n 's/.*name="_ajax_token" value="\([^"]*\)".*/\1/p' | head -1)"
[ -n "$ajax_token" ] || ajax_token="$(printf '%s' "$files_form" | sed -n 's/.*name="_token" value="\([^"]*\)".*/\1/p' | head -1)"
build_id="$(printf '%s' "$files_form" | sed -n 's/.*name="_form_build_id" value="\([^"]*\)".*/\1/p' | head -1)"
another="$(curl -s -b "$editor_jar" -X POST "$BASE/system/ajax" \
    -H 'Content-Type: application/json' -H "X-CSRF-Token: $ajax_token" \
    -d "{\"form_build_id\":\"$build_id\",\"trigger\":\"add_field_speakers\",\"values\":{}}")"
if grep -q '#field_speakers-items' <<<"$another" && grep -q 'field_speakers\[3\]' <<<"$another"; then
    ok "Add another speaker answers editor_alice with the next speaker slot, field_speakers[3]"
else
    bad "Add another speaker did not answer with a new slot: ${another:0:300}"
fi
# Topic autocomplete: the kernel's tags endpoint for `topics`, as the widget
# asks it.
if grep -q 'data-autocomplete-url="&#x2F;api&#x2F;v1&#x2F;tags&#x2F;autocomplete?category="' <<<"$files_form" \
    && grep -q '"title":"DevOps"' <<<"$(curl -s -b "$editor_jar" "$BASE/api/v1/tags/autocomplete?category=topics&q=Dev")"; then
    ok "the topics field autocompletes from the topics category (\"Dev\" suggests DevOps)"
else
    bad "the topics field has no tag autocomplete, or \"Dev\" suggests no DevOps"
fi
# P16: ritrovo_translate's tap_form_alter puts a language selector on the
# conference edit form, in place of the free-text field_language box, and a
# plain form post (no JavaScript, no X-CSRF-Token header) saves the choice.
# On a conference made for the check and deleted after it, so no real
# conference gains a revision.
lang_uid="$(sql "SELECT id FROM users WHERE name = 'editor_alice'")"
lang_id="$(sql "INSERT INTO item (id, type, title, status, author_id, stage_id, created, changed, fields, language) VALUES (gen_random_uuid(), 'conference', 'Ritrovo Language Check $RUN_TAG', 1, '${lang_uid:-00000000-0000-0000-0000-000000000000}', '$LIVE_STAGE', extract(epoch from now())::bigint, extract(epoch from now())::bigint, '{\"field_start_date\":\"2099-03-01\",\"field_end_date\":\"2099-03-02\",\"field_source_id\":\"ritrovo-language-check-$RUN_TAG\",\"field_language\":\"en\"}'::jsonb, 'en') RETURNING id" | head -c 36)"
if [ -n "$lang_id" ]; then
    lang_form="$(curl -s -b "$editor_jar" "$BASE/item/$lang_id/edit")"
    lang_select="$(printf '%s' "$lang_form" | tr '\n' ' ' | grep -o '<select[^>]*name="field_language"[^>]*>.*' | sed 's#</select>.*##')"
    if [[ "$lang_select" == *'<option value="en" selected>English (en)</option>'* ]] \
        && [[ "$lang_select" == *'<option value="it">Italiano (it)</option>'* ]] \
        && [[ "$lang_select" != *'value=""'* ]] \
        && ! grep -q 'type="text"[^>]*name="field_language"\|name="field_language"[^>]*type="text"' <<<"$lang_form"; then
        ok "editor_alice's conference edit form has a language selector (ritrovo_translate's tap_form_alter), English chosen, Italiano offered"
    else
        bad "the conference edit form has no language selector: ${lang_select:0:300}"
    fi
    lang_token="$(printf '%s' "$lang_form" | sed -n 's/.*name="_token" value="\([^"]*\)".*/\1/p' | head -1)"
    lang_build="$(printf '%s' "$lang_form" | sed -n 's/.*name="_form_build_id" value="\([^"]*\)".*/\1/p' | head -1)"
    lang_post_out="$(curl -s -b "$editor_jar" -o /dev/null -w '%{http_code} %{redirect_url}' -X POST "$BASE/item/$lang_id/edit" \
        -H 'Content-Type: application/x-www-form-urlencoded' \
        --data-urlencode "_token=$lang_token" --data-urlencode "_form_build_id=$lang_build" \
        --data-urlencode "title=Ritrovo Language Check $RUN_TAG" --data-urlencode "status=1" \
        --data-urlencode "_status_rendered=1" \
        --data-urlencode "field_start_date=2099-03-01" --data-urlencode "field_end_date=2099-03-02" \
        --data-urlencode "field_source_id=ritrovo-language-check-$RUN_TAG" \
        --data-urlencode "field_language=it")"
    # A browser's save lands on the item: a 303 to its own address, its live
    # alias when it has one and /item/{id} when not (Trovato bda41d64).
    lang_post="${lang_post_out%% *}"
    lang_landing="${lang_post_out#* }"
    lang_landing="${lang_landing#"$BASE"}"
    lang_landed=no
    if [ "$lang_landing" = "/item/$lang_id" ] \
        || [ "$(sql "SELECT count(*) FROM url_alias WHERE source = '/item/$lang_id' AND stage_id = '$LIVE_STAGE' AND alias = '${lang_landing//\'/\'\'}'")" = "1" ]; then
        lang_landed=yes
    fi
    lang_stored="$(sql "SELECT fields->>'field_language' FROM item WHERE id = '$lang_id'")"
    lang_page="$(curl -s "$BASE/item/$lang_id")"
    if [ "$lang_post" = "303" ] && [ "$lang_landed" = "yes" ] && [ "$lang_stored" = "it" ] \
        && [[ "$lang_page" == *'lang-badge" lang="it"'* ]]; then
        ok "a plain form post choosing Italiano saves field_language = it and lands on the conference ($lang_post to $lang_landing), and its badge says so at once"
    else
        bad "the language selector's post answered $lang_post to '${lang_landing:-nowhere}' and stored '${lang_stored:-nothing}'"
    fi
    sql "DELETE FROM url_alias WHERE source = '/item/$lang_id'" >/dev/null
    sql "DELETE FROM item WHERE id = '$lang_id'" >/dev/null
    lang_left="$(sql "SELECT (SELECT count(*) FROM item WHERE id = '$lang_id') + (SELECT count(*) FROM item_revision WHERE item_id = '$lang_id') + (SELECT count(*) FROM url_alias WHERE source = '/item/$lang_id')")"
    if [ "$lang_left" = "0" ]; then
        ok "the language check's conference, its revisions and its alias are gone"
    else
        bad "the language check left $lang_left row(s) for /item/$lang_id"
    fi
else
    note "skipped the language selector check: no database access"
fi

# D23's filters keep working without JavaScript: the listing's filter is a GET
# form, and a topic picked there narrows the page on the server to exactly the
# upcoming Live conferences under that topic or below it. The topic is the one
# most upcoming Live conferences name, so the seeded ones passing their dates
# never leaves the check with nothing to compare.
live_upcoming="i.type='conference' and i.status = 1 and i.stage_id = '0193a5a0-0000-7000-8000-000000000001' and i.fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD')"
topic_id="$(sql "select v from item i cross join jsonb_array_elements_text(i.fields->'field_topics') v where $live_upcoming group by v order by count(*) desc, v limit 1")"
topic_label="$(sql_text "select label from category_tag_rows where category_id='topics' and id::text = '$topic_id'")"
# Compared by item id, page one only: the gather's own order (start date, then
# title) and page size (25), so a page of the right size holding the wrong
# conferences fails, and so does more than one page's worth being shown.
topic_where="with recursive below(id) as (select '$topic_id'::uuid union select h.tag_id from category_tag_hierarchy h join below b on h.parent_id = b.id) select i.id, i.fields->>'field_start_date' as start, i.title from item i where $live_upcoming and exists (select 1 from jsonb_array_elements_text(i.fields->'field_topics') v join below b on b.id::text = v)"
topic_total="$(sql "select count(*) from ($topic_where) m")"
topic_want="$(sql "select coalesce(string_agg(id::text, ',' order by id::text collate \"C\"), '') from (select id from ($topic_where) m order by start, title limit 25) p")"
listing="$(curl -s "$BASE/conferences")"
# A card links the conference's own address, /conferences/<name>, or /item/<id>
# for one that has none, so each link is resolved back to the item it names.
topic_links="$(curl -s "$BASE/conferences?fields.field_topics=$topic_id" | tr '\n' ' ' \
    | grep -o '<article class="card card--conf">[^<]*<h3 class="card__title">[^<]*<a href="[^"]*"' \
    | sed 's/.*href="//; s/"$//; s/&#x2F;/\//g' || true)"
# In one query for the whole page. A link no conference answers to stays in the
# list as `unresolved:`, so it fails the comparison.
topic_got="$(sql "select coalesce(string_agg(got, ',' order by got collate \"C\"), '') from (
    select coalesce(case when link like '/item/%' then substr(link, 7) end,
                    (select replace(min(a.source), '/item/', '') from url_alias a
                      where a.alias = link and a.source like '/item/%'),
                    'unresolved:' || link) as got
      from unnest(string_to_array('${topic_links//\'/\'\'}', E'\\n')) as link
     where link <> '') g")"
if grep -q '<form id="gather_exposed_filters" action="/conferences" method="get"' <<<"$listing" \
    && grep -q 'name="fields.field_topics"' <<<"$listing" \
    && [ -n "$topic_want" ] && [ "$topic_got" = "$topic_want" ]; then
    ok "the conference filters are a GET form; the $topic_label topic's first page is exactly the upcoming Live conferences Postgres has under it ($topic_total in all)"
else
    bad "the conference filters: no GET form, or the ${topic_label:-?} topic's page held [${topic_got:-nothing}], Postgres has [${topic_want:-?}]"
fi

head_ "search and the cache, by stage"
# Search is stage-aware: the Pagefind index is built from Live items only
# (crates/kernel/src/cron/pagefind.rs:135-147) and server search reads the stage
# from the session, which only an administrator can change. So an anonymous
# visitor must never find an Incoming or a Curated conference by its own title,
# in either index. The editor half, an editor finding the stages they may read,
# is the host test's:
# search_returns_live_to_everyone_and_another_stage_only_to_an_administrator_on_it
# covers both halves against the kernel's route.
for stage_pair in incoming:0193a5a0-0000-7000-8000-000000000002 curated:0193a5a0-0000-7000-8000-000000000003; do
    stage_name="${stage_pair%%:*}"
    stage_uuid="${stage_pair#*:}"
    hidden_id="$(sql "select id from item where type='conference' and status=1 and stage_id='$stage_uuid' and title ~ '^[A-Za-z0-9 ]+\$' and not exists (select 1 from item l where l.stage_id='$LIVE_STAGE' and l.title = item.title) order by title limit 1")"
    if [ -z "$hidden_id" ]; then
        note "skipped the $stage_name search check: no plainly titled $stage_name conference"
        continue
    fi
    hidden_title="$(sql_text "select title from item where id='$hidden_id'")"
    server_hits="$(curl -s -G "$BASE/api/v1/search" --data-urlencode "q=$hidden_title")"
    if grep -q "$hidden_id" <<<"$server_hits"; then
        bad "anonymous server search returns the $stage_name conference \"$hidden_title\""
    else
        ok "anonymous server search does not return the $stage_name conference \"$hidden_title\""
    fi
    if command -v node >/dev/null 2>&1; then
        pf_hits="$(node "$ROOT/scripts/pagefind-query.mjs" "$BASE" "$hidden_title" 2>&1)"
        if grep -q "$hidden_id" <<<"$pf_hits"; then
            bad "the Pagefind index returns the $stage_name conference \"$hidden_title\""
        else
            ok "the Pagefind index does not return the $stage_name conference \"$hidden_title\""
        fi
    fi
    # The editor may read it, and caching the editor's read changes nothing
    # for the anonymous visitor straight after: the cache holds Items, the
    # access check runs on every request, and no rendered page is cached.
    editor_view="$(curl -s -o /dev/null -w '%{http_code}' -b "$editor_jar" "$BASE/item/$hidden_id")"
    anon_after="$(curl -s "$BASE/item/$hidden_id")"
    anon_code="$(code "/item/$hidden_id")"
    if [ "$editor_view" = "200" ] && [ "$anon_code" != "200" ] && [[ "$anon_after" != *"$hidden_title"* ]]; then
        ok "the editor reads the $stage_name conference (200); an anonymous request right after gets $anon_code"
    else
        bad "the $stage_name conference: editor $editor_view, anonymous right after $anon_code"
    fi
done

# The cache after an importer update, on the kernel's default item cache
# lifetime (300 s; the demo no longer shortens it). ritrovo_importer writes a
# conference it has already landed with raw SQL through host::execute_raw, and
# since Trovato 1dc0467 that host call bumps the item cache generation
# (crates/kernel/src/host/db.rs:306), which every server clears on its next
# 250 ms poll. So the update is on the conference's own page at once.
#
# Driven through the importer itself: one batch on its own queue, carrying a
# Live conference as the feed would, rebuilt from the stored fields with its
# name upper-cased (the source id slugs the name, so it is the same conference
# and the importer updates it rather than adding one), then one cron call to
# drain the queue. A psql write is made first as the control: nothing bumps a
# generation for it, so the page keeps the cached title, which shows the entry
# the importer's write is measured against really is cached. Afterwards the row
# is put back exactly as it was, the item cache is cleared the operator's way
# (`trovato cache clear --kind items`), and the queue row is deleted.
# docs/CACHING.md walks through the same thing by hand.
#
# The snapshot lives in a table, not in a shell variable, so a run that stops
# part way leaves it behind: this run's exit trap restores from it, and the next
# run restores from any snapshot it finds before taking its own, so an
# interrupted check never loses the conference's own title. The check deletes
# only a conference the batch itself added (one that did not exist before, with
# the batch's name), never another edition that happens to share the name.
restore_cache_snapshot
cache_cron_key="${CRON_KEY:-ritrovo-demo-cron-key}"
# A conference the importer landed (it carries the importer's source id): a
# seeded one has none, so a batch of it would be added, not matched.
cache_id="$(sql "select id from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and coalesce(fields->>'field_source_id', '') <> '' and title ~ '^[A-Za-z0-9 ]+\$' and title ~ '[a-z]' and fields->>'field_start_date' ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}\$' and fields->>'field_end_date' ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}\$' order by title limit 1")"
if [ -n "$cache_id" ]; then
    cache_title="$(sql_text "select title from item where id='$cache_id'")"
    cache_upper="$(sql_text "select upper(title) from item where id='$cache_id'")"
    cache_row="$(sql "select md5(row(title, fields, language, changed, stage_id, status)::text) from item where id='$cache_id'")"
    cache_count="$(sql "select count(*) from item where type='conference'")"
    # Every conference that already carries the batch's name, this one included:
    # the only ones the cleanup below may never touch.
    cache_namesakes="$(sql "select coalesce(string_agg(quote_literal(id::text), ',' order by id), '''''') from item where type='conference' and upper(title) = upper((select title from item where id='$cache_id'))")"
    sql "create table verify_demo_cache_snapshot as select id, title, fields, language, changed from item where id='$cache_id'" >/dev/null
    curl -s -o /dev/null "$BASE/item/$cache_id"
    # The control: a psql write, which bumps nothing.
    sql "update item set title = title || ' Psql' where id='$cache_id'" >/dev/null
    control="$(curl -s "$BASE/item/$cache_id")"
    # The importer's write, through its own queue and worker.
    sql "insert into plugin_queue (plugin_name, queue_name, payload, created_at)
         select 'ritrovo_importer', 'ritrovo_import',
                jsonb_build_object('topic', 'verify-demo', 'year', 2026, 'verify_demo_held', '$RUN_TAG',
                  'conferences', jsonb_build_array(jsonb_strip_nulls(jsonb_build_object(
                    'name', upper(s.title),
                    'url', s.fields->>'field_url',
                    'startDate', s.fields->>'field_start_date',
                    'endDate', s.fields->>'field_end_date',
                    'city', s.fields->>'field_city',
                    'country', s.fields->>'field_country',
                    'online', (s.fields->>'field_online')::boolean,
                    'cfpUrl', s.fields->>'field_cfp_url',
                    'cfpEndDate', s.fields->>'field_cfp_end_date')))::text),
                extract(epoch from now())::bigint
           from verify_demo_cache_snapshot s" >/dev/null
    curl -s -o /dev/null -X POST "$BASE/cron/$cache_cron_key"
    # The cron call returns once the importer has written. From then on, read
    # every tenth of a second until the kernel's own bound on a generation
    # reaching every server (cache::generation::SETTLE, one second) has passed.
    # A page counts only if its read finished inside that second, however long
    # each request took.
    cache_deadline=$(( $(now_ms) + 1000 ))
    fresh=""
    fresh_ms=""
    while :; do
        page="$(curl -s "$BASE/item/$cache_id")"
        read_end="$(now_ms)"
        if [ "$read_end" -gt "$cache_deadline" ]; then
            break
        fi
        if [[ "$page" == *"$cache_upper"* ]]; then
            fresh="$page"
            fresh_ms=$(( read_end - cache_deadline + 1000 ))
            break
        fi
        sleep 0.1
    done
    stored="$(sql_text "select title from item where id='$cache_id'")"
    after_count="$(sql "select count(*) from item where type='conference'")"
    # Put it back exactly, clear the cache the operator's way, drop the batch.
    # Inserted by the batch if the source id did not match, and so never wanted:
    # a conference with the batch's name that was not there before.
    cache_added="$(sql "select count(*) from item where type='conference' and upper(title) = '$cache_upper' and id::text not in ($cache_namesakes)")"
    sql "delete from item where type='conference' and upper(title) = '$cache_upper' and id::text not in ($cache_namesakes)" >/dev/null
    restore_cache_snapshot
    sql "delete from plugin_queue where plugin_name = 'ritrovo_importer' and payload->>'verify_demo_held' = '$RUN_TAG'" >/dev/null
    restored_page="$(curl -s "$BASE/item/$cache_id")"
    if [[ "$control" == *"$cache_title Psql"* ]]; then
        bad "a psql title change reached /item/$cache_id with nothing bumped, so the item cache is not in play"
    elif [ "$stored" = "$cache_upper" ] && [ "$after_count" = "$cache_count" ] && [ "$cache_added" = "0" ] && [ -n "$fresh" ]; then
        ok "an importer update (\"$cache_upper\") is on the conference's page ${fresh_ms} ms after the cron call, inside the kernel's one-second bound, on the default item cache lifetime"
    else
        bad "an importer update of /item/$cache_id: stored \"$stored\", conferences $cache_count -> $after_count ($cache_added added), on the page within a second: $([ -n "$fresh" ] && echo "yes, ${fresh_ms} ms" || echo no)"
    fi
    restored_row="$(sql "select md5(row(title, fields, language, changed, stage_id, status)::text) from item where id='$cache_id'")"
    cache_left="$(sql "select count(*) from plugin_queue where payload->>'verify_demo_held' = '$RUN_TAG'")"
    namesakes_left="$(sql "select count(*) from item where id::text in ($cache_namesakes)")"
    namesakes_before="$(printf '%s' "$cache_namesakes" | tr ',' '\n' | grep -c .)"
    if [ "$restored_row" = "$cache_row" ] && [ "$cache_left" = "0" ] && [ "$namesakes_left" = "$namesakes_before" ] \
        && [ "$(sql "select count(*) from item where type='conference'")" = "$cache_count" ] \
        && [ "$(sql "select to_regclass('verify_demo_cache_snapshot') is null")" = "t" ] && [[ "$restored_page" == *"$cache_title"* ]] && [[ "$restored_page" != *"$cache_upper"* || "$cache_title" = "$cache_upper" ]]; then
        ok "the conference is restored exactly, on the page too; its $namesakes_before namesake(s) and the conference count are as they were; the batch and the snapshot are gone"
    else
        bad "the cache check left /item/$cache_id changed (row restored: $([ "$restored_row" = "$cache_row" ] && echo yes || echo no), queue rows left: $cache_left, namesakes $namesakes_before -> $namesakes_left)"
    fi
else
    note "skipped the cache check: no database access"
fi

head_ "submit a conference"

# The three-step submission form, driven end to end as viewer_carol: a signed-in
# member with no editorial standing, which is exactly who the form is for.
#
# Every POST here is form-urlencoded with the token in a `_token` body field and
# NO X-CSRF-Token header, because that is all a plain HTML <form> can send. If
# this passes, the form works with JavaScript switched off. The one script on
# the page is the kernel's form-states.js, which only shows and hides step 2's
# CFP inputs as the "has a call for papers" box is ticked (STATUS 36.3); a post
# without it, like these, is what a browser without JavaScript sends.
SUBMIT_PATH="/conferences/submit"

# Pull the CSRF token out of a rendered form. Single-use, so every step reads the
# one on the page it is answering.
token_from() { printf '%s' "$1" | sed -n 's/.*name="_token" value="\([^"]*\)".*/\1/p' | head -1; }
draft_from() { printf '%s' "$1" | sed -n 's/.*name="draft" value="\([^"]*\)".*/\1/p' | head -1; }

submit_anon="$(code "$SUBMIT_PATH")"
if [ "$submit_anon" = "401" ]; then
    ok "$SUBMIT_PATH is 401 to an anonymous visitor"
else
    bad "$SUBMIT_PATH answered $submit_anon to an anonymous visitor, expected 401"
fi

step1_page="$(curl -s -b "$viewer_jar" "$BASE$SUBMIT_PATH")"
if grep -q "Step 1 of 3" <<<"$step1_page"; then
    ok "$SUBMIT_PATH serves step 1 to a signed-in member"
else
    bad "$SUBMIT_PATH did not serve step 1 to a signed-in member"
fi

# A name nothing else in the demo uses, so the assertions below cannot match an
# imported conference, and no other run's either.
SUBMITTED_NAME="Verify Demo Conference $RUN_TAG"

step2_page="$(curl -s -b "$viewer_jar" -X POST "$BASE$SUBMIT_PATH" \
    --data-urlencode "_token=$(token_from "$step1_page")" \
    --data 'step=1' --data 'draft=' \
    --data-urlencode "name=$SUBMITTED_NAME" \
    --data-urlencode 'url=https://example.org/verify' \
    --data 'start_date=2029-06-01' --data 'end_date=2029-06-03' \
    --data-urlencode 'city=Torino' --data-urlencode 'country=Italy')"
draft="$(draft_from "$step2_page")"
if grep -q "Step 2 of 3" <<<"$step2_page" && [ -n "$draft" ]; then
    ok "step 1 validates and advances, with its state on the server"
else
    bad "step 1 did not advance to step 2"
fi

review_page="$(curl -s -b "$viewer_jar" -X POST "$BASE$SUBMIT_PATH" \
    --data-urlencode "_token=$(token_from "$step2_page")" \
    --data 'step=2' --data-urlencode "draft=$draft" \
    --data 'has_cfp=1' \
    --data-urlencode 'cfp_url=https://example.org/verify/cfp' \
    --data 'cfp_end_date=2029-04-01' \
    --data "topic=$(sql "select id from category_tag_rows where category_id='topics' and label='Rust'")" \
    --data-urlencode 'description=Submitted by <b id="verify-escape">verify-demo.sh</b>.')"
if grep -q "Step 3 of 3" <<<"$review_page" \
    && grep -q "$SUBMITTED_NAME" <<<"$review_page"; then
    ok "step 2 validates and the review shows the answers back"
else
    bad "step 2 did not reach a review carrying the answers"
fi

done_page="$(curl -s -b "$viewer_jar" -X POST "$BASE$SUBMIT_PATH" \
    --data-urlencode "_token=$(token_from "$review_page")" \
    --data 'step=3' --data-urlencode "draft=$draft")"
if grep -q "not on the site yet" <<<"$done_page"; then
    ok "step 3 confirms, and says the submission is awaiting moderation"
else
    bad "step 3 did not confirm the submission"
fi

# It lands where an editor will find it, and nowhere a visitor will. The member's
# save is unpublished, which no visitor sees, and a timer moves it to Incoming a
# moment later (plugins/ritrovo_forms/src/arrival.rs); cron, once a minute, does
# what a timer missed.
submitted_status="$(sql "select status from item where type='conference' and title='$SUBMITTED_NAME' limit 1")"
if [ "$submitted_status" = "0" ]; then
    ok "the submission is unpublished from the moment it is saved"
else
    bad "right after the submission the conference's status is '${submitted_status:-nothing}', expected 0 (unpublished)"
fi
for _ in $(seq 1 90); do
    submitted_stage="$(sql "select stage_id from item where type='conference' and title='$SUBMITTED_NAME' limit 1")"
    [ "$submitted_stage" = "0193a5a0-0000-7000-8000-000000000002" ] && break
    sleep 1
done
if [ "$submitted_stage" = "0193a5a0-0000-7000-8000-000000000002" ]; then
    ok "the submitted conference is on Incoming"
else
    bad "the submitted conference is on stage '${submitted_stage:-nothing}', expected Incoming"
fi

submitted_author="$(sql "select u.name from item i join users u on u.id = i.author_id where i.type='conference' and i.title='$SUBMITTED_NAME' limit 1")"
if [ "$submitted_author" = "viewer_carol" ]; then
    ok "the submitter is recorded as the author (viewer_carol)"
else
    bad "the submitted conference is authored by '${submitted_author:-nobody}', expected viewer_carol"
fi

# A member's description is text, and the page an editor opens to review it
# prints it as text. The form stores it as a string, and the conference template
# escapes a string description. It once went through render_blocks and rendered
# live (FRICTION.md, G-RENDER-BLOCKS-PASSES-STRINGS-UNSANITIZED, fixed).
submitted_id="$(sql "select id from item where type='conference' and title='$SUBMITTED_NAME' limit 1")"
submitted_page="$(curl -s -b "$editor_jar" "$BASE/item/$submitted_id")"
if grep -q '<b id="verify-escape">' <<<"$submitted_page"; then
    bad "the submitted description's markup rendered raw on /item/$submitted_id for an editor"
elif grep -q '&lt;b id=&quot;verify-escape&quot;&gt;\|&lt;b id=&#34;verify-escape&#34;&gt;\|&lt;b id="verify-escape"&gt;' <<<"$submitted_page"; then
    ok "the submitted description renders as escaped text for an editor"
else
    bad "the submitted description is not on /item/$submitted_id for an editor"
fi

# Step 2 offers the CFP switch, the CFP inputs behind it for the kernel's
# conditional script, and the topics; what was ticked is stored as the type
# declares it: a JSON Boolean, and an array of topics tag uuids (29.1, 36.3).
if grep -q 'name="has_cfp" value="1"' <<<"$step2_page" \
    && grep -q 'data-visible-when-field="has_cfp" data-visible-when-equals="1"' <<<"$step2_page" \
    && grep -q 'name="topic" value=' <<<"$step2_page" \
    && grep -q 'form-states.js' <<<"$step2_page"; then
    ok "step 2 has the CFP switch, the CFP inputs behind it, the topics, and the conditional script"
else
    bad "step 2 lacks the CFP switch, its conditional wrapper, the topics or form-states.js"
fi
submitted_shape="$(sql "select (fields->'field_has_cfp')::text || '/' || (fields->>'field_cfp_url') || '/' || (select string_agg(t.label, ',') from jsonb_array_elements_text(fields->'field_topics') v join category_tag_rows t on t.id::text = v) from item where type='conference' and title='$SUBMITTED_NAME' limit 1")"
if [ "$submitted_shape" = "true/https://example.org/verify/cfp/Rust" ]; then
    ok "the submission stored its CFP switch, CFP and topic as the type declares them"
else
    bad "the submission stored has_cfp/cfp_url/topics as '${submitted_shape:-nothing}', expected true/https://example.org/verify/cfp/Rust"
fi

submitted_lang="$(sql "select coalesce(fields->>'field_language', '') || '/' || coalesce(language, '') from item where type='conference' and title='$SUBMITTED_NAME' limit 1")"
if [ "$submitted_lang" = "en/en" ]; then
    ok "the submitted conference carries its detected language (en)"
else
    bad "the submitted conference's field_language/language is '${submitted_lang:-nothing}', expected en/en"
fi

# A CFP that closes after the conference ends is refused, on the step that
# collects it. This is the brief's rule, enforced where something is allowed to
# say no: ritrovo_cfp's presave tap can only report it
# (FRICTION.md, G-PRESAVE-CANNOT-REFUSE).
bad_start="$(curl -s -b "$viewer_jar" "$BASE$SUBMIT_PATH")"
bad_step2="$(curl -s -b "$viewer_jar" -X POST "$BASE$SUBMIT_PATH" \
    --data-urlencode "_token=$(token_from "$bad_start")" \
    --data 'step=1' --data 'draft=' \
    --data-urlencode 'name=Late CFP Check' \
    --data 'start_date=2029-06-01' --data 'end_date=2029-06-03' \
    --data-urlencode 'country=Italy')"
bad_draft="$(draft_from "$bad_step2")"
refused="$(curl -s -b "$viewer_jar" -X POST "$BASE$SUBMIT_PATH" \
    --data-urlencode "_token=$(token_from "$bad_step2")" \
    --data 'step=2' --data-urlencode "draft=$bad_draft" \
    --data 'has_cfp=1' --data 'cfp_end_date=2029-06-04')"
if grep -q "cannot close after" <<<"$refused"; then
    ok "a CFP closing after the conference ends is refused on step 2"
else
    bad "a CFP closing after the conference ends was accepted"
fi

# And a step posted without a token is refused by the kernel, before the plugin
# is dispatched at all.
notoken="$(curl -s -b "$viewer_jar" -o /dev/null -w '%{http_code}' -X POST "$BASE$SUBMIT_PATH" \
    --data 'step=1' --data 'draft=' --data-urlencode 'name=No Token' \
    --data 'start_date=2029-06-01' --data 'end_date=2029-06-03' \
    --data-urlencode 'country=Italy')"
if [ "$notoken" = "403" ]; then
    ok "a submission step with no CSRF token is 403"
else
    bad "a submission step with no CSRF token answered $notoken, expected 403"
fi

head_ "comments"

# Story 37.1, on the released image, where the kernel's own comment templates
# are the ones the site serves. The host-in-the-loop suite drives the same
# routes but configures no TEMPLATES_DIR, so the rendered thread — the form, the
# depth class, the login prompt — can only be checked here.
#
# What this really checks is `demo/config`: `post comments` belongs to the
# kernel's `trovato_comments` and is granted to the authenticated role, which is a
# thing no role could hold before Trovato 0.103.0 dispatched `tap_perm`.
COMMENT_CONF="$(sql "SELECT id FROM item WHERE type = 'conference' AND status = 1 ORDER BY created LIMIT 1")"

if [ -z "$COMMENT_CONF" ]; then
    bad "no published conference to comment on"
else
    # Matched with `case`, never `printf | grep -q`. Under `pipefail` a `grep -q`
    # that exits on its first match can SIGPIPE the printf still writing a
    # 13KB page, and the pipeline's failure is indistinguishable from "not
    # found" — the same trap that once failed the Italian check for a page that
    # was correct.
    anon_page="$(curl -s "$BASE/item/$COMMENT_CONF")"
    case "$anon_page" in
        *'to post a comment'*) ok "an anonymous visitor is asked to log in rather than shown a form" ;;
        *) bad "an anonymous visitor was not offered the login prompt" ;;
    esac
    case "$anon_page" in
        *'comment-form'*) bad "an anonymous visitor was shown the comment form" ;;
        *) ok "an anonymous visitor is shown no comment form" ;;
    esac

    member_page="$(curl -s -b "$viewer_jar" "$BASE/item/$COMMENT_CONF")"
    case "$member_page" in
        *'comment-form'*) ok "a signed-in member is shown the comment form" ;;
        *) bad "a signed-in member was not shown the comment form; is 'post comments' granted?" ;;
    esac

    # The kernel's comment form posts `_token`, as a plugin route does, since
    # Trovato 76136d04 (it was `_csrf`), and since 0468762 it is a forms
    # pipeline form: a post must also carry the `_form_build_id` it was rendered
    # with, or the kernel redirects to `?comment=error` and writes nothing. Both
    # are read out of the comment form itself, not the first form on the page.
    comment_form_field() {
        printf '%s' "$1" | awk '/id="comment-form"/ { found = 1 } found' \
            | grep -o "name=\"$2\" value=\"[^\"]*\"" | head -1 \
            | sed 's/.*value="\([^"]*\)"/\1/'
    }

    COMMENT_BODY="Verify demo comment $RUN_TAG"
    REPLY_BODY="Verify demo reply $RUN_TAG"

    # Post as viewer_carol with a token from a fresh page. A 429 (the run's API
    # checks share the bucket) waits for the window and posts again.
    post_comment() {
        local code
        for _ in $(seq 1 40); do
            member_page="$(curl -s -b "$viewer_jar" "$BASE/item/$COMMENT_CONF")"
            code="$(curl -s -b "$viewer_jar" -o /dev/null -w '%{http_code}' -X POST "$BASE/api/v1/item/$COMMENT_CONF/comments" \
                --data-urlencode "_token=$(comment_form_field "$member_page" _token)" \
                --data-urlencode "_form_build_id=$(comment_form_field "$member_page" _form_build_id)" \
                --data "parent_id=$1" \
                --data-urlencode "body=$2")"
            [ "$code" = "429" ] || return 0
            sleep 3
        done
    }
    post_comment "" "$COMMENT_BODY"

    parent="$(sql "SELECT id FROM comment WHERE item_id = '$COMMENT_CONF' AND body LIKE '%$COMMENT_BODY%' ORDER BY created DESC LIMIT 1")"
    if [ -n "$parent" ]; then
        ok "a signed-in member's comment is stored"
    else
        bad "a signed-in member's comment was not stored"
    fi

    if [ -n "$parent" ]; then
        post_comment "$parent" "$REPLY_BODY"

        reply_id="$(sql "SELECT id FROM comment WHERE item_id = '$COMMENT_CONF' AND parent_id = '$parent' AND body LIKE '%$REPLY_BODY%' LIMIT 1")"
        reply_depth="$(sql "SELECT depth FROM comment WHERE id = '${reply_id:-00000000-0000-0000-0000-000000000000}'")"
        if [ "$reply_depth" = "1" ]; then
            ok "a reply is nested one level under its parent"
        else
            bad "the reply landed at depth '$reply_depth', expected 1"
        fi

        thread_page="$(curl -s -b "$viewer_jar" "$BASE/item/$COMMENT_CONF")"
        case "$thread_page" in
            *'comment--depth-1'*) ok "the reply renders with the kernel's own depth class" ;;
            *) bad "the reply did not render at depth 1 on the page" ;;
        esac
        case "$thread_page" in
            *"$COMMENT_BODY"*) ok "the comment renders under the conference" ;;
            *) bad "the comment does not render under the conference" ;;
        esac
        case "$thread_page" in
            *"$REPLY_BODY"*) ok "the reply renders under the conference" ;;
            *) bad "the reply does not render under the conference" ;;
        esac
    fi

    # Story 37.2. At 0.102 this screen called require_admin and no grant could
    # reach it (G-ADMIN-SCREENS-ARE-ADMIN-ONLY); at 0.103.0 it asks for
    # `administer comments`, which demo/config grants to the editorial roles.
    moderation_editor="$(code_with "$editor_jar" /admin/content/comments)"
    if [ "$moderation_editor" = "200" ]; then
        ok "editor_alice can open the comment moderation queue"
    else
        bad "the moderation queue answered $moderation_editor to editor_alice, expected 200"
    fi
    moderation_viewer="$(code_with "$viewer_jar" /admin/content/comments)"
    if [ "$moderation_viewer" = "403" ] || [ "$moderation_viewer" = "302" ]; then
        ok "viewer_carol cannot open the comment moderation queue"
    else
        bad "the moderation queue answered $moderation_viewer to viewer_carol, expected 403"
    fi
fi

head_ "subscriptions"

# Story 37.3, and STATUS P8 since A12b: the Subscribe toggle is on the
# conference page itself. ritrovo_notify's tap_item_view renders it, Ritrovo's
# conference template places it (from `plugin_output`, Trovato c8d1883), and
# the button submits a hidden form page.html renders with the page's own CSRF
# token, because a view tap is given none (FRICTION.md,
# G-VIEW-TAP-HAS-NO-CSRF-TOKEN). A plain form post; no JavaScript.
viewer_uid="$(sql "SELECT id FROM users WHERE name = 'viewer_carol'")"
SUBS_PATH="/subscriptions/$viewer_uid"

subs_anon="$(code "$SUBS_PATH")"
if [ "$subs_anon" = "401" ]; then
    ok "$SUBS_PATH is 401 to an anonymous visitor"
else
    bad "$SUBS_PATH answered $subs_anon to an anonymous visitor, expected 401"
fi

conf_page="$(curl -s "$BASE/item/$COMMENT_CONF")"
case "$conf_page" in
    *'ritrovo-subscribe__button'*|*'ritrovo-subscription-form'*) bad "a subscribe control reached an anonymous conference page" ;;
    *'>Sign in to subscribe</a>'*) ok "an anonymous visitor is offered a sign in link on the conference page, and no subscribe control" ;;
    *) bad "an anonymous visitor was offered neither a sign in link nor nothing on the conference page" ;;
esac

subs_page="$(curl -s -b "$viewer_jar" "$BASE$SUBS_PATH?conference=$COMMENT_CONF")"
case "$subs_page" in
    *'>Subscribe'*) ok "a signed-in member is offered the Subscribe control on their own page too" ;;
    *) bad "a signed-in member was not offered the Subscribe control" ;;
esac
case "$subs_page" in
    *'Nothing is emailed'*|*'no way to send mail'*) bad "the subscriptions page still says nothing is mailed" ;;
    *'name="mode" value="each" checked'*|*'name="mode" value="daily" checked'*) ok "the subscriptions page offers the delivery preference (each comment or a daily digest)" ;;
    *) bad "the subscriptions page offers no delivery preference" ;;
esac

curl -s -b "$viewer_jar" -o /dev/null -X POST "$BASE$SUBS_PATH/subscribe" \
    --data-urlencode "_token=$(token_from "$subs_page")" \
    --data "item_id=$COMMENT_CONF"

subscribed="$(sql "SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE user_id = '$viewer_uid' AND item_id = '$COMMENT_CONF'")"
if [ "$subscribed" = "1" ]; then
    ok "the subscription lands in ritrovo_notify's own table"
else
    bad "the subscription did not land; ritrovo_notify_subscription holds $subscribed row(s)"
fi

subs_page="$(curl -s -b "$viewer_jar" "$BASE$SUBS_PATH")"
case "$subs_page" in
    *'>Unsubscribe'*) ok "the list offers Unsubscribe for a conference already followed" ;;
    *) bad "the list did not offer Unsubscribe" ;;
esac

# One member's list is not another's.
other_uid="$(sql "SELECT id FROM users WHERE name = 'editor_alice'")"
subs_other="$(code_with "$viewer_jar" "/subscriptions/$other_uid")"
if [ "$subs_other" = "403" ]; then
    ok "another member's subscription list is 403"
else
    bad "another member's list answered $subs_other, expected 403"
fi

curl -s -b "$viewer_jar" -o /dev/null -X POST "$BASE$SUBS_PATH/unsubscribe" \
    --data-urlencode "_token=$(token_from "$subs_page")" \
    --data "item_id=$COMMENT_CONF"

still="$(sql "SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE user_id = '$viewer_uid' AND item_id = '$COMMENT_CONF'")"
if [ "$still" = "0" ]; then
    ok "unsubscribing removes the row"
else
    bad "the subscription survived unsubscribing; $still row(s) left"
fi

# The permission the routes are gated on is one the kernel knows about, which is
# the 0.103.0 change this whole plugin waited on.
declared="$(sql "SELECT plugin FROM plugin_permission WHERE name = 'manage own subscriptions'")"
if [ "$declared" = "ritrovo_notify" ]; then
    ok "tap_perm's declaration reached the kernel's plugin_permission table"
else
    bad "'manage own subscriptions' is declared by '$declared', expected ritrovo_notify"
fi

head_ "the Subscribe toggle, comment notices and the daily digest (A12b)"

# P8, D12, 37.6, P11 and P12 on the real demo, with the mail read back out of
# the demo's mail catcher, Mailpit, through its API.
#
# editor_alice and viewer_carol subscribe from a Live conference's own page;
# publisher_bob does too and chooses the daily digest on his subscriptions
# page. viewer_carol comments. Then: alice is mailed the comment at once, carol
# (the commenter) is not, and bob's notice is stored. bob's notice is then made
# a day old, as tomorrow would make it, and two cron calls at once send him
# exactly one digest that lists it.
#
# The conference is a Live one none of the three already follows, so the
# cleanup's unsubscribes undo exactly what this run did.
MAILPIT="${MAILPIT_URL:-http://localhost:${RITROVO_MAILPIT_PORT:-8025}}"
CRON_KEY="${CRON_KEY:-ritrovo-demo-cron-key}"
alice_uid="$(sql "SELECT id FROM users WHERE name = 'editor_alice'")"
bob_uid="$(sql "SELECT id FROM users WHERE name = 'publisher_bob'")"
carol_uid="$viewer_uid"
NOTIFY_CONF="$(sql "SELECT id FROM item WHERE type = 'conference' AND status = 1 AND stage_id = '$LIVE_STAGE' AND id NOT IN (SELECT item_id FROM ritrovo_notify_subscription WHERE user_id IN ('${alice_uid:-$NO_UUID}','${bob_uid:-$NO_UUID}','${carol_uid:-$NO_UUID}')) ORDER BY created LIMIT 1")"
NOTIFY_TITLE="$(sql_text "SELECT title FROM item WHERE id = '${NOTIFY_CONF:-$NO_UUID}'")"
bob_mode_before="$(sql "SELECT mode FROM ritrovo_notify_preference WHERE user_id = '${bob_uid:-$NO_UUID}'")"
# publisher_bob is a shared demo account: what he had before these checks is
# put back after them. Today's digest marker (0 or 1), and the notices already
# stored for his digest, which are held out of this run's digest and returned.
bob_marked_today_before="$(sql "SELECT COUNT(*) FROM ritrovo_notify_digest_sent WHERE user_id = '${bob_uid:-$NO_UUID}' AND day = (now() AT TIME ZONE 'UTC')::date")"
bob_held=""
NOTICE_BODY="Verify demo notice $RUN_TAG"
notice_comment=""
notify_subscribed=""

# The Mailpit API: how many messages match a search, and the text of the first.
mailpit_count() {
    curl -s -G "$MAILPIT/api/v1/search" --data-urlencode "query=$1" \
        | sed -n 's/.*"messages_count":\([0-9]*\).*/\1/p' | head -1
}
mailpit_first_text() {
    local id
    id="$(curl -s -G "$MAILPIT/api/v1/search" --data-urlencode "query=$1" \
        | grep -o '"ID":"[^"]*"' | head -1 | sed 's/"ID":"//; s/"//')"
    [ -n "$id" ] && curl -s "$MAILPIT/api/v1/message/$id" | sed -n 's/.*"Text":"\(.*\)","HTML".*/\1/p' | sed 's/\\n/\n/g; s/\\r//g; s/\\"/"/g'
}
# Poll until a search matches at least once, poking cron so the queue drains.
wait_for_mail() {
    for _ in $(seq 1 60); do
        [ "$(mailpit_count "$1")" -ge 1 ] 2>/dev/null && return 0
        curl -s -o /dev/null -X POST "$BASE/cron/$CRON_KEY"
        sleep 3
    done
    return 1
}
# One field of the kernel's comment form on a page (as the comments section
# reads it), defined here too so this section stands on its own.
notice_comment_field() {
    printf '%s' "$1" | awk '/id="comment-form"/ { found = 1 } found' \
        | grep -o "name=\"$2\" value=\"[^\"]*\"" | head -1 \
        | sed 's/.*value="\([^"]*\)"/\1/'
}
# The hidden form page.html renders for the toggle, and the toggle's button.
page_form_token() { printf '%s' "$1" | awk '/id="ritrovo-subscription-form"/ { found = 1 } found' | grep -o 'name="_token" value="[^"]*"' | head -1 | sed 's/.*value="\([^"]*\)"/\1/'; }
toggle_action() { printf '%s' "$1" | grep -o 'form="ritrovo-subscription-form" formaction="[^"]*"' | head -1 | sed 's/.*formaction="\([^"]*\)"/\1/; s|&#x2F;|/|g'; }
toggle_label() { printf '%s' "$1" | grep -o 'class="ritrovo-subscribe__button">[A-Za-z]*</button>' | head -1 | sed 's/.*">\([A-Za-z]*\)<.*/\1/'; }

mailpit_ready="$(curl -s -o /dev/null -w '%{http_code}' "$MAILPIT/api/v1/messages?limit=1")"
if [ "$mailpit_ready" = "200" ]; then
    ok "Mailpit's API answers at $MAILPIT"
else
    bad "Mailpit's API answered $mailpit_ready at $MAILPIT"
fi

if [ -z "$NOTIFY_CONF" ] || [ -z "$alice_uid" ] || [ -z "$bob_uid" ] || [ -z "$carol_uid" ]; then
    bad "no Live conference and demo accounts to check notices with (conference '$NOTIFY_CONF')"
else
    # Subscribe each from the conference page, the way a browser does: the
    # button's formaction, the hidden form's token and item_id.
    notify_subscribed=1
    for account in "alice:$editor_jar:$alice_uid" "bob:$publisher_jar:$bob_uid" "carol:$viewer_jar:$carol_uid"; do
        who="${account%%:*}"; rest="${account#*:}"; jar="${rest%%:*}"; uid="${rest#*:}"
        page="$(curl -s -b "$jar" "$BASE/item/$NOTIFY_CONF")"
        before="$(toggle_label "$page")"
        action="$(toggle_action "$page")"
        curl -s -b "$jar" -o /dev/null -X POST "$BASE$action" \
            --data-urlencode "_token=$(page_form_token "$page")" \
            --data "item_id=$NOTIFY_CONF" --data "return=item"
        after="$(toggle_label "$(curl -s -b "$jar" "$BASE/item/$NOTIFY_CONF")")"
        rows="$(sql "SELECT COUNT(*) FROM ritrovo_notify_subscription WHERE user_id = '$uid' AND item_id = '$NOTIFY_CONF'")"
        if [ "$before" = "Subscribe" ] && [ "$after" = "Unsubscribe" ] && [ "$rows" = "1" ]; then
            ok "$who subscribes from the conference page: the toggle read Subscribe, then Unsubscribe, and the row landed"
        else
            bad "$who's toggle read '$before' then '$after' with $rows row(s); expected Subscribe, Unsubscribe and 1"
        fi
    done

    # D12: the front page lists the member's own subscriptions.
    alice_front="$(curl -s -b "$editor_jar" "$BASE/" | tr '\n' ' ')"
    alice_tile="$(printf '%s' "$alice_front" | grep -o 'tile--my_subscriptions.*' | sed 's#</div> </div>.*##')"
    if [[ "$alice_tile" == *"href=\"/item/$NOTIFY_CONF\""* ]]; then
        ok "the front page's My Subscriptions tile lists $NOTIFY_TITLE for editor_alice"
    else
        bad "editor_alice's My Subscriptions tile does not list $NOTIFY_CONF"
    fi
    carol_front="$(curl -s -b "$viewer_jar" "$BASE/" | tr '\n' ' ')"
    carol_tile="$(printf '%s' "$carol_front" | grep -o 'tile--my_subscriptions.*' | sed 's#</div> </div>.*##')"
    if [[ "$carol_tile" == *"/subscriptions/$carol_uid"* ]] && [[ "$carol_tile" != *"/subscriptions/$alice_uid"* ]]; then
        ok "each member's tile is their own (viewer_carol's links her list, not editor_alice's)"
    else
        bad "viewer_carol's My Subscriptions tile is not her own"
    fi

    # bob chooses the daily digest on his own page.
    bob_page="$(curl -s -b "$publisher_jar" "$BASE/subscriptions/$bob_uid")"
    curl -s -b "$publisher_jar" -o /dev/null -X POST "$BASE/subscriptions/$bob_uid/preference" \
        --data-urlencode "_token=$(token_from "$bob_page")" --data "mode=daily"
    if [ "$(sql "SELECT mode FROM ritrovo_notify_preference WHERE user_id = '$bob_uid'")" = "daily" ]; then
        ok "publisher_bob chooses the daily digest on his subscriptions page"
    else
        bad "publisher_bob's daily digest preference was not stored"
    fi
    # A digest already claimed for bob today would hold this run's back until
    # tomorrow, so today's claim (and only today's) is lifted for the run and
    # put back after it. Notices already stored for bob are held out of this
    # run's digest (marked sent, which the digest never reads, and tagged with
    # this run) and returned unsent after it.
    sql "DELETE FROM ritrovo_notify_digest_sent WHERE user_id = '$bob_uid' AND day = (now() AT TIME ZONE 'UTC')::date" >/dev/null
    bob_held="$(sql "SELECT COUNT(*) FROM pending_notifications WHERE user_id = '$bob_uid' AND NOT sent")"
    sql "UPDATE pending_notifications SET sent = TRUE, payload = payload || jsonb_build_object('verify_demo_held', '$RUN_TAG') WHERE user_id = '$bob_uid' AND NOT sent" >/dev/null

    # 37.6: carol comments.
    for _ in $(seq 1 40); do
        page="$(curl -s -b "$viewer_jar" "$BASE/item/$NOTIFY_CONF")"
        posted="$(curl -s -b "$viewer_jar" -o /dev/null -w '%{http_code}' -X POST "$BASE/api/v1/item/$NOTIFY_CONF/comments" \
            --data-urlencode "_token=$(notice_comment_field "$page" _token)" \
            --data-urlencode "_form_build_id=$(notice_comment_field "$page" _form_build_id)" \
            --data "parent_id=" --data-urlencode "body=$NOTICE_BODY")"
        [ "$posted" = "429" ] || break
        sleep 3
    done
    notice_comment="$(sql "SELECT id FROM comment WHERE item_id = '$NOTIFY_CONF' AND body LIKE '%$NOTICE_BODY%' LIMIT 1")"
    queued="$(sql "SELECT COUNT(*) FROM plugin_queue WHERE plugin_name = 'ritrovo_notify' AND payload->>'comment_id' = '${notice_comment:-$NO_UUID}'")"
    if [ -n "$notice_comment" ]; then
        ok "viewer_carol's comment on $NOTIFY_TITLE is stored ($queued notice job(s) queued before the first drain)"
    else
        bad "viewer_carol's comment on $NOTIFY_CONF was not stored"
    fi

    # P11, "each comment": alice's mail, read back from Mailpit.
    alice_mail="$(sql_text "SELECT mail FROM users WHERE id = '$alice_uid'")"
    carol_mail="$(sql_text "SELECT mail FROM users WHERE id = '$carol_uid'")"
    bob_mail="$(sql_text "SELECT mail FROM users WHERE id = '$bob_uid'")"
    if wait_for_mail "to:$alice_mail \"$RUN_TAG\""; then
        text="$(mailpit_first_text "to:$alice_mail \"$RUN_TAG\"")"
        subject_ok="$(mailpit_count "to:$alice_mail subject:\"New comment on\" \"$RUN_TAG\"")"
        if [[ "$text" == *"commented on $NOTIFY_TITLE"* ]] && [[ "$text" == *"$NOTICE_BODY"* ]] \
            && [[ "$text" == *"/item/$NOTIFY_CONF#comment-$notice_comment"* ]] && [ "$subject_ok" = "1" ]; then
            ok "editor_alice is mailed the comment at once: Mailpit shows 'New comment on $NOTIFY_TITLE' quoting it, with its link"
        else
            bad "editor_alice's notice does not name the conference and the comment, or is not one mail (subject matches: ${subject_ok:-none}; comment $notice_comment): $(printf '%s' "$text" | head -c 300)"
        fi
    else
        bad "no comment notice reached editor_alice in Mailpit within 180 s"
    fi
    if [ "$(mailpit_count "to:$carol_mail \"$RUN_TAG\"")" = "0" ]; then
        ok "viewer_carol, who wrote the comment, is not mailed about it"
    else
        bad "viewer_carol was mailed about her own comment"
    fi

    # P11, "daily digest": bob's notice is stored, not mailed.
    stored="$(sql "SELECT COUNT(*) FROM pending_notifications WHERE user_id = '$bob_uid' AND payload->>'comment_id' = '${notice_comment:-$NO_UUID}'")"
    if [ "$stored" = "1" ] && [ "$(mailpit_count "to:$bob_mail \"$RUN_TAG\"")" = "0" ]; then
        ok "publisher_bob's notice is stored for his digest and not mailed"
    else
        bad "publisher_bob's notice: $stored stored, expected 1 and no mail"
    fi

    # P12: made a day old, then two cron calls at once.
    sql "UPDATE pending_notifications SET created = created - 86400 WHERE user_id = '$bob_uid' AND payload->>'comment_id' = '${notice_comment:-$NO_UUID}'" >/dev/null
    curl -s -o /dev/null -X POST "$BASE/cron/$CRON_KEY" &
    curl -s -o /dev/null -X POST "$BASE/cron/$CRON_KEY" &
    wait
    if wait_for_mail "to:$bob_mail subject:\"Your Ritrovo digest\" \"$RUN_TAG\""; then
        text="$(mailpit_first_text "to:$bob_mail subject:\"Your Ritrovo digest\" \"$RUN_TAG\"")"
        if [[ "$text" == *"commented on $NOTIFY_TITLE"* ]] && [[ "$text" == *"$NOTICE_BODY"* ]]; then
            ok "publisher_bob's daily digest arrives in Mailpit and lists the comment on $NOTIFY_TITLE"
        else
            bad "publisher_bob's digest does not list the comment: $(printf '%s' "$text" | head -c 300)"
        fi
    else
        bad "no digest reached publisher_bob in Mailpit within 180 s"
    fi
    # Two more calls, and a wait past the mail worker's poll: still one.
    curl -s -o /dev/null -X POST "$BASE/cron/$CRON_KEY"
    curl -s -o /dev/null -X POST "$BASE/cron/$CRON_KEY"
    sleep 8
    digests="$(mailpit_count "to:$bob_mail subject:\"Your Ritrovo digest\" \"$RUN_TAG\"")"
    cleared="$(sql "SELECT COUNT(*) FROM pending_notifications WHERE user_id = '$bob_uid' AND payload->>'comment_id' = '${notice_comment:-$NO_UUID}'")"
    marked="$(sql "SELECT COUNT(*) FROM ritrovo_notify_digest_sent WHERE user_id = '$bob_uid' AND day = (now() AT TIME ZONE 'UTC')::date")"
    if [ "$digests" = "1" ] && [ "$cleared" = "0" ] && [ "$marked" = "1" ]; then
        ok "four cron calls, two of them at once, sent one digest, cleared the notice and marked the day sent"
    else
        bad "the digest is not once a day: $digests digest(s), $cleared notice(s) left, $marked marker(s)"
    fi
fi

head_ "translations"

# A8: content in two languages through the kernel's own translation model. The
# Italian seed is fifteen conferences written in English with an
# item_translation row each in Italian; the kernel overlays the row under /it/.
#
# The conference used is fixed by the seed: its two titles differ, so a page
# showing one or the other says which language it rendered in.
TR_ID="37c34d73-22b2-43ab-ae98-611aeed7a1c0"
TR_EN="National Testing Day 2026"
TR_IT="Giornata Nazionale del Testing 2026"
TR_ALIAS_EN="/conferences/national-testing-day-2026"
TR_ALIAS_IT="/it/conferenze/giornata-nazionale-del-testing-2026"
html_lang() { printf '%s' "$1" | grep -o '<html lang="[^"]*"' | head -1 | sed 's/.*lang="//; s/"//'; }
title_of() { printf '%s' "$1" | sed -n 's/.*<h1 class="item__title">\([^<]*\)<\/h1>.*/\1/p' | head -1; }

translations="$(sql "select count(*) from item_translation t join item i on i.id = t.item_id where i.type = 'conference'")"
if [ -n "$translations" ]; then
    if [ "$translations" -ge 15 ]; then
        ok "$translations conference translation(s) in item_translation (the seed ships 15)"
    else
        bad "only ${translations} conference translation(s) in item_translation; the seed ships 15"
    fi
fi
leftover="$(sql "select count(*) from item where type='conference' and (fields ? 'primary_language' or fields ? 'translation_status' or jsonb_typeof(fields->'field_description') = 'object')")"
if [ -n "$leftover" ]; then
    if [ "$leftover" = "0" ]; then
        ok "no conference carries the old two-languages-in-one-field shape"
    else
        bad "$leftover conference(s) still carry primary_language, translation_status or a per-language description"
    fi
fi

en_page="$(curl -s "$BASE/item/$TR_ID")"
it_page="$(curl -s "$BASE/it/item/$TR_ID")"
if [ "$(title_of "$en_page")" = "$TR_EN" ] && [ "$(html_lang "$en_page")" = "en" ]; then
    ok "/item/$TR_ID renders \"$TR_EN\" with lang=\"en\""
else
    bad "/item/$TR_ID rendered \"$(title_of "$en_page")\" with lang=\"$(html_lang "$en_page")\", want \"$TR_EN\" / en"
fi
if [ "$(title_of "$it_page")" = "$TR_IT" ] && [ "$(html_lang "$it_page")" = "it" ]; then
    ok "/it/item/$TR_ID renders its translation \"$TR_IT\" with lang=\"it\""
else
    bad "/it/item/$TR_ID rendered \"$(title_of "$it_page")\" with lang=\"$(html_lang "$it_page")\", want \"$TR_IT\" / it"
fi
if [[ "$it_page" == *'Sessioni su test automation'* ]] && [[ "$en_page" == *'Sessions on test automation'* ]]; then
    ok "the description is translated too, not only the title"
else
    bad "the description did not follow the language (English page or Italian page shows the wrong text)"
fi

alias_en="$(curl -s "$BASE$TR_ALIAS_EN")"
alias_it="$(curl -s "$BASE$TR_ALIAS_IT")"
if [ "$(title_of "$alias_en")" = "$TR_EN" ]; then
    ok "$TR_ALIAS_EN resolves to the conference"
else
    bad "$TR_ALIAS_EN did not resolve to \"$TR_EN\" (got \"$(title_of "$alias_en")\")"
fi
if [ "$(title_of "$alias_it")" = "$TR_IT" ] && [ "$(html_lang "$alias_it")" = "it" ]; then
    ok "$TR_ALIAS_IT resolves to the conference, in Italian"
else
    bad "$TR_ALIAS_IT did not resolve to \"$TR_IT\" in Italian (got \"$(title_of "$alias_it")\", lang=\"$(html_lang "$alias_it")\")"
fi

# The switcher, followed both ways from the English alias: it must offer the
# other language only, and the round trip must land back on the same item.
switch_href() { printf '%s' "$1" | sed -n "s/.*href=\"\\([^\"]*\\)\"[^>]*class=\"lang-switcher__link lang-switcher__link--$2\".*/\\1/p" | head -1; }
to_it="$(switch_href "$alias_en" it)"
if [ -z "$to_it" ]; then
    bad "the English page offers no switcher link to Italian"
elif [ -n "$(switch_href "$alias_en" en)" ]; then
    bad "the English page's switcher offers English, the language it is already in"
else
    via_it="$(curl -s "$BASE$to_it")"
    back="$(switch_href "$via_it" en)"
    via_en="$(curl -s "$BASE$back")"
    if [ "$(title_of "$via_it")" = "$TR_IT" ] && [ -n "$back" ] && [ "$(title_of "$via_en")" = "$TR_EN" ] \
        && [ -z "$(switch_href "$via_it" it)" ]; then
        ok "switcher round trip: $TR_ALIAS_EN -> $to_it -> $back, the same conference both ways"
    else
        bad "switcher round trip broke: $to_it gave \"$(title_of "$via_it")\", back link \"$back\" gave \"$(title_of "$via_en")\""
    fi
fi

# The listing pages under /it/ are in Italian, the topics page included: until
# Trovato caef9bf1 it ignored the request language (FRICTION.md,
# G-TOPICS-PAGE-IGNORES-LANGUAGE, fixed), and this only reported it.
for path in /it/relatori /it/argomenti; do
    listing_lang="$(html_lang "$(curl -s "$BASE$path")")"
    if [ "$listing_lang" = "it" ]; then
        ok "$path renders lang=\"it\""
    else
        bad "$path renders lang=\"$listing_lang\", expected it"
    fi
done

# A translated conference on the /it/ listing shows its Italian description. Until
# Trovato d785e91f the original's fields won (FRICTION.md,
# G-GATHER-TRANSLATION-MERGE-IS-BACKWARDS, fixed). Which seeded conference is
# still upcoming changes with the date, so one off the first page is a note.
it_listing="$(curl -s "$BASE/it/conferenze")"
listed_tr="$(sql_text "select t.item_id || '|' || left(t.fields->'field_description'->0->'data'->>'text', 40) || '|' || left(i.fields->'field_description'->0->'data'->>'text', 40) from item_translation t join item i on i.id = t.item_id where t.language = 'it' and i.stage_id = '0193a5a0-0000-7000-8000-000000000001' and i.fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') order by i.fields->>'field_start_date' limit 1")"
if [ -n "$listed_tr" ]; then
    lt_id="${listed_tr%%|*}"; lt_rest="${listed_tr#*|}"; lt_it="${lt_rest%%|*}"; lt_en="${lt_rest#*|}"
    if grep -qF "$lt_it" <<<"$it_listing"; then
        ok "/it/conferenze shows the Italian description of $lt_id"
    elif grep -qF "$lt_en" <<<"$it_listing"; then
        bad "/it/conferenze shows the ORIGINAL description of translated $lt_id"
    else
        note "translated $lt_id is not on the first page of /it/conferenze"
    fi
fi

# The translation queue: refused to a visitor, refused to a signed-in reader,
# served to an editor. Anonymous is 401 rather than 403 for the same reason as
# the editorial queue above: the kernel answers UNAUTHORIZED when there is no
# session at all.
QUEUE_PATH="/admin/content/ritrovo-translate/translations"
q_anon="$(code "$QUEUE_PATH")"
q_viewer="$(code_with "$viewer_jar" "$QUEUE_PATH")"
q_editor="$(code_with "$editor_jar" "$QUEUE_PATH")"
if [ "$q_anon" = "401" ] && [ "$q_viewer" = "403" ] && [ "$q_editor" = "200" ]; then
    ok "$QUEUE_PATH — anonymous $q_anon, viewer $q_viewer, editor $q_editor"
else
    bad "$QUEUE_PATH — anonymous $q_anon, viewer $q_viewer, editor $q_editor (want 401 / 403 / 200)"
fi

# The workflow end to end, as editor_alice: take the first conference off the
# queue, open the kernel's translate screen it links to, save a translation
# there, see it render under the prefix and leave the queue, then delete it
# through the kernel's own delete route so the demo is left as it was found.
queue_page="$(curl -s -b "$editor_jar" "$BASE$QUEUE_PATH")"
# In the admin layout, not served bare: the kernel wraps a plugin page under
# /admin in its own admin template (FRICTION.md,
# G-THEMED-PLUGIN-PAGE-UNDER-ADMIN-RENDERS-UNWRAPPED, fixed).
# The admin shell's content region is `admin-main` since Trovato 10c407d (B199);
# it was `admin-content`.
if grep -q 'class="admin-main"' <<<"$queue_page"; then
    ok "the queue renders inside the admin layout"
else
    bad "the queue was served without the admin layout"
fi
translate_href="$(printf '%s' "$queue_page" | sed -n 's/.*class="translation-queue__translate" *href="\([^"]*\)".*/\1/p' | head -1)"
if [ -z "$translate_href" ]; then
    bad "the translation queue lists nothing to translate (no upcoming conference without one?)"
else
    q_id="$(printf '%s' "$translate_href" | sed 's#/admin/content/\([^/]*\)/translate/.*#\1#')"
    q_lang="${translate_href##*/}"
    prefix="/$q_lang"; [ "$q_lang" = "en" ] && prefix=""
    screen="$(curl -s -b "$editor_jar" -c "$editor_jar" "$BASE$translate_href")"
    if [[ "$screen" == *'name="title"'* ]]; then
        ok "the queue links the kernel's translate screen, and it renders for an editor ($translate_href)"
    else
        bad "the kernel's translate screen at $translate_href did not render a form for the editor"
    fi
    marker="Verifica traduzione $(date +%s)"
    saved="$(curl -s -b "$editor_jar" -c "$editor_jar" -o /dev/null -w '%{http_code}' -X POST "$BASE$translate_href" \
        --data-urlencode "_token=$(token_from "$screen")" \
        --data-urlencode "_form_build_id=$(printf '%s' "$screen" | sed -n 's/.*name="_form_build_id" value="\([^"]*\)".*/\1/p' | head -1)" \
        --data-urlencode "title=$marker")"
    # As the editor: the queue lists conferences on every stage, and one on
    # Incoming or Curated is 404 to a visitor by design.
    shown="$(title_of "$(curl -s -b "$editor_jar" "$BASE$prefix/item/$q_id")")"
    still_queued="$(curl -s -b "$editor_jar" "$BASE$QUEUE_PATH" | grep -c "data-item=\"$q_id\"" || true)"
    if [ "$saved" = "303" ] && { [ "$shown" = "$marker" ] || [ "$q_lang" = "en" ]; } && [ "$still_queued" = "0" ]; then
        ok "saved through the kernel screen: $prefix/item/$q_id renders it and the queue drops the conference"
    else
        bad "translate-and-save: POST answered $saved, $prefix/item/$q_id shows \"$shown\", still queued: $still_queued"
    fi
    # The delete form is on the translate screen itself, below the save form,
    # once a translation exists. Its fields are read from that form (the one
    # whose action ends in delete?confirm; the forms pipeline writes the
    # action's slashes as &#x2F;): its `_token`, and since Trovato 37f92eb
    # (B83c) its `_form_build_id` too, for the form is then on the forms
    # pipeline (routes/admin_translation.rs, delete_form_for and
    # translation_delete's admin_form::check).
    delete_screen="$(curl -s -b "$editor_jar" -c "$editor_jar" "$BASE$translate_href")"
    delete_form_field() {
        printf '%s' "$delete_screen" | awk '/delete\?confirm/ { found = 1 } found' \
            | grep -o "name=\"$1\" value=\"[^\"]*\"" | head -1 \
            | sed 's/.*value="\([^"]*\)"/\1/'
    }
    delete_token="$(delete_form_field _token)"
    delete_build="$(delete_form_field _form_build_id)"
    curl -s -b "$editor_jar" -c "$editor_jar" -o /dev/null -X POST "$BASE$translate_href/delete" \
        --data-urlencode "_token=$delete_token" \
        ${delete_build:+--data-urlencode "_form_build_id=$delete_build"}
    remaining="$(sql "select count(*) from item_translation where item_id = '$q_id' and language = '$q_lang'")"
    [ -n "$remaining" ] && [ "$remaining" != "0" ] && bad "the verification translation of $q_id was not deleted"
fi

translate_perm="$(sql "select count(*) from role_permissions rp join roles r on r.id = rp.role_id where r.machine_name = 'editor' and rp.permission = 'translate content'")"
if [ -n "$translate_perm" ]; then
    if [ "$translate_perm" = "1" ]; then ok "the editor role holds translate content"; else bad "the editor role does not hold translate content"; fi
fi

head_ "the JSON API"

# docs/API.md, checked against the running site. /api/v1/conferences is a URL
# alias onto the listing's own gather and /api/v1/search is the kernel's, both
# asked anonymously here unless it says otherwise. One conference and the topic
# tree are ritrovo_importer's tools at /api/v1/tools/{name}, which the kernel
# answers only for a signed in member or an API token.
CONFERENCE_TOOL="ritrovo_importer_conference_get"
TOPICS_TOOL="ritrovo_importer_topics_list"
csrf_of() { curl -s -b "$1" "$BASE/user/profile" | sed -n 's/.*name="csrf-token" content="\([^"]*\)".*/\1/p' | head -1; }
# Call a tool with a member's session: the answer, then its status on a line of
# its own. $1 is the cookie jar, $2 the tool, $3 the input. The kernel's CSRF
# token is single use, so each call reads a fresh one.
tool_as() {
    curl -s -w '\n%{http_code}' -b "$1" -X POST "$BASE/api/v1/tools/$2" \
        -H 'Content-Type: application/json' -H "X-CSRF-Token: $(csrf_of "$1")" -d "$3"
}
# The same with an API token, or anonymously when $1 is empty.
tool_with_token() {
    curl -s -w '\n%{http_code}' -X POST "$BASE/api/v1/tools/$2" \
        -H 'Content-Type: application/json' ${1:+-H "Authorization: Bearer $1"} -d "$3"
}
# A refusal without the request id the kernel stamps on every one.
refusal_of() { printf '%s' "$1" | sed 's/"request_id":"[^"]*"/"request_id":""/'; }
LIVE_STAGE="0193a5a0-0000-7000-8000-000000000001"
INCOMING_STAGE="0193a5a0-0000-7000-8000-000000000002"
total_of() { printf '%s' "$1" | grep -o '"total":[0-9]*' | head -1 | sed 's/.*://'; }
per_page_of() { printf '%s' "$1" | grep -o '"per_page":[0-9]*' | head -1 | sed 's/.*://'; }
# Every list is {data, total, page, per_page} since the kernel's one API
# convention, with no `total_pages`, so the page count is worked out.
pages_of() {
    t="$(total_of "$1")"
    k="$(per_page_of "$1")"
    if [ -n "$t" ] && [ -n "$k" ] && [ "$k" -gt 0 ]; then
        echo $(((t + k - 1) / k))
    fi
}
# Every page of a list request, concatenated. $1 is the path with its query.
all_pages() {
    first="$(curl -s "$BASE$1")"
    printf '%s' "$first"
    n="$(pages_of "$first")"
    p=2
    while [ -n "$n" ] && [ "$p" -le "$n" ]; do
        case "$1" in *\?*) sep='&' ;; *) sep='?' ;; esac
        curl -s "$BASE$1${sep}page=$p"
        p=$((p + 1))
    done
}

api_type="$(curl -s -o /dev/null -w '%{http_code} %{content_type}' "$BASE/api/v1/conferences")"
api_list="$(curl -s "$BASE/api/v1/conferences")"
api_total="$(total_of "$api_list")"
case "$api_type" in
    "200 application/json"*)
        if [ -n "$api_total" ] && [ "$api_total" -gt 0 ]; then
            ok "/api/v1/conferences answers JSON with $api_total upcoming conference(s)"
        else
            bad "/api/v1/conferences answered JSON with no conferences in it"
        fi ;;
    *) bad "/api/v1/conferences answered '$api_type', expected 200 application/json" ;;
esac

listed_upcoming="$(sql "select count(*) from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD')")"
if [ -n "$listed_upcoming" ] && [ "$api_total" = "$listed_upcoming" ]; then
    ok "it lists exactly the Live upcoming conferences ($listed_upcoming)"
else
    bad "/api/v1/conferences lists ${api_total:-nothing}; the database has ${listed_upcoming:-?} Live upcoming"
fi

api_all="$(all_pages /api/v1/conferences)"
other_stages="$(printf '%s' "$api_all" | grep -o '"stage_id":"[^"]*"' | grep -vc "$LIVE_STAGE")"
if [ "$other_stages" = "0" ]; then
    ok "every conference it lists is Live"
else
    bad "$other_stages conference(s) on /api/v1/conferences are not Live"
fi

# The proof that matters: a non-Live conference that WOULD match is absent.
hidden_id="$(sql "select id from item where type='conference' and stage_id='$INCOMING_STAGE' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') order by fields->>'field_start_date' limit 1")"
if [ -z "$hidden_id" ]; then
    bad "no upcoming Incoming conference to prove the API withholds"
else
    if grep -q "$hidden_id" <<<"$api_all"; then
        bad "Incoming conference $hidden_id is on /api/v1/conferences for an anonymous caller"
    else
        ok "an upcoming Incoming conference ($hidden_id) is absent from every page"
    fi
    # A stage the caller may not read (`use stages`) is answered from Live, not
    # refused: the same conferences as no stage at all, and never the hidden one.
    staged="$(curl -s "$BASE/api/v1/conferences?stage=$INCOMING_STAGE")"
    if [ "$(total_of "$staged")" = "$api_total" ] && ! grep -q "$hidden_id" <<<"$staged"; then
        ok "asking for the Incoming stage anonymously is answered from Live ($api_total)"
    else
        bad "?stage=Incoming answered $(total_of "$staged") conference(s) to an anonymous caller, want Live's $api_total without $hidden_id"
    fi
    hidden_answer="$(tool_as "$viewer_jar" "$CONFERENCE_TOOL" "{\"id\":\"$hidden_id\"}")"
    missing_answer="$(tool_as "$viewer_jar" "$CONFERENCE_TOOL" '{"id":"00000000-0000-0000-0000-00000000dead"}')"
    if [ "${hidden_answer##*$'\n'}" = "404" ] && [[ "$hidden_answer" == *'"code":"not_found"'* ]] \
        && [ "$(refusal_of "$hidden_answer")" = "$(refusal_of "$missing_answer")" ]; then
        ok "$CONFERENCE_TOOL answers a member the same 404 not_found for that Incoming conference and for an id nothing has"
    else
        bad "$CONFERENCE_TOOL tells an Incoming conference from a missing one: $(refusal_of "$hidden_answer" | head -c 160) / $(refusal_of "$missing_answer" | head -c 160)"
    fi
fi

page_two="$(curl -s "$BASE/api/v1/conferences?page=2")"
if [ "$(pages_of "$api_list")" -ge 2 ] 2>/dev/null; then
    first_one="$(printf '%s' "$api_list" | grep -o '"id":"[0-9a-f-]*"' | head -n 1)"
    first_two="$(printf '%s' "$page_two" | grep -o '"id":"[0-9a-f-]*"' | head -n 1)"
    if grep -q '"page":2' <<<"$page_two" && [ -n "$first_two" ] && [ "$first_one" != "$first_two" ]; then
        ok "it pages: page 2 says so and holds other conferences than page 1"
    else
        bad "?page=2 did not return page 2"
    fi
else
    note "one page of conferences, so paging is not exercised"
fi

# The four filters, each against the database's own count.
api_country="$(sql_text "select fields->>'field_country' from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') and coalesce(fields->>'field_country','') <> '' group by 1 order by count(*) desc, 1 limit 1")"
if [ -n "$api_country" ]; then
    want="$(sql "select count(*) from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') and fields->>'field_country' = '$api_country'")"
    got="$(total_of "$(curl -s -G "$BASE/api/v1/conferences" --data-urlencode "fields.field_country=$api_country")")"
    if [ "$got" = "$want" ]; then ok "country filter: $got in $api_country"; else bad "country filter for $api_country returned ${got:-nothing}, expected $want"; fi
fi
want="$(sql "select count(*) from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') and fields->'field_online' = 'true'::jsonb")"
got="$(total_of "$(curl -s "$BASE/api/v1/conferences?fields.field_online=true")")"
if [ "$got" = "$want" ]; then ok "online filter: $got online"; else bad "online filter returned ${got:-nothing}, expected $want"; fi
want="$(sql "select count(*) from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') and fields->>'field_language' = 'it'")"
got="$(total_of "$(curl -s "$BASE/api/v1/conferences?fields.field_language=it")")"
if [ "$got" = "$want" ]; then ok "language filter: $got in Italian"; else bad "language filter returned ${got:-nothing}, expected $want"; fi
api_topic="$(sql "select t.value from item i, jsonb_array_elements_text(i.fields->'field_topics') t where i.type='conference' and i.status=1 and i.stage_id='$LIVE_STAGE' and i.fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') group by 1 order by count(*) desc limit 1")"
if [ -n "$api_topic" ]; then
    want="$(sql "select count(distinct i.id) from item i where i.type='conference' and i.status=1 and i.stage_id='$LIVE_STAGE' and i.fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') and exists (select 1 from jsonb_array_elements_text(i.fields->'field_topics') t where t.value::uuid in (with recursive d(id) as (select '$api_topic'::uuid union select h.tag_id from category_tag_hierarchy h join d on h.parent_id = d.id) select id from d))")"
    got="$(total_of "$(curl -s "$BASE/api/v1/conferences?fields.field_topics=$api_topic")")"
    if [ "$got" = "$want" ]; then ok "topic filter: $got under topic $api_topic"; else bad "topic filter for $api_topic returned ${got:-nothing}, expected $want"; fi
fi

# One conference, with its public fields and nothing an editor wrote.
noted_id="$(sql "select id from item where type='conference' and status=1 and stage_id='$LIVE_STAGE' and coalesce(fields->>'field_editor_notes','') <> '' limit 1")"
if [ -n "$noted_id" ]; then
    one_answer="$(tool_as "$viewer_jar" "$CONFERENCE_TOOL" "{\"id\":\"$noted_id\"}")"
    one_code="${one_answer##*$'\n'}"
    if [ "$one_code" = "200" ] && [[ "$one_answer" == *'"stage":"live"'* ]] && [[ "$one_answer" == *"\"id\":\"$noted_id\""* ]]; then
        ok "$CONFERENCE_TOOL serves a member a Live conference"
    else
        bad "$CONFERENCE_TOOL for $noted_id answered $one_code: $(printf '%s' "$one_answer" | head -c 160)"
    fi
    if [ "$one_code" != "200" ] || [[ "$one_answer" == *field_editor_notes* ]]; then
        bad "$CONFERENCE_TOOL for $noted_id carries the editor's notes, or nothing to look for them in"
    else
        ok "and leaves out the editor's notes it has"
    fi
fi
bad_id_answer="$(tool_as "$viewer_jar" "$CONFERENCE_TOOL" '{"id":"not-a-uuid"}')"
if [ "$(refusal_of "$bad_id_answer")" = "$(refusal_of "${missing_answer:-}")" ]; then
    ok "and an id that is not a uuid gets that same 404"
else
    bad "$CONFERENCE_TOOL for not-a-uuid answered $(printf '%s' "$bad_id_answer" | head -c 160)"
fi

topics_answer="$(tool_as "$viewer_jar" "$TOPICS_TOOL" '{}')"
topic_tags="$(sql "select count(*) from category_tag_rows where category_id='topics'")"
topic_ids="$(printf '%s' "$topics_answer" | grep -o '"id":"[0-9a-f-]*"' | sort -u | wc -l | tr -d ' ')"
if [ "$(total_of "$topics_answer")" = "$topic_tags" ] && [ "$topic_ids" = "$topic_tags" ] && grep -q '"children":\[{' <<<"$topics_answer"; then
    ok "$TOPICS_TOOL returns all $topic_tags topics as a tree"
else
    bad "$TOPICS_TOOL did not return the $topic_tags topics nested: $(printf '%s' "$topics_answer" | head -c 160)"
fi

tools_listed="$(curl -s -b "$viewer_jar" "$BASE/api/v1/tools")"
if [[ "$tools_listed" == *"\"$CONFERENCE_TOOL\""* ]] && [[ "$tools_listed" == *"\"$TOPICS_TOOL\""* ]]; then
    ok "/api/v1/tools lists both of Ritrovo's read tools to a member"
else
    bad "/api/v1/tools does not list Ritrovo's read tools: $(printf '%s' "$tools_listed" | head -c 160)"
fi
anon_tool="$(tool_with_token "" "$TOPICS_TOOL" '{}')"
if [ "${anon_tool##*$'\n'}" = "401" ]; then
    ok "an anonymous call to a tool is refused (401)"
else
    bad "an anonymous call to $TOPICS_TOOL answered ${anon_tool##*$'\n'}, expected 401"
fi

# The addresses these pages and operations had before the kernel reserved them
# answer 404, to the administrator too: the kernel redirects neither /admin,
# /api nor a path with a member's id in it. So does the editorial screen, whose
# job the kernel's content list does.
old_left=""
for old in /admin/content/editorial /admin/content/ritrovo-access/editorial /admin/content/conferences /admin/config/importer \
    /admin/content/translations "/user/$viewer_uid/subscriptions" \
    "/api/v1/conferences/${noted_id:-x}" /api/v1/topics; do
    old_code="$(code_as_admin "$old")"
    [ "$old_code" = "404" ] || old_left="$old_left $old=$old_code"
done
if [ -z "$old_left" ]; then
    ok "the eight addresses that moved or went are 404"
else
    bad "addresses that moved or went still answer something else:$old_left"
fi

# Search is the kernel's, Live only. A seeded Live conference is found; an
# Incoming conference's own title finds nothing of it.
search_live="$(curl -s -G "$BASE/api/v1/search" --data-urlencode 'q=Codemotion')"
if grep -q '"title":"Codemotion Roma 2026"' <<<"$search_live"; then
    ok "/api/v1/search?q=Codemotion finds the Live seed conference"
else
    bad "/api/v1/search?q=Codemotion did not find Codemotion Roma 2026: $(printf '%s' "$search_live" | head -c 120)"
fi
# An imported conference is among the first three results for its own name, for a
# visitor and for a signed in editor: in the server's search with each session,
# and in the Pagefind index, one file that every browser is given.
title_where="i.type='conference' and i.status=1 and i.stage_id='$LIVE_STAGE' and i.title ~ '^[A-Za-z0-9 -]+\$' and exists (select 1 from item_revision r where r.item_id = i.id and r.log = 'Imported from confs.tech')"
title_want="$(sql_text "select i.title from item i where $title_where order by i.fields->>'field_start_date', i.title limit 1")"
if [ -n "$title_want" ]; then
    top_three() { grep -o '"title":"[^"]*"' | sed 's/^"title":"//; s/"$//' | head -n 3 | grep -cxF "$title_want" || true; }
    top_visitor="$(curl -s -G "$BASE/api/v1/search" --data-urlencode "q=$title_want" | top_three)"
    top_editor="$(curl -s -b "$editor_jar" -G "$BASE/api/v1/search" --data-urlencode "q=$title_want" | top_three)"
    top_browser=1
    if command -v node >/dev/null 2>&1; then
        top_browser="$(node "$ROOT/scripts/pagefind-query.mjs" "$BASE" "$title_want" 2>/dev/null | head -n 3 | cut -f1 | grep -cxF "$title_want" || true)"
    fi
    if [ "$top_visitor" -ge 1 ] && [ "$top_editor" -ge 1 ] && [ "$top_browser" -ge 1 ]; then
        ok "the imported conference \"$title_want\" is in the first three results for its name, for a visitor, for editor_alice and in the browser's index"
    else
        bad "\"$title_want\" is not in the first three results for its name (visitor $top_visitor, editor $top_editor, browser index $top_browser)"
    fi
else
    bad "no imported conference is on Live to search for"
fi
if [ -n "$hidden_id" ]; then
    hidden_title="$(sql_text "select title from item where id='$hidden_id'")"
    search_hidden="$(curl -s -G "$BASE/api/v1/search" --data-urlencode "q=$hidden_title")"
    if grep -q "$hidden_id" <<<"$search_hidden"; then
        bad "/api/v1/search returns Incoming conference $hidden_id"
    else
        ok "/api/v1/search does not return the Incoming conference"
    fi
fi

# Tokens. A token from /api/v1/tokens authenticates a request on its own, with no
# session: GET /api/v1/tokens answers 401 to nobody and to a made-up bearer, and
# 200 to the issued one (G-API-TOKENS-NEVER-AUTHENTICATE, fixed on the pinned
# kernel). The kernel's CSRF token is single-use, so the revoke reads a fresh
# one, and the token is revoked whatever the checks found.
token_json="$(curl -s -w '\n%{http_code}' -b "$editor_jar" -X POST "$BASE/api/v1/tokens" -H 'Content-Type: application/json' -H "X-CSRF-Token: $(csrf_of "$editor_jar")" -d '{"name":"verify-demo","scopes":["full"],"expires_in_days":1}')"
api_token="$(printf '%s' "$token_json" | sed -n 's/.*"token":"\([^"]*\)".*/\1/p')"
token_id="$(printf '%s' "$token_json" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')"
if [ -n "$api_token" ] && [ -n "$token_id" ]; then
    ok "an editor can create an API token at /api/v1/tokens"
    bearer_code="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $api_token" "$BASE/api/v1/tokens")"
    none_code="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/v1/tokens")"
    forged_code="$(curl -s -o /dev/null -w '%{http_code}' -H 'Authorization: Bearer verify-demo-not-a-token' "$BASE/api/v1/tokens")"
    if [ "$bearer_code" = "200" ] && [ "$none_code" = "401" ] && [ "$forged_code" = "401" ]; then
        ok "the token authenticates on its own: /api/v1/tokens is 200 with it, 401 without and 401 with a forged one"
    else
        bad "token authentication: issued $bearer_code, none $none_code, forged $forged_code (want 200, 401, 401)"
    fi
    token_topics="$(tool_with_token "$api_token" "$TOPICS_TOOL" '{}')"
    if [ "${token_topics##*$'\n'}" = "200" ] && [ "$(total_of "$token_topics")" = "$topic_tags" ]; then
        ok "and calls $TOPICS_TOOL with no session"
    else
        bad "$TOPICS_TOOL with the token answered $(printf '%s' "$token_topics" | tail -c 160)"
    fi
    revoke_code="$(curl -s -o /dev/null -w '%{http_code}' -b "$editor_jar" -X DELETE -H "X-CSRF-Token: $(csrf_of "$editor_jar")" "$BASE/api/v1/tokens/$token_id")"
    if [ "$revoke_code" = "204" ]; then
        ok "the token is revoked again (204)"
    else
        bad "revoking the verify-demo token answered $revoke_code; it is left on editor_alice's account"
    fi
else
    # Never the answer itself: it may hold a working token.
    bad "/api/v1/tokens issued no token to an editor, or one this script cannot read (HTTP ${token_json##*$'\n'})"
fi
# By the database, so a token whose answer could not be read goes too.
sql "delete from api_tokens where name='verify-demo'" >/dev/null
if [ "$(sql "select count(*) from api_tokens where name='verify-demo'")" = "0" ]; then
    ok "no verify-demo token is left"
else
    bad "a verify-demo token is left on editor_alice's account"
fi

# The kernel's ad-hoc gather route used to hand an anonymous caller the fields
# tap_field_access hides (G-ADHOC-GATHER-BYPASSES-FIELD-ACCESS). On the pinned
# kernel it requires a login; asserted so a regression is a failure here.
adhoc_code="$(curl -s -o /tmp/verify-demo-adhoc.$$ -w '%{http_code}' -X POST "$BASE/api/v1/gather/query" -H 'Content-Type: application/json' \
    -d '{"definition":{"base_table":"item","item_type":"conference","fields":[{"field_name":"id"},{"field_name":"fields"}],"filters":[],"sorts":[],"relationships":[],"includes":{},"stage_aware":true},"display":{"format":"table","items_per_page":100,"pager":{"enabled":false,"show_count":false,"style":"full"}}}')"
# Both halves: the route refuses (a 200 with no notes in it would pass a check
# on the body alone, whether the gate held or the demo simply had no notes),
# and nothing it sent back holds a note.
if grep -q 'field_editor_notes' "/tmp/verify-demo-adhoc.$$"; then
    bad "an anonymous POST to /api/v1/gather/query returns editors' notes (G-ADHOC-GATHER-BYPASSES-FIELD-ACCESS)"
elif [ "$adhoc_code" != "401" ] && [ "$adhoc_code" != "403" ]; then
    bad "an anonymous POST to /api/v1/gather/query answered $adhoc_code, expected 401 or 403"
else
    ok "an anonymous POST to /api/v1/gather/query is refused ($adhoc_code) and returns no editors' notes"
fi
rm -f "/tmp/verify-demo-adhoc.$$"

# The cache counters count (G-CACHE-METRICS-NEVER-COUNT, fixed on the pinned
# kernel): after every conference page read above, the item cache has hits.
# `/metrics` answers an operator only since Trovato 4503336 (BG14): a
# `METRICS_TOKEN` bearer, or a loopback caller with no forwarding header, and a
# 404 to everyone else (crates/kernel/src/routes/metrics.rs). So it is read from
# inside the kernel's container, as the operator on that host would read it.
metrics="$( (cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T trovato \
    curl -s http://127.0.0.1:3000/metrics) 2>/dev/null || true)"
item_hits="$(printf '%s\n' "$metrics" | sed -n 's/^cache_hits_total{cache="item"} \([0-9]*\).*/\1/p' | head -1)"
if [ -z "$metrics" ]; then
    note "skipped the /metrics check: needs the $COMPOSE_FILE stack"
elif [ -n "$item_hits" ] && [ "$item_hits" -gt 0 ]; then
    ok "/metrics counts item cache hits ($item_hits)"
else
    bad "/metrics shows no item cache hits ('${item_hits:-absent}') after reading conference pages (G-CACHE-METRICS-NEVER-COUNT)"
fi
if [ "$(code /metrics)" = "404" ]; then
    ok "/metrics is refused (404) to a caller who is not the operator"
else
    bad "/metrics answers a caller from outside the kernel's host: $(code /metrics)"
fi

head_ "AI"
# The kernel's AI features as Ritrovo configures them (docs/AI.md, STATUS 31.1
# to 31.4 and 31.9). These checks hold with or without the two provider keys,
# and spend nothing either way: no check here makes a model call.
# The state is read whole from the status column (scripts/plugin-state.sh): a
# list that leaves trovato_ai out fails, and only no list at all is a skip.
ai_plugin="$( (cd "$ROOT" && docker compose -f "$COMPOSE_FILE" exec -T trovato \
    ./trovato plugin list 2>/dev/null) | "$ROOT/scripts/plugin-state.sh" trovato_ai)"
case "$ai_plugin" in
    enabled) ok "trovato_ai is enabled" ;;
    unknown) note "skipped the trovato_ai check: needs the $COMPOSE_FILE stack" ;;
    *) bad "trovato_ai is not enabled: $ai_plugin" ;;
esac

# Anonymous: the kernel's 401 refusal (Trovato d88536f), as above.
for path in /admin/system/ai-providers /admin/system/ai-budgets /admin/system/ai-chat; do
    anon="$(code "$path")"
    admin="$(code_as_admin "$path")"
    if [ "$anon" = "401" ] && [ "$admin" = "200" ]; then
        ok "$path — anonymous $anon, administrator $admin"
    else
        bad "$path — anonymous $anon, administrator $admin (want 401 / 200)"
    fi
done
# The usage dashboard is `view ai usage`, which the editorial roles hold and a
# plain member does not.
usage_editor="$(code_with "$editor_jar" /admin/system/ai-budgets)"
usage_viewer="$(code_with "$viewer_jar" /admin/system/ai-budgets)"
if [ "$usage_editor" = "200" ] && [ "$usage_viewer" = "403" ]; then
    ok "the usage dashboard is 200 to editor_alice and 403 to viewer_carol"
else
    bad "the usage dashboard: editor $usage_editor, viewer $usage_viewer (want 200 / 403)"
fi

# Both providers, by their variable names, each shown only as set or not set.
providers_page="$(curl -s -b "$JAR" "$BASE/admin/system/ai-providers")"
anthropic_key_state=""
openai_key_state=""
for env in RITROVO_ANTHROPIC_API_KEY RITROVO_OPENAI_API_KEY; do
    state="$(printf '%s' "$providers_page" | grep -o "$env ([a-z ]*)" | head -1)"
    case "$state" in
        "$env (set)"|"$env (not set)") ok "the providers screen shows $state" ;;
        *) bad "the providers screen does not show $env as set or not set" ;;
    esac
    [ "$env" = RITROVO_ANTHROPIC_API_KEY ] && anthropic_key_state="$state"
    [ "$env" = RITROVO_OPENAI_API_KEY ] && openai_key_state="$state"
done
if grep -Eq 'sk-(ant-)?[A-Za-z0-9_-]{16,}' <<<"$providers_page"; then
    bad "the providers screen contains something shaped like a key"
else
    ok "the providers screen contains nothing shaped like a key"
fi

# Chat is for signed-in members: a visitor's session is refused before any
# provider work. The AI search stages are switched off in demo/config, because
# the kernel checks no permission or budget on them
# (G-SEARCH-AI-CHECKS-NO-PERMISSION-OR-BUDGET); each answers 404 to anyone.
anon_jar="$(mktemp)"
anon_token="$(curl -s -c "$anon_jar" "$BASE/user/login" | sed -n 's/.*name="_token" value="\([^"]*\)".*/\1/p' | head -1)"
anon_chat="$(curl -s -o /dev/null -w '%{http_code}' -b "$anon_jar" -X POST "$BASE/api/v1/chat" \
    -H 'Content-Type: application/json' -H "X-CSRF-Token: $anon_token" -d '{"message":"What Rust conferences are in Europe?"}')"
if [ "$anon_chat" = "401" ]; then
    ok "a visitor's chat request is refused (401)"
else
    bad "a visitor's chat request answered $anon_chat, expected 401"
fi
for path in /api/v1/search/expand /api/v1/search/summarize /api/v1/search/followup; do
    answer="$(curl -s -w ' %{http_code}' -b "$anon_jar" -X POST "$BASE$path" -H 'Content-Type: application/json' \
        -d '{"query":"rust conferences in europe","context":"x","messages":[{"role":"user","content":"rust"}]}')"
    case "$answer" in
        *"switched off"*" 404") ok "$path is switched off (404)" ;;
        *) bad "$path answered '$(printf '%s' "$answer" | head -c 120)', expected 404 switched off" ;;
    esac
done
rm -f "$anon_jar"

# With no key, a member's chat answers cleanly: no 500 and no word of the
# provider's refusal. Only without a key, so this script never spends tokens.
if [ "$anthropic_key_state" = "RITROVO_ANTHROPIC_API_KEY (not set)" ]; then
    member_chat="$(curl -s -w ' %{http_code}' -b "$viewer_jar" -X POST "$BASE/api/v1/chat" \
        -H 'Content-Type: application/json' -H "X-CSRF-Token: $(csrf_of "$viewer_jar")" \
        -d '{"message":"What Rust conferences are in Europe?"}')"
    case "$member_chat" in
        *authentication_error*|*x-api-key*|*" 500") bad "a member's chat with no key: $(printf '%s' "$member_chat" | head -c 160)" ;;
        *" 503") ok "a member's chat with no key answers 503 '$(printf '%s' "$member_chat" | sed -n 's/.*"message":"\([^"]*\)".*/\1/p')'" ;;
        *) bad "a member's chat with no key answered '$(printf '%s' "$member_chat" | head -c 160)', expected 503" ;;
    esac
else
    note "a member's chat is not exercised here while a key is set: it would spend tokens"
fi

# Similar conferences (STATUS 31.11): the kernel's semantic_similarity gather
# over pgvector, answered by the kernel's trovato_semantic plugin, which the demo
# builds from source. The demo's Postgres has pgvector, so the embedding table is there; every conference page links to the page (the main menu's link
# is checked with the others); and
# with no OpenAI key the page answers with no rows and no error. With a key each
# request is an embedding call, so the rows are not checked here.
if [ "$(sql "select to_regclass('item_embeddings') is not null")" = "t" ]; then
    ok "the demo Postgres has pgvector: item_embeddings is there"
else
    bad "no item_embeddings table: the demo Postgres has no pgvector"
fi
similar_from="$(sql "select id from item where type='conference' and stage_id='0193a5a0-0000-7000-8000-000000000001' order by title limit 1")"
if grep -q 'href="/conferences/similar?q=' <<<"$(curl -s "$BASE/item/$similar_from")"; then
    ok "a conference page links to its similar conferences"
else
    bad "the conference page /item/$similar_from has no similar-conferences link"
fi
similar="$(curl -s -w ' %{http_code}' "$BASE/conferences/similar?q=rust+conferences+in+europe")"
case "$similar" in
    *" 200") ok "/conferences/similar?q=... answers 200" ;;
    *) bad "/conferences/similar?q=... answered ${similar##* }, expected 200" ;;
esac
# An administrator is told when nothing answers the ranking; a visitor only sees
# an empty list, which is also what no key looks like.
semantic_status="$(sql "select status from plugin_status where name='trovato_semantic'")"
similar_admin="$(curl -s -b "$JAR" -w ' %{http_code}' "$BASE/conferences/similar?q=rust")"
if [ "$semantic_status" = "1" ] && [ "${similar_admin##* }" = "200" ] && [[ "$similar_admin" != *trovato_semantic* ]]; then
    ok "trovato_semantic is enabled and answers the similar-conferences ranking"
else
    bad "nothing answers the similar-conferences ranking: trovato_semantic's status is '${semantic_status:-absent}'"
fi
if [ "$openai_key_state" = "RITROVO_OPENAI_API_KEY (not set)" ]; then
    if [[ "$similar" == *"No similar conferences found."* ]] && [[ "$similar" != *card--conf* ]]; then
        ok "with no OpenAI key, similar conferences shows no rows and no error"
    else
        bad "with no OpenAI key, similar conferences did not show its empty text"
    fi
else
    note "similar conferences' rows are not checked while a key is set: each request is an embedding call"
fi

# The chat tile (STATUS 31.7): the kernel's chat widget in the sidebar for a
# signed-in member, and no tile at all for an anonymous visitor. Its prompt and
# retrieval settings are demo/config's, all eight fields (a partial value does
# not load). Nothing here asks a question.
if grep -q 'id="chat-widget-ask_ritrovo"' <<<"$(curl -s -b "$viewer_jar" "$BASE/item/$similar_from")"; then
    ok "a member's conference page carries the Ask Ritrovo chat tile"
else
    bad "viewer_carol's conference page has no Ask Ritrovo chat tile"
fi
if grep -q 'chat-widget' <<<"$(curl -s "$BASE/item/$similar_from")"; then
    bad "an anonymous visitor's conference page carries the chat tile"
else
    ok "an anonymous visitor's conference page has no chat tile"
fi
chat_config="$(sql "select (value ? 'system_prompt' and value ? 'rag_min_score' and value ? 'max_history_turns' and value ? 'rate_limit_per_hour')::text || ',' || (value->>'rag_enabled') from site_config where key = 'ai_chat_config'")"
if [ "$chat_config" = "true,true" ]; then
    ok "ai_chat_config is imported whole, with retrieval on"
else
    bad "ai_chat_config is missing or partial: '${chat_config:-absent}'"
fi

# The conference assistant (STATUS 31.8): `ritrovo_cfp`'s item scope, which
# needs `use ai assistant` and `edit any content`. An editor gets the launcher on
# a conference page and the conversation page; a member is refused; a visitor is
# refused with the kernel's 401, the access-denied page with the login form on
# it (Trovato d88536f, B156: the assistant used to write its own 303). Opening
# the page asks no model anything.
assistant_path="/ai/assistant/ritrovo_conference/$similar_from"
if grep -q "href=\"$assistant_path\"" <<<"$(curl -s -b "$editor_jar" "$BASE/item/$similar_from")"; then
    ok "editor_alice's conference page carries the assistant launcher"
else
    bad "editor_alice's conference page has no launcher to $assistant_path"
fi
assistant_editor="$(curl -s -b "$editor_jar" -w ' %{http_code}' "$BASE$assistant_path")"
assistant_viewer="$(code_with "$viewer_jar" "$assistant_path")"
assistant_anon="$(code "$assistant_path")"
if [[ "$assistant_editor" == *data-conversation-id=*" 200" ]] && [ "$assistant_viewer" = "403" ] \
    && [ "$assistant_anon" = "401" ]; then
    ok "the conference assistant opens for editor_alice, 403 to viewer_carol, 401 to a visitor"
else
    bad "the conference assistant: editor ${assistant_editor##* }, viewer $assistant_viewer, visitor $assistant_anon (want 200 / 403 / 401)"
fi
if [ "$(code_as_admin /admin/system/ai-assistant)" = "200" ] \
    && grep -q 'ritrovo_conference' <<<"$(curl -s -b "$JAR" "$BASE/admin/system/ai-assistant")"; then
    ok "/admin/system/ai-assistant lists the ritrovo_conference scope"
else
    bad "/admin/system/ai-assistant does not list the ritrovo_conference scope"
fi

# AI Assist (STATUS 31.6): trovato_ai's tap_form_alter puts a button on every
# plain-text field of an item form for a user holding `use ai chat`, and links
# its script. Every member holds that permission, so who sees the buttons is
# decided by who can open the form: editor_alice can, viewer_carol is refused
# (403), and so is a visitor (401). The description is a Blocks field and
# gets no button (FRICTION.md, G-AI-ASSIST-SKIPS-BLOCK-FIELDS). Rendering the
# form asks no model anything.
assist_form="$(curl -s -b "$editor_jar" "$BASE/item/$similar_from/edit")"
if grep -q 'class="ai-assist-btn" data-field="field_summary"' <<<"$assist_form" \
    && grep -q 'data-field="title"' <<<"$assist_form" \
    && grep -q 'ai-assist.js' <<<"$assist_form" \
    && grep -q 'name="field_description"' <<<"$assist_form" \
    && ! grep -q 'data-field="field_description"' <<<"$assist_form"; then
    ok "editor_alice's conference edit form has AI Assist on the title and summary, its script, and none on the Blocks description"
else
    bad "editor_alice's conference edit form: AI Assist buttons or script missing, or a button on the description"
fi
assist_viewer="$(curl -s -b "$viewer_jar" -w ' %{http_code}' "$BASE/item/$similar_from/edit")"
assist_anon="$(curl -s -w ' %{http_code}' "$BASE/item/$similar_from/edit")"
assist_page="$(curl -s -b "$editor_jar" "$BASE/item/$similar_from")"
if [[ "$assist_viewer" == *" 403" ]] && [[ "$assist_anon" != *" 200" ]] \
    && ! grep -q 'ai-assist-btn' <<<"$assist_viewer$assist_anon$assist_page"; then
    ok "no AI Assist button for viewer_carol (${assist_viewer##* }), a visitor (${assist_anon##* }) or on the conference page itself"
else
    bad "AI Assist reached a page it should not: viewer ${assist_viewer##* }, visitor ${assist_anon##* }"
fi


head_ "cleanup"

# What this run created goes again, through the kernel's own delete routes as the
# administrator, so a second run starts from the demo it found: the submitted
# conference, the comment and the reply, by the ids recorded when they were
# made. Nothing is deleted by title or body, so a conference or comment that
# only looks like this run's, another run's included, is left where it is, and
# the check below holds the cleanup to that. A token was revoked where it was
# made.
NO_ID="00000000-0000-0000-0000-000000000000"
run_items="'${submitted_id:-$NO_ID}'"
run_comments="'${reply_id:-$NO_ID}','${parent:-$NO_ID}','${notice_comment:-$NO_ID}'"
lookalikes() {
    sql "select (select count(*) from item where type='conference' and title like 'Verify Demo Conference%' and id not in ($run_items)) + (select count(*) from comment where body like '%Verify demo %' and id not in ($run_comments))"
}
lookalikes_before="$(lookalikes)"
# One delete as the administrator. The checks above have usually spent the
# rate limit bucket by now (the API checks most of all), so a 429 waits for the
# window and tries again, for up to two minutes.
admin_delete() {
    local code
    for _ in $(seq 1 40); do
        code="$(curl -s -o /dev/null -w '%{http_code}' -b "$JAR" -X "$1" -H "X-CSRF-Token: $(csrf_of "$JAR")" "$BASE$2")"
        [ "$code" = "429" ] || return 0
        sleep 3
    done
}
# The reply before its parent.
for id in $reply_id $parent $notice_comment; do
    admin_delete DELETE "/api/v1/comment/$id"
done
if [ -n "$submitted_id" ]; then
    admin_delete POST "/item/$submitted_id/delete"
fi
left="$(sql "select (select count(*) from item where id in ($run_items)) + (select count(*) from comment where id in ($run_comments))")"
if [ -z "$left" ]; then
    note "skipped the cleanup check: no database access"
elif [ "$left" = "0" ]; then
    ok "the submitted conference, the comment and the reply are deleted again"
else
    bad "$left of this run's conferences and comments are still in the demo after cleanup"
fi
# What the notice checks wrote: the three subscriptions, publisher_bob's
# preference put back as it was, the digest claimed for him today, any notice
# or queued job about this run's comment, and the mail it caused in Mailpit.
if [ -n "$notify_subscribed" ]; then
    sql "DELETE FROM ritrovo_notify_subscription WHERE item_id = '$NOTIFY_CONF' AND user_id IN ('$alice_uid','$bob_uid','$carol_uid')" >/dev/null
    if [ -n "$bob_mode_before" ]; then
        sql "UPDATE ritrovo_notify_preference SET mode = '$bob_mode_before' WHERE user_id = '$bob_uid'" >/dev/null
    else
        sql "DELETE FROM ritrovo_notify_preference WHERE user_id = '$bob_uid'" >/dev/null
    fi
    sql "DELETE FROM ritrovo_notify_digest_sent WHERE user_id = '$bob_uid' AND day = (now() AT TIME ZONE 'UTC')::date" >/dev/null
    if [ "${bob_marked_today_before:-0}" = "1" ]; then
        sql "INSERT INTO ritrovo_notify_digest_sent (user_id, day) VALUES ('$bob_uid', (now() AT TIME ZONE 'UTC')::date) ON CONFLICT DO NOTHING" >/dev/null
    fi
fi
if [ -n "$bob_held" ]; then
    sql "UPDATE pending_notifications SET sent = FALSE, payload = payload - 'verify_demo_held' WHERE payload->>'verify_demo_held' = '$RUN_TAG'" >/dev/null
fi
sql "DELETE FROM pending_notifications WHERE payload->>'comment_id' = '${notice_comment:-$NO_ID}'" >/dev/null
sql "DELETE FROM plugin_queue WHERE plugin_name = 'ritrovo_notify' AND payload->>'comment_id' = '${notice_comment:-$NO_ID}'" >/dev/null
# Mailpit's answer is read, never assumed: a delete that did not answer 200,
# or a count that is not a number (Mailpit down, an error page), fails here.
mail_deleted="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE -G "$MAILPIT/api/v1/search" --data-urlencode "query=\"$RUN_TAG\"")"
notify_left="$(sql "select (select count(*) from ritrovo_notify_subscription where item_id = '${NOTIFY_CONF:-$NO_ID}' and user_id in ('${alice_uid:-$NO_ID}','${bob_uid:-$NO_ID}','${carol_uid:-$NO_ID}')) + (select count(*) from pending_notifications where payload->>'comment_id' = '${notice_comment:-$NO_ID}') + (select count(*) from pending_notifications where payload->>'verify_demo_held' = '$RUN_TAG') + (select count(*) from plugin_queue where plugin_name = 'ritrovo_notify' and payload->>'comment_id' = '${notice_comment:-$NO_ID}')")"
bob_mode_after="$(sql "SELECT mode FROM ritrovo_notify_preference WHERE user_id = '${bob_uid:-$NO_ID}'")"
bob_marked_today_after="$(sql "SELECT COUNT(*) FROM ritrovo_notify_digest_sent WHERE user_id = '${bob_uid:-$NO_ID}' AND day = (now() AT TIME ZONE 'UTC')::date")"
mail_left="$(mailpit_count "\"$RUN_TAG\"")"
if [ "$notify_left" = "0" ] && [ "$bob_mode_after" = "${bob_mode_before:-}" ] \
    && [ "$bob_marked_today_after" = "${bob_marked_today_before:-0}" ] \
    && [ "$mail_deleted" = "200" ] && [ "$mail_left" = "0" ]; then
    ok "the subscriptions, the stored notices and this run's mail in Mailpit are gone, and publisher_bob's preference, digest marker and held notices are as they were"
else
    bad "the notice checks left $notify_left row(s); bob's preference '$bob_mode_after' (was '${bob_mode_before:-}'), today's marker $bob_marked_today_after (was ${bob_marked_today_before:-0}); Mailpit delete answered '${mail_deleted:-none}' and counts '${mail_left:-unreadable}' message(s)"
fi

lookalikes_after="$(lookalikes)"
if [ -n "$lookalikes_before" ] && [ "$lookalikes_after" != "$lookalikes_before" ]; then
    bad "the cleanup deleted conferences or comments this run did not make ($lookalikes_before before, $lookalikes_after after)"
elif [ -n "$lookalikes_before" ]; then
    ok "the cleanup left the $lookalikes_before look-alike conference(s) and comment(s) another run made"
fi

# The Recent Comments tile is rendered by the importer's tap_cron, so it shows
# the deleted comments until the next cron call. Wait for that call (the demo's
# cron pokes once a minute), so the demo is left as it was found and the next
# run's front page check compares a tile that is current.
tile_clear=""
for _ in $(seq 1 50); do
    case "$(curl -s "$BASE/")" in
        *"Verify demo comment $RUN_TAG"*|*"Verify demo reply $RUN_TAG"*) sleep 3 ;;
        *) tile_clear=1; break ;;
    esac
done
if [ -n "$tile_clear" ]; then
    ok "the Recent Comments tile no longer lists this run's comments"
else
    bad "the Recent Comments tile still lists this run's comments after 150 s"
fi

printf '\n'
if [ "$failures" -eq 0 ]; then
    echo "all checks passed"
else
    echo "$failures check(s) failed" >&2
fi
exit "$failures"
