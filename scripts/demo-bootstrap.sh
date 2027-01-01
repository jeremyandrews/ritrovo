#!/usr/bin/env sh
#
# The Ritrovo install recipe, executable, run inside the released Trovato image.
#
# This is the entrypoint of the `trovato` service in docker-compose.demo.yml. It
# is the whole of docs/INSTALL.md's walkthrough with the manual steps taken out,
# and it is a script rather than a list of compose commands for one reason: the
# steps are ORDERED, and three of the orderings are traps.
#
#   1. The kernel migrates its own schema on startup, and `plugin enable` and
#      `config import` write into tables that migration creates. So the server has
#      to come up once before either. `plugin check` alone comes earlier: it reads
#      the plugin directories and no table.
#
#   2. The role files name permissions that plugins declare, and only a server that
#      starts with those plugins enabled registers them. So trovato_comments,
#      ritrovo_notify and ritrovo_access are enabled, and the server comes up a
#      second time, before the import.
#
#   3. ritrovo_importer resolves the topic taxonomy ONCE, in tap_install, and
#      tap_install runs inside its first `plugin enable`. Enable it before the
#      taxonomy exists and it finds 0 of 22 terms, and there is no conference type
#      for what it fetches. So the config set is imported BEFORE that plugin is
#      enabled, and nothing is enabled while the final server is up.
#
# Hence: check -> serve (briefly) -> install -> stop -> enable the three -> serve
# (briefly) -> stop -> import -> enable the rest -> serve. The last step is an
# exec, so the kernel is PID 1 for the life of the container and `docker compose
# stop` reaches it.
#
# Every step is idempotent, so the script runs unconditionally on every start:
# the installer forms redirect and do nothing once the site is installed, config
# import upserts, and plugin enable is a no-op on an enabled plugin. There is no
# "already bootstrapped" flag to get out of step with the database.
#
# Environment (all defaulted by docker-compose.demo.yml):
#   PORT, DATABASE_URL, REDIS_URL, CRON_KEY   the kernel's own settings
#   PLUGINS_DIR, TEMPLATES_DIR, STATIC_DIR    the three search paths
#   DEMO_ADMIN_USER / _PASSWORD / _EMAIL      the account the installer creates
#   RITROVO_CONFIG_DIR                        Ritrovo's config set (this repo)
#
# The three editorial users — editor_alice, publisher_bob and viewer_carol — are
# created here, in step 2a, through the kernel's user service: the
# administrator's "Add user" form, then `trovato user role-add` once the import
# has created the roles. scripts/demo-users.sh does both, and gives a role only
# to an account this start created. Their passwords are in docs/EDITORIAL.md,
# next to the walkthrough that uses them.

set -eu

# The published port, which only the final server listens on.
SERVE_PORT="${PORT:-3000}"
# The final server's own default, given to every start so they agree on it.
export SITE_URL="${SITE_URL:-http://localhost:${SERVE_PORT}}"
# Every server before the last listens here instead: a port neither the cron
# container nor the host can reach. On the published port, the cron poker (which
# waits only for /health) ran cron against them before demo/config was imported,
# and cron cached the default search settings, AI stages on, for 300 seconds
# past the import. An import drops that cache now (FRICTION.md,
# G-CONFIG-IMPORT-LEAVES-SEARCH-SETTINGS-CACHED, fixed); the port stays private
# so that nobody is served, and no cron runs, before the site is configured.
# PORT goes back to SERVE_PORT just before the final `exec ./trovato serve`,
# after every import. Checked by demo/checks/tests/bootstrap_port.rs.
BOOTSTRAP_PORT=3099
export PORT="$BOOTSTRAP_PORT"
BASE="http://127.0.0.1:${BOOTSTRAP_PORT}"
DEMO_ADMIN_USER="${DEMO_ADMIN_USER:-admin}"
DEMO_ADMIN_PASSWORD="${DEMO_ADMIN_PASSWORD:-ritrovo-demo-password}"
DEMO_ADMIN_EMAIL="${DEMO_ADMIN_EMAIL:-admin@ritrovo.example}"
RITROVO_CONFIG_DIR="${RITROVO_CONFIG_DIR:-/ritrovo/demo/config}"

# The six plugins, in dependency order: the importer first because it is the one
# whose tap_install needs the taxonomy, ritrovo_translate last because it depends
# on the kernel's trovato_content_translation. ritrovo_forms sits in the middle and
# depends on nothing: it serves its own routes over its own table.
RITROVO_PLUGINS="ritrovo_importer ritrovo_access ritrovo_cfp ritrovo_forms ritrovo_notify ritrovo_translate"

# Kernel plugins the demo switches on. These ship in the image and are installed
# automatically at first start, but they declare default_enabled = false, so a
# stock kernel comes up without them.
#
#   trovato_search  builds the Pagefind index. Without it /search answers from
#                   the server's search alone, which is not the search this demo
#                   is about. The plugin's tap_cron
#                   compares the newest published item against last_indexed_at and
#                   asks for a rebuild when content has moved on, and the rebuild
#                   runs later in that same cron cycle — so enabling it here is the
#                   whole fix: the index is built on the first cron poke after this
#                   script hands over, and rebuilt after every import cycle that
#                   changes anything, with no further wiring.
#
#   trovato_ai      the AI content plugin: its AI Assist buttons on the item
#                   forms and its presave field rules (docs/AI.md). The AI
#                   permissions the role files grant are the kernel's own, so
#                   the import does not need it enabled first.
#
#   trovato_semantic  embeddings and the gather filter that ranks by meaning:
#                   /conferences/similar lists nothing without it. The pinned
#                   image does not carry it (FRICTION.md,
#                   G-IMAGE-LACKS-THE-SEMANTIC-PLUGIN), so the demo's
#                   plugin-builder builds it into the overlay from the pinned
#                   kernel's source (scripts/build-kernel-plugins.sh).
KERNEL_PLUGINS="trovato_search trovato_ai trovato_semantic"

say() { printf '\n==> %s\n' "$*"; }

# json_string, and the demo accounts. Beside this script in the image's mount.
SCRIPTS_DIR="$(dirname "$0")"
# shellcheck source=scripts/json-string.sh
. "$SCRIPTS_DIR/json-string.sh"
# shellcheck source=scripts/demo-users.sh
. "$SCRIPTS_DIR/demo-users.sh"

# The install-check middleware redirects every path to /install until the site is
# installed, so a Location header naming /install is the "not installed" signal.
# Asking the kernel beats keeping a flag of our own.
site_installed() {
    location="$(curl -s -o /dev/null -w '%{redirect_url}' "$BASE/")"
    case "$location" in
        */install*) return 1 ;;
        *) return 0 ;;
    esac
}

wait_for_health() {
    i=0
    while [ "$i" -lt 120 ]; do
        if curl -fsS "$BASE/health" >/dev/null 2>&1; then
            return 0
        fi
        i=$((i + 1))
        sleep 1
    done
    echo "error: the kernel never became healthy on $BASE" >&2
    return 1
}

# ── 0. Every plugin can load ─────────────────────────────────────────────────
#
# The kernel starts without a plugin it refuses, and says so only in its log. So
# ask first: this reads PLUGINS_DIR and PLUGIN_OVERRIDES, prints each plugin that
# would not load with the reason, and fails when there is one, which stops here.

say "checking that every plugin can load"
./trovato plugin check

# ── 1. Bring the kernel up once, so it migrates and discovers plugins ─────────
#
# This start also auto-installs the six Ritrovo plugins into plugin_status. They
# land DISABLED, because every Ritrovo manifest declares default_enabled = false,
# which is exactly what step 4 needs: `plugin enable` requires an installed
# plugin, and tap_install has not run for a disabled one.

say "starting the kernel once (schema migration, plugin discovery)"
./trovato serve >/tmp/bootstrap-serve.log 2>&1 &
bootstrap_pid=$!
if ! wait_for_health; then
    cat /tmp/bootstrap-serve.log >&2
    exit 1
fi

# ── 2. Complete the installer ────────────────────────────────────────────────
#
# The installer is two form POSTs, each checked against a CSRF token held in the
# session (Trovato 76136d04: `require_csrf` in install_admin_submit and
# install_site_submit, crates/kernel/src/routes/install.rs:395 and :589), and the
# site step belongs to the session that created the administrator (:595). So
# both steps run in one cookie jar: GET each form for its `_token` and the
# session cookie, then POST the form back with both. A refused token is a 400,
# which -f turns into a failure here rather than a site that never installs.
# Since Trovato 84fc7e2 (B83c) both forms are on the forms pipeline, and a post
# must also carry the `_form_build_id` the form was rendered with; it is posted
# whenever the form has one, so the same script installs either kernel.
# Passwords are validated at a 12-character minimum, which the default clears.

# One hidden field's value out of an installer form's HTML, empty if absent.
form_field() {
    grep -o "name=\"$1\" value=\"[^\"]*\"" | head -n 1 | sed 's/.*value="\([^"]*\)"/\1/'
}

if site_installed; then
    say "site already installed, leaving the admin account alone"
else
    say "completing the installer as '$DEMO_ADMIN_USER'"
    jar="$(mktemp)"
    form="$(curl -fsS -c "$jar" -b "$jar" "$BASE/install/admin")"
    token="$(printf '%s' "$form" | form_field _token)"
    build="$(printf '%s' "$form" | form_field _form_build_id)"
    if [ -z "$token" ]; then
        echo "error: /install/admin served no _token field" >&2
        exit 1
    fi
    curl -fsS -o /dev/null -c "$jar" -b "$jar" -X POST "$BASE/install/admin" \
        --data-urlencode "_token=$token" \
        ${build:+--data-urlencode "_form_build_id=$build"} \
        --data-urlencode "username=$DEMO_ADMIN_USER" \
        --data-urlencode "email=$DEMO_ADMIN_EMAIL" \
        --data-urlencode "password=$DEMO_ADMIN_PASSWORD" \
        --data-urlencode "password_confirm=$DEMO_ADMIN_PASSWORD"
    form="$(curl -fsS -c "$jar" -b "$jar" "$BASE/install/site")"
    token="$(printf '%s' "$form" | form_field _token)"
    build="$(printf '%s' "$form" | form_field _form_build_id)"
    if [ -z "$token" ]; then
        echo "error: /install/site served no _token field" >&2
        exit 1
    fi
    curl -fsS -o /dev/null -c "$jar" -b "$jar" -X POST "$BASE/install/site" \
        --data-urlencode "_token=$token" \
        ${build:+--data-urlencode "_form_build_id=$build"} \
        --data-urlencode "site_name=Ritrovo" \
        --data-urlencode "site_slogan=Conferences worth the trip" \
        --data-urlencode "site_mail=$DEMO_ADMIN_EMAIL"
    rm -f "$jar"

    # A form that fails validation renders the form again with a 200, so curl's
    # -f cannot tell us. Ask the kernel whether it worked.
    if ! site_installed; then
        echo "error: the installer did not complete; see the log below" >&2
        cat /tmp/bootstrap-serve.log >&2
        exit 1
    fi
fi

# ── 2a. The demo's editorial users ──────────────────────────────────────────
#
# Three accounts the walkthrough in docs/EDITORIAL.md logs in as. They used to
# be written by ritrovo_access's tap_install with raw SQL into `users` and
# `user_roles`, which the kernel has protected from every plugin since its 0.107
# line. They are created here instead, through the kernel's own user service:
# the administrator's "Add user" form for the account (active, with the
# published demo password), and `trovato user role-add` in step 3b for the
# role, once the config import has created the roles.
#
# An account that exists is left alone, whoever made it, and only the accounts
# made here are given a role in step 3b (scripts/demo-users.sh says why).
if ! demo_users_create; then
    echo "see the log below" >&2
    cat /tmp/bootstrap-serve.log >&2
    exit 1
fi

say "stopping the bootstrap server"
kill "$bootstrap_pid" 2>/dev/null || true
wait "$bootstrap_pid" 2>/dev/null || true

# ── 2b. Register the plugins' permissions, before the import names them ──────
#
# Since Trovato 0.103.0 a role file may name a permission a plugin declares: the
# kernel dispatches `tap_perm` at boot, writes what it collects to
# `plugin_permission`, and config-import validation reads that table.
# `demo/config` uses that for ritrovo_notify's `manage own subscriptions` and
# ritrovo_access's `edit conferences` and its two stage permissions.
#
# Validation accepts a name the kernel defines, OR one in that table, OR one
# some role already holds. The comment permissions the authenticated and
# editorial roles grant belong to the kernel's `trovato_comments`. The plugin
# permissions have no other way in, so without this step the whole import fails on
# one line and writes nothing:
#
#   role.00000000-0000-0000-0000-000000000002.yml: unknown permission
#   'manage own subscriptions' ... The likely cause is a plugin that declares it
#   not being enabled yet
#
# So the declaring plugins are enabled and the server booted once, which is the
# only thing that dispatches `tap_perm`. `plugin enable` on the CLI does not.
#
# trovato_comments first, which the image switches on by itself and this does not
# leave to it. Of Ritrovo's own, THESE TWO ALONE, and the ordering matters in both
# directions. They have no
# `tap_install` and no dependencies, so enabling them early costs nothing. The
# other four cannot come early: a plugin's first enable runs its `tap_install`,
# and `ritrovo_importer`'s needs the topics taxonomy, which is in the config
# set that has not been imported yet.
# That is the circle this step breaks at its narrowest point.

say "enabling trovato_comments, ritrovo_notify and ritrovo_access and booting once, so tap_perm registers their permissions"
./trovato plugin enable trovato_comments
./trovato plugin enable ritrovo_notify
./trovato plugin enable ritrovo_access

./trovato serve >/tmp/bootstrap-perm.log 2>&1 &
perm_pid=$!
if ! wait_for_health; then
    cat /tmp/bootstrap-perm.log >&2
    exit 1
fi
kill "$perm_pid" 2>/dev/null || true
wait "$perm_pid" 2>/dev/null || true

# ── 3. Import the config set, BEFORE enabling anything ───────────────────────
#
# The set is Ritrovo's own, in this repository, mounted at /ritrovo/demo/config.
# It used to be Trovato's tutorial copy inside the image; the content model is
# Ritrovo's to define, so the whole set moved here and the image's copy is no
# longer read. See demo/config/README.md.
#
# It imports as ONE set because import will not take it any other way: references
# are resolved across the whole directory and then the database, and an
# unresolved one fails the import with nothing written. The search field configs
# name the conference and speaker types, the tiles and aliases name the gathers,
# the tags name their category and their parents, and the seed's items name the
# type and the stage.
#
# --dry-run first because that validation is the expensive half and runs either
# way: a preflight costs a second and names every offending file.
#
# Between the two, the four sidebar tiles are dropped so the import writes them
# anew. An import never changes the type of a tile that exists (FRICTION.md,
# G-CONFIG-IMPORT-KEEPS-A-TILE-S-TYPE), and a database made before these four
# became `gather_query` tiles still holds them as `custom_html`, which would
# render them empty. A tile that is not there is no error, so a new site passes
# through this unchanged.

say "importing Ritrovo's config set from $RITROVO_CONFIG_DIR"
./trovato config import "$RITROVO_CONFIG_DIR" --dry-run
stale_tiles="$(mktemp)"
for n in 1 2 3 7; do
    printf '{"type":"delete","kind":"tile","id":"0193a5a0-0003-7000-8000-00000000000%s"}\n' "$n"
done >"$stale_tiles"
./trovato import "$stale_tiles"
rm -f "$stale_tiles"
./trovato config import "$RITROVO_CONFIG_DIR"

# ── 3b. The demo accounts' roles, which the import just created ─────────────

demo_users_grant_roles

# ── 4. Enable the six plugins ───────────────────────────────────────────────

say "enabling the Ritrovo plugins"
for plugin in $RITROVO_PLUGINS; do
    ./trovato plugin enable "$plugin"
done

# Enabled here rather than anywhere later because the kernel snapshots the enabled
# set when it builds its state: CronService reads it once at startup, and enabling
# trovato_search on a server that is already running leaves the Pagefind rebuild
# switched off until the next restart. Step 6 is that restart.
say "enabling the kernel plugins the demo uses"
for plugin in $KERNEL_PLUGINS; do
    ./trovato plugin enable "$plugin"
done

# ── 5. The seeded content ────────────────────────────────────────────────────
#
# Its own directory and its own import because config import does not recurse:
# it reads the .yml files in the directory it is given and skips subdirectories,
# which is what keeps the seeds out of the configuration set proper.
#
# Two seeds, both pure database writes, so they run here rather than against the
# live server. seed-italian is Part 7's content-translation demonstration.
# seed-content is Ritrovo's: descriptions, speakers, topics and editor notes on
# the conferences the importer landed bare, so the demo shows a filled-in
# conference without anyone typing one in, and the static pages the footer links
# to (About, Contact, Data sources, Privacy).

# Speakers first: the seeded conferences carry field_speakers referencing them,
# and while nothing validates an item's field references, a conference imported
# before its speakers renders a list of nothing until the next import.
say "importing the seeded speakers"
./trovato config import "$RITROVO_CONFIG_DIR/seed-content"

say "importing the Italian seed content"
./trovato config import "$RITROVO_CONFIG_DIR/seed-italian"

# The API documentation page, built from docs/API.md on every start so the page
# the footer links to is the reference in this checkout, never a copy of it that
# drifts. A kernel `page` item like About and Privacy (demo/config/seed-content),
# its body the Markdown verbatim under a YAML block scalar, which takes any text
# as long as every line is indented: so every line is.
API_DOC="${RITROVO_DOCS_DIR:-/ritrovo/docs}/API.md"
if [ -f "$API_DOC" ]; then
    say "importing the API documentation page from $API_DOC"
    api_dir="$(mktemp -d)"
    {
        echo "id: 7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e05"
        echo "type: page"
        echo "title: API documentation"
        echo "language: en"
        echo "status: 1"
        echo "created: 1794700000"
        echo "changed: 1794700000"
        echo "fields:"
        echo "  body:"
        echo "    format: markdown"
        echo "    value: |"
        # The first heading is the page title already.
        sed '1{/^# /d;}' "$API_DOC" | sed 's/^/      /'
    } >"$api_dir/item.7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e05.yml"
    {
        echo "id: '9e3b0a61-4f0e-4a43-8d0c-2a6b5f1e7c05'"
        echo "source: /item/7c1d4c55-2d39-4b4a-9a3e-0b1f6a2c9e05"
        echo "alias: /api-docs"
        echo "language: en"
        echo "stage_id: '0193a5a0-0000-7000-8000-000000000001'"
        echo "created: 1794700000"
    } >"$api_dir/url_alias.9e3b0a61-4f0e-4a43-8d0c-2a6b5f1e7c05.yml"
    ./trovato config import "$api_dir"
    rm -rf "$api_dir"
else
    echo "warning: $API_DOC not found; /api-docs will be 404" >&2
fi

# ── 6. Serve ─────────────────────────────────────────────────────────────────
#
# ritrovo_importer's tap_install ran in step 4 and left the confs.tech batches
# on the ritrovo_import queue. The cron service drains it from here on.

export PORT="$SERVE_PORT"
say "serving on port $PORT"
exec ./trovato serve
