use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::super::{GoalRound, GoalSaveError, GoalSaveKind};
use super::*;
use crate::api::{Command, Event};
use crate::core::Phase;

type Sent = Vec<(u64, String, Value)>;

fn client() -> (Client, UnboundedReceiver<Command>, u64) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.chat.id = "sess-1".into();
    let view = c.view_id;
    while rx.try_recv().is_ok() {}
    (c, rx, view)
}

fn sent(rx: &mut UnboundedReceiver<Command>) -> Sent {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn goal(title: &str, status: &str, created: f64) -> Value {
    json!({ "control": { "goal": {
        "title": title, "status": status, "turns_used": 1, "max_turns": 4, "created_at": created,
        "contract": { "outcome": "", "verification": "", "constraints": "", "boundaries": "", "stop_when": "" },
        "subgoals": [], "gates": []
    } } })
}

fn reply(c: &mut Client, id: u64, result: Result<Value, String>) {
    c.event(Event::Result { id, result });
}

fn status(c: &Client) -> &str {
    let snapshot = c.chat.status_stack.control.snapshot.as_ref().unwrap();
    &snapshot.goal.as_ref().unwrap().status
}

#[test]
fn a_late_action_or_read_reply_never_undoes_a_newer_action() {
    let (mut c, mut rx, view) = client();
    c.refresh_session_control(view);
    // A second read while the first is unanswered shares it.
    c.refresh_session_control(view);
    let read = sent(&mut rx);
    assert_eq!(read.len(), 1);
    assert!(c.run_session_control_action(view, "goal.pause", Value::Null));
    assert!(!c.run_session_control_action(view, "goal.resume", Value::Null));
    let pause = sent(&mut rx).remove(0);
    let want =
        json!({ "action": "goal.pause", "args": {}, "session_id": "sess-1", "profile": "default" });
    assert_eq!((pause.1.as_str(), &pause.2), ("session.control", &want));

    // A pushed event shows at once but the action stays unanswered.
    c.chat
        .status_stack
        .apply_control_snapshot(&goal("Ship", "paused", 1.0));
    assert!(c.chat.status_stack.control.pending_action.is_some());
    reply(&mut c, read[0].0, Ok(goal("Ship", "active", 1.0)));
    assert_eq!(status(&c), "paused");
    reply(&mut c, pause.0, Ok(goal("Ship", "paused", 1.0)));
    assert!(c.chat.status_stack.control.pending_action.is_none());

    // The connection dropped while Resume was unanswered; its old reply arrives after a new Pause.
    assert!(c.run_session_control_action(view, "goal.resume", Value::Null));
    let resume = sent(&mut rx).remove(0).0;
    c.chat.status_stack.control.drop_in_flight();
    assert!(c.run_session_control_action(view, "goal.pause", Value::Null));
    let pause = sent(&mut rx).remove(0).0;
    reply(&mut c, resume, Ok(goal("Ship", "active", 1.0)));
    assert_eq!(status(&c), "paused");
    let pending = c.chat.status_stack.control.pending_action.clone();
    assert_eq!(pending.as_deref(), Some("goal.pause"));
    reply(&mut c, pause, Err("denied".into()));
    let control = &c.chat.status_stack.control;
    assert_eq!(control.error.as_deref(), Some("denied"));
    assert!(control.error_from_action && control.pending_action.is_none());
}

#[test]
fn opening_a_chat_reads_the_state_once_per_connection() {
    let (mut c, mut rx, view) = client();
    assert!(c.hydrate_session_control(view));
    let first = sent(&mut rx).remove(0);
    assert_eq!(first.1, "session.control.read");
    reply(&mut c, first.0, Ok(goal("Ship", "active", 1.0)));
    for _ in 0..20 {
        assert!(!c.hydrate_session_control(view));
    }
    assert!(sent(&mut rx).is_empty());
    c.binding += 1;
    assert!(c.hydrate_session_control(view));
    assert_eq!(sent(&mut rx).len(), 1);
}

#[test]
fn saving_a_dialog_rereads_the_goal_and_sends_its_round() {
    let created = 1_797_552_123.456_789;
    let (mut c, mut rx, view) = client();
    let round = GoalRound {
        title: "Ship".into(),
        created_at: Stamp::new(created),
    };
    let edit = GoalSaveKind::EditGoal;
    assert!(c.save_goal_dialog(view, 7, edit, round.clone(), "  Ship it  "));
    assert!(!c.save_goal_dialog(view, 8, edit, round.clone(), "Other"));
    let read = sent(&mut rx).remove(0);
    assert_eq!(read.1, "session.control.read");
    // An event in between neither loses the read nor lets another action in.
    c.chat
        .status_stack
        .apply_control_snapshot(&goal("Ship", "active", created));
    reply(&mut c, read.0, Ok(goal("Ship", "active", created)));
    let write = sent(&mut rx).remove(0);
    assert_eq!(write.2["action"], "goal.edit");
    assert_eq!(
        write.2["args"],
        json!({ "text": "Ship it", "expected_title": "Ship", "expected_created_at": created })
    );
    assert!(c.take_goal_save_result(view).is_none());
    reply(&mut c, write.0, Ok(goal("Ship it", "active", created)));
    assert_eq!(c.take_goal_save_result(view), Some((7, Ok(()))));
    assert!(c.chat.status_stack.control.pending_action.is_none());

    // The same text created at another time is another goal: nothing is written.
    assert!(c.save_goal_dialog(view, 9, edit, round, "Again"));
    let read = sent(&mut rx).remove(0).0;
    reply(&mut c, read, Ok(goal("Ship", "active", created + 1.0)));
    assert!(sent(&mut rx).is_empty());
    let changed = Some((9, Err(GoalSaveError::Changed)));
    assert_eq!(c.take_goal_save_result(view), changed);
    assert!(c.chat.status_stack.control.pending_action.is_none());
}

#[test]
fn an_older_gateway_gets_the_criterion_without_the_guards_it_refuses() {
    let (mut c, mut rx, view) = client();
    let round = GoalRound {
        title: "Ship".into(),
        created_at: Stamp::new(5.0),
    };
    let add = GoalSaveKind::AddCriterion;
    assert!(c.save_goal_dialog(view, 1, add, round.clone(), "Tests pass"));
    let refusals = [
        "invalid params for session.control: args.expected_created_at: extra",
        "invalid params for session.control: args.expected_title: extra",
    ];
    let mut args = Vec::new();
    for refusal in refusals {
        let read = sent(&mut rx).remove(0).0;
        reply(&mut c, read, Ok(goal("Ship", "active", 5.0)));
        let write = sent(&mut rx).remove(0);
        args.push(write.2["args"].clone());
        reply(&mut c, write.0, Err(refusal.into()));
    }
    let read = sent(&mut rx).remove(0).0;
    reply(&mut c, read, Ok(goal("Ship", "active", 5.0)));
    let write = sent(&mut rx).remove(0);
    args.push(write.2["args"].clone());
    let want = [
        json!({ "text": "Tests pass", "expected_title": "Ship", "expected_created_at": 5.0 }),
        json!({ "text": "Tests pass", "expected_title": "Ship" }),
        json!({ "text": "Tests pass" }),
    ];
    assert_eq!(args, want);
    // Any other refusal is final and keeps its reason.
    reply(&mut c, write.0, Err("goal is locked".into()));
    let refused = GoalSaveError::Refused("goal is locked".into());
    assert_eq!(c.take_goal_save_result(view), Some((1, Err(refused))));
    assert!(sent(&mut rx).is_empty());

    // Losing the connection ends the save instead of leaving the dialog busy.
    assert!(c.save_goal_dialog(view, 2, add, round, "More"));
    c.chat.status_stack.control.drop_in_flight();
    let lost = Some((2, Err(GoalSaveError::Interrupted)));
    assert_eq!(c.take_goal_save_result(view), lost);
}

#[test]
fn goal_state_follows_the_pause_cause_and_staleness() {
    let base = SessionControlGoal {
        status: "paused".into(),
        created_at: Stamp::new(1_000.0),
        ..Default::default()
    };
    let with = |reason: &str, verdict: &str| SessionControlGoal {
        paused_reason: Some(reason.into()),
        last_verdict: Some(verdict.into()),
        ..base.clone()
    };
    use GoalDisplayState as D;
    assert_eq!(with("by user", "blocked").display_state(), D::Paused);
    let blocked = with("judged unachievable: no access", "blocked");
    assert_eq!(blocked.display_state(), D::Blocked);
    assert_eq!(with("waiting on you: key", "").display_state(), D::NeedsYou);
    assert!(with("turn budget exhausted (4/4)", "").budget_spent());
    assert!(!blocked.budget_spent());

    let idle = |now: f64, busy| base.idle_secs(busy, now);
    assert_eq!(idle(1_010.0, false), Some(10.0));
    assert_eq!(idle(1_010.0, true), None);
    assert!(!base.dismissable(idle(1_000.0 + GOAL_STALE_AFTER_SECS - 1.0, false)));
    assert!(base.dismissable(idle(1_000.0 + GOAL_STALE_AFTER_SECS, false)));
}

#[test]
fn returning_to_opened_chat_reuses_control_until_change_tool_or_reconnect() {
    use crate::core::chat::Chat;

    let (mut c, mut rx, view) = client();
    c.chat.seq = 10;
    c.chat.revision = 2;
    assert!(c.hydrate_session_control(view));
    let first = sent(&mut rx).remove(0);
    assert_eq!(first.1, "session.control.read");
    reply(&mut c, first.0, Ok(goal("Ship", "active", 1.0)));

    // Simulate switching away in-place to another chat and back (fresh Chat, new binding).
    let reopen = |c: &mut Client, sid: &str, seq: u64, rev: u64| {
        c.next_id += 1;
        c.binding = c.next_id;
        c.chat = Chat::snapshot(&json!({
            "session_id": sid,
            "stored_session_id": sid,
            "last_sequence": seq,
            "revision": rev,
        }));
    };
    reopen(&mut c, "sess-2", 5, 1);
    reopen(&mut c, "sess-1", 10, 2);
    assert!(!c.hydrate_session_control(view));
    assert!(sent(&mut rx).is_empty(), "must not reread unchanged chat");
    assert_eq!(
        c.chat
            .status_stack
            .control
            .snapshot
            .as_ref()
            .and_then(|s| s.goal.as_ref())
            .map(|g| g.title.as_str()),
        Some("Ship")
    );

    // A pushed `session.control.update` updates the cached state without extra RPCs.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "session.control.update",
            "session_id": "sess-1",
            "seq": 11,
            "payload": goal("Ship v2", "paused", 2.0),
        }),
    });
    reopen(&mut c, "sess-2", 5, 1);
    reopen(&mut c, "sess-1", 11, 2);
    assert!(!c.hydrate_session_control(view));
    assert!(sent(&mut rx).is_empty());
    assert_eq!(
        c.chat
            .status_stack
            .control
            .snapshot
            .as_ref()
            .and_then(|s| s.goal.as_ref())
            .map(|g| g.title.as_str()),
        Some("Ship v2")
    );

    // If the chat advanced while away (e.g. finished tool/turn), returning rereads once.
    reopen(&mut c, "sess-2", 5, 1);
    reopen(&mut c, "sess-1", 12, 2);
    assert!(c.hydrate_session_control(view));
    let second = sent(&mut rx).remove(0);
    assert_eq!(second.1, "session.control.read");
    reply(&mut c, second.0, Ok(goal("Ship v3", "active", 3.0)));

    // Reconnect wipes the cache, so returning rereads once.
    c.phase = Phase::Connecting;
    c.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    reopen(&mut c, "sess-1", 12, 2);
    assert!(c.hydrate_session_control(view));
    assert_eq!(
        sent(&mut rx)
            .iter()
            .filter(|r| r.1 == "session.control.read")
            .count(),
        1
    );
}

#[test]
fn late_control_read_retries_once_hides_while_busy_and_rereads_after_turn() {
    let late = "request timed out after 30s: session.control.read";
    let (mut c, mut rx, view) = client();
    c.refresh_session_control(view);
    let r1 = sent(&mut rx).remove(0);
    reply(&mut c, r1.0, Err(late.into()));
    let r2 = sent(&mut rx);
    assert_eq!(r2.len(), 1);
    assert_eq!(r2[0].1, "session.control.read");
    assert!(c.chat.status_stack.control.error.is_none());
    reply(&mut c, r2[0].0, Ok(goal("Ship", "active", 1.0)));
    assert!(c.chat.status_stack.control.error.is_none());
    assert_eq!(status(&c), "active");

    // Once answered, ending a turn does not re-read (pushed updates keep it current).
    c.chat.busy = true;
    c.on_event_settled(&json!({"type": "message.complete", "payload": {}}), false);
    assert!(sent(&mut rx).is_empty());

    // Two consecutive timeouts stop after one retry, hide while busy, and re-read after the turn.
    let (mut c, mut rx, view) = client();
    c.chat.busy = true;
    c.refresh_session_control(view);
    let r1 = sent(&mut rx).remove(0).0;
    reply(&mut c, r1, Err(late.into()));
    let r2 = sent(&mut rx).remove(0).0;
    reply(&mut c, r2, Err(late.into()));
    assert!(sent(&mut rx).is_empty());
    let ctl = &c.chat.status_stack.control;
    assert_eq!(ctl.visible_error(true), None);
    assert_eq!(ctl.visible_error(false), Some(late));

    c.chat.busy = false;
    c.on_event_settled(&json!({"type": "message.complete", "payload": {}}), false);
    let after = sent(&mut rx);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].1, "session.control.read");
    reply(&mut c, after[0].0, Ok(goal("Ship", "active", 1.0)));
    assert!(c.chat.status_stack.control.error.is_none());

    // A chat that went away or changed binding does not retry.
    let (mut c, mut rx, view) = client();
    c.refresh_session_control(view);
    let r1 = sent(&mut rx).remove(0).0;
    c.chat.id.clear();
    reply(&mut c, r1, Err(late.into()));
    assert!(sent(&mut rx).is_empty());

    // A non-timeout refusal does not retry and stays visible while busy.
    let (mut c, mut rx, view) = client();
    c.refresh_session_control(view);
    let r1 = sent(&mut rx).remove(0).0;
    reply(&mut c, r1, Err("permission denied".into()));
    assert!(sent(&mut rx).is_empty());
    assert_eq!(
        c.chat.status_stack.control.visible_error(true),
        Some("permission denied")
    );
}
