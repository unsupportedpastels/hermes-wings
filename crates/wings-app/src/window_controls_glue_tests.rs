use gpui::VisualTestContext;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

fn open(cx: &mut gpui::TestAppContext) -> (gpui::WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(Some("fixture".into()));
        let opts = RuntimeOptions::default();
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (win, vcx)
}

#[gpui::test]
fn close_asks_first_while_a_chat_is_working(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    cx.update(|cx| {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut client = wings_protocol::core::Client::new(tx);
        client.phase = wings_protocol::core::Phase::Online;
        client.tabs[0].chat.busy = true;
        cx.set_global(crate::globals::ProtocolClientGlobal(client));
        crate::bootstrap::quit_guard_glue::set_allow_test_prompt(true, cx);
    });
    win.update(&mut vcx, |_, window, cx| {
        run(WindowControl::Close, window, cx)
    })
    .expect("busy close");
    vcx.run_until_parked();
    assert!(cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 1);
}

#[gpui::test]
fn close_removes_an_idle_window(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |_, window, cx| {
        run(WindowControl::Close, window, cx)
    })
    .expect("idle close");
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn a_framed_window_gets_no_second_set(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open(cx);
    let drawn = win
        .read_with(&vcx, |ws, _| ws.shell.window_controls)
        .expect("read");
    assert_eq!(drawn, cfg!(target_os = "windows"));
    assert_eq!(vcx.debug_bounds("window-controls").is_some(), drawn);
}
