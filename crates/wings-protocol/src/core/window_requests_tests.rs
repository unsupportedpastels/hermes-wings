use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn online() -> (Client, Rx) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.sidebar_epoch = uuid::Uuid::new_v4();
    c.tabs = vec![Tab::new(1), Tab::new(2)];
    c.tabs[0].chat.id = "s1".into();
    c.tabs[1].chat.id = "s2".into();
    (c, rx)
}

fn ask(c: &mut Client, id: &str, method: &str, session: &str) {
    c.event(Event::Request {
        id: json!(id),
        method: method.into(),
        params: json!({"session_id": session}),
    });
}

fn replies(rx: &mut Rx) -> Vec<(Value, Result<Value, String>)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Reply { id, result } => Some((id, result)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_request_keeps_its_chat_and_is_answered_once_with_json_text() {
    let (mut c, mut rx) = online();
    ask(&mut c, "a", "preview.read", "s2");
    let taken = c.take_window_requests();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].key.session, "s2");
    assert!(c.take_window_requests().is_empty(), "handed out once");
    let key = taken[0].key.clone();
    assert!(c.answer_window_request(&key, Ok(Some(json!({"text": "hi"})))));
    assert!(!c.answer_window_request(&key, Ok(None)));
    let want = json!({"value": r#"{"text":"hi"}"#});
    assert_eq!(replies(&mut rx), [(json!("a"), Ok(want))]);

    ask(&mut c, "b", "terminal.read", "s1");
    let key = c.take_window_requests().remove(0).key;
    c.answer_window_request(&key, Ok(None));
    assert_eq!(replies(&mut rx)[0].1, Ok(json!({"value": ""})));
}

#[test]
fn a_chat_that_is_not_open_here_and_other_kinds_are_still_refused() {
    let (mut c, mut rx) = online();
    ask(&mut c, "a", "preview.act", "elsewhere");
    ask(&mut c, "b", "device.exec", "s1");
    ask(&mut c, "c", "plugin.request", "s1");
    assert!(c.take_window_requests().is_empty());
    let sent = replies(&mut rx);
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|(_, r)| r.is_err()), "{sent:?}");
}

#[test]
fn a_withdrawn_request_is_neither_run_nor_answered() {
    let (mut c, mut rx) = online();
    ask(&mut c, "a", "preview.act", "s1");
    ask(&mut c, "b", "preview.act", "s1");
    let cancel = |c: &mut Client, id: &str| {
        c.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": "request.cancel", "session_id": "s1", "payload": {"id": id}}),
        });
    };
    cancel(&mut c, "a");
    let taken = c.take_window_requests();
    assert_eq!(taken.len(), 1, "cancelled before it ran");
    let key = taken[0].key.clone();
    assert!(c.window_request_open(&key));
    cancel(&mut c, "b");
    assert!(!c.window_request_open(&key));
    assert!(!c.answer_window_request(&key, Ok(None)));
    assert!(replies(&mut rx).is_empty());
}

#[test]
fn a_request_delivered_again_after_a_reconnect_does_not_act_twice() {
    let (mut c, mut rx) = online();
    ask(&mut c, "a", "preview.act", "s1");
    let key = c.take_window_requests().remove(0).key;
    c.sidebar_epoch = uuid::Uuid::new_v4();
    assert!(!c.answer_window_request(&key, Ok(None)), "old connection");
    ask(&mut c, "a", "preview.act", "s1");
    assert!(c.take_window_requests().is_empty());
    assert_eq!(replies(&mut rx), [(json!("a"), Err(REPEATED.into()))]);
}
