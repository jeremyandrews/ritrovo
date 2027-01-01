# Ritrovo

Ritrovo is a conference management reference application built on [Trovato](https://github.com/jeremyandrews/trovato). It plays the role for Trovato that Umami plays for Drupal: a fully-functional demo installation that exercises real-world plugin composition and doubles as end-to-end documentation.

## Status

Extracted from the Trovato monorepo on 2026-04-14 via `git filter-repo`. History is preserved for all Ritrovo-specific commits.

**Builds standalone, from public sources.** All six plugins compile to WebAssembly against the Trovato SDK as an external git dependency on the public Trovato repository, with no Trovato checkout anywhere on disk and no credentials. See "Building" below.

**Runs standalone, on the released kernel.** `scripts/serve-demo.sh` stands the
whole site up against the pinned `ghcr.io/jeremyandrews/trovato` image, with
Docker as the only prerequisite. Verified against release 0.102.0 on 2026-09-17,
from empty volumes (images already pulled) to a checked site in 2m31s: all five
plugins enabled, 269 import batches drained, 5,661 conferences landed on that run
(159 of them upcoming), the importer's two admin screens answering 401 to an
anonymous visitor and 200 to an administrator, `/search?q=rust` returning 37
results, and `/it/conferenze` rendering with `lang="it"`. The conference count
moves run to run: confs.tech is live data. (The previous run, against 0.101.0 on
2026-08-21, took 1m41s and landed 5,644 conferences, 160 upcoming.)

## The demo, in one command

```bash
git clone https://github.com/jeremyandrews/ritrovo.git
cd ritrovo
scripts/serve-demo.sh
```

Docker is the only prerequisite. No Trovato checkout, no Rust toolchain, no
credentials. When it finishes, <http://localhost:3000> is a populated conference
site: a filterable listing of upcoming conferences imported from confs.tech,
speaker pages, open calls for papers, search, the importer's two admin screens,
and the same listing in Italian.

What it stands up, in order, because the order is the interesting part:

| | |
|---|---|
| Postgres 16, Redis 7 | the kernel's two dependencies |
| Mailpit | the demo's mail catcher: every message the site sends lands here and nowhere else (see "Mail on the demo" below) |
| the six Ritrovo plugins | compiled to WebAssembly in a throwaway `rust:1-bookworm` container, staged into an overlay volume |
| `ghcr.io/jeremyandrews/trovato` | the kernel image at the pinned revision (a release tag, or since A11 a `nightly-<sha>` image), unmodified, with the overlay appended to its three search paths, and `PLUGIN_OVERRIDES` naming the two plugins whose names the kernel keeps for its own directory |
| the installer | completed over HTTP, so nobody has to fill in a form |
| the tutorial config set | imported **before** the plugins are enabled, which is the trap: `ritrovo_importer` resolves the topic taxonomy once, in `tap_install` |
| the six plugins | enabled, then a restart, which is when `tap_install` fires and the conference import begins |
| a cron poker | the kernel runs cron on its own timer, every 300 seconds by default, and each run drains at most 100 import batches; the poker calls `POST /cron/<key>` every few seconds so the first import drains in minutes, then once a minute |
| the Italian seed content | Part 7's content-translation set |
| the front page | the welcome page item, rendered by `page--front.html` with the upcoming conferences under it |

`scripts/serve-demo.sh` is a wrapper that waits for all of that and then checks
it. The demo itself is the compose file, so this works too, it just does not tell
you when it has finished:

```bash
docker compose -f docker-compose.demo.yml up
```

To check a running demo, or to see what it found:

```bash
scripts/verify-demo.sh          # plugin status, conference counts, 401/200, search, Italian
scripts/serve-demo.sh --down    # stop it and delete its volumes
```

The full walkthrough, including installing Ritrovo onto a Trovato you built
yourself, is [docs/INSTALL.md](docs/INSTALL.md).

### Mail on the demo

The demo sends real mail into a mail catcher and never out of it. Its
`mailpit` service is [Mailpit](https://mailpit.axllent.org), pinned by image
digest (`axllent/mailpit:v1.27@sha256:e22dce5b…`, the multi-platform index, so
an arm64 Mac and an amd64 CI runner run the same build). The kernel is pointed
at it with `SMTP_HOST=mailpit`, `SMTP_PORT=1025` and `SMTP_ENCRYPTION=none`
(`docker-compose.demo.yml`). Its SMTP port is reachable on the demo network
only; its web UI and API are published on the loopback interface alone:

- <http://localhost:8025>, or `RITROVO_MAILPIT_PORT` to move it.

What arrives there: `ritrovo_notify`'s comment notices and daily digests, and
the kernel's own mail (an item author's comment notice, password resets). To
see one, sign in as `editor_alice` (`docs/EDITORIAL.md`), press **Subscribe**
on any conference page, sign in as `viewer_carol` in another browser and
comment on it; within a minute (the cron poker's interval) Mailpit shows
"New comment on …" to `editor_alice@ritrovo.example`. A member who chooses
"one daily digest" on their subscriptions page instead gets one mail a day,
at the first cron run after midnight UTC, listing the day before's comments.

Never point the `SMTP_*` settings at a real relay: the demo accounts'
addresses are made up. `scripts/verify-demo.sh` reads the delivered mail back
from Mailpit's API (`MAILPIT_URL`, default `http://localhost:8025`) and deletes
the messages its own run caused.

The demo runs without any AI provider key, and every AI feature degrades cleanly.
To turn AI on, set two environment variables; [docs/AI.md](docs/AI.md) says
which, what each feature costs and what is switched on.

## Repository layout

```
kernel-release.toml       The pinned Trovato release, authored here and nowhere
                          else; every other mention is written from it
docker-compose.demo.yml   The one-command demo: Postgres, Redis, the released
                          kernel image, a plugin builder, a cron poker
scripts/
  serve-demo.sh           Bring the demo up, wait for the import, check it
  demo-bootstrap.sh       The install recipe, run inside the kernel container
  demo-cron.sh            The cron poker: drains the first import fast
  verify-demo.sh          What a populated site looks like, asserted over HTTP
  assemble-overlay.sh     Stage built plugins into overlay/ for PLUGINS_DIR
  build-kernel-plugins.sh Add the kernel plugins its image lacks to overlay/
  sync-kernel-release.sh  Write kernel-release.toml into every file that names
                          the pinned release
plugins/                  Each plugin's tests/ holds its host-in-the-loop suite
  ritrovo_access/         Editorial workflow / role-based access control
  ritrovo_cfp/            Call for Papers submission + review
  ritrovo_importer/       Content import tooling
  ritrovo_notify/         Subscriptions, and the notifications the kernel cannot deliver yet
  ritrovo_translate/      Multi-language content translation workflow
tests/host/               The kernel harness every host-in-the-loop suite includes,
                          and the slice of Trovato's tutorial config they import
demo/
  config/                 The two pieces of config the tutorial set does not
                          carry: the front page and the Italian aliases
  checks/                 Tests pinning the demo's wiring to the repository
docs/
  INSTALL.md              The demo, then the manual walkthrough
  AI.md                   Turning the kernel's AI features on: two keys, the
                          budgets, the cost, what happens with no key
  ritrovo/                Architecture, epics, design docs
  tutorial/templates/     Ritrovo's templates; Trovato's tutorial mounts them
  tutorial/static/        ritrovo.css
FRICTION.md               Kernel gaps this repository has hit, for Trovato's backlog
CHANGELOG.md
```

## Building

Ritrovo plugins compile to WebAssembly modules that Trovato loads at runtime.

**No Trovato checkout is required.** `trovato-sdk` is consumed as a git dependency
pinned by revision in the workspace `Cargo.toml`, so the entire build is:

```bash
git clone git@github.com:jeremyandrews/ritrovo.git
cd ritrovo
cargo build --target wasm32-wasip1 --release
```

Artifacts land in `target/wasm32-wasip1/release/ritrovo_*.wasm`. Install each
alongside its `*.info.toml` (and `migrations/`, where the plugin has them), or
run `scripts/assemble-overlay.sh` to stage all five into `overlay/plugins/` in
the layout `PLUGINS_DIR` expects. Installing into a Trovato instance is
[docs/INSTALL.md](docs/INSTALL.md).

### Prerequisites

- **Rust toolchain** — pinned by `rust-toolchain.toml` (1.96.0) and installed
  automatically by rustup, including the `wasm32-wasip1` target. Nothing to do
  by hand.
- **Nothing else.** No credentials, no private repository, no Trovato checkout.
  `trovato-sdk` comes from the public
  [Trovato repository](https://github.com/jeremyandrews/trovato) over HTTPS, so
  `git clone` and `cargo build` is the whole story.

  This was not true until recently: the `trovato-sdk` dependency pointed at an
  unpublished development repository, so the build worked only for someone who
  already had access to a private repo, which is the opposite of what a public
  reference application is for. That repository is archived and is not the repo
  of record.

### Which SDK revision this builds against

The pin is a specific commit, not a branch, so "Ritrovo builds against the
published contract" names a contract rather than whatever `main` happens to be
today. It is authored in exactly one place, `kernel-release.toml`, and written
from there into every file that repeats it:

<!-- kernel-release:begin pin -->
| | |
|---|---|
| source | Trovato `main`, no release tag |
| `rev` | `db9d1ef6032f69731776edae4b46c2a961fe1251` |
| image | `ghcr.io/jeremyandrews/trovato:nightly-db9d1ef` |
| Trovato version | 0.108.0 (the workspace version at that commit) |
| `KERNEL_API_VERSION` | (0, 108) |

A nightly pin. The `rev` is a commit on Trovato's `main`, and the
`ghcr.io/jeremyandrews/trovato:nightly-db9d1ef` image is the multi-arch nightly whose build
provenance names that commit, so the SDK the plugins compile against and the
kernel the demo runs are the same code. The plugin manifests declare
`api_version = "0.108"` to match.
<!-- kernel-release:end pin -->

(Before 0.99 the two did not agree: that SDK crate labelled itself `1.0.0` ahead
of the kernel Trovato ships, and manifests copied from it were rejected at enable
time with `requires API 1.0 but kernel provides API 0.99`.)

To build against a different contract revision:

```bash
scripts/sync-kernel-release.sh --set-version X.Y.Z   # a release tag
scripts/sync-kernel-release.sh --set-nightly main    # kernel main's newest nightly image
scripts/sync-kernel-release.sh --set-nightly 81290cc # the nightly image of one main commit
```

`--set-version` resolves the tag against the public Trovato repository and refuses
a tag that does not exist. `--set-nightly` reads the commit out of the nightly
image's own build provenance (`docker buildx imagetools inspect`), so the image and
the `rev` cannot disagree, and reads the version from Trovato's `Cargo.toml` at that
commit. Either writes the version and the commit (and for a nightly the image tag)
into `kernel-release.toml`, and rewrites every derived location: both `rev`s and the pin block above in
`Cargo.toml`, `api_version` in all five plugin manifests, the kernel image on
both demo services, and the generated blocks in this file and `docs/INSTALL.md`. Review the diff.
`cargo test --workspace` fails if any of those disagree with
`kernel-release.toml`, so a missed location is a test failure rather than
something a reader discovers.

The `Kernel main` workflow (`.github/workflows/kernel-nightly.yml`) runs
`--set-nightly main` every night in CI without committing it, builds and tests
against the result, and keeps one issue, "Kernel main breaks Ritrovo", open while
that fails.


### Verifying a build

A plugin's `[capabilities] host_interfaces` must list exactly the
`trovato:kernel/<iface>` imports its compiled module actually has. The kernel
rejects the plugin at load time otherwise. Derive the list from the artifact, not
from reading the source — the SDK's tap macros generate host calls that no tap
body contains:

```bash
wasm-tools print target/wasm32-wasip1/release/ritrovo_notify.wasm \
  | grep '(import "trovato:kernel/'
```

## Testing

Two layers, and CI runs both on every push (`.github/workflows/ci.yml`):

- **Unit tests** in each plugin's `src/lib.rs`, and the demo's wiring checks in
  `demo/checks`. No services needed.
- **Host-in-the-loop suites** in `plugins/<name>/tests/<name>_host.rs`. Each
  loads the plugin's compiled module from the assembled overlay and drives it
  through the Trovato kernel at the pinned revision: the kernel's own install,
  enable and migration code, its tap dispatcher, `ItemService`, queue drain and
  router, against a real Postgres (and Redis, for the importer's admin screens).
  No test reaches the network: the importer's confs.tech fetch is answered from
  `plugins/ritrovo_importer/tests/fixtures/` by a local HTTPS server.

```bash
docker run -d --name ritrovo-test-pg -p 127.0.0.1:55432:5432 \
  -e POSTGRES_USER=trovato -e POSTGRES_PASSWORD=trovato -e POSTGRES_DB=trovato pgvector/pgvector:pg17
docker run -d --name ritrovo-test-redis -p 127.0.0.1:56379:6379 redis:7-alpine

cargo build --target wasm32-wasip1 --release && scripts/assemble-overlay.sh
scripts/build-kernel-plugins.sh
DATABASE_URL=postgres://trovato:trovato@127.0.0.1:55432/trovato \
REDIS_URL=redis://127.0.0.1:56379 \
cargo test --workspace
```

The suites write to that database freely, so point them at one that holds
nothing you want. The one-command demo itself runs weekly in
`.github/workflows/demo.yml`, which says why weekly.

## Next steps (fix-it phase)

- [x] Decide if `trovato-sdk` should be consumed by path (sibling checkout), git revision, or crates.io publish — **git revision**, pinned to the contract-freeze commit
- [x] Verify each plugin builds standalone
- [x] Add CI (GitHub Actions) for `cargo check` + `cargo clippy` on the wasm target — `.github/workflows/ci.yml`, which also gates the demo's wiring
- [x] A one-command demo on the released kernel, standing up unattended — `docker-compose.demo.yml`
- [x] Document the end-to-end "install Ritrovo on a fresh Trovato" walkthrough — [docs/INSTALL.md](docs/INSTALL.md)
- [ ] Decide: is Ritrovo a published product or a reference demo? The answer shapes release cadence, versioning, and public marketing

## License

GPL-2.0-or-later, matching Trovato.
