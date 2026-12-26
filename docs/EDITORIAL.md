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

   Everything the importer fetched is on **Incoming**. The importer saves each new
   conference through the kernel's item service and names that stage. A
   configuration set cannot name a stage for an item
   (`G-CONFIG-ITEM-CANNOT-NAME-A-STAGE`), which is why the seeded conferences
   in `demo/config/seed-content` are on Live whatever anyone wants.

   The Curated and Live counts are the demo seed: `ritrovo_access`'s `tap_cron`
   publishes the soonest 60 upcoming conferences and curates the next 20, once,
   when enough of the import has arrived. It stands in for editorial work nobody
   is going to do by hand on five thousand rows.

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

6. **Open the editorial queue.** "Editorial queue" in the admin bar opens the
   kernel's content list on `/admin/content`, filtered to conferences changed in
   the Incoming stage. The filter is the list's own "Changed in stage", offered to
   holders of `use stages`; pick Curated there for the next queue along. Each row
   has a checkbox, and a Stage column says where it lives.

7. **Promote a few.** As `editor_alice`, tick two or three, choose the bulk action
   "Move selected to stage" with Curated as the target, and press **Apply**. The
   list says how many it moved, and the conferences leave it. Every move writes a
   revision, which `/item/<id>/revisions` lists.

8. **Log in as `publisher_bob` and filter to Curated.** The target select offers
   him Live. It never offers `editor_alice` Live: publishing is the publisher's.

9. **Publish.** Tick the conferences you just curated and move them to Live.

   Who may make which move is `demo/config/variable.workflow.editorial.yml`, and
   the kernel's item service enforces it for every move, whichever screen or
   plugin asks (`ItemService::may_move`, `crates/kernel/src/content/item_service.rs`).
   Curated to Live and back name the kernel's `publish content`, which the publisher
   holds and the editor does not. A move the file does not name, Incoming straight
   to Live for one, is refused to everyone but the administrator
   (`an_editor_moves_incoming_to_curated_on_the_kernel_s_content_list`,
   `publishing_from_the_content_list_needs_publish_content`).

10. **Check as a visitor.** `/item/<id>` signed out is now **200**, and the
    conference appears in `/conferences`. Verified end to end on the run above.

### Step 10's page is current at once

A promoted conference appears in every **listing** immediately, because
listings query the database, and on its **own page** just as soon: the move goes
through the kernel's item service, which clears the item's cache entry.
`a_kernel_edit_and_a_stage_move_show_at_once_and_no_view_leaks` publishes and
unpublishes a conference from the content list and finds the change on its page
at once, on the kernel's default 300-second cache lifetime.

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

3. **Read the brief's permissions off the roles.** `ritrovo_access` declares them
   through `tap_perm`, and the kernel registers a plugin's permissions when it
   starts with the plugin enabled.

   | Permission | Held by | What it decides |
   | :- | :- | :- |
   | `view incoming conferences` | editor, publisher | opening a conference on Incoming |
   | `view curated conferences` | editor, publisher | opening a conference on Curated |
   | `edit conferences` | editor, publisher | editing or deleting any conference, both stages, and `field_editor_notes` |
   | `post comments`, `edit own comments` | authenticated | commenting |

   `publish conferences` is declared and held by nobody, because nothing asks for
   it: publishing is a move in the workflow, which names the kernel's
   `publish content`. `edit any comments` is the same: the kernel asks for
   `administer comments`.

   The kernel's `system` account, which cron and the queue worker act as, gets
   `edit conferences` from `ritrovo_access`'s own migration.

   **Naming a plugin's permission makes the set depend on that plugin.** The
   import refuses a permission nothing has declared, and one refusal imports
   nothing, so `scripts/demo-bootstrap.sh` enables `ritrovo_access` and
   `ritrovo_notify` and starts the server once before it imports.

4. **Notice what stays site-wide.** The kernel's content list and the workflow's
   move from Incoming to Curated ask for the kernel's `edit any content`, so the
   editor role holds that too, and with it may edit every other item type. It is
   not enough for a conference: `ritrovo_access` refuses whoever lacks
   `edit conferences`. Until A42 the plugin accepted `edit any content` in its
   place (`FRICTION.md`, `G-PERM-TAP-NOT-DISPATCHED`).

5. **Do not save the permission grid.** Saving `/admin/people/permissions`
   rebuilds every role's permissions from the checkboxes it rendered, and it
   renders kernel permissions only, so a save revokes every plugin permission
   from every role — including the three comment permissions the demo depends on.
   `G-PERM-GRID-SAVE-REVOKES-PLUGIN-GRANTS`.

---

## Walkthrough 3: bulk publish

The brief asks for bulk publish from Curated to Live as an operation on the admin
content list, and that is where it is: filter `/admin/content` to Curated, tick the
rows, choose "Move selected to stage" with Live as the target (Walkthrough 1, steps
8 and 9). Until A42 the kernel's list could not move an item between stages, and
Ritrovo served its own screen for it, at `/admin/content/ritrovo-access/editorial`;
that screen is gone and its address answers 404.

"Publish selected" on the same list is not publishing in the brief's sense. It
sets `status`, the draft flag. It does not touch the stage, so it cannot make
anything public that is sitting on Incoming.

The bulk action runs as one of the kernel's batches, and the list shows its
progress.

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
that each of the three accounts can log in; that the editorial queue, the content
list filtered to Incoming, answers 401 to a visitor, 403 to `viewer_carol` and 200 to `editor_alice`; that a
conference on Incoming answers 404, 404 and 200 to the same three; that a move
to Live is offered to the publisher and not to the editor; and that the importer
is still landing conferences on Incoming.

It fails on the first broken one and says which.
