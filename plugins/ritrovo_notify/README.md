# ritrovo_notify

**Status: built (A12b), but for one tap.** A signed-in member subscribes to a
conference from its own page, sees what they follow on the front page and on a
page of their own, and is mailed when someone comments on it: each comment as
it is posted, or one digest a day. The one tap not built, `tap_item_update`,
waits on the importer firing taps (STATUS P9).

## Taps

| tap | state | behaviour |
|---|---|---|
| `tap_perm` | **built** | `manage own subscriptions`, gating every route below. Granted to the `authenticated user` role in `demo/config`; the kernel checks it before dispatch. |
| `tap_menu` + `tap_api` | **built** | `GET /user/{uid}/subscriptions`, the member's own list and delivery preference, private to them; `POST .../subscribe`, `.../unsubscribe` and `.../preference`, as `_token` form posts. |
| `tap_item_view` | **built (P8, D12)** | The Subscribe toggle on a Live conference's page, and the My Subscriptions tile on the front page. See "The toggle and the tile". |
| `tap_comment_insert` | **built (37.6)** | A published comment on a Live conference queues one notice per subscriber, the commenter excepted. |
| `tap_queue_info` + `tap_queue_worker` | **built (P11)** | `ritrovo_notifications`, concurrency 1. The worker re-checks the comment and conference are still readable and the member still subscribed, then mails the notice now ("each comment", the default) or stores it in `pending_notifications` ("daily digest"). A read, store or send that fails for a reason that may pass is an error, so the kernel retries the job with a backoff and dead-letters it after its last attempt; a failed preference read is never taken for "each comment". |
| `tap_cron` | **built (P12)** | Once per UTC day per digest member: the notices stored before today, in one mail, then deleted. Idempotent across overlapping runs (below). |
| `tap_item_update` | **not declared** | Notices when the importer changes a conference. A plugin's item write fires no taps (`G-ITEM-API-BYPASSES-ITEM-SERVICE`), so nothing would call it; STATUS P9. |

**Nothing is declared that has nothing behind it.** That is the rule this
plugin was emptied for at 0.102. `administer notifications` is not declared: it
would gate a settings screen that does not exist.

## The toggle and the tile

Since Trovato `c8d1883` (B74.1) an item template gets every view tap's output
on its own, as `plugin_output`, and names its viewer as `viewer`; the page
template is rendered from the same context. Two kernel limits shape how this
plugin uses that, both in `FRICTION.md`:

- **`plugin_output` is one string for every plugin**
  (`G-PLUGIN-OUTPUT-IS-ONE-STRING-FOR-EVERY-PLUGIN`). On a conference page it is
  `ritrovo_cfp`'s badge, `ritrovo_translate`'s switcher and this plugin's
  toggle, and the conference template draws its own badge and switcher. So the
  toggle is wrapped in `<span data-ritrovo-mark="subscribe"></span>` markers
  and the template prints what is between them. The kernel cleans each
  plugin's string with `Policy::Display` before it reaches `plugin_output`
  (Trovato `2f92cf48`), which keeps that element, drops comments and writes a
  `<` in text as `&lt;`, so no output but this plugin's can contain the marker.
- **A view tap is given no CSRF token** (`G-VIEW-TAP-HAS-NO-CSRF-TOKEN`). The
  page template has the page's `csrf_token`, which its Log out form already
  posts. So `page.html` renders one hidden `<form id="ritrovo-subscription-form">`
  with the token and the conference's id on a conference page for a signed-in
  viewer, and a button submits it through the HTML `form` attribute, with
  `formaction` naming subscribe or unsubscribe. No JavaScript. The conference
  template draws that button: the kernel's cleaning takes `form` and
  `formaction` off a plugin's button. The plugin says which action applies,
  `data-ritrovo-subscribe="subscribe"` or `"unsubscribe"` on its block, beside
  the sentence that states whether the member follows the conference.

A visitor is shown "Sign in to subscribe", a link that comes back to the page,
and never a control that would refuse them. A conference off Live shows nothing,
and the endpoint refuses it. The post answers with the outcome and a link back
to the conference, since a plugin route cannot redirect
(`G-PLUGIN-RESPONSE-CANNOT-REDIRECT`).

**The My Subscriptions tile** is the same mechanism on the front page, which is
an item (`demo/config/variable.site_front_page.yml`; the plugin's
`front_page_item` variable names it, defaulting to the seeded one, because a
plugin cannot read the site's own setting). A kernel tile cannot hold
one member's list: a `custom_html` body is one string for everybody and a tile
template is given no viewer. So the front page item's view tap, which runs as
the viewer, renders the member's own Live subscriptions in the kernel's tile
markup between `<span data-ritrovo-mark="my-subscriptions"></span>` markers, and `page--front.html`
shows it at the head of the tile grid when `viewer.authenticated`.

## Mail

Through `mail.send-to-user` (Trovato `d02c721`, B73.4, `mail_users = true`):
the kernel resolves the member's address, which this plugin never sees, adds an
unsubscribe footer, and queues the message in its outbox. Mail from
`tap_queue_worker` and `tap_cron` works since `6ce4bf2` (B73.2). On the demo it
lands in Mailpit (`README.md` at the root, "Mail on the demo").

A notice says only what the recipient could read on the page, as far as a
plugin can tell: a published comment on a published conference on Live, to a
member still subscribed. Every role on this site holds `access content`; a
plugin cannot check another member's permissions
(`G-PLUGIN-CANNOT-ASK-WHAT-A-MEMBER-MAY-DO`). Every step re-checks it, so a
comment unpublished or a conference pulled off Live in between is never
mailed, and a stored notice about one is dropped from the digest. A comment
held for moderation notifies nobody.

Links in a mail start at the plugin's `site_url` variable
(`demo/config/variable.plugin.ritrovo_notify.site_url.yml`), because a plugin
cannot read the kernel's site URL (`G-PLUGIN-HAS-NO-SITE-URL`).

**The digest is once a day, whatever cron does.** The kernel's built-in timer
and `/cron/{key}` share one lock, and this does not rely on it: before mailing a
member, a run inserts `(user_id, today)` into `ritrovo_notify_digest_sent`,
whose primary key is the pair, and sends only when its insert wrote the row.
The run reads the UTC day once and binds it everywhere, so a run that crosses
midnight cannot touch the next day's claim. It marks the notices it takes as
sent before mailing, so a delete that fails afterwards never mails them again.
A read or send that fails for a reason that may pass puts every notice back and
gives the claim back. Markers older than a week are deleted, and one run sends
at most 200 digests; the rest go on the next run.

## Where things are stored

- Subscriptions: the kernel's own `user_subscriptions`, which nothing in the
  kernel calls; a subscription the kernel's `Subscription` model can read is
  worth more than a private one. Declared in `db_tables` with `item` and
  `comment`, which this plugin reads.
- `pending_notifications` (migration 001): notices stored for a digest.
- `ritrovo_notify_preference` (migration 002): `each` or `daily`; no row is
  `each`.
- `ritrovo_notify_digest_sent` (migration 002): the per-day claim above.

`db_tables` is advisory while `raw_sql = true`
(`G-PLUGIN-CANNOT-READ-BACK-AN-INSERT`); it is still the declaration an auditor
reads.

## Done means

`tests/ritrovo_notify_host.rs`, against the compiled module on the real kernel
with a real Postgres and Redis session, including Ritrovo's templates: a member
subscribes from the conference page and the toggle turns to Unsubscribe; a
visitor gets a sign in link and no control; the toggle is refused off Live; the
front page tile lists the viewing member's own subscriptions and nobody else's;
a comment queues one notice per subscriber and none for the commenter; an
unpublished comment or a conference off Live queues nothing; the worker mails
an "each comment" member at once and stores a digest member's notice; the
digest batches, clears and is sent once under two cron runs at once; and the
preference is the member's to set. `scripts/verify-demo.sh` drives the same on
the demo and reads the delivered mail from Mailpit's API.
