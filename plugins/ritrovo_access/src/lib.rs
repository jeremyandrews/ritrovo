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
//! # Who is an editor
//!
//! Whoever holds `edit conferences`, which this plugin declares through
//! `tap_perm` and `demo/config` grants to the editor and publisher roles. The
//! kernel's site-wide `edit any content` says nothing here: it stood in for
//! `edit conferences` while the kernel could not grant a plugin's permission.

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

/// The Curated stage's id.
const CURATED_STAGE: &str = "0193a5a0-0000-7000-8000-000000000003";

/// Machine name of the public stage.
const LIVE: &str = "live";

// ─── Permissions ─────────────────────────────────────────────────────

/// What makes a viewer an editor of conferences.
const EDIT_CONFERENCES: &str = "edit conferences";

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
        PermissionDefinition::new(EDIT_CONFERENCES, "Edit conference content"),
        PermissionDefinition::new("publish conferences", "Publish conferences to live"),
        PermissionDefinition::new("post comments", "Post comments on conferences"),
        PermissionDefinition::new("edit own comments", "Edit own comments"),
        PermissionDefinition::new("edit any comments", "Edit any user's comments"),
    ]
}

/// Control access to conference items based on editorial stage and operation.
///
/// **View operations** on internal stages:
/// - **Incoming:** `view incoming conferences`, or `edit conferences`
/// - **Curated:** `view curated conferences`, or `edit conferences`
/// - **Live (or no stage info):** Neutral, so the kernel decides public access
///
/// **Non-view operations** (`edit`, `delete`):
/// - Require `edit conferences` on any stage
/// - A viewer who may see an internal stage still may not change what is on it
///
/// Non-conference items always return Neutral, so this plugin never speaks about
/// content it does not own.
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

    // Non-view operations (edit, delete) require `edit conferences`
    // regardless of stage. This prevents viewers from mutating content
    // on internal stages even though they can see it.
    if input.operation != "view" {
        return if has_permission(&input, EDIT_CONFERENCES) {
            AccessResult::GrantUnpublished
        } else {
            AccessResult::Deny
        };
    }

    // View operations: check stage-specific permissions
    match stage {
        INCOMING => {
            if has_permission(&input, "view incoming conferences")
                || has_permission(&input, EDIT_CONFERENCES)
            {
                AccessResult::GrantUnpublished
            } else {
                AccessResult::Deny
            }
        }
        CURATED => {
            if has_permission(&input, "view curated conferences")
                || has_permission(&input, EDIT_CONFERENCES)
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

/// Whether the viewer holds a permission.
fn has_permission(input: &ItemAccessInput, permission: &str) -> bool {
    input.user_permissions.iter().any(|held| held == permission)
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
/// form** for anyone who can open it. Nobody who lacks `edit conferences`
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
        .any(|held| held == EDIT_CONFERENCES);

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
/// move ask for, the kernel's own.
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

/// The variable holding the [`SeedPlan`] while the seed is being carried out.
const SEED_PLAN: &str = "ritrovo_access.demo_seed_plan";

/// How many conferences the seed publishes to Live, at most.
const SEED_TO_LIVE: i64 = 60;

/// How many it leaves on Curated, at most, for the editorial queue to have work
/// in it.
const SEED_TO_CURATED: i64 = 20;

/// The importer's state key for "the historical import has landed".
///
/// `ritrovo_importer` owns the key and writes it from cron, once its
/// `tap_install` has queued the whole historical import and the queue has
/// drained; the name is repeated here because the two plugins share no crate.
const IMPORTER_HISTORICAL_LANDED: &str = "historical_import_landed";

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
/// something has been imported. The variable is set only once every chosen
/// conference is where it belongs; until then each cron call takes up the
/// stored [`SeedPlan`] where the last one stopped. An operator who wants the
/// demo back in its opening state clears both variables.
#[plugin_tap]
pub fn tap_cron(_input: CronInput) -> serde_json::Value {
    match host::variables_get(SEED_FLAG, "0") {
        Ok(done) if done == "1" => {
            return serde_json::json!({"status": "skipped", "reason": "already_seeded"});
        }
        Ok(_) => {}
        Err(code) => return seed_retry(&format!("could not read {SEED_FLAG}: host error {code}")),
    }

    let plan = match host::variables_get(SEED_PLAN, "") {
        Ok(stored) if stored.is_empty() => match new_seed_plan() {
            Ok(plan) => plan,
            Err(answer) => return answer,
        },
        Ok(stored) => match serde_json::from_str::<SeedPlan>(&stored) {
            Ok(plan) => plan,
            Err(e) => return seed_retry(&format!("{SEED_PLAN} does not parse: {e}")),
        },
        Err(code) => return seed_retry(&format!("could not read {SEED_PLAN}: host error {code}")),
    };

    let Some(stages) = stages_of(plan.live.iter().chain(&plan.curated)) else {
        return seed_retry("could not read the chosen conferences' stages");
    };
    // A conference that is gone, or already past where the seed would put it,
    // needs nothing more.
    let on = |id: &String, stage: &str| stages.get(id).is_some_and(|on| on == stage);

    let (mut published, mut curated, mut failed) = (0u64, 0u64, 0u64);
    // The workflow has no move from Incoming straight to Live, for the seed as
    // for anyone: a conference is curated, then published.
    for id in &plan.live {
        let moved = if on(id, INCOMING_STAGE) {
            move_to(id, CURATED) && move_to(id, LIVE)
        } else if on(id, CURATED_STAGE) {
            move_to(id, LIVE)
        } else {
            continue;
        };
        if moved {
            published += 1;
        } else {
            failed += 1;
        }
    }
    for id in plan.curated.iter().filter(|id| on(id, INCOMING_STAGE)) {
        if move_to(id, CURATED) {
            curated += 1;
        } else {
            failed += 1;
        }
    }
    if failed > 0 {
        return seed_retry(&format!("{failed} conference(s) could not be moved"));
    }

    if let Err(code) = host::variables_set(SEED_FLAG, "1") {
        return seed_retry(&format!("could not set {SEED_FLAG}: host error {code}"));
    }

    host::log(
        "info",
        "ritrovo_access",
        &format!("demo seed: published {published}, curated {curated}"),
    );

    serde_json::json!({
        "status": "seeded",
        "published": published,
        "curated": curated,
    })
}

/// The conferences the seed moves, chosen once and stored before the first
/// move. A run that stops part way is finished by the next cron call from the
/// same list, so it never publishes a second batch in place of what failed.
#[derive(serde::Serialize, serde::Deserialize)]
struct SeedPlan {
    /// Item ids to publish.
    live: Vec<String>,
    /// Item ids to leave on Curated.
    curated: Vec<String>,
}

/// Say why the seed is not finished. The flag stays unset, so the next cron
/// call takes it up again.
fn seed_retry(reason: &str) -> serde_json::Value {
    host::log(
        "error",
        "ritrovo_access",
        &format!("demo seed not finished, the next cron call retries it: {reason}"),
    );
    serde_json::json!({"status": "retrying", "reason": reason})
}

/// Choose the conferences and store the choice, or the answer `tap_cron` gives
/// when it is too early or something failed.
fn new_seed_plan() -> Result<SeedPlan, serde_json::Value> {
    // The importer works forward from 2015, so the early cron cycles see
    // thousands of conferences that finished years ago and almost no upcoming
    // ones. Seeding then would publish the handful that happened to exist and
    // leave nothing for Curated, so the seed waits for the full quota or for
    // the import to finish, whichever comes first.
    let Some((mut live, upcoming)) = soonest_on_incoming(SEED_TO_LIVE + SEED_TO_CURATED) else {
        return Err(seed_retry(
            "could not read the soonest conferences on Incoming",
        ));
    };
    let full = upcoming >= SEED_TO_LIVE + SEED_TO_CURATED;
    if !full && (upcoming == 0 || !import_settled()) {
        return Err(serde_json::json!({
            "status": "waiting",
            "reason": "import_not_finished",
            "upcoming": upcoming,
        }));
    }

    let (to_live, to_curated) = seed_split(upcoming);
    live.truncate((to_live + to_curated) as usize);
    let curated = live.split_off(live.len().min(to_live as usize));
    let plan = SeedPlan { live, curated };
    serde_json::to_string(&plan)
        .map_err(|e| e.to_string())
        .and_then(|json| {
            host::variables_set(SEED_PLAN, &json).map_err(|code| format!("host error {code}"))
        })
        .map_err(|e| seed_retry(&format!("could not store {SEED_PLAN}: {e}")))?;
    Ok(plan)
}

/// The stage each of these conferences is on now, by id. `None` when it cannot
/// be read; an id with no entry is a conference that is gone.
fn stages_of<'a>(
    ids: impl Iterator<Item = &'a String>,
) -> Option<std::collections::HashMap<String, String>> {
    let mut stages = std::collections::HashMap::new();
    for id in ids {
        if let Some(item) = host::get_item(id).ok()? {
            stages.insert(id.clone(), item.stage_id.to_string());
        }
    }
    Some(stages)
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
/// The importer says so itself, in its own state table: only it may read its
/// queue. Its cron call writes the key once every batch of the historical push
/// has left the queue (`record_import_landed` there).
///
/// False when the table cannot be read, which is the conservative answer: a
/// site without the importer seeds on the count alone, as it always did.
fn import_settled() -> bool {
    host::db::select(&serde_json::json!({
        "table": "ritrovo_state",
        "columns": ["value"],
        "where": {"name": IMPORTER_HISTORICAL_LANDED},
    }))
    .is_ok_and(|rows| !rows.is_empty())
}

/// The soonest upcoming conferences on Incoming, at most `limit`.
///
/// "Soonest upcoming" rather than "first N": a demo whose front page is full of
/// conferences that finished two years ago is a worse demo.
///
/// Returns them with how many upcoming conferences are on Incoming in all, or
/// `None` when they cannot be read. The rows are this plugin's own index, kept
/// by [`index_incoming`]: nothing the `query` host interface reads from cron is
/// on an internal stage. A row that has gone stale is harmless, because
/// `tap_cron` asks the kernel which stage each conference is on before it moves
/// one.
fn soonest_on_incoming(limit: i64) -> Option<(Vec<String>, i64)> {
    let page = host::query(
        &serde_json::json!({
            "base_table": INCOMING_INDEX,
            "fields": [{"field_name": "item_id"}],
            "filters": [{
                "field": "start_date",
                "operator": "greater_or_equal",
                "value": "current_date",
            }],
            "sorts": [
                {"field": "start_date", "direction": "asc"},
                {"field": "item_id", "direction": "asc"},
            ],
        }),
        &serde_json::json!({"per_page": limit}),
    )
    .ok()?;
    let ids: Option<Vec<String>> = page
        .items
        .iter()
        .map(|row| Some(row.get("item_id")?.as_str()?.to_string()))
        .collect();
    Some((ids?, i64::try_from(page.total).ok()?))
}

// ─── The index of Incoming ───────────────────────────────────────────

/// This plugin's own table of the conferences on Incoming
/// (`migrations/002_incoming_index.sql`).
const INCOMING_INDEX: &str = "ritrovo_access_incoming";

/// A conference was created: index it when it landed on Incoming.
#[plugin_tap]
pub fn tap_item_insert(item: Item) -> serde_json::Value {
    index_incoming(&item)
}

/// A conference was saved, or moved to another stage.
#[plugin_tap]
pub fn tap_item_update(item: Item) -> serde_json::Value {
    index_incoming(&item)
}

/// Keep the index right for one saved item. A deleted item's row goes with it,
/// by the table's foreign key.
fn index_incoming(item: &Item) -> serde_json::Value {
    if item.item_type != "conference" {
        return serde_json::json!({"status": "skipped"});
    }
    let id = item.id.to_string();
    let start = item
        .fields
        .get("field_start_date")
        .and_then(serde_json::Value::as_str)
        .filter(|_| item.stage_id.to_string() == INCOMING_STAGE);
    let kept = match start {
        Some(start) => host::db::upsert(
            INCOMING_INDEX,
            &serde_json::json!({"item_id": id, "start_date": start}),
            &serde_json::json!({"target": ["item_id"]}),
        )
        .map(|_| ()),
        None => host::db::delete(INCOMING_INDEX, &serde_json::json!({"item_id": id})).map(|_| ()),
    };
    if let Err(code) = kept {
        host::log(
            "error",
            "ritrovo_access",
            &format!("could not index {id} for the demo seed: host error {code}"),
        );
    }
    serde_json::json!({"status": "ok"})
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
    // it.

    /// The permission sets the five roles really resolve to.
    fn anonymous_perms() -> Vec<&'static str> {
        vec!["access content"]
    }
    fn viewer_perms() -> Vec<&'static str> {
        vec!["access content"]
    }
    fn editor_perms() -> Vec<&'static str> {
        vec![
            "access content",
            "edit any content",
            "view incoming conferences",
            "view curated conferences",
            "edit conferences",
        ]
    }
    fn publisher_perms() -> Vec<&'static str> {
        vec![
            "access content",
            "edit any content",
            "delete any content",
            "publish content",
            "view incoming conferences",
            "view curated conferences",
            "edit conferences",
        ]
    }
    /// An editor of conferences and of nothing else on the site.
    fn conference_editor_perms() -> Vec<&'static str> {
        vec!["access content", "edit conferences"]
    }
    /// An editor of the site's other content, whom conferences are not for.
    fn site_editor_perms() -> Vec<&'static str> {
        vec!["access content", "edit any content"]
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
                "conference editor",
                conference_editor_perms(),
                "conference",
                Some("incoming"),
                "view",
                GrantUnpublished,
            ),
            (
                "conference editor",
                conference_editor_perms(),
                "conference",
                Some("curated"),
                "view",
                GrantUnpublished,
            ),
            (
                "site editor",
                site_editor_perms(),
                "conference",
                Some("incoming"),
                "view",
                Deny,
            ),
            (
                "site editor",
                site_editor_perms(),
                "conference",
                Some("curated"),
                "view",
                Deny,
            ),
            (
                "site editor",
                site_editor_perms(),
                "conference",
                Some("live"),
                "edit",
                Deny,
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
                "conference editor",
                conference_editor_perms(),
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

        for who in [editor_perms(), publisher_perms(), conference_editor_perms()] {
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
