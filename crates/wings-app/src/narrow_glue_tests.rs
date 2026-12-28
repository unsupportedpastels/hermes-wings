use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowHandle, point, px, size};
use wings_shell::model::ShellAction;
use wings_sidebar::model::SidebarAction;
use wings_transcript::model::{ClarifyCardModel, TranscriptMessage};

type Win = WindowHandle<Ws>;

#[path = "narrow_drawer_tests.rs"]
mod drawer;

fn open(cx: &mut TestAppContext, width: f32) -> (Win, VisualTestContext) {
    install_test_guards();
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        let opts = RuntimeOptions::default();
        Ws::from_loaded(loaded, ConnectionMode::Fixture, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    resize(&mut vcx, width);
    (win, vcx)
}

fn resize(vcx: &mut VisualTestContext, width: f32) {
    vcx.simulate_resize(size(px(width), px(800.0)));
    vcx.run_until_parked();
}

fn act(win: Win, vcx: &mut VisualTestContext, action: ShellAction) {
    win.update(vcx, |ws, w, cx| ws.handle_shell_action(action, w, cx))
        .unwrap();
    vcx.run_until_parked();
}

fn sheet(win: Win, vcx: &mut VisualTestContext) -> Option<(Side, bool)> {
    win.update(vcx, |ws, _, _| {
        ws.shell.narrow.sheet.map(|s| (s.side, s.pinned))
    })
    .unwrap()
}

/// Shows a card that waits for an answer, or takes it away.
fn card(win: Win, vcx: &mut VisualTestContext, waits: bool) {
    win.update(vcx, |ws, _, cx| {
        let message = TranscriptMessage {
            clarify: Some(ClarifyCardModel::default()),
            ..TranscriptMessage::default()
        };
        ws.workspace.transcript.messages = if waits { vec![message] } else { Vec::new() }.into();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn the_chat_takes_the_stage_and_the_sidebar_slides_over_it(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 900.0);
    let before = vcx.debug_bounds("portal-center-slot").unwrap();
    assert!(vcx.debug_bounds("portal-sidebar-slot").is_none());
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    assert_eq!(sheet(win, &mut vcx), Some((Side::Left, true)));
    // Once it has slid in, it stands right beside the rail.
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    vcx.run_until_parked();
    let panel = vcx.debug_bounds("side-sheet").expect("the sheet");
    let rail = vcx.debug_bounds("portal-nav-rail").expect("the rail");
    assert_eq!(panel.left(), rail.right());
    assert_eq!(vcx.debug_bounds("portal-center-slot").unwrap(), before);
    assert!(panel.right() > before.left() && panel.right() < px(850.0));
    // Closing it leaves the wide window's own choice alone.
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    assert_eq!(sheet(win, &mut vcx), None);
    resize(&mut vcx, 1200.0);
    assert!(vcx.debug_bounds("portal-sidebar-slot").is_some());
}

#[gpui::test]
fn escape_a_click_beside_it_and_choosing_a_chat_close_it(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 900.0);
    win.update(&mut vcx, |ws, w, cx| ws.focus_composer(w, cx))
        .unwrap();
    let composer = vcx.update(|w, cx| w.focused(cx));
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    assert_ne!(vcx.update(|w, cx| w.focused(cx)), composer);
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(sheet(win, &mut vcx), None);
    assert_eq!(vcx.update(|w, cx| w.focused(cx)), composer);

    act(win, &mut vcx, ShellAction::ToggleSidebar);
    vcx.simulate_click(point(px(870.0), px(400.0)), Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(sheet(win, &mut vcx), None);
    assert_ne!(vcx.update(|w, cx| w.focused(cx)), composer);

    // Also when the chosen chat is the one already shown.
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    win.update(&mut vcx, |ws, w, cx| {
        let id = ws.workspace.active_session_id.clone().unwrap_or_default();
        ws.handle_sidebar_action(SidebarAction::SelectSession(id), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(sheet(win, &mut vcx), None);
}

#[gpui::test]
fn the_window_edge_opens_the_sidebar_until_the_pointer_leaves(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 900.0);
    let strip = vcx.debug_bounds("edge-strip-left").expect("the strip");
    let away = point(px(800.0), px(400.0));
    let none = Modifiers::default();
    let go = |vcx: &mut VisualTestContext, to| {
        vcx.simulate_mouse_move(to, None, none);
        vcx.run_until_parked();
    };
    let visit = |vcx: &mut VisualTestContext| {
        go(vcx, away);
        go(vcx, strip.center());
        go(vcx, strip.center() + point(px(20.0), px(0.0)));
    };
    visit(&mut vcx);
    assert_eq!(sheet(win, &mut vcx), Some((Side::Left, false)));
    // Closed under a pointer that rests on the edge, it stays closed.
    go(&mut vcx, strip.center());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(sheet(win, &mut vcx), None);
    visit(&mut vcx);
    go(&mut vcx, away);
    assert_eq!(sheet(win, &mut vcx), None);

    // Pinned by the shortcut, it stays.
    visit(&mut vcx);
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    go(&mut vcx, away);
    assert_eq!(sheet(win, &mut vcx), Some((Side::Left, true)));
    act(win, &mut vcx, ShellAction::CloseSheet);

    // Switched off, the edge does nothing and the shortcut still works.
    win.update(&mut vcx, |ws, _, cx| set_edges(ws, false, cx))
        .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("edge-strip-left").is_none());
    visit(&mut vcx);
    assert_eq!(sheet(win, &mut vcx), None);
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    assert_eq!(sheet(win, &mut vcx), Some((Side::Left, true)));
}

#[gpui::test]
fn nothing_covers_a_card_that_waits(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 900.0);
    // The pointer opened it: it closes.
    act(win, &mut vcx, ShellAction::TouchEdge(Side::Left));
    assert!(vcx.debug_bounds("side-sheet").is_some());
    card(win, &mut vcx, true);
    assert_eq!(sheet(win, &mut vcx), None);
    assert!(vcx.debug_bounds("edge-strip-left").is_none());
    // Asked for, it stands beside the chat.
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    let list = vcx.debug_bounds("portal-sidebar-slot").expect("docked");
    let chat = vcx.debug_bounds("portal-center-slot").unwrap();
    assert!(vcx.debug_bounds("side-sheet").is_none());
    assert!(list.right() <= chat.left() && chat.size.width >= px(240.0));
    // Answered, it lies over the chat again.
    card(win, &mut vcx, false);
    assert!(vcx.debug_bounds("side-sheet").is_some());
    card(win, &mut vcx, true);
    // The smallest windows have no room beside the chat.
    resize(&mut vcx, 420.0);
    assert_eq!(sheet(win, &mut vcx), None);
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    assert_eq!(sheet(win, &mut vcx), None);
}

#[gpui::test]
fn the_smallest_windows_put_the_rail_into_the_sheet(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx, 420.0);
    assert!(vcx.debug_bounds("portal-nav-rail").is_none());
    assert!(vcx.debug_bounds("portal-status-bar").is_none());
    let chat = vcx.debug_bounds("portal-center-slot").unwrap();
    assert!(chat.size.width > px(400.0), "{chat:?}");
    act(win, &mut vcx, ShellAction::ToggleSidebar);
    let menu = vcx.debug_bounds("compact-nav-toggle").expect("the menu");
    assert!(menu.left() < px(20.0) && vcx.debug_bounds("portal-sidebar-toggle").is_none());
    let rail = vcx.debug_bounds("portal-nav-rail").expect("the rail");
    let panel = vcx.debug_bounds("side-sheet").unwrap();
    // Both start at the window's edge; only the slide-in is under way.
    assert_eq!(rail.left(), panel.left());
    assert!(panel.left() <= px(0.0) && panel.size.width <= px(420.0 - 56.0));
}

#[test]
fn the_setting_is_on_unless_it_was_switched_off() {
    let saved = |raw: &str| edges_from(&BTreeMap::from([(EDGE_KEY.to_owned(), raw.to_owned())]));
    assert!(edges_from(&BTreeMap::new()) && saved("true") && saved("?"));
    assert!(!saved("false"));
}
