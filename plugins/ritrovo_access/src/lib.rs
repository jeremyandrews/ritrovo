//! Editorial workflow access control plugin for Ritrovo conferences.
//!
//! Provides permissions and access rules for conference editorial workflow:
//! - Stage-based visibility (Incoming, Curated, Live)
//! - Editor-only fields (editor_notes)
//! - Role-based permissions for conference management
//! - The "Editorial queue" menu entry, a link to the kernel's content list
//!
//! # Who moves a conference between stages
//!
//! The kernel does. Its content list (`/admin/content`) has a "Move selected to
//! stage" bulk action, its item forms have a stage selector, and both ask one
//! rule (`ItemService::may_move`, `crates/kernel/src/content/item_service.rs`)
//! against the workflow in `demo/config/variable.workflow.editorial.yml`, which
//! names the permission each transition needs. This plugin used to serve a
//! screen of its own that moved conferences with a raw `UPDATE`, because the
//! kernel had no such move; it is gone.
//!
//! # What is real access control here and what is not
//!
//! `tap_item_access` is real: the kernel asks this plugin before it will show an
//! item on an internal stage, and a `Deny` is final. `tap_field_access` is real
//! for the same reason: the kernel drops a denied field before it renders
//! anything. Both are enforced by the kernel, not by a template.
//!
//! The permission names are the compromise. Every permission this plugin
//! declares through `tap_perm` is invisible to the kernel, which never
//! dispatches that tap, so no role can hold one (`G-PERM-TAP-NOT-DISPATCHED`).
//! The editorial roles therefore carry kernel permissions instead, and this
//! plugin reads those as its editorial signal. See [`EDITOR_PERMISSIONS`] and
//! [`PUBLISHER_PERMISSIONS`], and `demo/config/role.*.yml`, which say the same
//! thing from the configuration side.

use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::types::MenuRoute;

// ─── Stages ──────────────────────────────────────────────────────────

/// The Incoming stage: imported, unreviewed. `demo/config/stage.*.yml`.
const INCOMING_STAGE: &str = "0193a5a0-0000-7000-8000-000000000002";

/// Machine name of each internal stage, as the access tap is told it and as
/// `host::save_item` takes it.
const INCOMING: &str = "incoming";
const CURATED: &str = "curated";

/// Machine name of the public stage.
const LIVE: &str = "live";

// ─── The permission substitution ─────────────────────────────────────

/// What this plugin accepts as "this viewer is an editor".
///
/// `edit conferences` is what the brief asks for and what `tap_perm` declares.
/// It is listed first because it is the right answer and the one this plugin
/// will use alone once the kernel dispatches `tap_perm`. Until then no role can
/// hold it, so `edit any content` — a kernel permission, granted to the editor
/// and publisher roles in `demo/config` — stands in for it.
///
/// The substitution is coarser than the brief: `edit any content` is site-wide,
/// so it makes a Ritrovo editor an editor of every item type rather than of
/// conferences only. That is a real widening of access and it is recorded in
/// `FRICTION.md` under `G-PERM-TAP-NOT-DISPATCHED`, not hidden here.
const EDITOR_PERMISSIONS: &[&str] = &["edit conferences", "edit any content"];

/// Register conference-specific permissions.
#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![
        PermissionDefinition::new(
            "view incoming conferences",
            "View incoming (unreviewed) conferences",
        ),
        PermissionDefinition::new(
            "view curated conferences",
            "View curated (reviewed) conferences",
        ),
        PermissionDefinition::new("edit conferences", "Edit conference content"),
        PermissionDefinition::new("publish conferences", "Publish conferences to live"),
        PermissionDefinition::new("post comments", "Post comments on conferences"),
        PermissionDefinition::new("edit own comments", "Edit own comments"),
        PermissionDefinition::new("edit any comments", "Edit any user's comments"),
    ]
}

/// Control access to conference items based on editorial stage and operation.
///
/// **View operations** on internal stages:
/// - **Incoming:** `view incoming conferences`, or an editor's permission
/// - **Curated:** `view curated conferences`, or an editor's permission
/// - **Live (or no stage info):** Neutral, so the kernel decides public access
///
/// **Non-view operations** (`edit`, `delete`):
/// - Require an editor's permission on any stage
/// - A viewer who may see an internal stage still may not change what is on it
///
/// Non-conference items always return Neutral, so this plugin never speaks about
/// content it does not own.
///
/// "An editor's permission" is [`EDITOR_PERMISSIONS`], which is the brief's
/// `edit conferences` plus the kernel permission standing in for it until
/// `tap_perm` is dispatched. Reading both means the plugin needs no change on
/// the day the kernel starts dispatching it.
///
/// # What this tap is never asked
///
/// Two layers run before it and can answer without it
/// (`crates/kernel/src/content/item_service.rs:1017-1155`): an administrator is
/// granted at `:1023`, and a published item on a public stage is granted for
/// `view` at `:1072-1082` to anyone holding `access content`. So this tap is
/// never consulted about a published Live conference, which is most of the site,
/// and it cannot Deny one. The kernel also denies an unauthenticated viewer any
/// item on an internal stage before dispatching (`:1070`), so every input here
/// is an authenticated viewer.
///
/// Every grant here is `GrantUnpublished`. Since Trovato `2dbac18e` (B411) a
/// plain `Grant` counts only on a published item, and what an editor reviews
/// on Incoming is unpublished: `ritrovo_forms` stores a member's submission
/// with `status = 0`. Reading a stage, or editing as an editor, has never
/// depended on the item's status here, and does not now.
///
/// A `Deny` from any plugin wins outright and returns immediately; a grant
/// wins over `Neutral`; all-`Neutral` falls through to the kernel's role
/// fallback (`:1109-1126`). `publish conferences` is deliberately not checked
/// here: publishing is a stage transition, which the kernel decides from the
/// editorial workflow, not an item-access operation. The kernel passes only
/// `view`, `edit` and `delete`.
#[plugin_tap]
pub fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    // Only control access to conference items
    if input.item_type != "conference" {
        return AccessResult::Neutral;
    }

    // No stage info means live/default — let kernel handle
    let Some(stage) = input.stage_machine_name.as_deref() else {
        return AccessResult::Neutral;
    };

    // Non-view operations (edit, delete) require an editor's permission
    // regardless of stage. This prevents viewers from mutating content
    // on internal stages even though they can see it.
    if input.operation != "view" {
        return if has_any_permission(&input, EDITOR_PERMISSIONS) {
            AccessResult::GrantUnpublished
        } else {
            AccessResult::Deny
        };
    }

    // View operations: check stage-specific permissions
    match stage {
        INCOMING => {
            if has_any_permission(&input, &["view incoming conferences"])
                || has_any_permission(&input, EDITOR_PERMISSIONS)
            {
                AccessResult::GrantUnpublished
            } else {
                AccessResult::Deny
            }
        }
        CURATED => {
            if has_any_permission(&input, &["view curated conferences"])
                || has_any_permission(&input, EDITOR_PERMISSIONS)
            {
                AccessResult::GrantUnpublished
            } else {
                AccessResult::Deny
            }
        }
        // Live/public or unknown stages — let kernel's default logic handle
        _ => AccessResult::Neutral,
    }
}

/// Check if the user has any of the given permissions.
fn has_any_permission(input: &ItemAccessInput, perms: &[&str]) -> bool {
    perms
        .iter()
        .any(|p| input.user_permissions.iter().any(|up| up == p))
}

/// The field only an editor may read.
///
/// Declared by `demo/config/item_type.conference.yml`, and the brief's one
/// example of field-level access: "editors see CFP notes, anonymous don't".
const EDITOR_ONLY_FIELD: &str = "field_editor_notes";

/// Hide `field_editor_notes` from anyone who is not an editor.
///
/// # This is access control, not presentation
///
/// The kernel drops a denied field from the Item **before** it renders anything
/// and before any view tap runs (`crates/kernel/src/content/item_service.rs:573`,
/// dispatching this tap at `:1236`). A template never sees the value, so there
/// is no markup to inspect, no API response carrying it, and nothing for a
/// theme change to undo. That is the difference between this and hiding a field
/// in a template, which would leave the value in every other representation of
/// the item.
///
/// # Why this tap and not `tap_item_view`
///
/// `tap_item_view` was the plan and is the wrong tool twice over: its input is
/// the `Item` alone with no viewer in it, and a view tap can only append HTML,
/// never remove a field. The kernel's own documentation describes a signature
/// (`tap_item_view(input: ItemViewInput) -> RenderElement`) that does not exist
/// in the SDK, which is what sent the previous implementation to wait for a
/// kernel change nobody needed. `FRICTION.md`,
/// `G-VIEW-TAP-INPUT-CARRIES-NO-VIEWER`. The no-op stub it left behind is gone
/// with this commit; it fired on every item view and did nothing.
///
/// # The three things this tap's contract makes non-obvious
///
/// **Fail open.** Field access refines item access, so the kernel treats
/// `NoOpinion`, an absent field, an unparseable answer and no implementer alike:
/// all mean visible (`aggregate_field_decisions`, `item_service.rs:274-293`).
/// Hiding therefore requires an explicit `Deny`; returning nothing shows the
/// field. Deny still wins over any other plugin's Allow.
///
/// **It is a batch, and a partial one.** The kernel caches decisions per
/// `(permission set, type, field, operation)` and asks only about fields it has
/// not already resolved, so this is handed some subset of the type's fields and
/// must answer about what it was given rather than about what it expects.
///
/// **It is type-level.** There is no item id in the payload, so a rule can say
/// "editor notes on a conference" and cannot say "on this conference". Nothing
/// here needs per-item granularity; a rule that did could not be written.
///
/// An administrator never reaches this tap: the kernel returns before dispatch
/// for `is_admin` (`item_service.rs:1194-1200`), so this needs no administrator
/// special case.
///
/// # Known hole, and it is the kernel's
///
/// The kernel evaluates field access for `view` only (`routes/item.rs:369`,
/// `:1382`), so a field hidden on the page is still rendered on the **edit
/// form** for anyone who can open it. Nobody who lacks an editor's permission
/// can open a conference's edit form — `tap_item_access` denies the `edit`
/// operation to them — so the hole is closed by the item-access tap rather than
/// by this one, and it would open the moment that stopped being true.
#[plugin_tap]
pub fn tap_field_access(input: FieldAccessBatchInput) -> FieldAccessBatchResult {
    let mut decisions = std::collections::HashMap::new();

    // Say nothing about other people's content types.
    if input.item_type != "conference" {
        return FieldAccessBatchResult { decisions };
    }

    let is_editor = input
        .user
        .permissions
        .iter()
        .any(|held| EDITOR_PERMISSIONS.iter().any(|p| held == p));

    // Answer only about the fields the kernel actually asked about, and only
    // about the one field this plugin has a rule for. Every other field is left
    // absent, which the kernel reads as NoOpinion.
    for field in &input.fields {
        if field == EDITOR_ONLY_FIELD {
            decisions.insert(
                field.clone(),
                if is_editor {
                    FieldAccessResult::Allow
                } else {
                    FieldAccessResult::Deny
                },
            );
        }
    }

    FieldAccessBatchResult { decisions }
}

// ═══ The editorial queue ═════════════════════════════════════════════

/// Put "Editorial queue" in the admin bar of whoever may open it.
///
/// A link and not a route: the page is the kernel's own content list, showing
/// the conferences on Incoming, whose bulk action moves what is selected to
/// another stage. `changed_in` is the list's "Changed in stage" filter, which
/// takes a stage's id and is read for a holder of `use stages`, as the editor
/// and publisher roles are. The entry asks for the permission the list and the
/// move ask for.
#[plugin_tap]
pub fn tap_menu() -> Vec<MenuRoute> {
    vec![
        MenuRoute::page(
            format!("/admin/content?type=conference&changed_in={INCOMING_STAGE}"),
            "Editorial queue",
        )
        .permission("edit any content")
        .parent("/admin/content"),
    ]
}

// ═══ The demo's editorial users ══════════════════════════════════════

// The demo's editorial users (editor_alice, publisher_bob, viewer_carol) used to
// be created here, by `tap_install`, with raw SQL into `users` and `user_roles`.
// The kernel protects both tables from every plugin since its 0.107 line, so
// `scripts/demo-bootstrap.sh` creates them through the kernel's own user service
// instead (the administrator's "Add user" form and `trovato user role-add`).

// ═══ The demo seed ═══════════════════════════════════════════════════

/// Variable recording that the demo's opening editorial state has been set up.
const SEED_FLAG: &str = "ritrovo_access.demo_seed_done";

/// How many conferences the seed publishes to Live, at most.
const SEED_TO_LIVE: i64 = 60;

/// How many it leaves on Curated, at most, for the editorial queue to have work
/// in it.
const SEED_TO_CURATED: i64 = 20;

/// The importer's state key for "the historical import is all on the queue".
///
/// `ritrovo_importer` owns the key and writes it as the last act of its
/// `tap_install`; the name is repeated here because the two plugins share no
/// crate. Read through raw SQL because the table is the importer's.
const IMPORTER_HISTORICAL_QUEUED: &str = "historical_import_queued";

/// Give the demo an opening editorial state, once.
///
/// # Why this exists
///
/// The importer lands every conference on Incoming, which is correct and which
/// would leave the public site empty, because a demo has no editors: nobody is
/// going to log in and promote five thousand conferences before a visitor looks
/// at it. This stands in for the editorial work that has not happened yet,
/// publishing the soonest upcoming conferences and leaving a smaller set on
/// Curated so the editorial queue has something in it at every stage.
///
/// It is a seed, not a feature.
///
/// # Why cron and not `tap_install`
///
/// `tap_install` fires at the first server start after the plugin is enabled,
/// which is the same start on which the importer begins fetching. There are no
/// conferences yet at that moment. Cron runs later and repeatedly, so the seed
/// waits for content to exist and then runs exactly once.
///
/// # When it runs
///
/// When the import has landed, however many upcoming conferences that turned
/// out to be. It used to wait for a fixed 80 (`SEED_TO_LIVE + SEED_TO_CURATED`)
/// and never ran at all once the live feed carried fewer than that: in November
/// 2026 confs.tech listed 54 upcoming conferences, the seed waited forever, and
/// the weekly demo found nothing on Curated and nothing Live outside the Italian
/// seed. Waiting for a count is the wrong question, because the count is the
/// feed's to decide. The right one is "has the import finished", which
/// [`import_settled`] answers; the count is still accepted as a shortcut, so a
/// large feed seeds as early as it always did.
///
/// # Why it is safe to run repeatedly
///
/// Guarded by a variable, and by its own precondition: it does nothing until
/// something has been imported. An operator who wants the demo back in its
/// opening state clears the variable.
#[plugin_tap]
pub fn tap_cron(_input: CronInput) -> serde_json::Value {
    if host::variables_get(SEED_FLAG, "0").unwrap_or_else(|_| "0".to_string()) == "1" {
        return serde_json::json!({"status": "skipped", "reason": "already_seeded"});
    }

    // The importer works forward from 2015, so the early cron cycles see
    // thousands of conferences that finished years ago and almost no upcoming
    // ones. Seeding then would publish the handful that happened to exist and
    // leave nothing for Curated, so the seed waits for the full quota or for
    // the import to finish, whichever comes first.
    let upcoming = count_upcoming_on_stage(INCOMING_STAGE);
    let full = upcoming >= SEED_TO_LIVE + SEED_TO_CURATED;
    if !full && (upcoming == 0 || !import_settled()) {
        return serde_json::json!({
            "status": "waiting",
            "reason": "import_not_finished",
            "upcoming": upcoming,
        });
    }

    let (to_live, to_curated) = seed_split(upcoming);
    let soonest = soonest_on_incoming(to_live + to_curated);
    let (live, queue) = soonest.split_at(soonest.len().min(to_live as usize));
    // The workflow has no move from Incoming straight to Live, for the seed as
    // for anyone: a conference is curated, then published.
    let published = live
        .iter()
        .filter(|id| move_to(id, CURATED) && move_to(id, LIVE))
        .count();
    let curated = queue.iter().filter(|id| move_to(id, CURATED)).count();

    if let Err(code) = host::variables_set(SEED_FLAG, "1") {
        // The seed has already run; failing to record that would run it again
        // next cycle and publish another batch, so say so loudly.
        host::log(
            "error",
            "ritrovo_access",
            &format!("demo seed ran but could not set {SEED_FLAG}: host error {code}"),
        );
    }

    host::log(
        "info",
        "ritrovo_access",
        &format!("demo seed: published {published}, curated {curated}, of {upcoming} upcoming"),
    );

    serde_json::json!({
        "status": "seeded",
        "published": published,
        "curated": curated,
    })
}

/// How many of `upcoming` conferences the seed publishes and how many it curates.
///
/// The full quota when there is enough; otherwise the same three-to-one split,
/// scaled down, so a small feed still gets both a public listing and an
/// editorial queue. Curated gets a quarter, rounded down; Live gets the rest.
fn seed_split(upcoming: i64) -> (i64, i64) {
    let upcoming = upcoming.max(0);
    let to_curated = (upcoming / 4).min(SEED_TO_CURATED);
    let to_live = (upcoming - to_curated).min(SEED_TO_LIVE);
    (to_live, to_curated)
}

/// Whether the conference import has finished landing.
///
/// True when the importer has recorded that its historical push is complete and
/// no job of its is still waiting on the queue. Both halves matter: the queue is
/// empty before the first push too, and the push takes minutes of HTTP fetches
/// while cron drains behind it. Dead-lettered jobs do not count as waiting; the
/// kernel keeps them for an operator and never retries them.
///
/// False when either table cannot be read, which is the conservative answer: a
/// site without the importer seeds on the count alone, as it always did.
fn import_settled() -> bool {
    let Ok(json) = host::query_raw(
        "SELECT \
           (SELECT count(*) FROM ritrovo_state WHERE name = $1) AS queued, \
           (SELECT count(*) FROM plugin_queue \
             WHERE plugin_name = 'ritrovo_importer' AND status <> 'dead') AS pending",
        &[serde_json::json!(IMPORTER_HISTORICAL_QUEUED)],
    ) else {
        return false;
    };
    let Some(row) = serde_json::from_str::<Vec<serde_json::Value>>(&json)
        .ok()
        .and_then(|rows| rows.into_iter().next())
    else {
        return false;
    };
    let queued = row.get("queued").and_then(serde_json::Value::as_i64);
    let pending = row.get("pending").and_then(serde_json::Value::as_i64);
    matches!((queued, pending), (Some(q), Some(0)) if q > 0)
}

/// How many conferences on one stage have not happened yet.
fn count_upcoming_on_stage(stage_uuid: &str) -> i64 {
    let Ok(json) = host::query_raw(
        "SELECT count(*) AS total FROM item \
         WHERE type = 'conference' AND stage_id = $1::uuid \
           AND fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD')",
        &[serde_json::json!(stage_uuid)],
    ) else {
        return 0;
    };
    serde_json::from_str::<Vec<serde_json::Value>>(&json)
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get("total")?.as_i64()))
        .unwrap_or(0)
}

/// The soonest upcoming conferences on Incoming, at most `limit`.
///
/// "Soonest upcoming" rather than "first N": a demo whose front page is full of
/// conferences that finished two years ago is a worse demo.
fn soonest_on_incoming(limit: i64) -> Vec<String> {
    let rows = host::query_raw(
        "SELECT id::text AS id FROM item \
         WHERE type = 'conference' \
           AND stage_id = $1::uuid \
           AND fields->>'field_start_date' >= to_char(now(), 'YYYY-MM-DD') \
         ORDER BY fields->>'field_start_date', id \
         LIMIT $2",
        &[serde_json::json!(INCOMING_STAGE), serde_json::json!(limit)],
    );
    match rows {
        Ok(json) => serde_json::from_str::<Vec<serde_json::Value>>(&json)
            .unwrap_or_default()
            .iter()
            .filter_map(|row| Some(row.get("id")?.as_str()?.to_string()))
            .collect(),
        Err(code) => {
            host::log(
                "error",
                "ritrovo_access",
                &format!("demo seed could not read Incoming: host error {code}"),
            );
            Vec::new()
        }
    }
}

/// Move one conference to a stage through the kernel's item service, as an
/// editor's move goes: the workflow decides it, it writes a revision, and the
/// other plugins' item taps fire. In cron the writer is the kernel's `system`
/// account, whose role holds the permissions the workflow names.
fn move_to(id: &str, stage: &str) -> bool {
    let saved = host::save_item(&serde_json::json!({
        "id": id,
        "stage": stage,
        "log": format!("Demo seed: moved to {stage}"),
    }));
    match saved {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(code) => {
            host::log(
                "error",
                "ritrovo_access",
                &format!("demo seed could not move {id} to {stage}: host error {code}"),
            );
            false
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_seed_takes_its_full_quota_from_a_large_feed() {
        assert_eq!(seed_split(80), (60, 20));
        assert_eq!(seed_split(500), (60, 20));
    }

    #[test]
    fn the_seed_scales_down_to_a_small_feed_and_still_curates() {
        // The November 2026 feed: 54 upcoming, below the old fixed 80.
        assert_eq!(seed_split(54), (41, 13));
        assert_eq!(seed_split(8), (6, 2));
    }

    #[test]
    fn the_seed_publishes_rather_than_curates_a_tiny_feed() {
        assert_eq!(seed_split(3), (3, 0));
        assert_eq!(seed_split(0), (0, 0));
        assert_eq!(seed_split(-1), (0, 0));
    }

    fn make_input(
        item_type: &str,
        stage: Option<&str>,
        permissions: &[&str],
        authenticated: bool,
    ) -> ItemAccessInput {
        make_input_op(item_type, stage, permissions, authenticated, "view")
    }

    fn make_input_op(
        item_type: &str,
        stage: Option<&str>,
        permissions: &[&str],
        authenticated: bool,
        operation: &str,
    ) -> ItemAccessInput {
        ItemAccessInput {
            item_id: Uuid::nil(),
            item_type: item_type.to_string(),
            author_id: Uuid::nil(),
            operation: operation.to_string(),
            user_id: Uuid::nil(),
            user_authenticated: authenticated,
            user_permissions: permissions.iter().map(|s| s.to_string()).collect(),
            stage_id: None,
            stage_machine_name: stage.map(|s| s.to_string()),
            // Added by Trovato `2dbac18e` (B411). `None` and no fields are what
            // a kernel before it sent, and what these rules never read.
            status: None,
            fields: Default::default(),
        }
    }

    #[test]
    fn permissions_count() {
        let perms = __inner_tap_perm();
        assert_eq!(perms.len(), 7);
    }

    #[test]
    fn permission_names_unique() {
        let perms = __inner_tap_perm();
        let names: std::collections::HashSet<&str> =
            perms.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names.len(), perms.len(), "duplicate permission names");
    }

    #[test]
    fn neutral_for_non_conference() {
        let input = make_input("blog", Some("incoming"), &[], true);
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn neutral_for_live_stage() {
        let input = make_input("conference", Some("live"), &["access content"], true);
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn neutral_for_no_stage() {
        let input = make_input("conference", None, &["access content"], true);
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    #[test]
    fn deny_incoming_without_permission() {
        let input = make_input("conference", Some("incoming"), &["access content"], true);
        assert_eq!(__inner_tap_item_access(input), AccessResult::Deny);
    }

    #[test]
    fn grant_incoming_with_view_permission() {
        let input = make_input(
            "conference",
            Some("incoming"),
            &["access content", "view incoming conferences"],
            true,
        );
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn grant_incoming_with_edit_permission() {
        let input = make_input(
            "conference",
            Some("incoming"),
            &["access content", "edit conferences"],
            true,
        );
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn deny_curated_without_permission() {
        let input = make_input("conference", Some("curated"), &["access content"], true);
        assert_eq!(__inner_tap_item_access(input), AccessResult::Deny);
    }

    #[test]
    fn grant_curated_with_view_permission() {
        let input = make_input(
            "conference",
            Some("curated"),
            &["access content", "view curated conferences"],
            true,
        );
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    // --- Operation-aware tests (edit/delete/update) ---

    #[test]
    fn deny_edit_incoming_with_only_view_permission() {
        let input = make_input_op(
            "conference",
            Some("incoming"),
            &["access content", "view incoming conferences"],
            true,
            "edit",
        );
        assert_eq!(__inner_tap_item_access(input), AccessResult::Deny);
    }

    #[test]
    fn grant_edit_incoming_with_edit_permission() {
        let input = make_input_op(
            "conference",
            Some("incoming"),
            &["access content", "edit conferences"],
            true,
            "edit",
        );
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn deny_delete_curated_with_only_view_permission() {
        let input = make_input_op(
            "conference",
            Some("curated"),
            &["access content", "view curated conferences"],
            true,
            "delete",
        );
        assert_eq!(__inner_tap_item_access(input), AccessResult::Deny);
    }

    #[test]
    fn grant_delete_curated_with_edit_permission() {
        let input = make_input_op(
            "conference",
            Some("curated"),
            &["access content", "edit conferences"],
            true,
            "delete",
        );
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn deny_update_live_without_edit_permission() {
        let input = make_input_op(
            "conference",
            Some("live"),
            &["access content"],
            true,
            "update",
        );
        assert_eq!(__inner_tap_item_access(input), AccessResult::Deny);
    }

    #[test]
    fn grant_update_live_with_edit_permission() {
        let input = make_input_op(
            "conference",
            Some("live"),
            &["access content", "edit conferences"],
            true,
            "update",
        );
        assert_eq!(
            __inner_tap_item_access(input),
            AccessResult::GrantUnpublished
        );
    }

    #[test]
    fn neutral_edit_non_conference() {
        let input = make_input_op(
            "blog",
            Some("incoming"),
            &["edit conferences"],
            true,
            "edit",
        );
        assert_eq!(__inner_tap_item_access(input), AccessResult::Neutral);
    }

    // ── The aggregation table ────────────────────────────────────────
    //
    // The tests above check one decision each. This checks the whole table in
    // one place, so that a change to the rules shows up as a diff of the table
    // rather than as a scatter of individually-plausible edits.
    //
    // Columns: who, which stage, which operation, what this tap must answer.
    // "who" is the permission set, named for the role in demo/config that holds
    // it. The kernel permissions are the ones those roles really carry; the
    // `conference` permissions are the ones the brief asks for and no role can
    // hold until `tap_perm` is dispatched. Both are here because the tap accepts
    // either, and must keep accepting either.

    /// The permission sets the five roles really resolve to.
    fn anonymous_perms() -> Vec<&'static str> {
        vec!["access content"]
    }
    fn viewer_perms() -> Vec<&'static str> {
        vec!["access content"]
    }
    fn editor_perms() -> Vec<&'static str> {
        vec!["access content", "edit any content"]
    }
    fn publisher_perms() -> Vec<&'static str> {
        vec![
            "access content",
            "edit any content",
            "delete any content",
            "publish content",
        ]
    }
    /// What an editor would hold if `tap_perm` were dispatched.
    fn brief_editor_perms() -> Vec<&'static str> {
        vec!["access content", "edit conferences"]
    }
    /// A reader granted one internal stage and nothing else.
    fn incoming_reader_perms() -> Vec<&'static str> {
        vec!["access content", "view incoming conferences"]
    }

    #[test]
    fn the_aggregation_table_holds() {
        use AccessResult::{Deny, GrantUnpublished, Neutral};

        // Factored into an alias because the row is six columns wide and
        // clippy rightly refuses the bare tuple type inline.
        type Case = (
            &'static str,
            Vec<&'static str>,
            &'static str,
            Option<&'static str>,
            &'static str,
            AccessResult,
        );

        // (who, permissions, item type, stage, operation, expected)
        let table: &[Case] = &[
            // Live is the kernel's business, not this plugin's: it answers
            // Neutral so the published-content fast path and the role fallback
            // decide. In practice the kernel never even asks for a published
            // Live item viewed by someone holding `access content`.
            (
                "viewer",
                viewer_perms(),
                "conference",
                Some("live"),
                "view",
                Neutral,
            ),
            (
                "editor",
                editor_perms(),
                "conference",
                Some("live"),
                "view",
                Neutral,
            ),
            (
                "viewer",
                viewer_perms(),
                "conference",
                None,
                "view",
                Neutral,
            ),
            // An unknown stage is somebody else's; say nothing.
            (
                "editor",
                editor_perms(),
                "conference",
                Some("legal_review"),
                "view",
                Neutral,
            ),
            // Another plugin's content type is never this plugin's business,
            // whatever the stage or the operation.
            (
                "editor",
                editor_perms(),
                "blog",
                Some("incoming"),
                "view",
                Neutral,
            ),
            (
                "editor",
                editor_perms(),
                "speaker",
                Some("curated"),
                "edit",
                Neutral,
            ),
            // Viewing an internal stage: denied to a plain reader, granted to an
            // editor, and granted to a reader holding just that stage's
            // permission — and only that stage's.
            (
                "viewer",
                viewer_perms(),
                "conference",
                Some("incoming"),
                "view",
                Deny,
            ),
            (
                "viewer",
                viewer_perms(),
                "conference",
                Some("curated"),
                "view",
                Deny,
            ),
            (
                "editor",
                editor_perms(),
                "conference",
                Some("incoming"),
                "view",
                GrantUnpublished,
            ),
            (
                "editor",
                editor_perms(),
                "conference",
                Some("curated"),
                "view",
                GrantUnpublished,
            ),
            (
                "publisher",
                publisher_perms(),
                "conference",
                Some("incoming"),
                "view",
                GrantUnpublished,
            ),
            (
                "publisher",
                publisher_perms(),
                "conference",
                Some("curated"),
                "view",
                GrantUnpublished,
            ),
            (
                "brief editor",
                brief_editor_perms(),
                "conference",
                Some("incoming"),
                "view",
                GrantUnpublished,
            ),
            (
                "brief editor",
                brief_editor_perms(),
                "conference",
                Some("curated"),
                "view",
                GrantUnpublished,
            ),
            (
                "incoming reader",
                incoming_reader_perms(),
                "conference",
                Some("incoming"),
                "view",
                GrantUnpublished,
            ),
            (
                "incoming reader",
                incoming_reader_perms(),
                "conference",
                Some("curated"),
                "view",
                Deny,
            ),
            // Changing anything needs an editor's permission, on every stage,
            // including Live. Seeing an internal stage is not permission to
            // change what is on it.
            (
                "viewer",
                viewer_perms(),
                "conference",
                Some("live"),
                "edit",
                Deny,
            ),
            (
                "viewer",
                viewer_perms(),
                "conference",
                Some("incoming"),
                "edit",
                Deny,
            ),
            (
                "incoming reader",
                incoming_reader_perms(),
                "conference",
                Some("incoming"),
                "edit",
                Deny,
            ),
            (
                "incoming reader",
                incoming_reader_perms(),
                "conference",
                Some("incoming"),
                "delete",
                Deny,
            ),
            (
                "editor",
                editor_perms(),
                "conference",
                Some("incoming"),
                "edit",
                GrantUnpublished,
            ),
            (
                "editor",
                editor_perms(),
                "conference",
                Some("curated"),
                "delete",
                GrantUnpublished,
            ),
            (
                "editor",
                editor_perms(),
                "conference",
                Some("live"),
                "edit",
                GrantUnpublished,
            ),
            (
                "brief editor",
                brief_editor_perms(),
                "conference",
                Some("curated"),
                "edit",
                GrantUnpublished,
            ),
            // Anonymous never reaches this tap for an internal stage — the
            // kernel denies first — but if it ever did, the answer is Deny.
            (
                "anonymous",
                anonymous_perms(),
                "conference",
                Some("incoming"),
                "view",
                Deny,
            ),
        ];

        let mut wrong = Vec::new();
        for (who, perms, item_type, stage, operation, expected) in table {
            let input = make_input_op(item_type, *stage, perms, *who != "anonymous", operation);
            let got = __inner_tap_item_access(input);
            if got != *expected {
                wrong.push(format!(
                    "{who} {operation} {item_type} on {}: got {got:?}, want {expected:?}",
                    stage.unwrap_or("(no stage)")
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "aggregation table wrong:\n{}",
            wrong.join("\n")
        );
    }

    // ── Field access ─────────────────────────────────────────────────

    fn field_input(
        item_type: &str,
        permissions: &[&str],
        fields: &[&str],
    ) -> FieldAccessBatchInput {
        FieldAccessBatchInput {
            user: FieldAccessUser {
                user_id: Uuid::nil(),
                authenticated: true,
                permissions: permissions.iter().map(|s| s.to_string()).collect(),
            },
            item_type: item_type.to_string(),
            operation: "view".to_string(),
            fields: fields.iter().map(|s| s.to_string()).collect(),
            // Added by Trovato `51629ba3` (B485b): the item's group context.
            // These decisions are by role and field, about no particular item.
            item: None,
        }
    }

    #[test]
    fn editor_notes_denied_to_a_reader_and_allowed_to_an_editor() {
        let denied = __inner_tap_field_access(field_input(
            "conference",
            &viewer_perms(),
            &[EDITOR_ONLY_FIELD],
        ));
        assert_eq!(
            denied.decisions.get(EDITOR_ONLY_FIELD),
            Some(&FieldAccessResult::Deny)
        );

        for who in [editor_perms(), publisher_perms(), brief_editor_perms()] {
            let allowed =
                __inner_tap_field_access(field_input("conference", &who, &[EDITOR_ONLY_FIELD]));
            assert_eq!(
                allowed.decisions.get(EDITOR_ONLY_FIELD),
                Some(&FieldAccessResult::Allow),
                "{who:?} should see {EDITOR_ONLY_FIELD}"
            );
        }
    }

    /// Every other field is left absent, which the kernel reads as NoOpinion.
    ///
    /// This is the test that stops a future edit from denying a whole type by
    /// accident: the tap must speak about one field and stay silent about the
    /// rest, because silence is what keeps the other fields visible.
    #[test]
    fn no_opinion_on_every_other_field() {
        let result = __inner_tap_field_access(field_input(
            "conference",
            &viewer_perms(),
            &["field_city", "field_start_date", EDITOR_ONLY_FIELD],
        ));
        assert_eq!(
            result.decisions.len(),
            1,
            "answered about more than one field"
        );
        assert!(result.decisions.contains_key(EDITOR_ONLY_FIELD));
    }

    /// The kernel asks about a subset, so the tap must answer about what it was
    /// handed rather than about what it expects to be handed.
    #[test]
    fn a_batch_without_the_field_gets_no_decisions() {
        let result = __inner_tap_field_access(field_input(
            "conference",
            &viewer_perms(),
            &["field_city", "field_country"],
        ));
        assert!(result.decisions.is_empty());
    }

    #[test]
    fn says_nothing_about_another_content_type() {
        let result =
            __inner_tap_field_access(field_input("blog", &viewer_perms(), &[EDITOR_ONLY_FIELD]));
        assert!(
            result.decisions.is_empty(),
            "this plugin must not speak about another type's fields"
        );
    }
}
