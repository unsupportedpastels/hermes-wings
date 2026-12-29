//! Applying a connection while a chat is open.

use gpui::{BorrowAppContext, VisualTestContext};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn conn(url: &str, profile: &str) -> Connection {
    Connection {
        url: url.into(),
        token: "tok-syn".into(),
        profile: profile.into(),
        oauth: false,
    }
}

#[gpui::test]
fn applying_the_connection_in_use_keeps_the_open_chat(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(conn("https://homelab.example.test", "default"));
    let _ = rx.try_recv();
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    client.tabs[0].chat.stored = "sess-1".into();
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.push("user", "hello".into());
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        let opts = RuntimeOptions::default();
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.composer_input
            .update(cx, |i, cx| i.set_text("a draft", cx));
        ws.workspace.composer.text = "a draft".into();
        while rx.try_recv().is_ok() {}
        let mut again = conn("https://homelab.example.test/", "default");
        again.token = "tok-new".into();
        ws.connect_connection(again, w, cx);
        assert!(matches!(rx.try_recv(), Ok(Command::Connect(c)) if c.token == "tok-new"));
        assert_eq!(ws.workspace.transcript.messages.len(), 1);
        assert_eq!(ws.workspace.composer.text, "a draft");
        assert_eq!(ws.workspace.composer.connection_notice, None);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
        });
        let resumed: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                Command::Rpc { id, method, params } if method == "session.resume" => {
                    Some((id, params))
                }
                _ => None,
            })
            .collect();
        assert_eq!(resumed.len(), 1, "{resumed:?}");
        assert_eq!(resumed[0].1["session_id"], "sess-1");
        ws.sync_from_client(w, cx);
        // A pending binding accepts local input, not a direct prompt.
        assert!(ws.workspace.composer.can_submit());
        let client = &cx.global::<Pcg>().0;
        assert!(client.can_queue_while_opening(client) && !client.idle());
        assert!(!std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
            matches!(cmd, Command::Rpc { method, .. } if matches!(method.as_str(),
                "prompt.submit" | "session.create" | "session.redirect" | "session.interrupt"))
        }));
        assert_eq!(ws.workspace.composer.connection_notice, None);
        let resume_id = resumed[0].0;
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: resume_id,
                result: Ok(serde_json::json!({
                    "session_id": "sess-1",
                    "stored_session_id": "sess-1",
                    "subscription_id": "sub-1",
                    "replay_epoch": "ep-1",
                    "last_sequence": 1,
                    "revision": 1,
                    "execution_generation": 1,
                    "running": false,
                    "messages": [{"id": "m1", "role": "user", "content": "hi"}],
                })),
            });
        });
        ws.sync_from_client(w, cx);
        assert!(
            ws.workspace.composer.can_submit(),
            "nothing is left waiting"
        );

        // Another gateway does not have that chat: a new one is ready, and nothing waits.
        ws.connect_connection(conn("https://other.example.test", "default"), w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
        assert!(ws.workspace.transcript.messages.is_empty());
        assert!(cx.global::<Pcg>().0.chat.stored.is_empty());
        assert!(!ws.workspace.composer.send_disabled);
    })
    .unwrap();
}
