use super::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

type Wire = UnboundedReceiver<Command>;

fn dialed() -> (Client, Wire) {
    let (tx, rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "https://qa.example.test".into(),
        token: "synthetic-token".into(),
        profile: "default".into(),
        ..Connection::default()
    });
    client.set_agents_for_test(vec!["default".into(), "lab".into()]);
    client.event(Event::Connecting(String::new()));
    (client, rx)
}

fn online() -> (Client, Wire) {
    let (mut client, mut rx) = dialed();
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    (client, rx)
}

fn save(agent: &str, chat: &str) -> SavedTab {
    SavedTab {
        agent: agent.into(),
        chat: chat.into(),
        title: format!("Title {chat}"),
        draft: String::new(),
    }
}

/// The chats asked for, and the number of new agent connections.
fn asked(rx: &mut Wire) -> (Vec<(u64, String)>, usize) {
    let (mut chats, mut forks) = (Vec::new(), 0);
    while let Ok(command) = rx.try_recv() {
        match command {
            Command::Rpc {
                id, method, params, ..
            } if method == "session.resume" => {
                chats.push((id, field(&params, "session_id").to_owned()));
            }
            Command::Fork { .. } => forks += 1,
            _ => {}
        }
    }
    (chats, forks)
}

fn only(chats: &[(u64, String)]) -> Vec<&str> {
    chats.iter().map(|(_, id)| id.as_str()).collect()
}

#[test]
fn restored_tabs_ask_nothing_until_shown() {
    let (mut c, mut rx) = online();
    let saved = [save("default", "a"), save("default", "b"), save("lab", "c")];
    let views = c.restore_tabs(&saved);
    assert!(views.iter().all(Option::is_some));
    assert_eq!(c.tabs.len(), 4);
    assert_eq!(c.tabs[2].chat.title, "Title b");
    assert_eq!(asked(&mut rx), (vec![], 0));

    c.select(1);
    let (chats, forks) = asked(&mut rx);
    assert_eq!((only(&chats), forks), (vec!["a"], 0));
    assert!(!c.tabs[1].is_asleep() && c.tabs[2].is_asleep());
    c.select(1);
    assert_eq!(
        asked(&mut rx),
        (vec![], 0),
        "a shown tab is not asked for twice"
    );

    // Another agent connects only when its tab is shown.
    c.select(3);
    let (chats, forks) = asked(&mut rx);
    assert_eq!((chats.len(), forks), (0, 1));
    assert_eq!(c.profile(), "lab");
}

#[test]
fn a_reconnect_asks_for_the_shown_tab_only() {
    let (mut c, mut rx) = online();
    c.restore_tabs(&[save("default", "a"), save("default", "b")]);
    c.select(1);
    let id = asked(&mut rx).0[0].0;
    let shown =
        json!({"session_id": "a", "stored_session_id": "a", "replay_epoch": "e", "messages": []});
    c.event(Event::Result {
        id,
        result: Ok(shown),
    });
    c.event(Event::Disconnected("drop".into()));
    c.force_reconnect();
    while rx.try_recv().is_ok() {}
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let mut chats = Vec::new();
    while let Ok(command) = rx.try_recv() {
        if let Command::Rpc { params, .. } = command
            && let Some(chat) = params["session_id"].as_str()
        {
            chats.push(chat.to_owned());
        }
    }
    assert!(
        !chats.is_empty() && chats.iter().all(|chat| chat == "a"),
        "{chats:?}"
    );
}

#[test]
fn a_chat_that_is_gone_leaves_quietly() {
    for (error, kept) in [("session not found", 1), ("gateway timed out", 2)] {
        let (mut c, mut rx) = online();
        c.restore_tabs(&[save("default", "gone")]);
        c.select(1);
        let id = asked(&mut rx).0[0].0;
        c.event(Event::Result {
            id,
            result: Err(error.into()),
        });
        assert_eq!(c.tabs.len(), kept, "{error}");
        assert_eq!(c.error.is_empty(), kept == 1, "{error}");
        assert!(c.closed.is_empty());
    }
    // A chat opened by hand still reports that it is missing.
    let (mut c, mut rx) = online();
    c.open_session("typed");
    let id = asked(&mut rx).0[0].0;
    c.event(Event::Result {
        id,
        result: Err("session not found".into()),
    });
    assert!(!c.error.is_empty());
}

#[test]
fn open_chats_and_removed_agents_are_not_restored() {
    let (mut c, _rx) = online();
    c.open_session("a");
    let views = c.restore_tabs(&[save("default", "a"), save("old", "b"), save("lab", "c")]);
    assert_eq!(
        views.iter().map(Option::is_some).collect::<Vec<_>>(),
        [false, false, true]
    );
    // The agent goes away later, while its tab sleeps.
    c.set_agents_for_test(vec!["default".into()]);
    c.drop_sleepers_without_agent();
    assert_eq!(c.tabs.len(), 1);
}

#[test]
fn a_tab_saves_its_chat_or_its_unsent_text() {
    let (mut c, _rx) = online();
    assert_eq!(c.tabs[0].to_saved(), None, "an empty new chat is not kept");
    c.draft = "half a thought".into();
    let key = c.own_draft_key();
    let saved = c.tabs[0].to_saved().expect("unsent text");
    assert_eq!((saved.chat.as_str(), &saved.draft), ("", &key));
    let (mut next, mut rx) = online();
    next.restore_tabs(std::slice::from_ref(&saved));
    assert_eq!(next.tabs[1].to_saved().as_ref(), Some(&saved));
    next.select(1);
    assert_eq!(asked(&mut rx), (vec![], 0));
    assert_eq!(next.draft_key, key);
}

#[test]
fn a_closed_tab_reopens_in_its_place_with_its_draft() {
    let (mut c, _rx) = online();
    c.open_session("a");
    c.open_session("b");
    c.open_session("c");
    c.tabs[1].draft = "kept".into();
    c.close_confirmed(1);
    c.close_confirmed(0);
    assert!(!c.reopen_chat(Some("lab"), "b"));
    assert!(c.reopen_chat(Some("default"), "b"));
    let open: Vec<&str> = c.tabs.iter().map(|t| t.chat.stored.as_str()).collect();
    assert_eq!(open, ["b", "c"]);
    assert_eq!((c.selected, c.draft.as_str()), (0, "kept"));
    assert!(c.reopen_chat(None, "a"));
    assert!(!c.reopen_chat(None, "a"));

    // One that closed asleep comes back too, and only then connects its agent.
    let (mut c, mut rx) = online();
    c.restore_tabs(&[save("lab", "z")]);
    c.close(1);
    assert_eq!(asked(&mut rx).1, 0);
    assert!(c.reopen_chat(None, "z"));
    assert_eq!(asked(&mut rx).1, 1);
}

#[test]
fn words_for_a_chat_that_is_gone_stay_as_a_new_chat() {
    let (mut c, mut rx) = online();
    c.restore_tabs(&[save("default", "gone")]);
    c.select(1);
    c.draft = "half a thought".into();
    let id = asked(&mut rx).0[0].0;
    c.event(Event::Result {
        id,
        result: Err("session not found".into()),
    });
    assert_eq!((c.tabs.len(), c.draft.as_str()), (2, "half a thought"));
    assert!(c.chat.stored.is_empty() && c.error.is_empty());
    let kept = c.tabs[1].to_saved().expect("kept for the next start");
    assert!(kept.chat.is_empty() && kept.draft.starts_with("default:__new__:"));
}

/// A tab nobody looked at knows nothing of its chat, so the question there still shows.
#[test]
fn a_sleeping_tab_does_not_hide_a_question() {
    let (mut c, _rx) = online();
    c.restore_tabs(&[save("default", "a")]);
    let now = std::time::Instant::now();
    let gap = std::time::Duration::ZERO;
    let pace = elsewhere::Pace {
        now,
        gap,
        recheck: gap,
        round: gap,
    };
    let agents = ["default"].into_iter();
    c.elsewhere.take_due(agents, pace, |_| false);
    let row = json!({"id": "a", "session_key": "a", "status": "waiting", "title": "A"});
    c.elsewhere
        .apply("default", &json!({"sessions": [row]}), 100);
    let told = c.waiting_elsewhere();
    assert!(
        told.iter()
            .any(|(_, s)| s.chat == "a" && s.attention.waits())
    );
}

/// The chats of another machine come back only once its connection is known.
#[test]
fn a_chat_of_another_machine_is_not_saved() {
    let (mut c, _rx) = online();
    c.open_session("a");
    assert!(c.tabs[c.selected].to_saved().is_some());
    let at = c.selected;
    c.tabs[at].profile = crate::remote_owner::encode("lab", "default");
    assert_eq!(c.tabs[at].to_saved(), None);
}

#[test]
fn a_chat_on_an_unreachable_machine_can_close() {
    let (mut c, _rx) = online();
    let key = crate::remote_owner::encode("tabs-away", "default");
    let account = Connection {
        url: "https://away.example.test".into(),
        ..Connection::default()
    };
    assert!(c.open_remote_session(&key, account, "far"));
    let (at, view) = (c.selected, c.tabs[c.selected].view_id);
    assert_ne!(c.phase, Phase::Online);
    assert!(c.can_close(view));
    c.close(at);
    assert_eq!(c.index_of(view), None);
}
