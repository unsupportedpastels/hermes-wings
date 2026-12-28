//! Headless GPUI tests for the 2 s slow-loading label, empty-session failure
//! overlay with retry recovery, and painted-transcript failed-tail notice.

use gpui::{
    BorrowAppContext, Modifiers, TestAppContext, VisualTestContext, WindowHandle, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ConnectionNotice;
use wings_i18n::generated::strings;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::TranscriptAction;

use super::{SESSION_LOADING_DELAY, SESSION_LOADING_SLOW_DELAY};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn open_workspace(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: "http://127.0.0.1:18649".into(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting("dial".into()));
    client.event(Event::Connected);
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.open_window(size(px(1280.0), px(800.0)), |_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn draw(vcx: &mut VisualTestContext) {
    vcx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
    });
    vcx.run_until_parked();
}

fn take_resume(rx: &mut UnboundedReceiver<Command>, sid: &str) -> u64 {
    let mut found = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.resume"
            && params["session_id"].as_str() == Some(sid)
        {
            found = Some(id);
        }
    }
    found.unwrap_or_else(|| panic!("expected session.resume for {sid}"))
}

fn resume_ok(sid: &str, messages: Value) -> Value {
    json!({
        "session_id": format!("rt:{sid}"),
        "stored_session_id": sid,
        "subscription_id": format!("sub-{sid}"),
        "replay_epoch": "ep-1",
        "execution_generation": 1,
        "messages": messages,
    })
}

#[gpui::test]
fn slow_loading_label_reveals_at_2s_and_resets_on_switch(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_workspace(cx);
    draw(&mut vcx);

    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("sess-slow".into()), window, cx);
    })
    .unwrap();
    let _ = take_resume(&mut rx, "sess-slow");
    draw(&mut vcx);

    vcx.background_executor.advance_clock(SESSION_LOADING_DELAY);
    draw(&mut vcx);
    assert!(vcx.debug_bounds("transcript-session-loading").is_some());
    assert!(
        vcx.debug_bounds("transcript-session-loading-slow")
            .is_none()
    );

    vcx.background_executor
        .advance_clock(SESSION_LOADING_SLOW_DELAY - SESSION_LOADING_DELAY);
    draw(&mut vcx);
    assert!(
        vcx.debug_bounds("transcript-session-loading-slow")
            .is_some()
    );

    // Switching chats resets both the spinner and the slow-wait label.
    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("sess-next".into()), window, cx);
        assert!(!ws.workspace.transcript.show_session_spinner);
        assert!(!ws.workspace.transcript.session_loading_slow);
    })
    .unwrap();
    draw(&mut vcx);
    assert!(
        vcx.debug_bounds("transcript-session-loading-slow")
            .is_none()
    );
}

#[gpui::test]
fn failed_session_shows_retry_overlay_and_retry_action_recovers(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_workspace(cx);
    draw(&mut vcx);

    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("sess-fail".into()), window, cx);
    })
    .unwrap();
    let rpc1 = take_resume(&mut rx, "sess-fail");

    win.update(&mut vcx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc1,
                result: Err("Gateway request timed out; outcome unknown".into()),
            });
        });
        ws.sync_live_after(window, cx);
        assert!(ws.workspace.transcript.session_load_failed);
        assert!(!ws.workspace.transcript.session_loading);
    })
    .unwrap();
    draw(&mut vcx);
    assert!(vcx.debug_bounds("transcript-session-failed").is_some());
    assert!(vcx.debug_bounds("transcript-session-retry").is_some());
    assert!(vcx.debug_bounds("transcript-session-new").is_some());

    // Clicking Retry (dispatching RetrySessionLoad) sends a new session.resume and clears the error.
    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_transcript_action_in(TranscriptAction::RetrySessionLoad, window, cx);
        assert!(!ws.workspace.transcript.session_load_failed);
        assert!(ws.workspace.transcript.session_loading);
    })
    .unwrap();
    let rpc2 = take_resume(&mut rx, "sess-fail");

    win.update(&mut vcx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc2,
                result: Ok(resume_ok(
                    "sess-fail",
                    json!([{"role": "assistant", "content": "recovered"}]),
                )),
            });
        });
        ws.sync_live_after(window, cx);
        assert!(!ws.workspace.transcript.session_load_failed);
        assert_eq!(ws.workspace.transcript.messages.len(), 1);
    })
    .unwrap();
    draw(&mut vcx);
    assert!(vcx.debug_bounds("transcript-session-failed").is_none());
}

#[gpui::test]
fn painted_transcript_with_failed_resume_shows_inline_retry_and_start_new_clears(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx, mut rx) = open_workspace(cx);
    draw(&mut vcx);

    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(
            SidebarAction::SelectSession("sess-paint".into()),
            window,
            cx,
        );
    })
    .unwrap();
    let rpc1 = take_resume(&mut rx, "sess-paint");
    win.update(&mut vcx, |ws, window, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc1,
                result: Ok(resume_ok(
                    "sess-paint",
                    json!([{"role": "assistant", "content": "visible"}]),
                )),
            });
            g.0.refresh_chat();
        });
        let rpc2 = take_resume(&mut rx, "sess-paint");
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id: rpc2,
                result: Err("timed out".into()),
            });
        });
        ws.sync_live_after(window, cx);
        assert!(!ws.workspace.transcript.session_load_failed);
        assert_eq!(ws.workspace.transcript.messages.len(), 1);
        assert_eq!(
            ws.workspace.composer.connection_notice,
            Some(ConnectionNotice {
                message: strings::DESKTOP_SESSION_RECONNECT_FAILED.to_owned(),
                can_retry: true,
                reconnecting: false,
            })
        );
    })
    .unwrap();
}

#[gpui::test]
fn failure_overlay_buttons_work_when_clicked(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = open_workspace(cx);
    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::SelectSession("sess-x".into()), window, cx);
    })
    .unwrap();
    let mut rpc = take_resume(&mut rx, "sess-x");
    for button in ["transcript-session-retry", "transcript-session-new"] {
        win.update(&mut vcx, |ws, window, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Result {
                    id: rpc,
                    result: Err("storage_unavailable".into()),
                });
            });
            ws.sync_live_after(window, cx);
        })
        .unwrap();
        draw(&mut vcx);
        let at = vcx.debug_bounds(button).expect(button).center();
        vcx.simulate_click(at, Modifiers::none());
        draw(&mut vcx);
        assert!(vcx.debug_bounds("transcript-session-failed").is_none());
        if button == "transcript-session-retry" {
            rpc = take_resume(&mut rx, "sess-x");
        }
    }
    win.update(&mut vcx, |ws, _, cx| {
        assert!(!ws.workspace.transcript.session_load_failed);
        let c = &cx.global::<Pcg>().0;
        assert!(c.tabs[c.selected].chat.stored.is_empty(), "a new chat");
    })
    .unwrap();
}
