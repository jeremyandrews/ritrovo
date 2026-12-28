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
//! The moment is a kernel timer due at once. The submission is written down in
//! `ritrovo_forms_arrival` before the conference is saved ([`expect`]), so one
//! that is saved is known of whatever fails after it, and [`sweep`] moves from
//! cron whatever a timer did not.

use trovato_sdk::host;
use trovato_sdk::host_errors;
use trovato_sdk::prelude::*;
use trovato_sdk::types::TimerRequest;

/// The submissions still to be moved: this plugin's own table.
const ARRIVALS: &str = "ritrovo_forms_arrival";

/// Where a submission goes, by its machine name (`demo/config/stage.*.yml`).
const INCOMING: &str = "incoming";

/// How many one cron call moves.
const PER_SWEEP: i64 = 50;

/// How long a row may go without naming its conference, in seconds, before cron
/// takes the request that wrote it for dead and looks for the conference itself.
/// Far longer than a request takes.
const UNNAMED_FOR: i64 = 600;

/// Write down that `user_id` is about to submit a conference called `title`, and
/// return what [`send`] is to be told. `None` when it could not be written: the
/// conference must not be saved then, since nothing would be sure to move it.
pub fn expect(user_id: &str, title: &str) -> Option<String> {
    let id = crate::submit::new_uuid()?;
    let row = serde_json::json!({"id": id, "user_id": user_id, "title": title});
    match host::db::insert(ARRIVALS, &row) {
        Ok(_) => Some(id),
        Err(code) => {
            complain("of a member", "written down", code);
            None
        }
    }
}

/// Send a submission that was just saved on its way.
///
/// The submitter is told of neither failure: a timer that could not be set
/// leaves the row for cron, and a row that could not be given the conference is
/// one cron finds the conference of.
pub fn send(arrival: &str, item_id: &str) {
    if let Err(code) = host::db::update(
        ARRIVALS,
        &serde_json::json!({"item_id": item_id}),
        &serde_json::json!({"id": arrival}),
    ) {
        complain(item_id, "named for cron", code);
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
    let rows = match due() {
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
    for row in &rows {
        let (done, id) = match row["item_id"].as_str() {
            Some(id) => (land(id).map(|()| 1), id),
            None => {
                let id = row["id"].as_str().unwrap_or_default();
                (land_unnamed(row), id)
            }
        };
        match done {
            Ok(count) => moved += count,
            Err(code) => {
                left += 1;
                complain(id, "moved to Incoming", code);
            }
        }
    }
    (moved, left)
}

/// The rows to deal with now: those that name their conference first, then
/// those that have not for [`UNNAMED_FOR`].
fn due() -> Result<Vec<serde_json::Value>, i32> {
    let raw = host::query_raw(
        "SELECT id::text AS id, item_id::text AS item_id, user_id::text AS user_id, title, \
                created - 60 AS since \
           FROM ritrovo_forms_arrival \
          WHERE item_id IS NOT NULL OR created < extract(epoch FROM now())::bigint - $1::bigint \
          ORDER BY item_id IS NULL, created LIMIT $2::bigint",
        &[serde_json::json!(UNNAMED_FOR), serde_json::json!(PER_SWEEP)],
    )?;
    serde_json::from_str(&raw).map_err(|_| host_errors::ERR_PARAM_DESERIALIZE)
}

/// Move the conference of a row that does not name it: what its member has saved
/// under that title since it was written (`since` is a minute earlier, for a
/// database clock ahead of the kernel's) and nobody has dealt with. There is none
/// when the save itself failed. Either way the row is done.
fn land_unnamed(row: &serde_json::Value) -> Result<u32, i32> {
    let found = host::query(
        &serde_json::json!({
            "base_table": "item",
            "item_type": "conference",
            "fields": [{"field_name": "id"}],
            "filters": [
                {"field": "author_id", "operator": "equals", "value": row["user_id"]},
                {"field": "title", "operator": "equals", "value": row["title"]},
                {"field": "status", "operator": "equals", "value": 0},
                {"field": "stage_id", "operator": "equals", "value": live_stage_id()},
                {"field": "created", "operator": "greater_or_equal", "value": row["since"]},
            ],
            "sorts": [{"field": "id", "direction": "asc"}],
        }),
        &serde_json::json!({"per_page": PER_SWEEP}),
    )?;
    // What is missing must not read as "there is none".
    if found.access_capped {
        return Err(host_errors::ERR_QUERY_BOUND);
    }
    let mut moved = 0;
    for id in found.items.iter().filter_map(|item| item["id"].as_str()) {
        land(id)?;
        moved += 1;
    }
    host::db::delete(ARRIVALS, &serde_json::json!({"id": row["id"]}))?;
    Ok(moved)
}

fn complain(item_id: &str, what: &str, code: i32) {
    host::log(
        "error",
        "ritrovo_forms",
        &format!("submission {item_id} could not be {what}: host error {code}"),
    );
}
