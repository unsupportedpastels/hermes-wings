use super::super::tests::{Rx, open_chats};
use super::*;
use crate::agent_requests::{run as answer_requests, take};
use crate::globals::ProtocolClientGlobal as Pcg;
use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use wings_protocol::api::{Command, Event};
use wings_webview::RecordingWebView;

const PAGE: &str = "https://a.example/";

/// Opens a page in the pane and returns the page behind it.
fn open_page(win: WindowHandle<Ws>, cx: &mut VisualTestContext) -> RecordingWebView {
    win.update(cx, |ws, _, cx| {
        let mut page = None;
        let opened = ws
            .browser_pane
            .host
            .open_with(PAGE, |config, options, host| {
                let view = RecordingWebView::with_options(config, options, host);
                page = Some(view.clone());
                Ok((Box::new(view), None))
            });
        assert!(opened.is_ok());
        ws.browser_pane.mode = RightPaneMode::Browser;
        sync_scope(ws, cx);
        page.unwrap()
    })
    .unwrap()
}

fn next_id() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// One request end to end: the frame, the window's work and every reply it sent.
fn ask(
    win: WindowHandle<Ws>,
    cx: &mut VisualTestContext,
    rx: &mut Rx,
    method: &str,
    session: &str,
    mut params: Value,
) -> Value {
    params["session_id"] = json!(session);
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Request {
                id: json!(next_id()),
                method: method.into(),
                params,
            });
        });
    });
    cx.cx.update(|cx| {
        let waiting = take(cx);
        answer_requests(waiting, &[win], cx);
    });
    cx.run_until_parked();
    cx.background_executor.advance_clock(SETTLE);
    cx.run_until_parked();
    let mut replies = std::iter::from_fn(|| rx.try_recv().ok()).filter_map(|cmd| match cmd {
        Command::Reply { result, .. } => Some(result.expect("an answer")),
        _ => None,
    });
    let answer = replies.next().expect("one answer");
    assert!(replies.next().is_none(), "answered once");
    let text = answer["value"].as_str().unwrap().to_owned();
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

fn scripts(page: &RecordingWebView) -> usize {
    let calls = page.calls();
    calls
        .iter()
        .filter(|c| c.starts_with("evaluate_script"))
        .count()
}

#[gpui::test]
fn the_open_page_is_read_in_windows_and_only_for_its_own_chat(cx: &mut TestAppContext) {
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    let nothing = ask(win, cx, &mut rx, "preview.read", "s1", json!({}));
    assert!(nothing.is_null(), "no page is open");

    let page = open_page(win, cx);
    let text = json!({"title": "Shop", "url": PAGE, "text": "0123456789"}).to_string();
    page.push_script_result(Ok(text));
    let part = json!({"start": 2, "count": 3});
    let got = ask(win, cx, &mut rx, "preview.read", "s1", part);
    assert_eq!(got["text"], "234");
    assert_eq!(
        (&got["title"], &got["end"], &got["total_chars"]),
        (&json!("Shop"), &json!(5), &json!(10))
    );
    let other = ask(win, cx, &mut rx, "preview.read", "s2", json!({}));
    assert!(other.is_null());
    assert_eq!(scripts(&page), 1, "the other chat never reached the page");
}

#[gpui::test]
fn an_action_works_the_page_then_reports_what_is_on_it(cx: &mut TestAppContext) {
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    let click = json!({"action": "click", "ref": "e1"});
    let none = ask(win, cx, &mut rx, "preview.act", "s1", click.clone());
    assert_eq!(none["error"], NOTHING_OPEN);

    let page = open_page(win, cx);
    page.push_script_result(Ok(
        json!({"success": true, "acted": "clicked Buy"}).to_string()
    ));
    let after = json!({"success": true, "elements": ["e2 button Pay"], "title": "Pay"});
    page.push_script_result(Ok(after.to_string()));
    let got = ask(win, cx, &mut rx, "preview.act", "s1", click.clone());
    assert_eq!(got["acted"], "clicked Buy");
    assert_eq!(got["elements"], after["elements"]);

    let got = ask(win, cx, &mut rx, "preview.act", "s2", click);
    assert_eq!(got["success"], false, "a background chat");
    let vault = json!({"action": "vault", "vault": {"operation": "open"}});
    let got = ask(win, cx, &mut rx, "preview.act", "s1", vault);
    assert_eq!(got["error"], NO_VAULT);
    assert_eq!(scripts(&page), 2);
}

fn show_tab(win: WindowHandle<Ws>, cx: &mut VisualTestContext, view: u64, session: &str) {
    win.update(cx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let pos =
                g.0.tabs
                    .iter()
                    .position(|t| t.view_id == view)
                    .expect("tab view_id exists");
            g.0.selected = pos;
        });
        ws.live_draft = None;
        ws.live.last_timeline_rev = Some((view, 0, 0));
        ws.workspace.active_session_id = Some(session.to_owned());
        assert!(
            shows_session(ws, session, "default", cx),
            "expected {session} (view {view}) to be on screen"
        );
    })
    .unwrap();
}

#[gpui::test]
fn pinned_page_belongs_to_its_chat_and_other_chat_cannot_act_read_or_close(
    cx: &mut TestAppContext,
) {
    use super::super::{apply, take as take_events};
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    show_tab(win, cx, 1, "s1");

    let page = open_page(win, cx);
    win.update(cx, |ws, _, _| ws.browser_pane.pinned = true)
        .unwrap();

    // Switch to chat B ("s2") on the same profile/connection.
    show_tab(win, cx, 2, "s2");
    win.update(cx, |ws, _, cx| sync_scope(ws, cx)).unwrap();
    assert!(
        win.read_with(cx, |ws, _| ws.browser_pane.is_host_open())
            .unwrap(),
        "pinned page stays visible when switching within the same profile"
    );

    // Chat B must not click/act, navigate, or read chat A's pinned page.
    let click = ask(
        win,
        cx,
        &mut rx,
        "preview.act",
        "s2",
        json!({"action": "click", "ref": "e1"}),
    );
    assert_eq!(click["success"], false, "chat B must not click A's pin");
    assert_eq!(click["error"], OTHER_CHAT_PIN);
    assert_eq!(scripts(&page), 0);

    let back = ask(
        win,
        cx,
        &mut rx,
        "preview.act",
        "s2",
        json!({"action": "back"}),
    );
    assert_eq!(back["success"], false, "chat B must not navigate A's pin");
    assert_eq!(back["error"], OTHER_CHAT_PIN);

    let read = ask(win, cx, &mut rx, "preview.read", "s2", json!({}));
    assert!(read.is_null(), "chat B must not read A's pin");
    assert_eq!(scripts(&page), 0);

    // Chat B must not close (even by naming A's exact URL) or overwrite chat A's pinned page.
    win.update(cx, |ws, window, cx| {
        for ev in [
            json!({"type": "preview.close", "session_id": "s2", "profile": "default", "payload": {}}),
            json!({"type": "preview.close", "session_id": "s2", "profile": "default", "payload": {"url": PAGE}}),
            json!({"type": "preview.open", "session_id": "s2", "profile": "default", "payload": {"url": "https://b.example/"}}),
        ] {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Notification {
                    method: "event".into(),
                    params: ev,
                });
            });
            let events = take_events(cx);
            apply(ws, &events, window, cx);
        }
        assert!(ws.browser_pane.is_host_open(), "chat B must not close A's pin");
        assert_eq!(ws.browser_pane.active_url(), PAGE, "chat B must not overwrite A's pin");
    })
    .unwrap();

    // Switching back to chat A restores A's ability to act on its own pinned page.
    show_tab(win, cx, 1, "s1");
    win.update(cx, |ws, _, cx| sync_scope(ws, cx)).unwrap();
    page.push_script_result(Ok(json!({"success": true, "elements": []}).to_string()));
    let got = ask(
        win,
        cx,
        &mut rx,
        "preview.act",
        "s1",
        json!({"action": "elements"}),
    );
    assert_eq!(got["success"], true);
    assert_eq!(scripts(&page), 1);

    // Unpinning while viewing chat B closes A's page instead of handing it to B.
    show_tab(win, cx, 2, "s2");
    win.update(cx, |ws, _, cx| {
        sync_scope(ws, cx);
        ws.browser_pane.pinned = false;
        sync_scope(ws, cx);
        assert!(
            !ws.browser_pane.is_host_open(),
            "unpinning while viewing B closes A's page"
        );
    })
    .unwrap();
}
