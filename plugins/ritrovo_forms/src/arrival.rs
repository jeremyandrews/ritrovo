//! A submission's way to the Incoming stage.
//!
//! The kernel lets a member create a conference and not put it on a stage: a
//! create on Incoming is a move there from Live, which the workflow gives to a
//! publisher (`crates/kernel/src/content/item_service.rs`, `may_move`). So it
//! takes two steps. The submitter saves the conference as themselves, through
//! the kernel's item service and unpublished, which is what keeps it from
//! everybody but its author and the editors; and this plugin, as the kernel's
//! `system` account, moves it to Incoming a moment later.
//!
//! The moment is a kernel timer due at once. The submission is also written down
//! in `ritrovo_forms_arrival`, and [`sweep`] moves from cron whatever a timer did
//! not.

use trovato_sdk::host;
use trovato_sdk::prelude::*;
use trovato_sdk::types::TimerRequest;

/// The submissions still to be moved: this plugin's own table.
const ARRIVALS: &str = "ritrovo_forms_arrival";

/// Where a submission goes, by its machine name (`demo/config/stage.*.yml`).
const INCOMING: &str = "incoming";

/// How many one cron call moves.
const PER_SWEEP: i64 = 50;

/// Send a submission that was just saved on its way.
///
/// Either half is enough, so the submitter is told of neither: a timer that
/// could not be set leaves the row for cron, and a row that could not be written
/// leaves the timer.
pub fn send(item_id: &str) {
    if let Err(code) = host::db::insert(ARRIVALS, &serde_json::json!({"item_id": item_id})) {
        complain(item_id, "noted for cron", code);
    }
    let due = TimerRequest {
        name: format!("arrival:{item_id}"),
        run_at: 0,
        repeat_secs: None,
        payload: serde_json::json!({"item_id": item_id}),
    };
    if let Err(code) = host::timer_set(&due) {
        complain(item_id, "given a timer", code);
    }
}

/// Move one submission to Incoming, as the kernel's `system` account.
///
/// `Err` when it is still to do. A conference that is gone, or that an editor
/// has already published or moved, is left as it is found and is done.
pub fn land(item_id: &str) -> Result<(), i32> {
    if let Some(item) = host::get_item(item_id)?
        && item.status == 0
        && item.stage_id == live_stage_id()
    {
        host::save_item(&serde_json::json!({
            "id": item_id,
            "stage": INCOMING,
            "expected_revision_id": item.current_revision_id,
            "log": "Submitted: sent to Incoming for an editor to review",
        }))?;
    }
    host::db::delete(ARRIVALS, &serde_json::json!({"item_id": item_id}))?;
    Ok(())
}

/// Move what no timer has. Returns how many were moved and how many were not.
pub fn sweep() -> (u32, u32) {
    let rows = match host::db::select(&serde_json::json!({
        "table": ARRIVALS,
        "columns": ["item_id"],
        "limit": PER_SWEEP,
    })) {
        Ok(rows) => rows,
        Err(code) => {
            host::log(
                "error",
                "ritrovo_forms",
                &format!("could not read the submissions still to be moved: host error {code}"),
            );
            return (0, 1);
        }
    };
    let (mut moved, mut left) = (0, 0);
    for id in rows.iter().filter_map(|row| row["item_id"].as_str()) {
        match land(id) {
            Ok(()) => moved += 1,
            Err(code) => {
                left += 1;
                complain(id, "moved to Incoming", code);
            }
        }
    }
    (moved, left)
}

fn complain(item_id: &str, what: &str, code: i32) {
    host::log(
        "error",
        "ritrovo_forms",
        &format!("submission {item_id} could not be {what}: host error {code}"),
    );
}
