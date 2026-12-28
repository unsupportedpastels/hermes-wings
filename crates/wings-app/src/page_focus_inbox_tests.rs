//! A result opened from the Inbox page takes the keyboard along to its chat; one that cannot be
//! opened leaves the page usable by keyboard.
use super::*;

impl Rig {
    /// The Inbox in front, for a gateway with the agents `default` and `ops`.
    fn inbox(cx: &mut TestAppContext) -> Self {
        let mut rig = Self::open(cx);
        // Signed in, and with an empty chat, so that the result opens in its place.
        let (tx, rx) = unbounded_channel();
        let mut client = wings_protocol::core::Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:9".into(),
            token: "synthetic".into(),
            profile: "default".into(),
            ..Default::default()
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        client.refresh_agents();
        rig.fr.rx = rx;
        rig.fr.with(|ws, w, cx| {
            cx.set_global(Pcg(client));
            ws.composer_input.update(cx, |input, cx| input.clear(cx));
            ws.sync_from_client(w, cx);
        });
        let row = |name: &str| json!({"name": name, "is_default": name == "default", "last_session": null, "canonical_session": null, "worker_session": null});
        let list = json!({"profiles": [row("default"), row("ops")]});
        let (id, _) = take(&mut rig.fr.rx, "profiles.list");
        rig.event(Event::Result {
            id,
            result: Ok(list),
        });
        rig.show_inbox();
        rig
    }
    fn show_inbox(&mut self) {
        self.fr.with(|ws, _, _| ws.shell.show_inbox = true);
        click(self, "portal-nav-item-inbox");
        assert!(self.page_has_keyboard(), "{}", self.fr.focus_name());
        self.fr.drain();
    }
    fn event(&mut self, event: Event) {
        self.fr.with(|ws, w, cx| {
            cx.global_mut::<Pcg>().0.event(event);
            ws.sync_from_client(w, cx);
            cx.notify();
        });
    }
    fn open_result(&mut self, agent: &str) {
        let ask = json!({"v": 1, "kind": "evt", "type": "guest.navigateToChatSession",
            "payload": {"sessionId": "run", "connectionId": "local", "profile": agent}});
        self.message(&ask.to_string());
    }
    fn place(&mut self) -> (Nav, String) {
        (self.nav(), self.fr.focus_name())
    }
    /// Types a letter and returns the message box of the chat in front.
    fn typed(&mut self) -> (String, String) {
        self.fr.key("X");
        self.fr.with(|ws, _, cx| {
            let chat = cx.global::<Pcg>().0.chat.stored.clone();
            (chat, ws.composer_input.read(cx).text().to_owned())
        })
    }
}

fn take(rx: &mut UnboundedReceiver<Command>, want: &str) -> (u64, serde_json::Value) {
    let mut seen = Vec::new();
    while let Ok(c) = rx.try_recv() {
        match c {
            Command::Rpc { id, method, params } if method == want => return (id, params),
            Command::Rpc { method, .. } => seen.push(method),
            _ => seen.push("other".into()),
        }
    }
    panic!("no {want} in {seen:?}")
}

fn opened() -> serde_json::Value {
    json!({"session_id": "live", "stored_session_id": "run", "messages": []})
}

#[gpui::test]
fn a_result_opened_from_the_inbox_has_the_keyboard_in_its_message_box(cx: &mut TestAppContext) {
    let mut rig = Rig::inbox(cx);
    rig.open_result("default");
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));
    let (id, _) = take(&mut rig.fr.rx, "session.resume");
    rig.event(Event::Result {
        id,
        result: Ok(opened()),
    });
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));
    let (chat, text) = rig.typed();
    assert_eq!((chat.as_str(), text.matches('X').count()), ("run", 1));
}

#[gpui::test]
fn a_result_of_an_agent_not_yet_connected_gets_the_keyboard_too(cx: &mut TestAppContext) {
    let mut rig = Rig::inbox(cx);
    rig.open_result("ops");
    assert_eq!(rig.nav(), Nav::Chats);
    let forks = std::iter::from_fn(|| rig.fr.rx.try_recv().ok()).find_map(|c| match c {
        Command::Fork { slot, commands } => Some((slot, commands)),
        _ => None,
    });
    let (slot, mut ops) = forks.expect("a socket for ops");
    let on_ops = |event| Event::Agent {
        slot,
        event: Box::new(event),
    };
    rig.event(on_ops(Event::Connecting(String::new())));
    rig.event(on_ops(Event::Connected));
    let (id, _) = take(&mut ops, "session.resume");
    rig.event(on_ops(Event::Result {
        id,
        result: Ok(opened()),
    }));
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));
    let (chat, text) = rig.typed();
    assert_eq!((chat.as_str(), text.matches('X').count()), ("run", 1));
}

#[gpui::test]
fn a_result_that_cannot_open_leaves_the_inbox_to_the_keyboard(cx: &mut TestAppContext) {
    let mut rig = Rig::inbox(cx);
    // Not even tried: the agent is gone. The page stays, with a message over it.
    rig.open_result("removed");
    assert_eq!(rig.nav(), Nav::Inbox);
    assert!(rig.page_has_keyboard(), "{}", rig.fr.focus_name());
    rig.escape(3);
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));

    // Fails later: the chat is in front by then. The Inbox has the keyboard when it is back.
    rig.show_inbox();
    rig.open_result("default");
    let (id, _) = take(&mut rig.fr.rx, "session.resume");
    rig.event(Event::Result {
        id,
        result: Err("storage_unavailable".into()),
    });
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));
    rig.show_inbox();
    rig.escape(3);
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));
}

#[gpui::test]
fn escape_in_the_inbox_while_a_result_is_still_opening_only_leaves_the_page(
    cx: &mut TestAppContext,
) {
    let mut rig = Rig::inbox(cx);
    rig.open_result("default");
    let (id, _) = take(&mut rig.fr.rx, "session.resume");
    // Back to the Inbox before the chat is there, and away again.
    rig.show_inbox();
    rig.escape(3);
    assert_eq!(rig.place(), (Nav::Chats, "composer".into()));
    rig.event(Event::Result {
        id,
        result: Ok(opened()),
    });
    // The chat still opened, once, and the page is told so while it is hidden.
    let (chat, text) = rig.typed();
    assert_eq!((chat.as_str(), text.matches('X').count()), ("run", 1));
    let waits = rig
        .fr
        .with(|ws, _, _| ws.secondary.push_state.waits_for_chats());
    assert!(!waits, "the page never heard how it went");
}
