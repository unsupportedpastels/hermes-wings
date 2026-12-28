use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

const PASSWORD: &str = "synthetic-pass-9d2";

type Wire = UnboundedReceiver<Command>;

fn online(sessions: &[&str]) -> (Client, Wire) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connection = Some(Connection {
        url: "https://gateway.invalid".into(),
        profile: "default".into(),
        ..Default::default()
    });
    c.phase = Phase::Online;
    c.sidebar_epoch = uuid::Uuid::new_v4();
    c.tabs = sessions
        .iter()
        .zip(1..)
        .map(|(sid, view)| {
            let mut tab = Tab::new(view);
            (tab.chat.id, tab.chat.stored) = ((*sid).into(), (*sid).into());
            tab.chat.busy = true;
            tab
        })
        .collect();
    (c, rx)
}

fn ask(c: &mut Client, id: &str, method: &str, params: Value) {
    c.event(Event::Request {
        id: json!(id),
        method: method.into(),
        params,
    });
}

fn event(c: &mut Client, params: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params,
    });
}

fn replies(rx: &mut Wire) -> Vec<(Value, Result<Value, String>)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Reply { id, result } => Some((id, result)),
            _ => None,
        })
        .collect()
}

fn typed(text: &str) -> SecretText {
    SecretText::from(text.to_owned())
}

fn shown(c: &Client, view: u64) -> Option<String> {
    c.secret_prompt_for(Some(view)).map(|p| p.key.request_id())
}

fn answer(c: &mut Client, view: u64, text: &str) -> SecretAnswer {
    let key = c
        .secret_prompt_for(Some(view))
        .expect("a prompt")
        .key
        .clone();
    c.answer_secret_prompt(&key, &mut typed(text))
}

#[test]
fn every_kind_is_parked_and_answered_with_exactly_value() {
    let sid = |mut p: Value| {
        p["session_id"] = json!("s1");
        p
    };
    let cases = [
        (
            "sudo",
            sid(json!({"command": "apt update"})),
            SecretPromptKind::Sudo {
                command: "apt update".into(),
            },
        ),
        (
            "display.install.sudo",
            json!({"session_id": "", "profile_key": "default"}),
            SecretPromptKind::InstallSudo,
        ),
        (
            "secret",
            sid(json!({"env_var": "API_KEY", "prompt": "Paste it"})),
            SecretPromptKind::Secret {
                env_var: "API_KEY".into(),
                prompt: "Paste it".into(),
            },
        ),
        (
            "vault.unlock_prompt",
            sid(json!({"backend": "bitwarden", "display_name": ""})),
            SecretPromptKind::VaultUnlock {
                name: "bitwarden".into(),
            },
        ),
        (
            "vault.save_login",
            sid(json!({"origin": "https://a.example", "site": ""})),
            SecretPromptKind::VaultSave {
                origin: "https://a.example".into(),
                site: "https://a.example".into(),
            },
        ),
        (
            "vault.code",
            sid(json!({"site": "a.example", "hint": "sms"})),
            SecretPromptKind::VaultCode {
                site: "a.example".into(),
            },
        ),
    ];
    for (method, params, kind) in cases {
        for value in [PASSWORD, ""] {
            let (mut c, mut rx) = online(&["s1"]);
            ask(&mut c, "srq-1", method, params.clone());
            assert!(replies(&mut rx).is_empty(), "{method} was refused");
            let prompt = c.secret_prompt_for(Some(1)).expect(method).clone();
            assert_eq!(prompt.kind, kind);
            assert_eq!(
                c.tabs[0].secret_waiting,
                method != "display.install.sudo",
                "{method}"
            );
            assert_eq!(answer(&mut c, 1, value), SecretAnswer::Sent);
            assert_eq!(
                replies(&mut rx),
                [(json!("srq-1"), Ok(json!({"value": value})))]
            );
            assert!(shown(&c, 1).is_none() && !c.tabs[0].secret_waiting);
            // A second click on the same prompt sends nothing.
            assert_eq!(
                c.answer_secret_prompt(&prompt.key, &mut typed(PASSWORD)),
                SecretAnswer::Closed
            );
            assert!(replies(&mut rx).is_empty());
        }
    }
}

#[test]
fn two_prompts_queue_and_a_background_chat_keeps_its_own() {
    let (mut c, mut rx) = online(&["s1", "s2"]);
    ask(
        &mut c,
        "a",
        "sudo",
        json!({"session_id": "s1", "command": "one"}),
    );
    ask(
        &mut c,
        "b",
        "secret",
        json!({"session_id": "s1", "env_var": "K"}),
    );
    ask(
        &mut c,
        "z",
        "sudo",
        json!({"session_id": "s2", "command": "two"}),
    );
    assert_eq!(shown(&c, 1).as_deref(), Some("a"));
    assert_eq!(shown(&c, 2).as_deref(), Some("z"));
    assert!(c.tabs.iter().all(Tab::needs_input));
    // The chat on screen has changed since this key was drawn: it still answers its own.
    let key = c.secret_prompt_for(Some(2)).unwrap().key.clone();
    c.selected = 0;
    assert_eq!(
        c.answer_secret_prompt(&key, &mut typed("two")),
        SecretAnswer::Sent
    );
    assert_eq!(
        replies(&mut rx),
        [(json!("z"), Ok(json!({"value": "two"})))]
    );
    assert!(!c.tabs[1].needs_input() && c.tabs[0].needs_input());
    assert_eq!(answer(&mut c, 1, "one"), SecretAnswer::Sent);
    assert_eq!(shown(&c, 1).as_deref(), Some("b"));
    assert_eq!(answer(&mut c, 1, ""), SecretAnswer::Sent);
    assert_eq!(
        replies(&mut rx),
        [
            (json!("a"), Ok(json!({"value": "one"}))),
            (json!("b"), Ok(json!({"value": ""}))),
        ]
    );
}

#[test]
fn another_profile_or_an_unopened_chat_is_never_shown() {
    let (mut c, mut rx) = online(&["s1"]);
    let foreign = json!({"session_id": "s1", "profile": "other", "command": "x"});
    ask(&mut c, "a", "sudo", foreign);
    ask(
        &mut c,
        "b",
        "sudo",
        json!({"session_id": "s9", "command": "x"}),
    );
    assert!(shown(&c, 1).is_none());
    let sent = replies(&mut rx);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|(_, r)| r.is_err()));
}

#[test]
fn expiry_turn_end_and_stop_take_the_prompt_down() {
    let sudo = json!({"session_id": "s1", "command": "x"});
    let cancel = |id: &str| {
        json!({"type": "request.cancel", "session_id": "s1",
            "payload": {"id": id, "method": "sudo", "reason": "timeout"}})
    };
    let (mut c, mut rx) = online(&["s1"]);
    ask(&mut c, "a", "sudo", sudo.clone());
    event(&mut c, cancel("older"));
    assert_eq!(
        shown(&c, 1).as_deref(),
        Some("a"),
        "a late cancel is not ours"
    );
    let key = c.secret_prompt_for(Some(1)).unwrap().key.clone();
    event(&mut c, cancel("a"));
    assert!(shown(&c, 1).is_none() && !c.tabs[0].secret_waiting);
    assert_eq!(
        c.answer_secret_prompt(&key, &mut typed(PASSWORD)),
        SecretAnswer::Closed
    );

    ask(&mut c, "b", "sudo", sudo.clone());
    event(
        &mut c,
        json!({"type": "message.complete", "session_id": "s1", "payload": {"text": "done"}}),
    );
    assert!(!c.tabs[0].chat.busy && shown(&c, 1).is_none());
    assert!(replies(&mut rx).is_empty());

    c.tabs[0].chat.busy = true;
    ask(&mut c, "c", "sudo", sudo.clone());
    c.stop();
    assert!(shown(&c, 1).is_none());
    ask(&mut c, "d", "sudo", sudo);
    assert!(shown(&c, 1).is_none());
    assert_eq!(
        replies(&mut rx),
        [(json!("d"), Err(SESSION_INTERRUPTED.to_owned()))]
    );
}

#[test]
fn a_dropped_connection_keeps_the_prompt_until_it_is_delivered_again() {
    let (mut c, mut rx) = online(&["s1"]);
    let sudo = json!({"session_id": "s1", "command": "x"});
    for id in ["a", "b", "c"] {
        ask(&mut c, id, "sudo", sudo.clone());
    }
    c.lost("Gateway closed the connection".into());
    assert_eq!(shown(&c, 1).as_deref(), Some("a"));
    assert_eq!(answer(&mut c, 1, PASSWORD), SecretAnswer::Offline);
    assert_eq!(shown(&c, 1).as_deref(), Some("a"), "kept to answer again");
    // Cancel works offline: the gateway times the request out as a refusal.
    assert_eq!(answer(&mut c, 1, ""), SecretAnswer::Closed);
    assert_eq!(shown(&c, 1).as_deref(), Some("b"));
    // Online again but not delivered on this connection yet.
    (c.phase, c.sidebar_epoch) = (Phase::Online, uuid::Uuid::new_v4());
    assert_eq!(answer(&mut c, 1, PASSWORD), SecretAnswer::Offline);
    assert!(replies(&mut rx).is_empty());
    // "c" ended while the connection was down.
    c.install_snapshot(
        &json!({"session_id": "s1", "stored_session_id": "s1", "running": true,
            "open_requests": [{"id": "b", "method": "sudo", "params": sudo}]}),
        false,
    );
    assert_eq!(c.secret_prompts().count(), 1);
    assert_eq!(answer(&mut c, 1, PASSWORD), SecretAnswer::Sent);
    assert_eq!(
        replies(&mut rx),
        [(json!("b"), Ok(json!({"value": PASSWORD})))]
    );
    // A snapshot read before that answer landed cannot bring it back.
    c.install_snapshot(
        &json!({"session_id": "s1", "stored_session_id": "s1", "running": true,
            "open_requests": [{"id": "b", "method": "sudo", "params": {"command": "x"}}]}),
        false,
    );
    assert!(shown(&c, 1).is_none());
}

#[test]
fn a_closed_chat_drops_its_prompt_and_a_new_account_drops_them_all() {
    let (mut c, _rx) = online(&["s1", "s2"]);
    ask(
        &mut c,
        "a",
        "sudo",
        json!({"session_id": "s1", "command": "x"}),
    );
    ask(
        &mut c,
        "i",
        "display.install.sudo",
        json!({"session_id": ""}),
    );
    assert_eq!(shown(&c, 2).as_deref(), Some("i"), "belongs to no chat");
    c.tabs.remove(0);
    c.sync_secret_prompts();
    assert_eq!(c.secret_prompts().count(), 1);
    c.connection.as_mut().unwrap().url = "https://other.invalid".into();
    c.sync_secret_prompts();
    assert_eq!(c.secret_prompts().count(), 0);
}
