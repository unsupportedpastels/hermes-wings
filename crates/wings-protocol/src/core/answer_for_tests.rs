use super::*;

type Rx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn approval_data() -> Value {
    json!({"kind": "command", "command": "ls", "choices": ["once", "deny"]})
}

fn online_client(with_conn: bool) -> (Client, Rx) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    if with_conn {
        c.connection = Some(Connection {
            url: "https://host.invalid".into(),
            token: String::new(),
            profile: "default".into(),
            oauth: false,
        });
    }
    (c.phase, c.chat.id, c.chat.generation) = (Phase::Online, "s1".into(), 2);
    (c, rx)
}

#[test]
fn answer_for_returns_true_on_valid_canonical_and_legacy_dispatch() {
    let (mut c, mut rx) = online_client(true);
    c.chat.ask(json!("p1"), Some(2), true, approval_data());
    let dec = c.decision().expect("approval decision");
    assert!(c.answer_for(&dec, "once"));
    assert!(c.chat.questions.front().expect("front").waiting);
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Rpc { method, .. }) if method == "approval.respond"
    ));

    let (mut c, mut rx) = online_client(true);
    c.chat
        .ask(json!("c1"), Some(2), false, json!({"question": "ok?"}));
    let dec = c.decision().expect("clarify decision");
    assert!(c.answer_for(&dec, "yes"));
    assert!(c.chat.questions.front().expect("front").waiting);
    assert!(matches!(
        rx.try_recv(),
        Ok(Command::Rpc { method, .. }) if method == "clarify.respond"
    ));

    let (mut c, mut rx) = online_client(true);
    c.chat.ask(json!("l1"), None, true, approval_data());
    let dec = c.decision().expect("legacy decision");
    assert!(c.answer_for_with_reason(&dec, "deny", Some("unsafe")));
    assert!(c.chat.questions.is_empty());
    assert!(matches!(rx.try_recv(), Ok(Command::Reply { id, .. }) if id == "l1"));
}

#[test]
fn answer_for_returns_false_on_offline_wrong_id_and_non_front() {
    for phase in [Phase::Setup, Phase::Connecting, Phase::Lost] {
        let (mut c, mut rx) = online_client(true);
        c.chat.ask(json!("p1"), Some(2), true, approval_data());
        let dec = c.decision().expect("decision");
        c.phase = phase;
        assert!(!c.answer_for(&dec, "once"));
        assert!(!c.answer_for_with_reason(&dec, "deny", Some("nope")));
        assert!(!c.chat.questions.front().expect("front").waiting);
        assert!(rx.try_recv().is_err());
    }

    let (mut c, mut rx) = online_client(true);
    c.chat.ask(json!("p1"), Some(2), true, approval_data());
    c.chat.ask(json!("p2"), Some(2), true, approval_data());
    let front = c.decision().expect("front decision");
    let non_front = c.tabs[0].decision_for(&c.chat.questions[1]);
    let mut wrong_id = front.clone();
    wrong_id.id = json!("missing");
    let mut wrong_view = front.clone();
    wrong_view.view = 999;
    assert!(!c.answer_for(&non_front, "once"));
    assert!(!c.answer_for(&wrong_id, "once"));
    assert!(!c.answer_for(&wrong_view, "once"));
    assert!(!c.chat.questions[0].waiting && !c.chat.questions[1].waiting);
    assert!(rx.try_recv().is_err());

    assert!(c.answer_for(&front, "once"));
    assert!(!c.answer_for(&front, "once"));
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());
}

#[test]
fn answer_for_returns_false_on_guard_and_closed_channel_paths() {
    let (mut c, mut rx) = online_client(true);
    c.chat.ask(json!("p1"), Some(2), true, approval_data());
    let dec = c.decision().expect("decision");

    c.tabs[0].retry = true;
    assert!(!c.answer_for(&dec, "once"));
    c.tabs[0].retry = false;

    let view = c.tabs[0].view_id;
    c.pending.insert(
        42,
        Pending {
            owner: Some(view),
            action: Action::Resume,
        },
    );
    assert!(!c.answer_for(&dec, "once"));
    c.pending.remove(&42);

    assert!(!c.answer_for(&dec, "session"));

    c.chat.generation = 3;
    assert!(!c.answer_for(&dec, "once"));
    assert!(rx.try_recv().is_err());

    // Closed channel on canonical path without connection keeps question non-waiting.
    let (mut c, rx) = online_client(false);
    c.chat.ask(json!("p1"), Some(2), true, approval_data());
    let dec = c.decision().expect("decision");
    drop(rx);
    assert!(!c.answer_for(&dec, "once"));
    assert!(!c.chat.questions.front().expect("front").waiting);

    // Closed channel on canonical path with connection marks phase lost.
    let (mut c, rx) = online_client(true);
    c.chat.ask(json!("p1"), Some(2), true, approval_data());
    let dec = c.decision().expect("decision");
    drop(rx);
    assert!(!c.answer_for(&dec, "once"));
    assert_eq!(c.phase, Phase::Lost);

    // Closed channel on legacy path returns false without popping when no connection is set.
    let (mut c, rx) = online_client(false);
    c.chat.ask(json!("l1"), None, true, approval_data());
    let dec = c.decision().expect("decision");
    drop(rx);
    assert!(!c.answer_for(&dec, "once"));
    assert_eq!(c.chat.questions.len(), 1);
}
