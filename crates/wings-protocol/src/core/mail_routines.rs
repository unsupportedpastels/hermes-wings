//! Status of scheduled routines, from their job records.
use super::*;

pub(super) fn stamp(j: &Value) -> i128 {
    time::OffsetDateTime::parse(
        field(j, "last_run_at"),
        &time::format_description::well_known::Rfc3339,
    )
    .map(|t| t.unix_timestamp_nanos())
    .unwrap_or_default()
}

/// Classify a routine job's status matching Hermes Desktop `routine-model.ts`.
pub(super) fn routine_status(j: &Value) -> (usize, &'static str) {
    let e = &j["latest_execution"];
    let live =
        matches!(field(e, "status"), "running" | "claimed") || j["live_execution"].is_object();
    let resting = match field(j, "state").trim() {
        "completed" => (3, "Finished"),
        "paused" | "disabled" => (2, "Paused"),
        "" if j["enabled"] == false => (2, "Paused"),
        _ => (1, "On"),
    };
    if live {
        return (resting.0, "Running");
    }
    if if e.is_object() {
        e["status"] == "failed"
    } else {
        j["last_status"] == "error" || !field(j, "last_error").is_empty()
    } {
        return (0, "Failed");
    }
    if if e["delivery_outcome"].is_null() {
        j["last_status"] == "delivery_failed" || !field(j, "last_delivery_error").is_empty()
    } else {
        e["delivery_outcome"] == "failed"
    } {
        return (0, "Not delivered");
    }
    if resting.0 == 1
        && time::OffsetDateTime::parse(
            field(j, "next_run_at"),
            &time::format_description::well_known::Rfc3339,
        )
        .is_ok_and(|t| time::OffsetDateTime::now_utc() - t > time::Duration::minutes(15))
    {
        return (0, "Overdue");
    }
    resting
}

/// Count of routines needing attention (failed, not delivered, or overdue),
/// matching Hermes Desktop's `routineNeedsAttention` (`app/routines/routine-model.ts:96`).
pub fn routines_attention_count(jobs: &[Value]) -> usize {
    jobs.iter()
        .filter(|j| matches!(routine_status(j).1, "Failed" | "Not delivered" | "Overdue"))
        .count()
}
