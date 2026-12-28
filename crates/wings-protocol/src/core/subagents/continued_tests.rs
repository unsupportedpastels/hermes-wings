use super::controls::{
    SubagentControlFeedback, SubagentControlKind, SubagentControlStatus, SubagentTail,
};
use super::{
    MAX_RETIRED, MAX_SUBAGENTS, SubagentProgress, SubagentStatus, prune_finished_subagents,
    reconcile_subagent_snapshot, upsert_subagent,
};
use crate::api::{Command, Connection, Event};
use crate::core::Client;
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::sync::mpsc::UnboundedReceiver;

pub(super) fn online_client(session_id: &str) -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "wss://example.test/api/ws".into(),
        token: "test-tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (c.chat.id, c.chat.stored, c.binding) = (session_id.into(), session_id.into(), 7);
    (c, rx)
}

pub(super) fn next_rpc(rx: &mut UnboundedReceiver<Command>) -> (u64, String) {
    match rx.try_recv().expect("expected RPC") {
        Command::Rpc { id, method, .. } => (id, method),
        _ => panic!("unexpected command"),
    }
}

fn emit(c: &mut Client, kind: &str, payload: Value) {
    c.chat.receive(&json!({ "type": kind, "payload": payload }));
}

fn start(c: &mut Client, sid: &str, did: &str) {
    let p = json!({ "subagent_id": sid, "delegation_id": did, "status": "running" });
    emit(c, "subagent.start", p);
}

fn finish(c: &mut Client, sid: &str, did: &str, status: &str) {
    let p = json!({ "subagent_id": sid, "delegation_id": did, "status": status });
    emit(c, "subagent.complete", p);
}

fn prune(c: &mut Client, turn: &str) {
    emit(c, "message.start", json!({ "turn_id": turn }));
}

fn push_list(c: &mut Client, rx: &mut UnboundedReceiver<Command>, children: Value, delegs: Value) {
    c.refresh_subagents(c.view_id);
    let (id, method) = next_rpc(rx);
    assert_eq!(method, "subagent.list");
    let result = Ok(json!({ "subagents": children, "delegations": delegs }));
    c.event(Event::Result { id, result });
}

fn live_count(list: &[SubagentProgress]) -> usize {
    list.iter().filter(|s| s.status.is_live()).count()
}

fn ids_of(list: &[SubagentProgress]) -> Vec<&str> {
    list.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn continued_after_finished_row_removed() {
    let (mut c, mut rx) = online_client("sess-1");
    let p1 = json!({
        "subagent_id": "sa-1", "delegation_id": "d1", "child_session_id": "child-1",
        "goal": "First pass", "status": "running", "tool_name": "bash",
        "input_tokens": 500, "output_tokens": 200, "tool_count": 4,
        "files_read": ["old.rs"], "task_index": 0
    });
    emit(&mut c, "subagent.start", p1);
    let d1_end = json!({
        "subagent_id": "sa-1", "delegation_id": "d1", "status": "completed",
        "summary": "Done 1", "duration_seconds": 9.0, "task_index": 0
    });
    emit(&mut c, "subagent.complete", d1_end);
    c.chat.subagent_controls.insert_feedback(
        "sa-1".into(),
        SubagentControlFeedback {
            kind: SubagentControlKind::Interrupt,
            status: SubagentControlStatus::StopRequested,
            pending: false,
            failed: false,
            detail: None,
        },
    );
    prune(&mut c, "t-2");
    assert!(c.chat.subagents.is_empty());
    assert!(c.is_known_subagent_session("sa-1"));

    // Stale frame and stale snapshot for retired d1 stay blocked.
    start(&mut c, "sa-1", "d1");
    let stale = json!([{ "subagent_id": "sa-1", "delegation_id": "d1", "status": "running" }]);
    push_list(&mut c, &mut rx, stale, json!([]));
    assert!(c.chat.subagents.is_empty());

    // Continuation d2 via live events is accepted with fresh detail and control state.
    let spawn = json!({
        "subagent_id": "sa-1", "delegation_id": "d2", "child_session_id": "child-1",
        "goal": "Second pass", "status": "queued", "task_index": 0
    });
    emit(&mut c, "subagent.spawn_requested", spawn);
    let tool = json!({
        "subagent_id": "sa-1", "delegation_id": "d2", "status": "running",
        "tool_name": "read_file", "tool_preview": "src/lib.rs", "tool_count": 1
    });
    emit(&mut c, "subagent.tool", tool);
    assert_eq!(c.chat.subagents.len(), 1);
    let row = &c.chat.subagents[0];
    assert_eq!(row.delegation_id.as_deref(), Some("d2"));
    assert_eq!(row.status, SubagentStatus::Running);
    assert_eq!(row.current_tool.as_deref(), Some("read_file"));
    assert_eq!((row.summary.as_deref(), row.duration_ms), (None, None));
    let detail = c.chat.subagent_controls.detail("sa-1").expect("detail");
    assert_eq!(detail.tool_count, Some(1));
    assert_eq!((detail.input_tokens, detail.output_tokens), (None, None));
    assert!(detail.files_read.is_empty());
    assert!(c.chat.subagent_controls.feedback("sa-1").is_none());

    // Continuation d3 via subagent.list after prune updates both list and detail.
    finish(&mut c, "sa-1", "d2", "completed");
    prune(&mut c, "t-3");
    let snap = json!([{
        "subagent_id": "sa-1", "delegation_id": "d3", "child_session_id": "child-1",
        "goal": "Third pass", "status": "running", "started_at": 1_700_000_500.0,
        "last_tool": "search_files", "tool_count": 2
    }]);
    push_list(&mut c, &mut rx, snap, json!([]));
    assert_eq!(c.chat.subagents.len(), 1);
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d3"));
    assert_eq!(c.chat.subagents[0].started_at_ms, 1_700_000_500_000);
    let d3 = c
        .chat
        .subagent_controls
        .detail("sa-1")
        .expect("snapshot detail");
    assert_eq!(d3.tool_count, Some(2));
}

#[test]
fn continued_while_still_shown_resets_run_and_keeps_identity_and_place() {
    let (mut c, mut rx) = online_client("sess-2");
    start(&mut c, "sa-first", "d0");
    let mid = json!({
        "subagent_id": "sa-mid", "delegation_id": "d1", "parent_id": "p-root",
        "child_session_id": "child-mid", "goal": "Original goal", "model": "m-1",
        "task_count": 3, "task_index": 1, "status": "running", "tool_name": "bash",
        "tool_count": 7, "input_tokens": 900, "output_tokens": 400,
        "files_read": ["old.rs"], "files_written": ["old_w.rs"]
    });
    emit(&mut c, "subagent.start", mid);
    start(&mut c, "sa-last", "d9");
    c.chat.subagents[1].started_at_ms = 1_000;
    c.chat.subagents[1].updated_at_ms = 2_000;
    let done1 = json!({
        "subagent_id": "sa-mid", "delegation_id": "d1", "status": "completed",
        "summary": "Done 1", "duration_seconds": 12.0, "task_index": 1
    });
    emit(&mut c, "subagent.complete", done1);
    c.chat.subagent_controls.insert_tail(
        "sa-mid".into(),
        SubagentTail {
            available: true,
            text: "old tail".into(),
            truncated: false,
        },
    );
    c.chat
        .subagent_controls
        .record_tail_error("sa-mid".into(), "old err".into());

    // Continue without pruning, omitting identity fields so they must be preserved.
    start(&mut c, "sa-mid", "d2");
    assert_eq!(ids_of(&c.chat.subagents), ["sa-first", "sa-mid", "sa-last"]);
    let row = &c.chat.subagents[1];
    assert_eq!(row.delegation_id.as_deref(), Some("d2"));
    assert_eq!(row.status, SubagentStatus::Running);
    assert_eq!(row.goal, "Original goal");
    assert_eq!(row.parent_id.as_deref(), Some("p-root"));
    assert_eq!(row.session_id.as_deref(), Some("child-mid"));
    assert_eq!(row.model.as_deref(), Some("m-1"));
    assert_eq!((row.task_count, row.task_index), (1, super::NO_TASK_INDEX));
    assert!(row.started_at_ms > 1_000 && row.updated_at_ms >= row.started_at_ms);
    assert_eq!((row.duration_ms, row.summary.as_deref()), (None, None));
    assert_eq!(row.current_tool, None);
    assert!(row.stream.is_empty());

    let detail = c.chat.subagent_controls.detail("sa-mid").unwrap();
    let counts = (detail.tool_count, detail.input_tokens, detail.output_tokens);
    assert_eq!(counts, (None, None, None));
    assert!(detail.files_read.is_empty() && detail.files_written.is_empty());
    assert!(detail.stream.is_empty());
    assert!(c.chat.subagent_controls.tail("sa-mid").is_none());
    assert!(c.chat.subagent_controls.tail_error("sa-mid").is_none());

    // Finish d2 with tokens/summary, then supersede unpruned row via subagent.list (d3).
    let done2 = json!({
        "subagent_id": "sa-mid", "delegation_id": "d2", "status": "completed",
        "summary": "Done 2", "input_tokens": 321, "output_tokens": 111, "duration_seconds": 5.0
    });
    emit(&mut c, "subagent.complete", done2);
    let snap = json!([
        { "subagent_id": "sa-first", "delegation_id": "d0", "status": "running" },
        {
            "subagent_id": "sa-mid", "delegation_id": "d3", "status": "running",
            "started_at": 500.0, "last_tool": "read_file", "tool_count": 1
        },
        { "subagent_id": "sa-last", "delegation_id": "d9", "status": "running" }
    ]);
    push_list(&mut c, &mut rx, snap, json!([]));
    assert_eq!(ids_of(&c.chat.subagents), ["sa-first", "sa-mid", "sa-last"]);
    let row = &c.chat.subagents[1];
    assert_eq!(row.delegation_id.as_deref(), Some("d3"));
    assert_eq!(row.status, SubagentStatus::Running);
    assert_eq!(row.goal, "Original goal");
    assert_eq!((row.started_at_ms, row.updated_at_ms), (500_000, 500_000));
    assert_eq!((row.duration_ms, row.summary.as_deref()), (None, None));
    assert_eq!(row.current_tool.as_deref(), Some("read_file"));
    assert_eq!(row.stream.len(), 1);
    let d3 = c.chat.subagent_controls.detail("sa-mid").unwrap();
    let counts3 = (d3.tool_count, d3.input_tokens, d3.output_tokens);
    assert_eq!(counts3, (Some(1), None, None));
    assert_eq!(d3.stream.len(), 1);
}

#[test]
fn two_follow_ups_in_a_row() {
    let (mut c, _rx) = online_client("sess-3");
    for (did, do_prune, turn) in [("d1", false, ""), ("d2", true, "t-2"), ("d3", false, "")] {
        start(&mut c, "sa-1", did);
        assert_eq!(c.chat.subagents.len(), 1);
        assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some(did));
        assert_eq!(c.chat.subagents[0].status, SubagentStatus::Running);
        if did != "d3" {
            finish(&mut c, "sa-1", did, "completed");
            if do_prune {
                prune(&mut c, turn);
                assert!(c.chat.subagents.is_empty());
            }
        }
    }
    for old in ["d1", "d2"] {
        let late = json!({
            "subagent_id": "sa-1", "delegation_id": old, "status": "failed", "summary": "late"
        });
        emit(&mut c, "subagent.complete", late);
        start(&mut c, "sa-1", old);
    }
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d3"));
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Running);
    assert_eq!(c.chat.subagents[0].summary, None);

    finish(&mut c, "sa-1", "d3", "completed");
    prune(&mut c, "t-3");
    for old in ["d1", "d2", "d3"] {
        start(&mut c, "sa-1", old);
    }
    assert!(c.chat.subagents.is_empty());
}

#[test]
fn late_completion_of_first_run_during_second() {
    let (mut c, _rx) = online_client("sess-4");
    start(&mut c, "sa-1", "d1");
    finish(&mut c, "sa-1", "d1", "completed");
    prune(&mut c, "t-2");
    start(&mut c, "sa-1", "d2");
    let rev = c.chat.subagent_rev;
    let late_end = json!({
        "subagent_id": "sa-1", "delegation_id": "d1", "status": "completed", "summary": "stale"
    });
    let late_tool = json!({
        "subagent_id": "sa-1", "delegation_id": "d1", "tool_name": "stale_tool"
    });
    emit(&mut c, "subagent.complete", late_end);
    emit(&mut c, "subagent.tool", late_tool);
    assert_eq!(c.chat.subagent_rev, rev);
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Running);
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(c.chat.subagents[0].summary, None);
    assert_eq!(c.chat.subagents[0].current_tool, None);

    // Unpruned via direct upsert_subagent (immutable retired set).
    let (mut list, retired) = (Vec::new(), HashSet::new());
    upsert_subagent(
        &mut list,
        &retired,
        &json!({ "subagent_id": "sa-u", "delegation_id": "d1", "status": "completed" }),
        true,
        "subagent.complete",
    );
    upsert_subagent(
        &mut list,
        &retired,
        &json!({ "subagent_id": "sa-u", "delegation_id": "d2", "status": "running" }),
        true,
        "subagent.start",
    );
    upsert_subagent(
        &mut list,
        &retired,
        &json!({ "subagent_id": "sa-u", "delegation_id": "d1", "status": "completed", "summary": "late" }),
        false,
        "subagent.complete",
    );
    assert_eq!(list[0].status, SubagentStatus::Running);
    assert_eq!(list[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(list[0].summary, None);

    // Nested grandchild spawn_requested inheriting parent's delegation_id transitions cleanly
    // without retiring the parent's delegation_id.
    let g_spawn = json!({
        "subagent_id": "g-1", "parent_id": "p-1", "delegation_id": "dp", "status": "queued"
    });
    emit(&mut c, "subagent.spawn_requested", g_spawn);
    start(&mut c, "g-1", "dc");
    finish(&mut c, "g-1", "dc", "completed");
    let g = c.chat.subagents.iter().find(|s| s.id == "g-1").unwrap();
    assert_eq!(g.delegation_id.as_deref(), Some("dc"));
    assert_eq!(g.status, SubagentStatus::Completed);
}

#[test]
fn missed_completion_on_live_only_or_timed_run_replaced_by_timed_list() {
    for timed_prev in [false, true] {
        let (mut c, mut rx) = online_client("sess-disc");
        if timed_prev {
            let s1 = json!([{
                "subagent_id": "sa-1", "delegation_id": "d1",
                "status": "running", "started_at": 100.0
            }]);
            push_list(&mut c, &mut rx, s1, json!([]));
        } else {
            start(&mut c, "sa-1", "d1");
        }
        let t1 = json!({
            "subagent_id": "sa-1", "delegation_id": "d1", "tool_name": "read_file"
        });
        emit(&mut c, "subagent.tool", t1);
        assert_eq!(c.live_subagents_total(), 1);

        // Completion of d1 missed during a long disconnect; timed subagent.list shows d2.
        let s2 = json!([{
            "subagent_id": "sa-1", "delegation_id": "d2",
            "status": "running", "started_at": 200.0
        }]);
        push_list(&mut c, &mut rx, s2, json!([]));
        let row = &c.chat.subagents[0];
        assert_eq!(
            row.delegation_id.as_deref(),
            Some("d2"),
            "timed={timed_prev}"
        );
        assert_eq!(row.status, SubagentStatus::Running, "timed={timed_prev}");
        assert_eq!(row.started_at_ms, 200_000, "timed={timed_prev}");
        assert_eq!(row.current_tool, None, "timed={timed_prev}");
        assert!(row.stream.is_empty(), "timed={timed_prev}");

        // Events for d2 update the row; late completion of retired d1 is dropped.
        let t2 = json!({
            "subagent_id": "sa-1", "delegation_id": "d2", "tool_name": "terminal"
        });
        emit(&mut c, "subagent.tool", t2);
        finish(&mut c, "sa-1", "d1", "completed");
        let row = &c.chat.subagents[0];
        assert_eq!(row.delegation_id.as_deref(), Some("d2"));
        assert_eq!(row.status, SubagentStatus::Running);
        assert_eq!(row.current_tool.as_deref(), Some("terminal"));
        assert_eq!(c.live_subagents_total(), 1);

        // d2 finishes cleanly and live count returns to 0.
        let end2 = json!({
            "subagent_id": "sa-1", "delegation_id": "d2",
            "status": "completed", "summary": "Done 2"
        });
        emit(&mut c, "subagent.complete", end2);
        assert_eq!(c.chat.subagents[0].status, SubagentStatus::Completed);
        assert_eq!(c.chat.subagents[0].summary.as_deref(), Some("Done 2"));
        assert_eq!(c.live_subagents_total(), 0);
        assert_eq!(c.status_metrics().active_subagents, Some(0));
    }

    // After reload (empty retired set), late events and older/untimed snapshots of d1 are dropped.
    let (mut c, mut rx) = online_client("sess-reload");
    let s2 = json!([{
        "subagent_id": "sa-1", "delegation_id": "d2", "goal": "Run 2",
        "status": "running", "started_at": 200.0
    }]);
    push_list(&mut c, &mut rx, s2, json!([]));
    start(&mut c, "sa-1", "d1");
    finish(&mut c, "sa-1", "d1", "completed");
    let older = json!([{
        "subagent_id": "sa-1", "delegation_id": "d1", "goal": "Run 1",
        "status": "running", "started_at": 100.0
    }]);
    let untimed = json!([{
        "subagent_id": "sa-1", "delegation_id": "d1", "goal": "Run 1", "status": "running"
    }]);
    push_list(&mut c, &mut rx, older.clone(), json!([]));
    push_list(&mut c, &mut rx, untimed, json!([]));
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(c.chat.subagents[0].goal, "Run 2");
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Running);
    finish(&mut c, "sa-1", "d2", "completed");
    push_list(&mut c, &mut rx, older, json!([]));
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Completed);
}

#[test]
fn list_answer_older_than_event() {
    let (mut c, mut rx) = online_client("sess-5");
    emit(
        &mut c,
        "subagent.start",
        json!({ "subagent_id": "sa-1", "delegation_id": "d1", "goal": "G1", "status": "running" }),
    );
    c.refresh_subagents(c.view_id);
    let (rpc_id, _) = next_rpc(&mut rx);

    finish(&mut c, "sa-1", "d1", "completed");
    let d2 = json!({
        "subagent_id": "sa-1", "delegation_id": "d2", "goal": "G2",
        "status": "running", "tool_name": "read_file", "tool_count": 3
    });
    emit(&mut c, "subagent.start", d2);

    // In-flight timed reply carrying only d1 is dropped by subagent_rev.
    let stale_child = json!([{
        "subagent_id": "sa-1", "delegation_id": "d1", "goal": "G1",
        "status": "running", "started_at": 100.0, "tool_count": 99
    }]);
    let res = Ok(json!({ "subagents": stale_child, "delegations": [] }));
    c.event(Event::Result {
        id: rpc_id,
        result: res,
    });
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(c.chat.subagents[0].goal, "G2");
    let tc = |cl: &Client| cl.chat.subagent_controls.detail("sa-1").unwrap().tool_count;
    assert_eq!(tc(&c), Some(3));

    // Fresh-rev timed reply echoing retired d1 still leaves d2 and its detail untouched.
    let echo = json!([{
        "subagent_id": "sa-1", "delegation_id": "d1", "goal": "G1-stale",
        "status": "running", "started_at": 100.0, "tool_count": 999
    }]);
    push_list(&mut c, &mut rx, echo, json!([]));
    assert_eq!(c.chat.subagents[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(c.chat.subagents[0].goal, "G2");
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Running);
    assert_eq!(tc(&c), Some(3));

    // After reload (empty retired set), an in-flight timed snapshot of d1 straddling live d2
    // is dropped by subagent_rev even though d2 has no server start time.
    let (mut c2, mut rx2) = online_client("sess-5b");
    c2.refresh_subagents(c2.view_id);
    let (inflight_id, _) = next_rpc(&mut rx2);
    start(&mut c2, "sa-1", "d2");
    let stale_d1 = Ok(json!({
        "subagents": [{
            "subagent_id": "sa-1", "delegation_id": "d1",
            "status": "running", "started_at": 100.0
        }],
        "delegations": []
    }));
    c2.event(Event::Result {
        id: inflight_id,
        result: stale_d1,
    });
    assert_eq!(c2.chat.subagents.len(), 1);
    assert_eq!(c2.chat.subagents[0].delegation_id.as_deref(), Some("d2"));
    assert_eq!(c2.chat.subagents[0].status, SubagentStatus::Running);
}

#[test]
fn failed_and_stopped_follow_up() {
    let (mut c, mut rx) = online_client("sess-6");
    start(&mut c, "sa-1", "d1");
    finish(&mut c, "sa-1", "d1", "failed");
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Failed);
    assert_eq!(c.live_subagents_total(), 0);

    start(&mut c, "sa-1", "d2");
    assert_eq!(c.live_subagents_total(), 1);
    finish(&mut c, "sa-1", "d2", "interrupted");
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Interrupted);
    assert_eq!(c.live_subagents_total(), 0);

    start(&mut c, "sa-1", "d3");
    assert_eq!(c.live_subagents_total(), 1);
    let err3 = json!({
        "subagent_id": "sa-1", "delegation_id": "d3", "status": "error", "summary": "boom 3"
    });
    emit(&mut c, "subagent.complete", err3);
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Failed);
    assert_eq!(c.chat.subagents[0].summary.as_deref(), Some("boom 3"));
    prune(&mut c, "t-2");

    let delegs = json!([
        { "delegation_id": "d1", "task_index": 0, "error": "old err" },
        { "delegation_id": "d4", "task_index": 0, "error": "new err" }
    ]);
    push_list(&mut c, &mut rx, json!([]), delegs);
    assert_eq!(c.chat.subagents.len(), 1);
    assert_eq!(c.chat.subagents[0].id, "delegation:d4:0");
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Failed);
}

#[test]
fn missing_delegation_id_keeps_legacy_behavior() {
    let (mut c, mut rx) = online_client("sess-7");
    let bare = |sid: &str, st: &str| json!({ "subagent_id": sid, "status": st });

    // Legacy run without delegation_id, pruned.
    emit(&mut c, "subagent.start", bare("leg-1", "running"));
    emit(&mut c, "subagent.complete", bare("leg-1", "completed"));
    prune(&mut c, "t-2");
    emit(&mut c, "subagent.start", bare("leg-1", "running"));
    push_list(
        &mut c,
        &mut rx,
        json!([bare("leg-1", "running")]),
        json!([]),
    );
    assert!(c.chat.subagents.is_empty());

    // Legacy run without delegation_id, unpruned.
    emit(&mut c, "subagent.start", bare("leg-2", "completed"));
    emit(&mut c, "subagent.start", bare("leg-2", "running"));
    push_list(
        &mut c,
        &mut rx,
        json!([bare("leg-2", "running")]),
        json!([]),
    );
    assert_eq!(c.chat.subagents[0].status, SubagentStatus::Completed);

    // Run with d1, unpruned and pruned: bare frame stays blocked.
    start(&mut c, "sa-d", "d1");
    finish(&mut c, "sa-d", "d1", "completed");
    emit(&mut c, "subagent.start", bare("sa-d", "running"));
    assert_eq!(c.chat.subagents[1].status, SubagentStatus::Completed);
    prune(&mut c, "t-3");
    push_list(&mut c, &mut rx, json!([bare("sa-d", "running")]), json!([]));
    assert!(c.chat.subagents.is_empty());

    // Bare progress frame while d2 is active still updates d2.
    start(&mut c, "sa-d", "d2");
    let bare_tool = json!({ "subagent_id": "sa-d", "tool_name": "read_file" });
    emit(&mut c, "subagent.tool", bare_tool);
    assert_eq!(c.chat.subagents.len(), 1);
    assert_eq!(
        c.chat.subagents[0].current_tool.as_deref(),
        Some("read_file")
    );
}

#[test]
fn twenty_subagents_with_thirteen_continued_live_and_list() {
    for via_list in [false, true] {
        for do_prune in [false, true] {
            let (mut c, mut rx) = online_client("sess-20");
            for i in 0..20 {
                start(&mut c, &format!("sa-{i:02}"), &format!("d1-{i}"));
            }
            for i in 0..13 {
                finish(
                    &mut c,
                    &format!("sa-{i:02}"),
                    &format!("d1-{i}"),
                    "completed",
                );
            }
            assert_eq!(live_count(&c.chat.subagents), 7);
            if do_prune {
                prune(&mut c, "t-2");
                assert_eq!(c.chat.subagents.len(), 7);
            }
            if via_list {
                let children: Vec<Value> = (0..20)
                    .map(|i| {
                        let did = if i < 13 {
                            format!("d2-{i}")
                        } else {
                            format!("d1-{i}")
                        };
                        json!({
                            "subagent_id": format!("sa-{i:02}"), "delegation_id": did,
                            "goal": format!("Task {i}"), "status": "running", "tool_count": i + 1
                        })
                    })
                    .collect();
                push_list(&mut c, &mut rx, Value::Array(children), json!([]));
            } else {
                for i in 0..13 {
                    let p = json!({
                        "subagent_id": format!("sa-{i:02}"), "delegation_id": format!("d2-{i}"),
                        "goal": format!("Task {i}"), "status": "running", "tool_count": i + 1
                    });
                    emit(&mut c, "subagent.start", p);
                }
            }
            let ctx = format!("via_list={via_list} do_prune={do_prune}");
            assert_eq!(c.chat.subagents.len(), 20, "{ctx}");
            assert_eq!(live_count(&c.chat.subagents), 20, "{ctx}");
            assert_eq!(c.live_subagents_total(), 20, "{ctx}");
            assert_eq!(c.status_metrics().active_subagents, Some(20), "{ctx}");
            assert_eq!(c.chat.subagent_controls.details.len(), 20, "{ctx}");
            if !do_prune {
                let want: Vec<String> = (0..20).map(|i| format!("sa-{i:02}")).collect();
                assert_eq!(ids_of(&c.chat.subagents), want, "{ctx}");
            }
        }
    }
}

#[test]
fn retired_set_stays_bounded_without_dropping_needed_runs() {
    let (mut c, _rx) = online_client("sess-cap");
    start(&mut c, "z-active", "d1");
    finish(&mut c, "z-active", "d1", "completed");
    prune(&mut c, "t-1");
    start(&mut c, "z-active", "d2");
    for i in 0..(MAX_RETIRED + 64) {
        let p = json!({ "subagent_id": format!("a-old-{i:04}"), "status": "completed" });
        emit(&mut c, "subagent.start", p);
        prune(&mut c, &format!("t-p-{i}"));
    }
    assert!(c.chat.retired_subagents.len() <= MAX_RETIRED);
    finish(&mut c, "z-active", "d1", "completed");
    let active = c
        .chat
        .subagents
        .iter()
        .find(|s| s.id == "z-active")
        .unwrap();
    assert_eq!(active.delegation_id.as_deref(), Some("d2"));
    assert_eq!(active.status, SubagentStatus::Running);
    finish(&mut c, "z-active", "d2", "completed");
    prune(&mut c, "t-end");
    assert!(c.chat.retired_subagents.len() <= MAX_RETIRED);
    start(&mut c, "z-active", "d1");
    assert!(c.chat.subagents.is_empty());

    // Snapshot overflow preserves both a live row's prior run and a retired echoed row.
    let (mut list, mut retired) = (Vec::new(), HashSet::new());
    let put = |l: &mut Vec<SubagentProgress>, r: &HashSet<String>, p: Value| {
        upsert_subagent(l, r, &p, true, "subagent.start");
    };
    put(
        &mut list,
        &retired,
        json!({ "subagent_id": "z-live", "delegation_id": "d1", "status": "completed" }),
    );
    put(
        &mut list,
        &retired,
        json!({ "subagent_id": "z-echo", "delegation_id": "e1", "status": "completed" }),
    );
    prune_finished_subagents(&mut list, &mut retired);
    put(
        &mut list,
        &retired,
        json!({ "subagent_id": "z-live", "delegation_id": "d2", "status": "running" }),
    );
    for i in 0..(MAX_SUBAGENTS - 1) {
        let p = json!({
            "subagent_id": format!("a-term-{i:04}"),
            "delegation_id": format!("a-del-{i:04}"),
            "status": "completed"
        });
        put(&mut list, &retired, p);
    }
    let echo = vec![
        json!({ "subagent_id": "z-live", "delegation_id": "d2", "status": "running", "started_at": 200.0 }),
        json!({ "subagent_id": "z-echo", "delegation_id": "e1", "status": "running", "started_at": 100.0 }),
    ];
    reconcile_subagent_snapshot(&mut list, &mut retired, &echo, &[]);
    assert_eq!(retired.len(), MAX_RETIRED);
    assert!(!list.iter().any(|s| s.id == "z-echo"));
    // Even with a newer started_at (300), retired z-live/d1 and z-echo/e1 stay blocked.
    let echo2 = vec![
        json!({ "subagent_id": "z-live", "delegation_id": "d1", "status": "running", "goal": "stale", "started_at": 300.0 }),
        json!({ "subagent_id": "z-echo", "delegation_id": "e1", "status": "running", "started_at": 300.0 }),
    ];
    reconcile_subagent_snapshot(&mut list, &mut retired, &echo2, &[]);
    assert!(!list.iter().any(|s| s.id == "z-echo"));
    let zl = list.iter().find(|s| s.id == "z-live").unwrap();
    assert_eq!(zl.delegation_id.as_deref(), Some("d2"));
    assert_ne!(zl.goal, "stale");

    // 3. Single-batch prune of MAX_SUBAGENTS - 1 terminal rows also keeps z-live/d1 retired.
    prune_finished_subagents(&mut list, &mut retired);
    assert_eq!(retired.len(), MAX_RETIRED);
    reconcile_subagent_snapshot(&mut list, &mut retired, &echo2, &[]);
    let zl = list.iter().find(|s| s.id == "z-live").unwrap();
    assert_eq!(zl.delegation_id.as_deref(), Some("d2"));
    assert_ne!(zl.goal, "stale");
}
