use gpui::{Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
use wings_shell::model::TabItem;

use super::super::test_gateway::{Dir, Gateway, open_window};
use super::super::{focus_handle, reveal};
use super::*;

type Win = gpui::WindowHandle<Ws>;
type Vcx = VisualTestContext;

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn press(win: &Win, vcx: &mut Vcx, keys: &str) {
    let os = vcx.update(|_, cx| cx.platform_info().os);
    let keys = Keystroke::parse_with_os(keys, os).expect("keys");
    vcx.dispatch_keystroke((*win).into(), keys);
    vcx.run_until_parked();
}

/// A wide window with two chats open and the workspace holding the keyboard.
fn with_chats(cx: &mut TestAppContext, gateway: &Gateway, dir: &Dir) -> (Win, Vcx) {
    let (win, mut vcx) = open_window(cx, gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        w.resize(gpui::size(px(1_600.0), px(900.0)));
        w.activate_window();
        ws.shell.tabs = vec![TabItem::new("s1", "One"), TabItem::new("s2", "Two")];
        ws.shell.tabs[0].active = true;
        w.focus(&ws.focus.clone(), cx);
        cx.notify();
    });
    (win, vcx)
}

fn chats(ws: &Ws) -> usize {
    ws.shell.tabs.len()
}

fn front(win: &Win, vcx: &mut Vcx) -> Option<Tool> {
    act(win, vcx, |ws, _, _| state(ws).front())
}

#[gpui::test]
fn close_and_reopen_follow_the_tool_used_last(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        open(ws, Tool::Review, w, cx);
    });
    let before = act(&win, &mut vcx, |ws, _, _| chats(ws));
    act(&win, &mut vcx, |ws, w, cx| assert!(close_front(ws, w, cx)));
    assert_eq!(front(&win, &mut vcx), Some(Tool::Files));
    act(&win, &mut vcx, |ws, w, cx| {
        state(ws).zones.use_right();
        assert!(close_front(ws, w, cx));
        assert!(state(ws).tabs().is_empty());
        assert_eq!(chats(ws), before);
        // Nothing is left on the right, so the chat's tabs get the key.
        assert!(!close_front(ws, w, cx));
    });

    // The last one closed comes back first, and one opened by hand is passed over.
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Review, w, cx);
        assert!(reopen_last(ws, w, cx));
        assert_eq!(state(ws).front(), Some(Tool::Files));
        assert!(!reopen_last(ws, w, cx));
    });
}

#[gpui::test]
fn the_pointer_decides_before_the_last_click(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        open(ws, Tool::Review, w, cx);
    });
    let panel = vcx.debug_bounds("tool-panel").expect("panel");
    let owns = |win: &Win, vcx: &mut Vcx| act(win, vcx, |ws, w, cx| owns_keys(ws, w, cx));
    let (over, beside) = (
        panel.center(),
        point(panel.left() - px(80.0), panel.center().y),
    );
    let none = Modifiers::default();
    vcx.simulate_mouse_move(beside, None, none);
    let hovers = act(&win, &mut vcx, |_, w, _| w.is_window_hovered());
    assert_eq!(
        owns(&win, &mut vcx),
        !hovers,
        "the chat is under the pointer"
    );
    vcx.simulate_mouse_down(beside, MouseButton::Left, none);
    vcx.simulate_mouse_up(beside, MouseButton::Left, none);
    assert!(!owns(&win, &mut vcx));
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(!close_front(ws, w, cx) && !step(ws, 1, w, cx));
        assert_eq!(select_nth(ws, 1, w, cx), None);
    });
    vcx.simulate_mouse_move(over, None, none);
    vcx.simulate_mouse_down(over, MouseButton::Left, none);
    vcx.simulate_mouse_up(over, MouseButton::Left, none);
    assert!(owns(&win, &mut vcx));
}

#[gpui::test]
fn next_and_numbered_tabs_move_through_the_panel(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        open(ws, Tool::Review, w, cx);
    });
    // Overview, Files, Review.
    act(&win, &mut vcx, |ws, w, cx| {
        assert!(step(ws, -1, w, cx));
        assert_eq!(state(ws).front(), Some(Tool::Files));
        assert!(step(ws, 1, w, cx) && step(ws, 1, w, cx));
        assert_eq!(state(ws).front(), None);
        assert!(ws.shell.overview_open);
        assert_eq!(select_nth(ws, 3, w, cx), Some(true));
        assert_eq!(state(ws).front(), Some(Tool::Review));
        assert_eq!(select_nth(ws, 4, w, cx), Some(false));
        assert_eq!(chats(ws), 2);
    });
}

#[gpui::test]
fn closing_overview_brings_a_tool_forward_and_can_be_undone(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        show_overview(ws, cx);
        assert!(close_front(ws, w, cx));
        assert_eq!(state(ws).front(), Some(Tool::Files));
        assert!(!ws.shell.overview_open);
        assert!(close_front(ws, w, cx) && !on_screen(ws));
        assert!(reopen_last(ws, w, cx));
        assert_eq!(
            (state(ws).front(), ws.shell.overview_open),
            (Some(Tool::Files), false)
        );
        assert!(reopen_last(ws, w, cx));
        assert_eq!((state(ws).front(), ws.shell.overview_open), (None, true));
    });
}

#[gpui::test]
fn a_tool_without_a_folder_stays_closed(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        assert!(close_front(ws, w, cx));
        ws.shell.status_bar.cwd = None;
        ws.workspace.active_session_id = None;
        assert!(!reopen_last(ws, w, cx));
        assert!(state(ws).tabs().is_empty() && ws.shell.closed_tabs.is_empty());
    });
}

#[gpui::test]
fn a_message_being_written_keeps_the_keys_with_the_chat(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        ws.focus_composer(w, cx);
        reveal(ws, Tool::Files, w, cx);
        assert!(!owns_keys(ws, w, cx));
        bring(ws, Tab::Overview, w, cx);
        bring(ws, Tab::Tool(Tool::Files), w, cx);
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        let panel = focus_handle(ws, cx);
        w.focus(&panel, cx);
        assert!(owns_keys(ws, w, cx));
    });
}

#[gpui::test]
fn the_shortcuts_reach_the_panel(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = with_chats(cx, &gateway, &dir);
    act(&win, &mut vcx, |ws, w, cx| {
        open(ws, Tool::Files, w, cx);
        open(ws, Tool::Review, w, cx);
    });
    press(&win, &mut vcx, "secondary-2");
    assert_eq!(front(&win, &mut vcx), Some(Tool::Files));
    press(&win, &mut vcx, "secondary-w");
    assert_eq!(front(&win, &mut vcx), Some(Tool::Review));
    press(&win, &mut vcx, "secondary-shift-t");
    assert_eq!(front(&win, &mut vcx), Some(Tool::Files));
    press(&win, &mut vcx, "ctrl-tab");
    assert_ne!(front(&win, &mut vcx), Some(Tool::Files));
}
