use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

fn client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Online;
    c.connection = Some(Connection {
        url: "http://127.0.0.1:1".into(),
        profile: "default".into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    c.chat = Chat::snapshot(&json!({"session_id":"one", "replay_epoch":"root"}));
    c.new_tab();
    c.chat = Chat::snapshot(&json!({"session_id":"two"}));
    c.new_tab();
    c.chat = Chat::snapshot(&json!({"session_id":"same", "replay_epoch":"root"}));
    (c, rx)
}

const ROOT: [&str; 3] = [
    "session.events.since:one",
    "session.resume:two",
    "session.events.since:same",
];

// Collect the whole burst, not just the first matching call.
fn calls(rx: &mut UnboundedReceiver<Command>, profile: &str) -> Vec<String> {
    let mut result = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        let Command::Rpc { method, params, .. } = cmd else {
            panic!("unexpected transport command")
        };
        match method.as_str() {
            "session.events.since" | "session.resume" => {
                assert_eq!(params["profile"], profile);
                result.push(format!("{method}:{}", field(&params, "session_id")));
            }
            "config.get"
            | "model.options"
            | "session.list"
            | "inbox.list"
            | "provider.auth.status"
            | "profiles.list" => {}
            _ => panic!("unexpected {method}"),
        }
    }
    result
}

#[test]
fn background_slot_keeps_its_order_and_only_the_selected_slot_promotes() {
    let (mut c, mut root) = client();
    c.set_agents_for_test(vec!["default".into(), "lab".into()]);
    assert!(c.new_agent_tab("lab"));
    let Command::Fork {
        slot,
        commands: mut lab,
    } = root.try_recv().unwrap()
    else {
        panic!()
    };
    assert!(matches!(lab.try_recv(), Ok(Command::Connect(_))));
    let agent = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    c.event(agent(Event::Connecting(String::new())));
    c.chat = Chat::snapshot(&json!({"session_id":"lab-first", "replay_epoch":"other"}));
    c.push_draft();
    c.chat = Chat::snapshot(
        &json!({"session_id":"same", "stored_session_id":"stored-lab", "replay_epoch":"other"}),
    );
    let selected = c.view_id;
    c.event(Event::Disconnected("Gateway stopped responding".into()));
    assert!(c.retry_due(c.retry_timer().unwrap().0));
    assert!(matches!(root.try_recv(), Ok(Command::Connect(_))));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert_eq!(calls(&mut root, "default"), ROOT);
    assert!(lab.try_recv().is_err());
    c.event(agent(Event::Connected));
    assert_eq!(
        calls(&mut lab, "lab"),
        [
            "session.events.since:same",
            "session.events.since:lab-first"
        ]
    );
    assert_eq!((c.view_id, c.agent_slot()), (selected, slot));
    let id = c.binding;
    c.select(3);
    assert!(lab.try_recv().is_err());
    c.event(agent(Event::Result {
        id,
        result: Err("replay unavailable".into()),
    }));
    assert_eq!(calls(&mut lab, "lab"), ["session.resume:stored-lab"]);
    assert!(root.try_recv().is_err());
    assert_eq!(c.chat.id, "lab-first");
}

#[test]
fn only_a_restorable_selection_leads_even_with_a_background_route() {
    let [one, two, same] = ROOT;
    for (selected, expected) in [
        (2, [same, one, two]),
        (3, ROOT),          // sleeping
        (4, ROOT),          // refused
        (5, ROOT),          // draft
        (usize::MAX, ROOT), // no selection
    ] {
        let (mut c, mut rx) = client();
        c.restore_tabs(&[saved_tabs::SavedTab {
            agent: "default".into(),
            chat: "asleep".into(),
            ..Default::default()
        }]);
        c.new_tab();
        c.chat = Chat::snapshot(&json!({"session_id":"refused", "replay_epoch":"root"}));
        c.retry = true;
        c.new_tab();
        c.selected = selected;
        c.routing = Some(1);
        c.phase = Phase::Connecting;
        c.reduce(Event::Connected);
        assert_eq!(calls(&mut rx, "default"), expected);
        assert_eq!((c.selected, c.routing), (selected, Some(1)));
        assert!(c.tabs[3].is_asleep() && c.tabs[4].retry);
    }
}

#[test]
fn unshelve_prioritizes_the_saved_selection_even_without_a_cursor() {
    let (mut c, mut rx) = client();
    c.select(1);
    assert!(rx.try_recv().is_err());
    let saved = c.shelve();
    assert!(matches!(rx.try_recv(), Ok(Command::Disconnect)));
    c.phase = Phase::Online;
    c.unshelve(saved);
    let [one, two, same] = ROOT;
    assert_eq!(calls(&mut rx, "default"), [two, one, same]);
    assert_eq!(c.selected, 1);
}
