//! A resumed goal starts its next turn, tied to that resume.
use super::super::{Action, Client, Phase};
use super::{CONTINUATION_BUSY, CONTINUATION_FAILED};
use crate::api::{Command, Connection, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn client(modern: bool) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.reader.modern = modern;
    c.chat.id = "s1".into();
    (c, rx)
}

fn prompts(rx: &mut UnboundedReceiver<Command>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, params, .. } = cmd
            && method == "prompt.submit"
        {
            out.push(params);
        }
    }
    out
}

fn resume(c: &mut Client, rx: &mut UnboundedReceiver<Command>, dispatch: &Value) {
    let view = c.view_id;
    c.run_session_control_action(view, "goal.resume", Value::Null);
    let id = match rx.try_recv().expect("control rpc") {
        Command::Rpc { id, method, .. } if method == "session.control" => id,
        _ => panic!("expected session.control"),
    };
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "control": {"goal": {"title": "Ship", "status": "active"}},
            "dispatch": dispatch,
            "goal_resume": "tok-1",
        })),
    });
}

#[test]
fn resumed_goal_submits_its_kickoff_once_as_a_hidden_turn() {
    let (mut c, mut rx) = client(true);
    let send = json!({"type": "send", "message": "Continue toward the goal"});
    resume(&mut c, &mut rx, &send);
    let sent = prompts(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["text"], "Continue toward the goal");
    assert_eq!(sent[0]["display_kind"], "hidden");
    assert_eq!(sent[0]["goal_resume"], "tok-1");
    assert_eq!(sent[0]["session_id"], "s1");
    assert!(c.chat.busy && c.chat.rows.is_empty());
    assert_eq!(c.chat.status_stack.control.error, None);
}

#[test]
fn plain_control_actions_submit_nothing() {
    let (mut c, mut rx) = client(true);
    resume(&mut c, &mut rx, &json!({"type": "exec", "output": "ok"}));
    assert!(prompts(&mut rx).is_empty() && !c.chat.busy);
}

#[test]
fn busy_chat_queues_the_kickoff_or_says_why_it_cannot() {
    let send = json!({"type": "send", "message": "Continue"});
    let (mut c, mut rx) = client(true);
    c.chat.busy = true;
    resume(&mut c, &mut rx, &send);
    let sent = prompts(&mut rx);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (&sent[0]["queued"], &sent[0]["goal_resume"]),
        (&json!(true), &json!("tok-1"))
    );

    let (mut old, mut old_rx) = client(false);
    old.chat.busy = true;
    resume(&mut old, &mut old_rx, &send);
    assert!(prompts(&mut old_rx).is_empty());
    assert_eq!(
        old.chat.status_stack.control.error.as_deref(),
        Some(CONTINUATION_BUSY)
    );
}

#[test]
fn empty_kickoff_is_reported() {
    let (mut c, mut rx) = client(true);
    resume(&mut c, &mut rx, &json!({"type": "send", "message": ""}));
    assert!(prompts(&mut rx).is_empty());
    assert_eq!(
        c.chat.status_stack.control.error.as_deref(),
        Some(CONTINUATION_FAILED)
    );
}

#[test]
fn cancelled_receipt_ends_the_turn_and_keeps_the_prompt() {
    let (mut c, _rx) = client(true);
    c.chat.begin("typed".into(), "sub-1".into());
    let receipt = json!({"ref": {"session_id": "s1"}, "status": "cancelled", "admission_id": "a1"});
    c.receipt(1, Action::Submit("sub-1".into(), None), receipt);
    assert!(!c.chat.busy);
    assert_eq!(c.chat.rows[0].text, "typed");
}
