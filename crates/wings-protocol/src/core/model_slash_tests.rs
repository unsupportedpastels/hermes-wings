use super::*;
use crate::api::Event;
use crate::core::model_switch::ModelAnswer;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn chat(modern: bool) -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    (c.phase, c.reader.modern) = (Phase::Online, modern);
    (c.chat.id, c.chat.stored) = ("s1".into(), "s1".into());
    c.chat.model.model = "current".into();
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn next(rx: &mut Rx) -> (u64, String, Value) {
    match rx.try_recv() {
        Ok(Command::Rpc { id, method, params }) => (id, method, params),
        _ => panic!("nothing was sent"),
    }
}

fn answer(c: &mut Client, id: u64, result: Value) {
    let result = Ok(result);
    c.event(Event::Result { id, result });
}

fn guarded() -> Value {
    json!({"key": "model", "value": "big-900k", "confirm_required": true,
        "confirm_message": "Large context"})
}

#[test]
fn a_flagged_model_asks_then_resends_the_same_words_once() {
    let (mut c, mut rx) = chat(false);
    assert!(c.execute_slash("/model big-900k --global".into()));
    let (id, method, params) = next(&mut rx);
    assert_eq!(method, "config.set");
    assert_eq!(params["value"], "big-900k --global");
    assert!(params.get("confirm_expensive_model").is_none());
    answer(&mut c, id, guarded());

    let ask = c.pending_confirmation().expect("a question").clone();
    assert_eq!(
        (ask.target.model.as_str(), ask.message.as_str()),
        ("big-900k", "Large context")
    );
    assert!(rx.try_recv().is_err(), "nothing is sent before the answer");
    let view = c.view_id;
    assert_eq!(
        c.answer_model_ask(view, &ask.token, true),
        ModelAnswer::Sent
    );
    let (id, method, params) = next(&mut rx);
    assert_eq!(method, "config.set");
    assert_eq!(params["value"], "big-900k --global");
    assert_eq!(params["confirm_expensive_model"], true);

    // Asked again for the same confirmation: a failure, not another question.
    answer(&mut c, id, guarded());
    assert!(!c.has_pending_confirmation() && rx.try_recv().is_err());
    assert_eq!(c.take_model_notice(None).unwrap().text, "Large context");
}

#[test]
fn keeping_the_current_model_sends_nothing() {
    let (mut c, mut rx) = chat(false);
    assert!(c.execute_slash("/model big-900k --once".into()));
    let (id, ..) = next(&mut rx);
    answer(&mut c, id, guarded());
    let (view, token) = (c.view_id, c.pending_confirmation().unwrap().token.clone());
    assert_eq!(c.answer_model_ask(view, &token, false), ModelAnswer::Kept);
    assert!(rx.try_recv().is_err() && !c.has_pending_confirmation());
}

#[test]
fn a_shared_gateway_gets_a_session_pick_and_refuses_other_flags_itself() {
    for typed in [
        "m --provider p",
        "--session m --provider p",
        "m --provider p --session",
    ] {
        let (mut c, mut rx) = chat(true);
        assert!(c.execute_slash(format!("/model {typed}")));
        let (_, method, params) = next(&mut rx);
        assert_eq!(method, "session.mutate", "{typed}");
        assert_eq!(params["payload"], json!({"model": "m", "provider": "p"}));
    }
    for typed in ["m --global", "m --provider --session"] {
        let (mut c, mut rx) = chat(true);
        assert!(c.execute_slash(format!("/model {typed}")));
        assert_eq!(next(&mut rx).1, "slash.exec", "{typed}");
    }
}
