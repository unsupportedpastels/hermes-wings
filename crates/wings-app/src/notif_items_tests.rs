use serde_json::json;
use wings_overview::model::{RoutineResult, RoutineRowModel};
use wings_shell::model::{ShellState, UpdatePhase};

use super::{
    APP_UPDATE_ID, CHECK_IN_ID, MEET_HERMES_ID, MOBILE_APP_ID, ROUTINE_RESULT_ID, USAGE_STATS_ID,
    build_notification_items, remember, routine_result, token,
};

const NOW: i64 = 1_797_552_000; // 2026-12-18T00:00:00Z

fn routine(id: &str, name: &str, run: Option<(&str, &str)>) -> RoutineRowModel {
    RoutineRowModel {
        id: id.into(),
        name: name.into(),
        result: run.map(|(execution_id, at)| RoutineResult {
            execution_id: execution_id.into(),
            finished_at: at.into(),
        }),
        ..RoutineRowModel::default()
    }
}

#[test]
fn items_follow_the_table_order_and_skip_what_has_nothing_to_say() {
    let mut shell = ShellState::default();
    let build = |shell: &ShellState, rows: &[RoutineRowModel], online| {
        build_notification_items(shell, rows, "Hermes", online, NOW)
    };
    assert!(build(&shell, &[routine("r0", "Idle", None)], false).is_empty());
    shell.update_phase = Some(UpdatePhase::Installing);
    assert!(build(&shell, &[], false).is_empty());

    shell.update_phase = Some(UpdatePhase::Available);
    let rows = [
        routine("r1", "Older", Some(("e1", "2026-12-16T09:00:00Z"))),
        routine("r2", "Morning brief", Some(("e2", "2026-12-17T09:00:00Z"))),
    ];
    (shell.guidance.usage_stats_due, shell.guidance.check_in_due) = (true, true);
    let items = build(&shell, &rows, true);
    let ids: Vec<&str> = items.iter().map(|i| i.row.id.as_str()).collect();
    let expected = [
        ROUTINE_RESULT_ID,
        APP_UPDATE_ID,
        USAGE_STATS_ID,
        MEET_HERMES_ID,
        CHECK_IN_ID,
        MOBILE_APP_ID,
    ];
    assert_eq!(ids, expected);
    let first = &items[0];
    assert_eq!(first.token, "routine-result@r2/e2");
    assert_eq!(
        (first.row.title.as_str(), first.row.description.as_str()),
        ("Morning brief", "Hermes")
    );
    assert_eq!(first.row.when.as_deref(), Some("15 hr. ago"));
}

#[test]
fn a_routine_run_is_listed_only_when_it_finished_with_something_to_show() {
    let job = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut job = json!({
            "last_run_silent": false, "last_status": "ok", "last_run_at": "2026-12-17T09:00:00Z",
            "latest_execution": {"id": "e1", "status": "completed", "delivery_outcome": "delivered"},
        });
        change(&mut job);
        routine_result(&job)
    };
    assert_eq!(job(&|_| ()).expect("listed").execution_id, "e1");
    assert!(job(&|j| j["last_run_silent"] = json!(true)).is_none());
    assert!(job(&|j| j["last_status"] = json!("delivery_failed")).is_none());
    assert!(job(&|j| j["latest_execution"]["status"] = json!("running")).is_none());
    assert!(job(&|j| j["latest_execution"]["delivery_outcome"] = json!("failed")).is_none());
    assert!(job(&|j| j["latest_execution"] = json!(null)).is_none());
}

#[test]
fn a_new_announcement_replaces_the_old_one_and_names_from_older_versions_are_dropped() {
    // Older versions saved bare item names, which hid that item for good.
    let mut list = vec!["routine-result".to_owned(), "mobile-app@v1".to_owned()];
    remember(&mut list, token(ROUTINE_RESULT_ID, "r1/e1"));
    remember(&mut list, token(ROUTINE_RESULT_ID, "r 1/e2"));
    assert_eq!(list, ["mobile-app@v1", "routine-result@r_1/e2"]);
}
