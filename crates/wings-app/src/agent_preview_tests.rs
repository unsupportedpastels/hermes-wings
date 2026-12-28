use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Phase, Tab};

pub(crate) type Rx = UnboundedReceiver<Command>;

const PAGE: &str = "https://a.example/";

pub(crate) fn open_chats(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext, Rx) {
    install_test_guards();
    let (tx, rx) = unbounded_channel();
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://gateway.invalid".into(),
            profile: "default".into(),
            ..Default::default()
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Connected);
        assert_eq!(client.phase, Phase::Online);
        client.tabs = [("s1", 1), ("s2", 2)]
            .into_iter()
            .map(|(sid, view)| {
                let mut tab = Tab::new(view);
                (tab.chat.id, tab.chat.stored) = (sid.into(), sid.into());
                tab
            })
            .collect();
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        Ws::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

/// Sends one gateway event through the client and applies the queue, as the pump does.
/// Returns the page the pane shows.
fn send(
    win: WindowHandle<Ws>,
    cx: &mut VisualTestContext,
    kind: &str,
    session: &str,
    payload: Value,
) -> Option<String> {
    win.update(cx, |ws, window, cx| {
        let params = json!({"type": kind, "session_id": session, "payload": payload});
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Notification {
                method: "event".into(),
                params,
            });
        });
        let events = take(cx);
        apply(ws, &events, window, cx);
        assert!(take(cx).is_empty(), "nothing waits for a later screen");
        ws.browser_pane
            .is_active()
            .then(|| ws.browser_pane.active_url())
    })
    .unwrap()
}

#[gpui::test]
fn only_the_chat_on_screen_may_open_or_close_the_pane(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open_chats(cx);
    let cx = &mut cx;
    let page = json!({"url": PAGE});
    assert_eq!(send(win, cx, "preview.open", "s2", page.clone()), None);
    let shown = send(win, cx, "preview.open", "s1", page.clone());
    assert_eq!(shown.as_deref(), Some(PAGE));

    let still = send(win, cx, "preview.close", "s2", page.clone());
    assert_eq!(still.as_deref(), Some(PAGE), "a background chat");
    let other = json!({"url": "https://b.example/"});
    let still = send(win, cx, "preview.close", "s1", other);
    assert_eq!(still.as_deref(), Some(PAGE), "another page");
    assert_eq!(send(win, cx, "preview.close", "s1", page), None);

    send(win, cx, "preview.open", "s1", json!({"url": PAGE}));
    win.update(cx, |ws, _, _| ws.browser_pane.pinned = true)
        .unwrap();
    let still = send(win, cx, "preview.close", "s1", json!({}));
    assert_eq!(still.as_deref(), Some(PAGE), "a pin it did not name");
    win.update(cx, |ws, _, _| ws.browser_pane.pinned = false)
        .unwrap();
    assert_eq!(send(win, cx, "preview.close", "s1", json!({})), None);
}

#[gpui::test]
fn an_unsafe_address_or_a_replayed_event_opens_nothing(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open_chats(cx);
    let cx = &mut cx;
    for url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://u:p@a.example/",
        "  ",
    ] {
        let shown = send(win, cx, "preview.open", "s1", json!({"url": url}));
        assert_eq!(shown, None, "{url}");
    }
    let shown = send(win, cx, "preview.open", "s1", json!({"url": PAGE}));
    assert_eq!(
        shown.as_deref(),
        Some(PAGE),
        "the same path opens a safe one"
    );
    send(win, cx, "preview.close", "s1", json!({}));
    win.update(cx, |ws, window, cx| {
        let replayed = json!({"type": "preview.open", "session_id": "s1", "profile": "default",
            "replayed": true, "payload": {"url": PAGE}});
        apply(ws, &[replayed], window, cx);
        assert!(!ws.browser_pane.is_active());
    })
    .unwrap();
}

#[gpui::test]
fn pane_reveal_opens_the_session_list_for_the_chat_on_screen(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open_chats(cx);
    let cx = &mut cx;
    win.update(cx, |ws, _, _| ws.shell.sidebar_open = false)
        .unwrap();
    let is_open =
        |cx: &mut VisualTestContext| win.read_with(cx, |ws, _| ws.shell.sidebar_open).unwrap();
    send(win, cx, "pane.reveal", "s2", json!({"pane": "sessions"}));
    assert!(!is_open(cx));
    for _ in 0..2 {
        send(win, cx, "pane.reveal", "s1", json!({"pane": "sessions"}));
        assert!(is_open(cx), "a reveal never hides it");
    }
}

#[gpui::test]
fn pane_reveal_shows_the_tools_and_leaves_the_keyboard_alone(cx: &mut TestAppContext) {
    let (win, mut cx, _rx) = open_chats(cx);
    let cx = &mut cx;
    let front = |cx: &mut VisualTestContext| {
        win.read_with(cx, |ws, _| ws.browser_pane.tools.front())
            .unwrap()
    };
    win.update(cx, |ws, window, cx| ws.focus_composer(window, cx))
        .unwrap();
    send(win, cx, "pane.reveal", "s2", json!({"pane": "files"}));
    assert_eq!(front(cx), None, "a background chat");
    for (pane, tool) in [
        ("files", Tool::Files),
        ("review", Tool::Review),
        ("terminal", Tool::Terminal),
    ] {
        send(win, cx, "pane.reveal", "s1", json!({"pane": pane}));
        assert_eq!(front(cx), Some(tool));
        let typing = win.update(cx, |ws, window, cx| {
            gpui::Focusable::focus_handle(ws.composer_input.read(cx), cx).is_focused(window)
        });
        assert!(typing.unwrap(), "{pane}");
    }
    let shown = send(win, cx, "preview.open", "s1", json!({"url": PAGE}));
    assert_eq!(shown.as_deref(), Some(PAGE));
    assert_eq!(front(cx), None, "the page is in front");
}
