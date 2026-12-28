use super::*;
use crate::api::{Connection, Event};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

const DROP: &str = "Gateway stopped responding";

fn online() -> (Client, Rx) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    go_online(&mut c);
    c.tabs = [("s1", 1), ("s2", 2)]
        .into_iter()
        .map(|(sid, view)| {
            let mut tab = Tab::new(view);
            (tab.chat.id, tab.chat.stored) = (sid.into(), sid.into());
            tab.chat.model = mdl("current");
            tab
        })
        .collect();
    while rx.try_recv().is_ok() {}
    (c, rx)
}

fn go_online(c: &mut Client) {
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
}

/// Reconnects and answers the open chat's replay and resume, as the gateway does.
fn reattach(c: &mut Client, rx: &mut Rx) {
    c.reconnect();
    go_online(c);
    assert_eq!(c.phase, Phase::Online);
    let mut resumed = false;
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { id, method, params } = cmd else {
            continue;
        };
        if params["session_id"] != "s1" {
            continue;
        }
        match method.as_str() {
            "session.events.since" => reply(c, id, json!({"snapshot_required": true})),
            "session.resume" => {
                let snapshot = json!({"session_id": "s1", "stored_session_id": "s1",
                    "subscription_id": "sub", "replay_epoch": "ep", "execution_generation": 1,
                    "revision": 1, "last_sequence": 0, "running": false, "messages": [],
                    "model": "current", "provider": "p"});
                reply(c, id, snapshot);
                resumed = true;
            }
            "session.mutate" => panic!("a reconnect resent the switch"),
            _ => {}
        }
    }
    assert!(resumed && !c.opening());
}

fn mdl(name: &str) -> Model {
    Model {
        provider: "p".into(),
        model: name.into(),
    }
}

/// The `session.mutate` model requests sent so far.
fn sent(rx: &mut Rx) -> Vec<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } if method == "session.mutate" => {
                assert_eq!(params["operation"], "model");
                Some((id, params))
            }
            _ => None,
        })
        .collect()
}

fn reply(c: &mut Client, id: u64, result: Value) {
    c.event(Event::Result {
        id,
        result: Ok(result),
    });
}

fn refusal(sid: &str, token: &str) -> Value {
    json!({"session_id": sid, "operation": "model", "status": "confirmation_required",
        "confirm_required": true, "confirm": token, "target_model": "big-900k",
        "confirm_message": "Large context"})
}

/// Picks `big-900k` in the chat at `index` and has the gateway ask about it.
fn guarded(c: &mut Client, rx: &mut Rx, index: usize, token: &str) {
    let (view, sid) = (c.tabs[index].view_id, c.tabs[index].chat.id.clone());
    c.select_model_for_view(view, mdl("big-900k"), None);
    let (id, params) = sent(rx).pop().expect("the pick");
    assert!(params["payload"].get("confirm").is_none());
    reply(c, id, refusal(&sid, token));
}

fn updated(c: &mut Client, sid: &str, seq: u64, payload: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "session.updated", "session_id": sid, "seq": seq,
            "payload": payload}),
    });
}

fn deferred_ask(token: &str) -> Value {
    let mut ask = refusal("s1", token);
    ask["payload"] = json!({"model": "big-900k", "provider": "p", "reasoning": "high"});
    ask["committed_model"] = json!("current");
    ask["committed_provider"] = json!("p");
    ask
}

#[test]
fn an_idle_pick_asks_then_resends_the_exact_token_once() {
    let (mut c, mut rx) = online();
    guarded(&mut c, &mut rx, 0, "tok");
    let ask = c.tabs[0].pending_confirmation().expect("a question");
    assert_eq!(
        (&ask.target, ask.message.as_str()),
        (&mdl("big-900k"), "Large context")
    );
    assert_eq!(
        c.tabs[0].chat.model,
        mdl("current"),
        "the picker shows the committed model"
    );
    assert!(c.tabs[0].needs_input() && c.tabs[0].error.is_empty());

    assert_eq!(c.answer_model_ask(1, "tok", true), ModelAnswer::Sent);
    let [(id, params)] = &sent(&mut rx)[..] else {
        panic!("one resend");
    };
    assert_eq!(params["session_id"], "s1");
    assert_eq!(
        params["payload"],
        json!({"model": "big-900k", "provider": "p", "confirm": "tok"})
    );
    assert_eq!(
        c.answer_model_ask(1, "tok", true),
        ModelAnswer::Stale,
        "a double click"
    );
    reply(
        &mut c,
        *id,
        json!({"session_id": "s1", "model": "big-900k", "provider": "p"}),
    );
    assert_eq!(c.tabs[0].chat.model, mdl("big-900k"));
    assert!(!c.tabs[0].needs_input() && c.take_model_notice(None).is_none());
}

#[test]
fn a_second_refusal_of_the_resend_is_a_failure_not_a_loop() {
    let (mut c, mut rx) = online();
    guarded(&mut c, &mut rx, 0, "tok");
    c.answer_model_ask(1, "tok", true);
    let id = sent(&mut rx)[0].0;
    reply(&mut c, id, refusal("s1", "tok-2"));
    assert!(!c.tabs[0].has_pending_confirmation() && sent(&mut rx).is_empty());
    let notice = c.take_model_notice(Some(1)).expect("a notice");
    assert_eq!(
        (notice.text.as_str(), notice.sign_in),
        ("Large context", None)
    );
    assert_eq!(c.tabs[0].chat.model, mdl("current"));

    // A refused RPC says so too.
    c.model(mdl("x"), None);
    let id = sent(&mut rx)[0].0;
    c.event(Event::Result {
        id,
        result: Err("model_resolution_failed".into()),
    });
    let notice = c.take_model_notice(Some(1)).expect("a notice");
    assert_eq!(notice.text, "model_resolution_failed");
}

#[test]
fn keeping_the_model_sends_nothing_and_frees_the_composer() {
    let (mut c, mut rx) = online();
    guarded(&mut c, &mut rx, 0, "tok");
    assert_eq!(c.answer_model_ask(1, "tok", false), ModelAnswer::Kept);
    assert!(rx.try_recv().is_err() && c.idle() && !c.tabs[0].needs_input());
    c.draft = "next".into();
    c.send();
    assert!(matches!(rx.try_recv(),
        Ok(Command::Rpc { method, .. }) if method == "prompt.submit"));
}

#[test]
fn a_question_the_chat_moved_past_is_stale_and_sends_nothing() {
    let (mut c, mut rx) = online();
    guarded(&mut c, &mut rx, 0, "tok");
    assert_eq!(c.answer_model_ask(1, "older", true), ModelAnswer::Stale);
    assert!(c.tabs[0].has_pending_confirmation());
    // Another viewer switched the chat while the question was open.
    updated(
        &mut c,
        "s1",
        1,
        json!({"operation": "model", "model": "other", "provider": "p"}),
    );
    assert_eq!(c.answer_model_ask(1, "tok", true), ModelAnswer::Stale);
    assert!(sent(&mut rx).is_empty() && !c.tabs[0].has_pending_confirmation());

    // A newer pick owns the choice: the older one's question never opens.
    c.model(mdl("big-900k"), None);
    let first = sent(&mut rx)[0].0;
    c.model(mdl("small"), None);
    reply(&mut c, first, refusal("s1", "late"));
    assert!(!c.tabs[0].has_pending_confirmation());
}

#[test]
fn two_chats_ask_at_once_and_each_answer_stays_in_its_chat() {
    let (mut c, mut rx) = online();
    guarded(&mut c, &mut rx, 0, "one");
    guarded(&mut c, &mut rx, 1, "two");
    assert_eq!(c.selected, 0);
    assert_eq!(c.answer_model_ask(1, "two", true), ModelAnswer::Stale);
    assert_eq!(c.answer_model_ask(2, "two", true), ModelAnswer::Sent);
    let requests = sent(&mut rx);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1["session_id"], "s2");
    assert_eq!(requests[0].1["payload"]["confirm"], "two");
    assert!(c.tabs[0].needs_input() && !c.tabs[1].needs_input());
}

#[test]
fn a_pick_made_during_a_turn_asks_when_the_turn_ends() {
    let (mut c, mut rx) = online();
    c.tabs[0].chat.busy = true;
    c.model(mdl("big-900k"), None);
    let id = sent(&mut rx)[0].0;
    reply(
        &mut c,
        id,
        json!({"session_id": "s1", "status": "deferred"}),
    );
    assert_eq!(c.chat.status, deferred_status("big-900k"));
    c.tabs[0].chat.finish();
    c.tabs[0].chat.status = deferred_status("big-900k");

    updated(&mut c, "s1", 3, deferred_ask("tok"));
    let ask = c.tabs[0]
        .pending_confirmation()
        .expect("a question")
        .clone();
    assert_eq!(
        (ask.target.model.as_str(), ask.token.as_str()),
        ("big-900k", "tok")
    );
    assert_eq!(c.tabs[0].chat.model, mdl("current"));
    assert!(
        c.tabs[0].chat.status.is_empty(),
        "it does not apply any more"
    );
    c.answer_model_ask(1, "tok", true);
    // The level picked with the model goes back too.
    assert_eq!(
        sent(&mut rx)[0].1["payload"],
        json!({"model": "big-900k", "provider": "p", "reasoning": "high", "confirm": "tok"})
    );
    // An event the chat already read cannot ask again.
    updated(&mut c, "s1", 3, deferred_ask("tok"));
    assert!(!c.tabs[0].has_pending_confirmation());
}

#[test]
fn a_refused_deferred_pick_says_why_and_shows_the_committed_model() {
    let (mut c, _rx) = online();
    c.tabs[0].chat.model = mdl("big-900k");
    c.tabs[0].chat.status = deferred_status("big-900k");
    let refused = |reason: &str| {
        json!({"session_id": "s1", "operation": "model", "status": "refused", "reason": reason,
            "target_model": "big-900k", "model": "current", "provider": "p"})
    };
    updated(&mut c, "s1", 1, refused("session_gone"));
    assert_eq!(c.tabs[0].chat.model, mdl("current"));
    assert!(c.tabs[0].chat.status.is_empty() && !c.tabs[0].needs_input());
    assert!(
        c.take_model_notice(Some(2)).is_none(),
        "another chat's window"
    );
    assert_eq!(c.take_model_notice(Some(1)).unwrap().text, "session_gone");

    let mut expired = refused("provider_reauth_required");
    expired["field"] = json!("codex");
    updated(&mut c, "s1", 2, expired);
    let notice = c.take_model_notice(None).unwrap();
    assert_eq!(
        (notice.sign_in.as_deref(), notice.text.as_str()),
        (Some("codex"), "")
    );

    let level = json!({"operation": "reasoning", "status": "refused", "reason": "r",
        "detail": "Not on this model"});
    updated(&mut c, "s1", 3, level);
    assert_eq!(c.take_model_notice(None).unwrap().text, "Not on this model");
}

#[test]
fn a_question_survives_a_reconnect_and_the_gateways_new_one_replaces_it() {
    let (mut c, mut rx) = online();
    guarded(&mut c, &mut rx, 0, "tok");
    c.lost(DROP.into());
    assert_eq!(c.answer_model_ask(1, "tok", true), ModelAnswer::Offline);
    assert!(c.tabs[0].has_pending_confirmation() && sent(&mut rx).is_empty());
    reattach(&mut c, &mut rx);
    assert!(c.tabs[0].has_pending_confirmation());
    // The gateway asks a newly attached viewer again, with a fresh token.
    updated(&mut c, "s1", 1, deferred_ask("fresh"));
    assert_eq!(c.tabs[0].pending_confirmation().unwrap().token, "fresh");
    assert_eq!(c.answer_model_ask(1, "tok", true), ModelAnswer::Stale);
    assert_eq!(c.answer_model_ask(1, "fresh", true), ModelAnswer::Sent);
    // Its outcome is unknown after another drop: say so, never send it twice.
    assert_eq!(sent(&mut rx).len(), 1);
    c.lost(DROP.into());
    reattach(&mut c, &mut rx);
    assert!(c.take_model_notice(None).is_some() && !c.tabs[0].has_pending_confirmation());
    assert!(sent(&mut rx).is_empty());
}
