use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Rx = UnboundedReceiver<Command>;

fn account(url: &str, profile: &str) -> Connection {
    Connection {
        url: url.into(),
        token: "synthetic".into(),
        profile: profile.into(),
        ..Connection::default()
    }
}

fn online() -> (Client, Rx) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(account("https://home.invalid", "default"));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert_eq!(c.phase, Phase::Online);
    (c, rx)
}

fn sent(rx: &mut Rx) -> Vec<Command> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

fn forks(commands: Vec<Command>) -> Vec<(u64, Rx)> {
    let fork = |c| match c {
        Command::Fork { slot, commands } => Some((slot, commands)),
        _ => None,
    };
    commands.into_iter().filter_map(fork).collect()
}

fn calls(rx: &mut Rx) -> Vec<(String, Value)> {
    let call = |c| match c {
        Command::Rpc { method, params, .. } => Some((method, params)),
        _ => None,
    };
    sent(rx).into_iter().filter_map(call).collect()
}

fn answer(c: &mut Client, slot: u64) {
    for event in [Event::Connecting(String::new()), Event::Connected] {
        let event = Box::new(event);
        c.event(Event::Agent { slot, event });
    }
}

#[test]
fn one_chat_id_on_two_machines_opens_twice_each_on_its_own_socket() {
    let (mut c, mut root) = online();
    sent(&mut root);
    let (east, west) = (
        remote_owner::encode("slots-east", "default"),
        remote_owner::encode("slots-west", "default"),
    );
    assert!(c.open_remote_session(&east, account("https://east.invalid", ""), "same"));
    assert!(c.open_remote_session(&west, account("https://west.invalid", ""), "same"));
    let mut lines = forks(sent(&mut root));
    assert_eq!(lines.len(), 2, "one socket per machine");
    for (at, url) in [(0, "https://east.invalid"), (1, "https://west.invalid")] {
        let dial = sent(&mut lines[at].1).into_iter().find_map(|c| match c {
            Command::Connect(c) => Some((c.url, c.profile)),
            _ => None,
        });
        assert_eq!(dial, Some((url.to_owned(), "default".to_owned())));
        let slot = lines[at].0;
        answer(&mut c, slot);
        let sent = calls(&mut lines[at].1);
        let resume = sent.iter().find(|(m, _)| m == "session.resume");
        let (_, params) = resume.expect("the chat is resumed there");
        assert_eq!(params["session_id"], "same");
        assert_eq!(params["profile"], "default");
        let mut asked: Vec<_> = sent.iter().map(|(m, _)| m.as_str()).collect();
        asked.sort_unstable();
        let needed = [
            "config.get",
            "config.get",
            "model.options",
            "session.resume",
        ];
        assert_eq!(asked, needed, "nothing the chat does not show");
        assert!(!format!("{sent:?}").contains("fleet"));
    }
    assert!(calls(&mut root).iter().all(|(m, _)| m != "session.resume"));

    // Opening one again shows it, without another socket or resume.
    let tabs = c.tabs.len();
    assert!(c.open_remote_session(&east, account("https://east.invalid", ""), "same"));
    assert_eq!((c.tabs.len(), c.profile()), (tabs, east.as_str()));
    assert!(forks(sent(&mut root)).is_empty());
}

#[test]
fn this_machine_stays_itself_while_another_machines_chat_is_in_front() {
    let (mut c, mut root) = online();
    let key = remote_owner::encode("slots-home", "work");
    assert!(c.open_remote_session(&key, account("https://far.invalid", ""), "s"));
    let mut lines = forks(sent(&mut root));
    assert_eq!(c.profile(), key);
    assert_eq!(c.home_profile(), "default");
    assert_eq!(c.gateway_url(), Some("https://home.invalid"));
    assert_eq!(c.home_phase(), Phase::Online);
    assert_eq!(
        c.home_rest_account().map(|a| a.url).as_deref(),
        Some("https://home.invalid")
    );
    assert_eq!(c.with_home_slot(|h| h.profile().to_owned()), "default");
    assert_eq!(c.profile(), key, "back in front");

    // What it says about its agent is known by this app's name for it.
    answer(&mut c, lines[0].0);
    let mut event = Event::Result {
        id: 1,
        result: Ok(serde_json::json!({
            "profile": "work", "messages": [{ "profile": "work" }], "x": { "profile": "other" },
        })),
    };
    c.own_remote_event(&mut event);
    let Event::Result { result: Ok(v), .. } = event else {
        panic!("result");
    };
    assert_eq!(v["profile"], key);
    assert_eq!(
        v["messages"][0]["profile"], "work",
        "chat text is untouched"
    );
    assert_eq!(v["x"]["profile"], "other");

    // Closing its last chat hangs up once the startup RPCs have been answered.
    let slot = lines[0].0;
    for cmd in sent(&mut lines[0].1) {
        if let Command::Rpc { id, .. } = cmd {
            let event = Box::new(Event::Result {
                id,
                result: Ok(serde_json::json!({})),
            });
            c.event(Event::Agent { slot, event });
        }
    }
    sent(&mut lines[0].1);
    let at = c.selected;
    c.close_confirmed(at);
    let bye = sent(&mut lines[0].1);
    assert!(bye.iter().any(|c| matches!(c, Command::Disconnect)));
    assert_eq!(c.profile(), "default");
}

#[test]
fn a_call_to_a_machine_without_an_open_chat_waits_for_its_dial_then_hangs_up() {
    let (mut c, mut root) = online();
    let key = remote_owner::encode("slots-call", "work");
    let refused = c.owned_rpc(&key, "projects.list", serde_json::json!({}));
    assert!(refused.recv_blocking().is_err(), "unknown machine");
    remote_owner::register(&key, &account("https://far.invalid", ""));
    let reply = c.owned_rpc(&key, "projects.list", serde_json::json!({}));
    assert_eq!(c.profile(), "default", "nothing moves in front");
    let mut lines = forks(sent(&mut root));
    let (slot, line) = &mut lines[0];
    assert!(calls(line).is_empty(), "not before the machine answers");
    answer(&mut c, *slot);
    let asked = calls(line);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].0, "projects.list");
    assert_eq!(asked[0].1["profile"], "work");
    // Another caller that is done does not cut this one off.
    c.release_idle_remotes();
    assert!(!sent(line).iter().any(|c| matches!(c, Command::Disconnect)));
    assert!(reply.is_empty());
    let id = c.parked[&*slot].pending.keys().copied().next().unwrap();
    let result = Ok(serde_json::json!({ "ok": true }));
    let event = Box::new(Event::Result { id, result });
    c.event(Event::Agent { slot: *slot, event });
    assert!(reply.try_recv().unwrap().is_ok());
    c.release_idle_remotes();
    assert!(sent(line).iter().any(|c| matches!(c, Command::Disconnect)));
}

#[test]
fn another_machines_news_changes_nothing_here() {
    let (mut c, mut root) = online();
    let key = remote_owner::encode("slots-news", "default");
    assert!(c.open_remote_session(&key, account("https://far.invalid", ""), "s"));
    let (slot, mut line) = forks(sent(&mut root)).remove(0);
    answer(&mut c, slot);
    for kind in [
        "sessions.changed",
        "projects.changed",
        "groups.changed",
        "cron.changed",
    ] {
        let params = serde_json::json!({ "type": kind, "payload": { "room_ids": ["r"] } });
        let method = "event".to_owned();
        let event = Box::new(Event::Notification { method, params });
        c.event(Event::Agent { slot, event });
    }
    assert!(c.group_changes_after(&mut 0).is_empty());
    assert!(!(c.mail.dirty || c.mail.projects_dirty || c.mail.jobs_dirty));
    // Its list is this machine's, whoever is in front.
    c.list(false);
    assert_eq!(c.profile(), key);
    assert!(calls(&mut line).iter().all(|(m, _)| m != "session.list"));
}

#[test]
fn a_plain_open_replaces_an_idle_tab_but_never_one_with_a_draft() {
    let (mut c, mut root) = online();
    let key = remote_owner::encode("slots-place", "default");
    assert!(!c.open_remote_in_place(&key, "s"), "unknown machine");
    remote_owner::register(&key, &account("https://far.invalid", ""));
    assert_eq!(c.tabs.len(), 1);
    assert!(c.open_remote_in_place(&key, "s"));
    assert_eq!((c.tabs.len(), c.profile()), (1, key.as_str()));
    let (slot, _line) = forks(sent(&mut root)).remove(0);

    // Its machine never answered; the tab still closes, and this machine is back.
    assert_eq!(c.tabs[0].slot, slot);
    c.close_confirmed(0);
    assert_eq!((c.tabs.len(), c.profile()), (1, "default"));
    c.draft = "unsent".into();
    assert!(c.open_remote_in_place(&key, "s"));
    assert_eq!(c.tabs.len(), 2);
}
