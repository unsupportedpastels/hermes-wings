use super::*;
use crate::api::Connection;
use crate::api::{Command, Event};
use crate::core::chat::field;
use crate::core::queue::BusyInputMode;
use crate::core::send_gate::{Answer, Passed, SendGate};
use crate::core::{Chat, Phase};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const TIMED_OUT: &str = "Gateway request timed out; outcome unknown";

fn snapshot(extra: Value) -> Value {
    let mut v = json!({"session_id": "s1", "stored_session_id": "stored", "messages": []});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn chat(extra: Value) -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        profile: "default".into(),
        ..Default::default()
    });
    c.busy_input_mode = Some(BusyInputMode::Steer);
    c.chat = Chat::snapshot(&snapshot(extra));
    c.chat.stored = "stored".into();
    (c, rx)
}

/// The newest send: its request and submission ids.
fn sent(rx: &mut UnboundedReceiver<Command>) -> (u64, String) {
    let sends = std::iter::from_fn(|| rx.try_recv().ok()).filter_map(|c| match c {
        Command::Rpc { id, method, params } if is_message(&method) => {
            Some((id, field(&params, "submission_id").to_owned()))
        }
        _ => None,
    });
    sends.last().expect("a message was sent")
}

fn is_message(method: &str) -> bool {
    matches!(
        method,
        "prompt.submit" | "prompt.replace_queued" | "session.steer" | "session.redirect"
    )
}

fn answer(c: &mut Client, id: u64, result: Result<Value, String>) {
    c.event(Event::Result { id, result });
}

/// The gateway answers the reopen that follows a lost answer.
fn reopened(c: &mut Client, extra: Value) {
    let reopen = |p: &Pending| matches!(p.action, Action::Resume);
    let id = c.pending.iter().find(|(_, p)| reopen(p)).map(|(id, _)| *id);
    answer(c, id.expect("the chat is read again"), Ok(snapshot(extra)));
    c.pending.clear();
}

fn assert_kept(c: &Client, text: &str) {
    assert_eq!(c.draft, text);
    assert_eq!(c.error, DELIVERY_UNCONFIRMED_ERROR);
    assert!(!c.chat.rows.iter().any(|r| r.text == text), "shown once");
}

#[test]
fn only_a_refusal_proves_that_a_message_did_not_arrive() {
    let marked = |error: Value| {
        let mut text = field(&error, "message").to_owned();
        mark_unproven(&mut text, &error);
        is_unconfirmed(&text)
    };
    for refused in [
        json!({"code": 4001, "message": "invalid_params"}),
        json!({"code": -32601, "message": "unknown method"}),
        json!({"code": 5000, "message": "session busy"}),
        json!({"message": "Session not found"}),
        json!({"code": 5001, "message": "x", "data": {"reason": "runtime_draining"}}),
    ] {
        assert!(!marked(refused.clone()), "{refused}");
    }
    for open in [
        json!({"code": 5000, "message": "database is locked"}),
        json!({"code": -32603, "message": "internal error"}),
        json!({"message": "relay went away"}),
    ] {
        assert!(marked(open.clone()), "{open}");
    }
}

#[test]
fn a_chat_message_is_kept_and_sent_again_under_its_own_id() {
    let (mut c, mut rx) = chat(json!({}));
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, first) = sent(&mut rx);
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert_kept(&c, "hello");
    reopened(&mut c, json!({}));
    assert_kept(&c, "hello");
    assert!(c.send_checked());
    let (id, again) = sent(&mut rx);
    assert_eq!(first, again);
    // Changed words are a new message.
    answer(&mut c, id, Err(TIMED_OUT.into()));
    reopened(&mut c, json!({}));
    c.draft = "hello, changed".into();
    assert!(c.send_checked());
    assert_ne!(sent(&mut rx).1, first);
}

#[test]
fn a_refused_chat_message_is_called_not_sent() {
    let (mut c, mut rx) = chat(json!({}));
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, _) = sent(&mut rx);
    answer(&mut c, id, Err("invalid_params".into()));
    assert_eq!(c.draft, "hello");
    assert!(c.error.starts_with("Message not sent"), "{}", c.error);
    assert_eq!(
        c.delivery_of(c.view_id, "hello", Marks::default()),
        Delivery::Failed
    );
}

#[test]
fn a_lost_connection_keeps_the_message() {
    let (mut c, mut rx) = chat(json!({}));
    c.draft = "hello".into();
    assert!(c.send_checked());
    sent(&mut rx);
    c.lost("Disconnected".into());
    assert_kept(&c, "hello");
    assert_eq!(
        c.delivery_of(c.view_id, "hello", Marks::default()),
        Delivery::Unconfirmed
    );
}

#[test]
fn the_kept_copy_goes_once_the_chat_holds_the_message() {
    let listed = |sub: &str| json!({"pending": [{"admission_id": "a", "input_id": sub, "status": "queued", "text": "hello"}]});
    let stored = |sub: &str| {
        json!({"messages": [{"role": "user", "content": "hello", "row_id": 5,
            "display_metadata": {"submission_id": "first", "submission_ids": ["first", sub]}}]})
    };
    for holds in [listed as fn(&str) -> Value, stored] {
        let (mut c, mut rx) = chat(json!({}));
        c.draft = "hello".into();
        assert!(c.send_checked());
        let (id, sub) = sent(&mut rx);
        answer(&mut c, id, Err(TIMED_OUT.into()));
        c.install_snapshot(&snapshot(holds("someone else")), false);
        assert_eq!(c.draft, "hello");
        c.install_snapshot(&snapshot(holds(&sub)), false);
        assert!(c.draft.is_empty() && c.error.is_empty(), "{}", c.error);
        assert_eq!(
            c.delivery_of(c.view_id, "hello", Marks::default()),
            Delivery::Sent
        );
    }
}

#[test]
fn a_text_written_meanwhile_is_not_touched() {
    let (mut c, mut rx) = chat(json!({}));
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, sub) = sent(&mut rx);
    c.draft = "next".into();
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert_eq!(c.draft, "next");
    assert_eq!(c.failed_submissions()[0].text, "hello");
    let ids = HashSet::from([sub]);
    c.sends_landed(&ids);
    assert_eq!(c.draft, "next");
    assert!(c.failed_submissions().is_empty() && c.error.is_empty());
}

#[test]
fn an_edited_message_sent_again_is_kept() {
    let (mut c, mut rx) = chat(json!({}));
    c.chat.begin("edited".into(), "sub-edit".into());
    c.rpc(
        Action::Submit("sub-edit".into(), None),
        "prompt.submit",
        json!({"submission_id": "sub-edit"}),
    );
    let (id, _) = sent(&mut rx);
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert_kept(&c, "edited");
    reopened(&mut c, json!({}));
    assert!(c.send_checked());
    assert_eq!(sent(&mut rx).1, "sub-edit");
}

#[test]
fn a_correction_is_kept() {
    let (mut c, mut rx) = chat(json!({"running": true}));
    c.draft = "use the other file".into();
    assert!(c.steer_draft(BusyInputMode::Steer));
    let (id, _) = sent(&mut rx);
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert_kept(&c, "use the other file");
}

#[test]
fn queued_messages_and_their_edits_are_kept() {
    for edit in [false, true] {
        let (mut c, _rx) = chat(json!({"running": true}));
        let (submission_id, text) = ("sub-q".to_owned(), "queued".to_owned());
        let rpc = if edit {
            CanonicalRpc::ReplaceQueued {
                admission_id: "adm".into(),
                submission_id,
                text,
                reply_to: None,
                reply_retry: None,
            }
        } else {
            CanonicalRpc::SubmitQueued {
                submission_id,
                text,
                reply_to: None,
                reply_retry: None,
            }
        };
        assert!(c.send_canonical_rpc("prompt.submit", json!({}), None, rpc));
        let id = c.last_request_id();
        answer(&mut c, id, Err(TIMED_OUT.into()));
        assert_kept(&c, "queued");
        assert_eq!(c.resend_id("queued", &[]).as_deref(), Some("sub-q"));
    }
}

#[test]
fn a_message_plugins_held_is_kept() {
    let (mut c, mut rx) = chat(json!({}));
    c.set_send_gate(SendGate::Ask);
    c.draft = "hello".into();
    assert!(c.send_checked());
    let view = c.view_id;
    assert_eq!(
        c.delivery_of(view, "hello", Marks::default()),
        Delivery::Waiting
    );
    let ask = c.take_asks().remove(0);
    let passed = Passed {
        text: ask.text + " [checked]",
        ..Passed::default()
    };
    c.answer_ask(ask.seq, Answer::Send(passed));
    assert_eq!(
        c.delivery_of(view, "hello", Marks::default()),
        Delivery::Waiting
    );
    let (id, _) = sent(&mut rx);
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert_kept(&c, "hello [checked]");
    assert_eq!(
        c.delivery_of(view, "hello", Marks::default()),
        Delivery::Unconfirmed
    );
}

#[test]
fn a_chat_that_is_not_in_front_keeps_its_own_message() {
    let (mut c, mut rx) = chat(json!({}));
    c.draft = "hello".into();
    assert!(c.send_checked());
    let (id, _) = sent(&mut rx);
    let view = c.view_id;
    c.new_tab();
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert!(c.draft.is_empty() && c.error.is_empty());
    let back = c.index_of(view).unwrap();
    assert_eq!(c.tabs[back].draft, "hello");
    assert_eq!(c.tabs[back].error, DELIVERY_UNCONFIRMED_ERROR);
}

#[test]
fn hidden_text_never_becomes_a_draft() {
    let (mut c, mut rx) = chat(json!({}));
    assert!(c.submit_hidden("machine words".into()));
    let (id, _) = sent(&mut rx);
    answer(&mut c, id, Err(TIMED_OUT.into()));
    assert!(c.draft.is_empty() && c.failed_submissions().is_empty());
}
