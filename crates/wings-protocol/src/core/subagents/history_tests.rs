use super::*;
use crate::api::Event;
use crate::core::chat::Chat;
use crate::core::subagents::continued_tests::{next_rpc, online_client};
use serde_json::json;

const CALL: &str = "call-1";

/// The rows of a call that was handed to the background with these goals.
fn called(goals: &[&str], extra: Value) -> Vec<DelegateRow> {
    let tasks: Vec<_> = goals.iter().map(|g| json!({"goal": g})).collect();
    let mut result = json!({"status": "dispatched", "delegation_id": "deleg_a"});
    for (key, value) in extra.as_object().into_iter().flatten() {
        result[key] = value.clone();
    }
    delegate_rows_from_call(Some(&json!({"tasks": tasks})), Some(&result), true, CALL)
}

fn event(chat: &mut Chat, kind: &str, child: &str, index: usize, more: Value) {
    let mut payload = json!({
        "subagent_id": child, "delegation_id": "deleg_a", "task_index": index, "goal": "same goal"
    });
    for (key, value) in more.as_object().into_iter().flatten() {
        payload[key] = value.clone();
    }
    chat.receive(&json!({"type": kind, "payload": payload}));
}

fn now(chat: &Chat, rows: &[DelegateRow]) -> Vec<DelegateRowStatus> {
    let rows = current_delegate_rows(rows, &chat.subagents, &chat.delegations, CALL);
    rows.iter().map(|r| r.status).collect()
}

use DelegateRowStatus as S;

#[test]
fn a_finished_child_stays_finished_when_the_next_turn_starts() {
    let rows = called(&["same goal", "same goal"], json!({}));
    let mut chat = Chat::default();
    event(&mut chat, "subagent.start", "c0", 0, json!({}));
    event(&mut chat, "subagent.start", "c1", 1, json!({}));
    let failed = json!({"status": "failed", "summary": "no access"});
    event(&mut chat, "subagent.complete", "c1", 1, failed);
    assert_eq!(now(&chat, &rows), [S::Running, S::Failed]);

    chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t2"}}));
    assert_eq!(chat.subagents.len(), 1, "the live list is only what runs");
    assert_eq!(now(&chat, &rows), [S::Running, S::Failed]);

    // Another call with the same goal is not described by it.
    let mut other = called(&["same goal"], json!({}));
    other[0].delegation_id = Some("deleg_b".into());
    assert_eq!(now(&chat, &other), [S::Dispatched]);
}

#[test]
fn a_child_is_found_by_its_place_in_the_call_before_its_goal() {
    let rows = called(&["a long goal", "a long goal that is cut"], json!({}));
    let mut chat = Chat::default();
    let cut = json!({"goal": "a long goal"});
    event(&mut chat, "subagent.start", "c1", 1, cut.clone());
    assert_eq!(now(&chat, &rows), [S::Dispatched, S::Running]);

    // An older gateway does not say the place: it must not pass for the first task.
    let mut old = Chat::default();
    old.receive(&json!({"type": "subagent.start", "payload": {
        "subagent_id": "c1", "delegation_id": "deleg_a", "goal": "a long goal that is cut"
    }}));
    assert_eq!(old.subagents[0].task_index, NO_TASK_INDEX);
    assert_eq!(now(&old, &rows), [S::Dispatched, S::Running]);
}

#[test]
fn a_refused_task_says_why_and_takes_no_other_child() {
    let extra = json!({
        "refused": [{"task_index": 0, "status": "error", "error": "no such backend"}],
        "inline_results": [{"task_index": 2, "status": "completed", "summary": "done here"}]
    });
    let rows = called(&["same goal", "same goal", "third"], extra);
    let mut chat = Chat::default();
    event(&mut chat, "subagent.start", "c1", 1, json!({}));
    assert_eq!(now(&chat, &rows), [S::Failed, S::Running, S::Completed]);
    assert_eq!(rows[0].activity, ["no such backend"]);
    assert!(rows[0].refused && !rows[1].refused && !rows[2].refused);
    assert_eq!(rows[2].activity, ["done here"]);

    // The whole call was refused, for example because it has too many tasks.
    let args = json!({"tasks": [{"goal": "one"}, {"goal": "two"}]});
    let error = json!({"error": "Too many tasks: 2 (limit 1)"});
    let rows = delegate_rows_from_call(Some(&args), Some(&error), true, CALL);
    assert!(rows.iter().all(|r| r.refused && r.status == S::Interrupted));
    assert_eq!(rows[1].activity, ["Too many tasks: 2 (limit 1)"]);
}

#[test]
fn stored_ends_settle_only_the_rows_that_wait() {
    let rows = called(&["a", "b", "c", "d"], json!({}));
    let mut chat = Chat::default();
    event(&mut chat, "subagent.start", "c1", 1, json!({"goal": "b"}));
    let outcomes = [
        json!({"delegation_id": "deleg_a-1", "task_index": 0, "status": "completed"}),
        json!({"delegation_id": "deleg_a", "task_index": 1, "status": "failed"}),
        json!({"delegation_id": "deleg_a", "task_index": 2, "status": "cancelled"}),
        json!({"delegation_id": "deleg_a", "task_index": 3, "status": "running"}),
        json!({"delegation_id": "deleg_ab", "task_index": 3, "status": "failed"}),
        json!({"task_index": 3, "status": "failed"}),
        json!("junk"),
    ];
    assert!(chat.delegations.record(&outcomes));
    let want = [S::Completed, S::Running, S::Interrupted, S::Dispatched];
    assert_eq!(now(&chat, &rows), want);
    assert!(
        !chat.delegations.record(&outcomes),
        "the same again is no news"
    );
    let count = DelegateProgress::of(want);
    let numbers = (count.done, count.running, count.waiting, count.cancelled);
    assert_eq!((numbers, count.total), ((1, 1, 1, 1), 4));
}

#[test]
fn a_waiting_child_keeps_waiting_until_it_starts() {
    let mut chat = Chat::default();
    let spawned = json!({"status": "queued"});
    event(
        &mut chat,
        "subagent.spawn_requested",
        "c0",
        0,
        spawned.clone(),
    );
    event(
        &mut chat,
        "subagent.spawn_requested",
        "c1",
        1,
        spawned.clone(),
    );
    chat.subagents[0].started_at_ms = 5;
    event(
        &mut chat,
        "subagent.start",
        "c0",
        0,
        json!({"status": "running"}),
    );
    assert!(
        chat.subagents[0].started_at_ms > 5,
        "waiting is not running time"
    );
    let began = chat.subagents[0].started_at_ms;
    event(&mut chat, "subagent.spawn_requested", "c0", 0, spawned);
    let first = &chat.subagents[0];
    assert_eq!(
        (first.status, first.started_at_ms),
        (SubagentStatus::Running, began)
    );

    // A list of only what runs keeps the one that waits, while its call goes on.
    let mut retired = HashSet::new();
    let run = json!({"subagent_id": "c0", "delegation_id": "deleg_a-1", "status": "running"});
    let other = json!({"subagent_id": "x", "delegation_id": "deleg_b", "status": "running"});
    for (children, left) in [(vec![run], 2), (vec![other], 1)] {
        reconcile_subagent_snapshot(&mut chat.subagents, &mut retired, &children, &[]);
        assert_eq!(chat.subagents.len(), left);
    }

    // The list dropped it, then it was cancelled: that is the only word on its end.
    event(
        &mut chat,
        "subagent.complete",
        "c1",
        1,
        json!({"status": "cancelled"}),
    );
    let rows = called(&["same goal", "same goal"], json!({}));
    assert_eq!(now(&chat, &rows)[1], S::Interrupted);
}

#[test]
fn whole_calls_are_forgotten_oldest_first() {
    let mut history = DelegationHistory::default();
    let end = |call: usize, task: usize| json!({"delegation_id": format!("d{call}x"), "task_index": task, "status": "ok"});
    let small: Vec<_> = (0..MAX_TASKS + 8).map(|call| end(call, 0)).collect();
    history.record(&small);
    assert_eq!(history.outcomes.len(), MAX_TASKS);
    assert_eq!(history.outcomes[0].delegation_id, "d8x");
    let big: Vec<_> = (0..MAX_TASKS * 2).map(|task| end(9_999, task)).collect();
    history.record(&big);
    let kept = history
        .outcomes
        .iter()
        .filter(|o| o.delegation_id == "d9999x");
    assert_eq!(kept.count(), MAX_TASKS * 2);
    assert_eq!(history.outcomes.len(), MAX_TASKS * 2 + MAX_CALLS - 1);
}

#[test]
fn a_reopened_chat_asks_once_how_its_tasks_ended() {
    let (mut c, mut rx) = online_client("s-deleg");
    let view = c.view_id;
    assert!(!c.ask_delegation_outcomes(view), "nothing waits");
    let args = json!({"tasks": [{"goal": "a"}, {"goal": "b"}]});
    let result = json!({"status": "dispatched", "delegation_id": "deleg_a"});
    for (kind, more) in [
        ("tool.start", json!({"args": args})),
        ("tool.complete", json!({"args": args, "result": result})),
    ] {
        let mut payload = json!({"name": "delegate_task", "tool_id": CALL, "tool_call_id": CALL});
        for (key, value) in more.as_object().unwrap() {
            payload[key] = value.clone();
        }
        c.chat.receive(&json!({"type": kind, "payload": payload}));
    }
    assert!(c.ask_delegation_outcomes(view));
    let (id, method) = next_rpc(&mut rx);
    assert_eq!(method, "subagent.list");
    let ended = |at: usize, status: &str| json!({"delegation_id": "deleg_a", "task_index": at, "status": status});
    let outcomes = [ended(0, "completed"), ended(1, "failed")];
    let reply = json!({"subagents": [], "delegations": [], "outcomes": outcomes});
    let result = Ok(reply);
    c.event(Event::Result { id, result });
    let tools = c.chat.rows.iter().filter_map(|r| r.tool.as_ref());
    let rows: Vec<_> = tools.flat_map(|t| t.delegate_rows.clone()).collect();
    assert_eq!(now(&c.chat, &rows), [S::Completed, S::Failed]);
    c.chat.changed();
    assert!(!c.ask_delegation_outcomes(view));
    assert!(rx.try_recv().is_err());
}
