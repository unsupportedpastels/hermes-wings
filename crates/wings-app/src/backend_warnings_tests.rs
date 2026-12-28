use std::io::{Read, Write};
use std::net::TcpListener;

use gpui::{TestAppContext, WindowHandle};
use wings_protocol::api::Connection;

use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

#[test]
fn problems_in_the_settings_are_listed_with_their_fixes() {
    let one = json!({ "issues": [
        { "severity": "warning", "message": "bad timezone", "hint": "use Europe/Berlin" },
        { "severity": "error", "message": "provider without URL", "hint": "" },
    ]});
    let toast = config_warning(&one).unwrap();
    assert_eq!(toast.tone, Tone::Danger);
    assert!(toast.message.unwrap().contains("2 problems"));
    let detail = "• bad timezone\n• provider without URL\n→ use Europe/Berlin";
    assert_eq!(toast.detail.unwrap().text, detail);
    assert!(config_warning(&json!({ "issues": [] })).is_none());
    assert!(config_warning(&Value::Null).is_none(), "an older gateway");
}

#[test]
fn only_a_broken_terminal_that_is_in_use_is_named() {
    let row = |name: &str, status: &str, active: bool| {
        json!({ "backends": [
            { "name": "docker", "label": "Docker", "status": "unavailable", "active": false },
            { "name": name, "label": "Mine", "status": status, "active": active, "detail": "no daemon" },
        ]})
    };
    let toast = terminal_warning(&row("ssh", "needs_setup", true)).unwrap();
    assert!(toast.message.unwrap().contains("Mine isn't ready"));
    assert_eq!(toast.detail.unwrap().text, "no daemon");
    for fine in [
        row("ssh", "ready", true),
        row("local", "unavailable", true),
        row("ssh", "unavailable", false),
    ] {
        assert!(terminal_warning(&fine).is_none());
    }
}

fn window(cx: &mut TestAppContext) -> WindowHandle<WingsWorkspace> {
    install_test_guards();
    let options = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, options.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(options, w, cx));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| cx.set_global(Pcg(wings_protocol::core::Client::new(tx))));
    win
}

fn ids(win: &WindowHandle<WingsWorkspace>, cx: &TestAppContext) -> Vec<String> {
    let ids = |ws: &WingsWorkspace| ws.shell.toasts.iter().map(|t| t.id.clone()).collect();
    win.read_with(cx, |ws, _| ids(ws)).unwrap()
}

fn tick(win: &WindowHandle<WingsWorkspace>, cx: &mut TestAppContext) {
    win.update(cx, |ws, _, cx| sync(ws, cx)).unwrap();
}

#[gpui::test]
fn an_agent_is_asked_once_and_what_was_closed_stays_closed(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let answers = [
            json!({ "issues": [{ "severity": "warning", "message": "bad" }] }),
            json!({ "backends": [
                { "name": "ssh", "label": "SSH", "status": "unavailable", "active": true }
            ]}),
        ];
        let mut asked = Vec::new();
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            let n = stream.read(&mut buf).unwrap();
            let head = String::from_utf8_lossy(&buf[..n]);
            asked.push(head.split(['?', ' ']).nth(1).unwrap().to_owned());
            let body = answer.to_string();
            let len = body.len();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n{body}"
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
        listener.set_nonblocking(true).unwrap();
        (asked, listener)
    });
    let win = window(cx);
    let up = win
        .read_with(cx, |ws, _| ws.secondary.upstream().clone())
        .unwrap();
    up.set_connection(Some(Connection {
        url,
        token: "t".into(),
        ..Connection::default()
    }));
    tick(&win, cx);
    tick(&win, cx);
    assert!(ids(&win, cx).is_empty(), "the chats come first");
    cx.executor().advance_clock(DELAY);
    cx.run_until_parked();
    let (asked, listener) = server.join().unwrap();
    assert_eq!(
        asked,
        ["/api/config/issues", "/api/tools/terminal/backends"]
    );
    assert_eq!(ids(&win, cx), [CONFIG, TERMINAL]);

    win.update(cx, |ws, _, cx| {
        crate::toast_life::close(ws, CONFIG, cx);
        // Another agent, and back.
        ws.warnings.shown_for = None;
        for id in [CONFIG, TERMINAL] {
            ws.shell.dismiss_toast(id);
        }
    })
    .unwrap();
    tick(&win, cx);
    cx.executor().advance_clock(DELAY * 2);
    cx.run_until_parked();
    assert_eq!(ids(&win, cx), [TERMINAL]);
    assert!(listener.accept().is_err(), "nothing was asked again");
}

#[gpui::test]
fn a_chat_out_of_sight_that_ran_out_of_credits_says_so_once(cx: &mut TestAppContext) {
    let win = window(cx);
    let block = |provider: &str| BillingBlock {
        provider: provider.into(),
        provider_label: provider.into(),
        is_nous: false,
        message: "Payment required\nmore".into(),
        billing_url: None,
    };
    let set = |cx: &mut TestAppContext, tab: usize, block: Option<BillingBlock>| {
        cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[tab].chat.billing_block = block);
        tick(&win, cx);
        ids(&win, cx)
    };
    cx.update(|cx| {
        let tabs = &mut cx.global_mut::<Pcg>().0.tabs;
        let next = tabs[0].view_id + 1;
        tabs.push(wings_protocol::core::Tab::new(next));
    });
    assert!(
        set(cx, 0, Some(block("acme"))).is_empty(),
        "it is on screen"
    );
    let id = format!("{BILLING}other");
    assert_eq!(set(cx, 1, Some(block("other"))), [id.as_str()]);
    let text = win.read_with(cx, |ws, _| ws.shell.toasts[0].message.clone());
    assert_eq!(text.unwrap().as_deref(), Some("Payment required"));
    win.update(cx, |ws, _, cx| crate::toast_life::close(ws, &id, cx))
        .unwrap();
    assert!(set(cx, 1, Some(block("other"))).is_empty(), "told once");
    assert!(set(cx, 1, None).is_empty());
    assert_eq!(set(cx, 1, Some(block("other"))), [id], "it ran out again");
    assert!(set(cx, 1, None).is_empty(), "paid");
}
