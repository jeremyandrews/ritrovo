# Installing Ritrovo

Two paths. The first needs Docker and five minutes. The second is the one a
developer wants, and it is the same steps with the automation taken off.

Ritrovo installs as a pure overlay either way. Nothing is copied into Trovato and
nothing in it is edited: the kernel's three search-path settings (`PLUGINS_DIR`,
`TEMPLATES_DIR`, `STATIC_DIR`) each take a colon-separated list where later
entries win, so Ritrovo is simply appended to the end.

## The one-command demo

```bash
scripts/serve-demo.sh
```

That brings up Postgres and Redis, compiles the six plugins to WebAssembly in a
throwaway container, and starts the **pinned** kernel image with the Ritrovo
overlay on its search paths. Since A11 the pin is a kernel `main` revision's nightly
image rather than a release, because no release carried what Ritrovo needed
(`kernel-release.toml`):

<!-- kernel-release:begin image -->
    ghcr.io/jeremyandrews/trovato:nightly-db9d1ef
<!-- kernel-release:end image -->

It then completes the installer over HTTP, imports the tutorial config set,
enables the plugins, drains the conference import queue, loads the Italian seed
content, points the front page at the welcome page, and checks the result and
prints what it saw. `http://localhost:3000` is a populated site when it returns.

The demo is the compose file, so this reaches the same site on its own — it just
does not report when it has finished:

```bash
docker compose -f docker-compose.demo.yml up
```

| | |
|---|---|
| check a running demo | `scripts/verify-demo.sh` |
| logs | `docker compose -f docker-compose.demo.yml logs -f trovato` |
| the cron poker's progress | `docker compose -f docker-compose.demo.yml logs -f cron` |
| start over | `scripts/serve-demo.sh --fresh` |
| stop, and delete the volumes | `scripts/serve-demo.sh --down` |

Defaults worth knowing: the admin account is `admin` / `ritrovo-demo-password`
(the kernel's minimum is 12 characters, not the 8 an older draft of this file
claimed), the host port is 3000, and `CRON_KEY` is `ritrovo-demo-cron-key`. All
three are environment variables; see the header of `docker-compose.demo.yml`.

Two kernel settings the demo sets because it is served over plain HTTP on
localhost, and which an internet-facing install must not copy:

- `COOKIE_SECURE=never`. The kernel marks its session cookie `Secure` by default
  since its 0.107 line, and a browser never sends a `Secure` cookie back over
  `http://`, so without this nobody stays signed in. Behind TLS, leave it unset (the
  kernel's default, `always`).
- `TRUSTED_PROXIES` is unset, so the kernel believes no `X-Forwarded-For` or
  `X-Forwarded-Proto` header. Behind a reverse proxy, set it to the proxy's
  address or CIDR so rate limits and the cookie see the real client.

### What takes the time

`ritrovo_importer`'s `tap_install` fetches every confs.tech topic/year file from
2015 to the current year and pushes each as a queue batch. That is a few hundred
HTTP requests, and the kernel drains at most 100 queue items per cron call, so
the import is minutes rather than seconds. The site is browsable throughout; it
just has fewer conferences in it than it will have. `serve-demo.sh` waits for the
`cron` service to report the queue drained before it runs its checks.

## API version

<!-- kernel-release:begin api -->
Each plugin declares `api_version = "0.108"` in its `.info.toml`, matching the
`KERNEL_API_VERSION` of (0, 108) at the commit the SDK is pinned to,
`db9d1ef6032f69731776edae4b46c2a961fe1251` (Trovato 0.108.0).
<!-- kernel-release:end api -->

That value lives in the manifest, not the compiled `.wasm`, and the kernel reads
it at install time, so it is a plain declaration, not something baked in at
build. It is written by `scripts/sync-kernel-release.sh` from
`kernel-release.toml`, along with every other place the release is named.

The kernel accepts a plugin when the plugin's major equals the kernel's and the
plugin's minor is less than or equal to the kernel's. A manifest therefore states
the oldest kernel a plugin is promised to run on, and the honest value is the
contract the plugins were compiled and tested against. On 2026-08-21 that was
`0.99`, and the plugins ran unchanged on the `0.101` kernel. On 2026-09-17 the SDK
pin moved to `v0.102.0`, so the manifests moved with it. The consequence is
deliberate: these plugins refuse any kernel older than the release named above,
which is a kernel they were never built or verified against.

(Earlier revisions of these manifests declared `1.0`, copied from an SDK crate
that labelled itself `1.0.0` ahead of the released kernel. That mismatch made the
kernel reject every plugin at enable time with `requires API 1.0 but kernel
provides API 0.99`. Declaring the released version was the correct fix, and the
mismatch is gone at the source too: the SDK is pinned at a release tag of the
public Trovato repository, where the crate version, the manifests and
`KERNEL_API_VERSION` agree.)

**Every feature is available.** The importer's two admin screens
(`/admin/content/ritrovo-importer/conferences`, `/admin/config/ritrovo-importer`) used to 404, and the
caveat that lived here blamed the kernel: it said `tap-api` was "an export added
after 0.99". That was wrong on both counts. `tap-api` shipped *in* 0.99.0, and
the reason those paths 404ed was on this side of the boundary — the entries were
built with `MenuDefinition`, which leaves `handler_type` at `"page"`, and the
plugin exported nothing to answer them, so the kernel correctly served a 404. Both
are fixed: the entries are `MenuRoute::route`, `tap_page` serves them, and since
A44 they are at addresses the kernel leaves to the plugin. The walkthrough below is what the one-command demo
runs unattended, and that was most recently verified end to end against the
released `0.102.0` kernel on 2026-09-17.

## Installing by hand

The demo above is this section, automated. Follow it when you are working on
Ritrovo itself, or against a Trovato you built rather than the released image.

### Prerequisites

PostgreSQL 15+, Redis 7+, and a Rust toolchain. No credentials and no private
repository: the SDK is a git dependency on the public Trovato repository (see
[Building](../README.md#building)).

### Steps

```bash
# 1. Build the plugins and stage them where a search path can reach them.
cd ritrovo
cargo build --target wasm32-wasip1 --release
scripts/assemble-overlay.sh                    # -> overlay/plugins/<name>/
scripts/build-kernel-plugins.sh                # trovato_semantic, for similar conferences

# 2. Build the kernel from a Trovato checkout you never modify.
cd ../trovato
cargo build --release --bin trovato

# 3. Point the three search paths at both trees. Ritrovo comes last so it wins
#    name collisions. The FIRST static dir receives the generated Pagefind
#    index, so it must be writable and must not be inside the Trovato checkout.
export DATABASE_URL="postgres://trovato:trovato@localhost:5432/ritrovo"
export REDIS_URL="redis://127.0.0.1:6379/0"
export CRON_KEY="change-me"
export PLUGINS_DIR="$PWD/plugins:$RITROVO/overlay/plugins"
# The kernel loads a plugin under these two names from a later directory only
# when they are listed here.
export PLUGIN_OVERRIDES="ritrovo_importer,trovato_semantic"
export TEMPLATES_DIR="$PWD/templates:$RITROVO/docs/tutorial/templates"
export STATIC_DIR="/var/tmp/ritrovo-index:$PWD/static:$RITROVO/docs/tutorial/static"
export UPLOADS_DIR="/var/tmp/ritrovo-uploads"

# Every plugin must be able to load. This prints each one that would not, and why.
./target/release/trovato plugin check

# 4. Start it, then complete the web installer at http://localhost:3000
#    (admin password minimum is 12 characters, not the 8 INSTALL.md claims).
./target/release/trovato

# 5. Enable the three plugins whose permissions the role files name, then stop the
#    kernel and start it again: only a start registers what a plugin declares, and
#    the import refuses a permission nobody has declared. In a second terminal, with
#    the same exports:
for p in trovato_comments ritrovo_notify ritrovo_access; do
    ./target/release/trovato plugin enable $p
done

# 6. Import Ritrovo's configuration set BEFORE enabling the other plugins: see the
#    note below. It is the only copy: Trovato's tutorial imports this same
#    directory (`docs/tutorial/config` was deleted from the kernel in f3daf40).
#    Upgrading a site whose sidebar tiles are still `custom_html`: first delete
#    those four with `trovato import`, as step 3 of scripts/demo-bootstrap.sh
#    does; a configuration import does not change the type of a tile.
./target/release/trovato config import $RITROVO/demo/config --dry-run
./target/release/trovato config import $RITROVO/demo/config

# 7. Enable the other four. Plugins install automatically but stay disabled,
#    because each of Ritrovo's declares default_enabled = false.
for p in ritrovo_importer ritrovo_cfp ritrovo_forms ritrovo_translate; do
    ./target/release/trovato plugin enable $p
done

# 8. Restart. The kernel runs cron on its own timer (every 300 seconds by
#    default; `cron_interval_secs` on the cron report, or the CRON_INTERVAL_SECS
#    environment variable, where 0 turns it off), and each run drains at most
#    100 import batches. To drain the first import faster, call cron yourself
#    until the queue is empty:
curl -X POST http://localhost:3000/cron/$CRON_KEY

# 9. The seeded content: Ritrovo's speakers, pages and welcome page, then the
#    Italian translations, each its own import because import does not recurse.
./target/release/trovato config import $RITROVO/demo/config/seed-content
./target/release/trovato config import $RITROVO/demo/config/seed-italian
```

The front page is `variable.site_front_page.yml` in the configuration set: the
welcome page item in `demo/config/seed-content`, so `/` renders Ritrovo's
`page--front.html` once that seed is imported; until then `/` shows the
kernel's promoted listing. The kernel serves the configured front page in place,
whatever local path it names (`crates/kernel/src/routes/front.rs`, `dispatch`).

### Checking the install

Log in as the admin you created and open the importer's two screens:

- `/admin/content/ritrovo-importer/conferences` — what the importer has landed, newest first.
- `/admin/config/ritrovo-importer` — the importer's own state: last run, which topics
  the next cron cycle takes, how many ETags are cached, how many topic terms
  resolved, and how many jobs are waiting in the queue.

Both are read-only operator views. Both must return 200 for an administrator and
401 for an anonymous visitor; the kernel checks each entry's declared permission
(`view conference content` and `administer conference import`) before the plugin
sees the request.

Also worth opening: `/conferences` (the front page redirects here), `/speakers`,
`/cfps`, `/search?q=rust`, and `/it/conferenze` — the Italian listing, which
renders with `lang="it"`. `scripts/verify-demo.sh` checks all of these against a
running site and prints what it found, including the conference counts, so it is
worth running by hand after a manual install too.

**Ordering matters.** `ritrovo_importer` resolves the topic taxonomy once, in
`tap_install`. Enable it before importing the config and it finds 0 of 22 terms,
and its first batches have no conference type to go into. If that happens, the plugin
says so in the log; recover with `UPDATE plugin_status SET tap_install_called =
FALSE WHERE name = 'ritrovo_importer';` and restart. On a correct run the log says
`discover_taxonomy_uuids: 22/22 terms found`, which is the line to grep for.

**The Italian URLs need Ritrovo's own aliases.** Trovato's tutorial config set
declares them with the language prefix included (`/it/conferenze`), but the
kernel's language middleware strips `/it/` before the alias lookup runs, so those
rows can never match and the paths 404. `demo/config/` carries the same three
aliases stored prefix-free, which is what the middleware asks for; step 6 above
imports them. The reasoning is in `demo/config/README.md`.

### Upgrading a site that runs

The pinned kernel turns tags, tiles, translations and menu links into items, which
needs the site stopped and cannot be undone without a backup. Read the kernel's
`UPGRADING.md` and `upgrading.d/` at the pinned commit first. Then:

1. Stop every server of the site, and its cron caller.
2. Back up the database: `pg_dump -Fc "$DATABASE_URL" > before-upgrade.dump`.
3. Put the new kernel and the new overlay in place, export `PLUGIN_OVERRIDES` as
   above, and run `trovato plugin check`. Go on only when it names no refused plugin.
4. Start the kernel once. It migrates before it serves. Plugins are enabled already.
5. Import the configuration set again, as in step 6 above, and restart.

The two comment permissions pass from `ritrovo_access` to `trovato_comments` at the
first start, and the roles keep them. `scripts/serve-demo.sh` without `--fresh` does
steps 3 to 5 to a demo that exists.

## Templates and static assets

Every template under `docs/tutorial/templates` is Ritrovo's: the page, item,
gather and tile templates that give the site its layout, layered over the
kernel's `templates/` by the same search-path mechanism as everything else.
`ritrovo.css` under `docs/tutorial/static` is the stylesheet.

Some of them started as copies of the Trovato tutorial's own templates, vendored
so a demo running on the kernel image alone needed nothing but Docker, and
`scripts/check-tutorial-templates.sh` held the copies to the pinned kernel. The
direction has since flipped: Trovato's tutorial now mounts this repository and
reads these templates (`TEMPLATES_DIR=/app/templates:/ritrovo/docs/tutorial/templates`,
Part 2 of the tutorial), and no kernel file is the source of any of them, so
there is nothing left to diff and the script is gone (A18).

The overlay itself is still plugins and nothing else. These files sit in
`docs/`, on `TEMPLATES_DIR`, where a reader can see whose they are.
