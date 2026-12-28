use super::super::agent_preview::tests::{Rx, open_chats};
use super::super::fallback_copy;
use super::*;
use crate::workspace_actions::browser_pane::{BrowserPaneError, RightPaneMode};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use wings_protocol::api::{Command, Event};

const PAGE: &str = "http://localhost:5173/";

fn failed_page(win: WindowHandle<Ws>, cx: &mut VisualTestContext) {
    win.update(cx, |ws, _, cx| {
        let pane = &mut ws.browser_pane;
        pane.mode = RightPaneMode::Browser;
        pane.requested_url = Some(PAGE.into());
        pane.error = Some(BrowserPaneError::LoadFailed);
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
}

fn requests(rx: &mut Rx) -> Vec<(u64, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } if method == "preview.restart" => {
                Some((id, params))
            }
            _ => None,
        })
        .collect()
}

fn click(cx: &mut VisualTestContext) {
    let button = cx.debug_bounds("browser-pane-ask-restart").expect("button");
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
}

fn tell(win: WindowHandle<Ws>, cx: &mut VisualTestContext, kind: &str, task: &str, text: &str) {
    win.update(cx, |ws, window, cx| {
        let event = json!({"type": kind, "session_id": "s1",
            "payload": {"task_id": task, "text": text}});
        report(ws, &event, window, cx);
    })
    .unwrap();
}

fn state(win: WindowHandle<Ws>, cx: &mut VisualTestContext) -> Option<(bool, String)> {
    win.read_with(cx, |ws, _| {
        let restart = ws.browser_pane.restart.as_ref()?;
        Some((restart.running, restart.message.clone()))
    })
    .unwrap()
}

#[gpui::test]
fn the_agent_restarts_the_server_and_its_progress_shows(cx: &mut TestAppContext) {
    assert_eq!(
        fallback_copy(BrowserPaneError::LoadFailed).1,
        s::PREVIEW_WEB_FAILED_TO_LOAD
    );
    let (win, mut cx, mut rx) = open_chats(cx);
    let cx = &mut cx;
    failed_page(win, cx);
    click(cx);
    click(cx);
    let sent = requests(&mut rx);
    assert_eq!(sent.len(), 1, "one at a time");
    assert_eq!(sent[0].1["session_id"], "s1");
    assert_eq!(sent[0].1["url"], PAGE);

    let progress = "preview.restart.progress";
    tell(win, cx, progress, "t1", "early");
    let result = Ok(json!({"task_id": "t1"}));
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: sent[0].0,
                result,
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(state(win, cx), Some((true, "early".into())));
    tell(win, cx, progress, "other", "not ours");
    tell(win, cx, progress, "t1", "Running npm");
    assert_eq!(state(win, cx), Some((true, "Running npm".into())));

    tell(
        win,
        cx,
        "preview.restart.complete",
        "t1",
        "Error: no script",
    );
    assert_eq!(state(win, cx), Some((false, "Error: no script".into())));
    let titles = |cx: &mut VisualTestContext| {
        let read = |ws: &Ws, _: &_| ws.shell.toasts.last().map(|t| t.title.clone());
        win.read_with(cx, read).unwrap()
    };
    let failed = Some(s::PREVIEW_WEB_RESTART_FAILED_TITLE);
    assert_eq!(titles(cx).as_deref(), failed);
    tell(win, cx, "preview.restart.complete", "t1", "up");
    assert_eq!(titles(cx).as_deref(), failed, "a second result is ignored");

    // A task that never reports stops counting as running.
    click(cx);
    assert_eq!(requests(&mut rx).len(), 1);
    assert_eq!(state(win, cx), Some((true, String::new())));
    // The gateway never answers this one either, so only the clock can end it.
    cx.background_executor.advance_clock(TIMEOUT);
    cx.run_until_parked();
    assert_eq!(state(win, cx).map(|s| s.0), Some(false));
}
