# Ritrovo: The Editorial Workflow

How a conference gets from the importer to the public site, who is allowed to
move it, and what to type to watch it happen.

This is tutorial material and a record of what was verified. Every numbered step
below was run against the demo stood up from empty volumes with
`scripts/serve-demo.sh` on 2026-09-18, and the responses quoted are the ones it
gave. Where the kernel cannot do something the brief asks for, the step says so
and names the `FRICTION.md` entry rather than pretending.

**Kernel:** Trovato `v0.102.0`, rev `20baa121810b5c656b3f80028335770069fab5e0`.

---

## The pipeline

```
confs.tech ──▶ Incoming ──▶ Curated ──▶ Live ──▶ the public site
   importer     editor       publisher
```

Three stages, configured in `demo/config/stage.*.yml`, plus a fourth,
`legal_review`, which exists to show that adding a stage is configuration rather
than code. Each is a `category_tag` in the synthetic `stages` category with a
`stage_config` row carrying its machine name and visibility.

| Stage | Visibility | Who can see what is on it |
| :- | :- | :- |
| Incoming | internal | editors, publishers, administrators |
| Curated | internal | editors, publishers, administrators |
| Legal Review | internal | editors, publishers, administrators |
| Live | public | everyone, including anonymous visitors |

**Visibility is enforced by the kernel, not by a template.** `ItemService::check_access`
denies an unauthenticated viewer any item on an internal stage before it asks any
plugin, and for a signed-in viewer it asks `ritrovo_access`, whose `Deny` is
final. A conference on Incoming answers **404** to a visitor: not a styled "no
access" page, but the absence a 404 is built from, which is the right answer
because the existence of an unreviewed conference is itself not public.

Only one stage may be public: `uq_stage_visibility_public` is a partial unique
index, so "promote to Live" is the only way to make anything public and there is
no second public stage to leak through.

---

## The three editorial accounts

Created by `scripts/demo-bootstrap.sh` when the demo bootstraps: each account through the
kernel's own `/admin/people/add` form as the administrator, then its role with
`trovato user role-add`. Through 0.103 `ritrovo_access`'s `tap_install` inserted them by
SQL; on the pinned kernel `users` and `user_roles` are under the raw-SQL floor, so no
plugin can write them, and the kernel's own paths are the right ones anyway. The host
tests make the same three through the kernel's `User` and `Role` models
(`tests/host/mod.rs`, `create_demo_users`). **These
passwords are published because the point of the accounts is that you log in as
each one and see a different site.** They exist only on a demo database.

| User | Password | Role | What they can do that the one above cannot |
| :- | :- | :- | :- |
| `viewer_carol` | `ritrovo-viewer-demo` | viewer | read Live |
| `editor_alice` | `ritrovo-editor-demo` | editor | see Incoming and Curated, edit any conference, promote Incoming to Curated |
| `publisher_bob` | `ritrovo-publisher-demo` | publisher | publish Curated to Live, and unpublish |
| `admin` | `ritrovo-demo-password` | administrator | everything, plus `/admin` |

Log in at `/user/login`.

### Why the bootstrap creates them rather than the registration form

The brief's recipe is to register the three and activate them by SQL, and that is
what this did first. It cannot work on this kernel. **The registration rate limit
is counted twice per request** — once in the middleware and once in the handler —
so the configured three per hour admits **one** account per hour. On a completely
clean install the first POST succeeds, the second is refused by the handler and
the third by the middleware, each with a different error shape.
`FRICTION.md`, `G-RATE-LIMIT-COUNTED-TWICE`.

To watch registration itself, register a fourth account by hand at
`/user/register`. Exactly one will succeed per hour, for the reason above. It
will land inactive and with no role. Through 0.103 nothing in the kernel could activate
it or give it one. On the pinned kernel the administrator can, at `/admin/people`, and
`trovato user role-add <name> <role>` gives a role from the command line, which is what
the bootstrap uses.

---

## Walkthrough 1: follow a conference from import to the public site

1. **Stand the demo up from nothing.**

   ```sh
   docker compose -f docker-compose.demo.yml down -v
   scripts/serve-demo.sh
   ```

   Wait for the import queue to drain. It takes a few minutes; watch it with
   `docker compose -f docker-compose.demo.yml exec -T postgres psql -U trovato -d ritrovo -tAc 'select count(*) from plugin_queue'`.

2. **See where the importer put everything.**

   ```sh
   docker compose -f docker-compose.demo.yml exec -T postgres psql -U trovato -d ritrovo \
     -c "SELECT sc.machine_name, count(i.id) FROM stage_config sc
         LEFT JOIN item i ON i.stage_id = sc.tag_id AND i.type = 'conference'
         GROUP BY 1 ORDER BY 1;"
   ```

   On the verified run: `incoming 5561`, `curated 20`, `live 75`, `legal_review 0`.

   Everything the importer fetched is on **Incoming**. It gets there because the
   importer writes its own `INSERT` through the raw-SQL host call and binds
   `stage_id` itself. No other path can: `item-api`'s `save-item` hardcodes
   `stage_id: None`, and a configuration set cannot name a stage for an item at
   all (`G-CONFIG-ITEM-CANNOT-NAME-A-STAGE`), which is why the seeded conferences
   in `demo/config/seed-content` are on Live whatever anyone wants.

   The Curated and Live counts are the demo seed: `ritrovo_access`'s `tap_cron`
   publishes the soonest 60 upcoming conferences and curates the next 20, once,
   when enough of the import has arrived. It stands in for editorial work nobody
   is going to do by hand on five thousand rows, and it runs the same UPDATE the
   editorial screen runs.

3. **Look at it as a visitor.** Open `/conferences` in a private window. The
   listing is full, and every conference on it is on Live. Pick one and note its
   id from the URL.

4. **Try to reach an unreviewed one as a visitor.** Take an id from Incoming:

   ```sh
   docker compose -f docker-compose.demo.yml exec -T postgres psql -U trovato -d ritrovo -tAc \
     "select id from item where type='conference'
      and stage_id='0193a5a0-0000-7000-8000-000000000002' limit 1"
   ```

   Visiting `/item/<that id>` signed out gives **404**. Signed in as
   `viewer_carol`, still **404**: being signed in is not editorial standing.

5. **Log in as `editor_alice` and visit the same URL.** **200.** The same item,
   the same kernel, a different viewer. That difference is `tap_item_access`
   returning `Grant` where it returned `Deny`, and it is the kernel that asked.

6. **Open the editorial queue** at `/admin/content/ritrovo-access/editorial`. Three tabs,
   Incoming, Curated and Live, with a count each, a checkbox per conference, and
   the transitions you are allowed to make. As `editor_alice` from Incoming
   there is one button: **Promote to Curated**.

7. **Promote a few.** Tick two or three, press the button. The page comes back
   with `Moved 3 conference(s) from incoming to curated.` and the counts move.

8. **Log in as `publisher_bob` and open the Curated tab.** Two buttons now:
   **Publish to Live** and **Send back to Incoming**. `editor_alice` sees neither
   of those on Curated: publishing is the publisher's.

9. **Publish.** Tick the conferences you just curated, press **Publish to Live**.
   On the verified run: `Moved 2 conference(s) from curated to live.`

   Since A11 the publisher role carries the kernel's `publish content` as well as
   `ritrovo_access`'s `publish conferences`. The pinned kernel checks the workflow's
   transitions on import and refuses a permission it does not define, and it requires
   `publish content` for any write that changes what is published. So the curated to
   live transitions in `demo/config/variable.workflow.editorial.yml` name the kernel's
   permission, and so does `ritrovo_access`: **Publish to Live** and **Unpublish
   to Curated** are shown to, and accepted from, a role holding `publish content`,
   and nothing else. The screen moves a conference with a raw `UPDATE`, which the
   kernel's own check never sees, so the plugin's gate is the only one and must
   ask for what the kernel asks for. A role with `publish conferences` or
   `delete any content` and without `publish content` is refused with a 403
   (`publishing_on_the_editorial_screen_needs_publish_content`).

10. **Check as a visitor.** `/item/<id>` signed out is now **200**, and the
    conference appears in `/conferences`. Verified end to end on the run above.

### Step 10's page is current at once

A promoted conference appears in every **listing** immediately, because
listings query the database, and on its **own page** just as soon. The kernel
caches items in process, keyed by id, and the editorial screen moves a
conference with a raw `UPDATE` through `host::execute_raw`; since Trovato
`1dc0467` that host call bumps the item cache generation
(`crates/kernel/src/host/db.rs:306`), and the server clears the item cache on
its next 250 ms poll. `a_kernel_edit_and_a_plugin_s_raw_write_show_at_once_and_no_view_leaks`
publishes and unpublishes a conference on this screen and finds the change on
its page within that poll, on the kernel's default 300-second cache lifetime.

Until A12c this was the one wrinkle in step 10: no host call reached the item
cache (`G-PLUGIN-CANNOT-INVALIDATE-THE-ITEM-CACHE`, now fixed), a promoted
conference could 404 on its own page for up to five minutes, and the demo set
`CACHE_TTL_ITEMS: 10` to hide it while the screen warned after every move. The
setting and the warning are gone (docs/CACHING.md).

---

## Walkthrough 2: who may do what, and how they were told

1. **Look at the roles as configuration.** `demo/config/role.*.yml`, five files:
   `anonymous`, `authenticated`, `viewer`, `editor`, `publisher`. Those are their
   machine names, which a config file and `trovato user role-add` use; the label
   beside each is what people read. Administrator is not among them because the
   kernel seeds it: it is the role marked `is_admin`, and it bypasses every check
   in this document.

2. **Import them and watch the permissions land.**

   ```sh
   docker compose -f docker-compose.demo.yml exec -T postgres psql -U trovato -d ritrovo \
     -c "SELECT r.name, count(rp.permission) FROM roles r
         LEFT JOIN role_permissions rp ON rp.role_id = r.id GROUP BY 1 ORDER BY 1;"
   ```

3. **Notice what is missing** (at 0.102; since A7 `tap_perm` is dispatched and the
   roles carry `ritrovo_access`'s own permissions, so this step is history). The
   brief asks for seven permissions:
   `view incoming`, `view curated`, `edit conferences`, `publish conferences`,
   `post comments`, `edit own comments`, `edit any comments`. `ritrovo_access`
   declares all seven through `tap_perm`. **Not one of them is held by any role,
   and none can be.**

   | Brief's permission | Declared by | What the demo uses instead |
   | :- | :- | :- |
   | `view incoming conferences` | `ritrovo_access` | `edit any content` |
   | `view curated conferences` | `ritrovo_access` | `edit any content` |
   | `edit conferences` | `ritrovo_access` | `edit any content` |
   | `publish conferences` | `ritrovo_access` | `delete any content` |
   | `post comments` | `trovato_comments` | nothing; comments are Part 6 |
   | `edit own comments` | `trovato_comments` | nothing; comments are Part 6 |
   | `edit any comments` | `trovato_comments` | nothing; comments are Part 6 |

   **Why.** The kernel never dispatches `tap_perm`, so a plugin's permissions
   reach no registry, no permission grid and no config-import validation. Config
   import rejects a permission string it has never seen, and the grid at
   `/admin/people/permissions` cannot render one. `G-PERM-TAP-NOT-DISPATCHED`.

   **There is a loophole, and this demo deliberately does not use it.** Config
   import accepts a permission the kernel defines *or that some role in the
   database already holds*, and `trovato_comments` seeds its three onto its own
   role when it installs. Because that install happens before the config import
   in `scripts/demo-bootstrap.sh`, naming the comment permissions in the role
   files did import cleanly — and then failed everywhere else. The
   host-in-the-loop suites import the same set into a bare database where that
   plugin has never installed, and since import is all-or-nothing, three
   ungrantable strings failed all 94 files and wrote nothing.

   The lesson is worth more than the three permissions: **naming another plugin's
   permission in a configuration set makes the set depend on that plugin's
   install order.** `demo/config` now names only permissions the kernel itself
   defines, so it imports into any Trovato database.

4. **Understand the cost of the substitution.** `edit any content` is a site-wide
   kernel permission, so a Ritrovo editor is an editor of every item type rather
   than of conferences only. That is a real widening of access, recorded in
   `FRICTION.md` and in the role files themselves. `delete any content` is worse:
   the kernel has no permission that means "publish", because promoting a stage
   is not an operation it models, so nothing means the same thing and
   `delete any content` is used purely as the marker that separates a publisher
   from an editor. (Since A11 it no longer does: publishing on the editorial
   screen needs the kernel's `publish content`, as step 9 of Walkthrough 1 says,
   and `delete any content` grants nothing there.)

   `ritrovo_access` reads the brief's permission **first** and the substitute
   second, so the day the kernel dispatches `tap_perm` the role files gain four
   lines and nothing else changes.

5. **Do not save the permission grid.** Saving `/admin/people/permissions`
   rebuilds every role's permissions from the checkboxes it rendered, and it
   renders kernel permissions only, so a save revokes every plugin permission
   from every role — including the three comment permissions the demo depends on.
   `G-PERM-GRID-SAVE-REVOKES-PLUGIN-GRANTS`.

---

## Walkthrough 3: bulk publish

**It works, and it is not where you would look for it.**

The brief asks for bulk publish from Curated to Live as an operation on the admin
content list. The kernel's content list at `/admin/content` offers exactly three
bulk actions — publish, unpublish, delete — as three string literals in a
`matches!`, re-matched below with `unreachable!()` on the other arms. There is no
tap, no registry, no alter hook and no data-driven list: **a plugin cannot add a
fourth bulk action to that screen.** `G-BULK-ACTIONS-NOT-EXTENSIBLE`.

Note also that `publish` there is not publishing in the brief's sense. It sets
`status`, the draft flag. It does not touch the stage, so it cannot make anything
public that is sitting on Incoming.

So bulk publish lives on Ritrovo's own screen, `/admin/content/ritrovo-access/editorial`,
described in Walkthrough 1. Two further consequences of it being a plugin route,
both visible:

- **No flash message, no redirect.** No host call can write the session the
  kernel's flash messages live in, so the screen says what moved on the page
  that answers the POST. (`ApiResponse::redirect` exists now; it did not when
  this was built, `G-PLUGIN-ROUTE-NO-HEADERS`.) The POST
  renders its own result page instead. Reloading that page re-submits the POST;
  the form carries the stage it acted on and the UPDATE is conditional on the
  source stage, so a re-submission moves nothing a second time.
- **It is not in the admin sidebar.** That navigation is hardcoded in
  `templates/page--admin.html` and keys on two specific plugin names.

### Progress display

There is none, and the brief asks for one ("progress tracking via Redis
polling"). The kernel has a batch service that creates and polls a Redis progress
record, and **nothing anywhere executes a batch**: `update_progress`, `complete`
and `fail` have no callers outside their own module, and `operation_type` is a
free string with no implementation behind any value. `G-BATCH-NO-EXECUTOR`.

The kernel's own bulk publish does not use it either: it loops over the selected
ids inline in the request. Ritrovo's editorial screen does the same, for the same
reason, and the selection is bounded by a 50-row page.

---

## Walkthrough 4: revisions

**Since A11 this works.** On Trovato `main` `81290cc` an editor's save writes a
revision with its log message, and the same editor can open `/item/<id>/revisions`,
preview a revision at `/item/<id>/revisions/<rev>`, compare two at
`/item/<id>/revisions/compare?from=<rev>&to=<rev>` and revert with the button on the
history page. `an_editor_lists_previews_compares_and_reverts_revisions`
(`plugins/ritrovo_access/tests/ritrovo_access_host.rs`) does all four through the
kernel's routes. The brief's draft-while-live, cross-stage and emergency-unpublish
scenarios have not been walked (`docs/ritrovo/STATUS.md`, 35.4). The rest of this
section is the record of how it failed at 0.103.0, kept for the reader who meets an
older pin.

**At 0.103.0 this did not work, and the failure was the kernel's.** It was written up
rather than demonstrated because there was nothing to demonstrate.

What the brief asks for is edit, preview the draft, revert, and compare. Here is
the state of each at the pinned release.

1. **Edit a conference.** Works. Log in as `editor_alice`, open a conference on
   Incoming, `/item/<id>/edit`, change the title, save. The kernel writes an
   `item_revision` row inside the same transaction as the update, every time,
   with no change detection.

2. **See its history.** **500.** `/item/<id>/revisions` fails for any item that
   has a revision. `ItemRevision` declares two fields, `change_summary` and
   `ai_generated`, that neither revision query selects and that carry no
   `#[sqlx(default)]`, so decoding a row fails on a missing column.

   Reproduced directly: the same conference answered **200** with zero revisions
   and **500** with one. It is every item created through the kernel, not merely
   every edited one, because `Item::create` writes an initial revision of its own.
   The imported conferences are the only ones whose history page answers, and
   only because the importer writes raw SQL and creates no revision at all.
   `G-REVISION-HISTORY-500`.

3. **Revert.** Unreachable twice over. `revert_to_revision` calls the same broken
   query as its first statement, so it 500s; and the only button that reaches it
   lives inside the loop of the history template, on the page that 500s before it
   renders. The access check runs first, so an unauthorized caller still gets a
   correct 403 and an authorized one gets a 500.

4. **Compare two revisions.** Does not exist. No route, no handler, no service
   method, no template. The `change_summary` column that was clearly meant to
   carry a diff is written by nothing and read by nothing.
   `G-REVISION-NO-COMPARE`.

5. **Preview a draft.** Does not exist either. `/item/{id}` always renders the
   current row and takes no revision parameter. The nearest thing is the session's
   active stage, which is set only by a JSON endpoint requiring a CSRF header and
   administrator rights, and which no template in the kernel calls.

**Ritrovo did not build a replacement.** It could: the revision rows are readable
through the `db` host call, and a plugin could serve its own history, comparison
and even revert. That was considered and rejected for this pull request — it
would mean re-implementing a kernel subsystem the kernel claims to own, and
hiding a defect that ought to be visible. The fix is four columns in two SELECT
lists, in the kernel.

What this costs the demo: of the brief's five revision scenarios, only
**emergency unpublish** can be shown end to end, using the Published checkbox on
the edit form. Its audit trail is real in the database and invisible in the UI,
for the same reason as everything above.

---

## Walkthrough 5: the field only editors can read

`field_editor_notes` is declared on the `conference` type and is the brief's one
example of field-level access: editors see the notes, everyone else does not.

**It is hidden by `tap_field_access`, and that is real access control.** The
kernel drops a denied field from the Item *before* it renders anything and before
any view tap runs. A template never receives the value, so there is no markup to
inspect and nothing a theme change could undo.

This is worth stating precisely, because the demo alone cannot prove it. No
template prints `field_editor_notes`, so "the note is not on the anonymous page"
is true whether the field was stripped or merely never rendered. The proof is a
host-in-the-loop test,
`editor_notes_is_stripped_from_the_item_a_reader_is_given`, which never looks at
HTML: it asks the kernel for the Item as `viewer_carol` sees it and asserts the
key is absent from `fields` entirely, then asks as `editor_alice` and asserts the
value is there. It also checks that `field_city` survives, so that hiding one
field cannot quietly hide the item.

### The two things about this tap that are easy to get wrong

- **It fails open.** `NoOpinion`, an absent field, an unparseable answer and no
  implementer all mean *visible*: field access refines item access rather than
  replacing it. Hiding therefore takes an explicit `Deny`, and a tap that returns
  nothing shows the field. A `Deny` from any plugin still wins over every Allow.
- **It is type-level and batched.** The payload carries no item id, so a rule can
  say "editor notes on a conference" and cannot say "on this conference". The
  kernel caches decisions per permission set and asks only about fields it has
  not resolved, so the tap gets a subset and must answer about what it was handed.

### The hole, and where it is actually closed

The kernel evaluates field access for `view` only, so a field hidden on the page
is still rendered on the **edit form**. Nothing closes that in the field tap.
What closes it is `tap_item_access`, which denies the `edit` operation to anyone
without an editor's permission, so nobody who cannot read the notes can open the
form that shows them. It is worth knowing that the guard is the item tap and not
the field tap, because the hole reopens the moment that stops being true.

The Pagefind index is a second place the field could escape, and it is held shut
by configuration rather than by this tap: the indexer never runs field access, so
a field listed in `search_field_config` is in the public index whatever any
plugin says. `field_editor_notes` is not listed.

---

## What the search index contains, and why

**The Pagefind index an anonymous visitor searches holds published Live items
only.** The mechanism is a build-time filter, not per-viewer filtering: the
indexer selects `WHERE status = 1 AND stage_id = $1` bound to the Live stage, and
writes one global index to disk that every viewer is served.

Verified on the run above: the index was rebuilt as the demo filled, ending at
**83 items**, which is exactly the count of published items on Live, while 5,561
conferences on Incoming were absent from it. It tracked the seed and the manual
promotions: 21 items, then 81, then 83.

Two things follow that are worth stating plainly.

- **It is the same index for an administrator as for a visitor.** Nothing is
  filtered at query time, so "the index is Live-only" is a property of what was
  built, and an editor searching the site does not find Incoming conferences
  through it.
- **It carries no field-level access filtering.** `tap_field_access` never runs
  over the indexer, so a restricted field on a published Live item is in the
  public index if `search_field_config` lists it. `editor_notes` is not listed,
  which is what keeps it out today; that is configuration holding the line, not
  access control.

The server-side half of `/search` is a different engine — Postgres full-text,
filtered by the session's stage — and the client hides its results as soon as
`scolta.js` loads. That split, and what it does when the index is missing, is
`G-SEARCH-PAGE-BLANK-WITHOUT-INDEX`.

---

## Checking all of this without reading it

`scripts/verify-demo.sh` asserts the load-bearing claims above on a running demo:
that each of the three accounts can log in; that `/admin/content/ritrovo-access/editorial`
answers 401 to a visitor, 403 to `viewer_carol` and 200 to `editor_alice`; that a
conference on Incoming answers 404, 404 and 200 to the same three; that Publish
to Live is offered to the publisher and not to the editor; and that the importer
is still landing conferences on Incoming.

It fails on the first broken one and says which.
