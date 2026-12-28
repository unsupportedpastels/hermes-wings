use gpui::{KeyDownEvent, Keystroke, Modifiers, Render, TestAppContext, point, px};
use wings_shell::model::ShellAction;

use super::test_gateway::{Dir, Gateway, open_window, settle, wait};
use super::*;
use crate::workspace_actions::browser_pane::BrowserPaneError;

type Win = gpui::WindowHandle<Ws>;
type Vcx = gpui::VisualTestContext;

fn act<R>(win: &Win, vcx: &mut Vcx, f: impl FnOnce(&mut Ws, &mut Window, &mut Cx<'_>) -> R) -> R {
    let out = win.update(vcx, f).expect("window");
    vcx.run_until_parked();
    out
}

fn show_chat(ws: &mut Ws, id: &str, cwd: &str) {
    ws.workspace.active_session_id = Some(id.into());
    ws.shell.status_bar.cwd = Some(cwd.into());
}

fn click(vcx: &mut Vcx, selector: &'static str) {
    let bounds = vcx.debug_bounds(selector);
    let at = bounds.unwrap_or_else(|| panic!("{selector} is not shown"));
    vcx.simulate_click(at.center(), Modifiers::default());
}

#[gpui::test]
fn tabs_open_close_and_return_with_their_chat(cx: &mut TestAppContext) {
    let (gateway, a, b) = (Gateway::start(), Dir::new(), Dir::new());
    a.write("a.txt", "a");
    b.write("b.txt", "b");
    let (win, mut vcx) = open_window(cx, &gateway, &a.str());
    assert!(vcx.debug_bounds("tool-panel").is_none());

    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    assert!(vcx.debug_bounds("tool-tab-files").is_some());
    wait(&win, &mut vcx, "first tree", |ws| {
        state(ws).files.names() == ["a.txt"]
    });

    // Another chat starts without tabs and never shows the first chat's files.
    act(&win, &mut vcx, |ws, _, cx| {
        show_chat(ws, "s2", &b.str());
        cx.notify();
    });
    assert!(vcx.debug_bounds("tool-panel").is_none());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    wait(&win, &mut vcx, "second tree", |ws| {
        state(ws).files.names() == ["b.txt"]
    });
    act(&win, &mut vcx, |ws, w, cx| close(ws, Tool::Files, w, cx));
    assert!(vcx.debug_bounds("tool-panel").is_none());

    // The first chat's tab is still open when it comes back.
    act(&win, &mut vcx, |ws, _, cx| {
        show_chat(ws, "s1", &a.str());
        cx.notify();
    });
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| state(ws).front()),
        Some(Tool::Files)
    );
    wait(&win, &mut vcx, "first tree again", |ws| {
        state(ws).files.names() == ["a.txt"]
    });
}

#[gpui::test]
fn panel_toggle_hides_and_restores_the_tool(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    let toggle = |ws: &mut Ws, w: &mut Window, cx: &mut Cx<'_>| {
        ws.handle_shell_action(ShellAction::ToggleOverview, w, cx);
        (state(ws).front(), ws.shell.overview_open)
    };
    // Without a tool the toggle still belongs to Overview.
    assert_eq!(act(&win, &mut vcx, toggle), (None, true));
    assert_eq!(act(&win, &mut vcx, toggle), (None, false));
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    assert_eq!(act(&win, &mut vcx, toggle), (None, false));
    assert!(vcx.debug_bounds("tool-panel").is_none());
    assert_eq!(act(&win, &mut vcx, toggle), (Some(Tool::Files), false));
    assert!(vcx.debug_bounds("files-pane").is_some());
}

#[gpui::test]
fn browser_stays_open_behind_a_tool(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(
        &win,
        &mut vcx,
        crate::workspace_keys_extra::toggle_browser_pane,
    );
    assert!(vcx.debug_bounds("portal-browser-pane").is_some());
    assert!(
        vcx.debug_bounds("tool-tab-strip").is_none(),
        "Browser alone is unchanged"
    );

    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    assert!(vcx.debug_bounds("portal-browser-pane").is_none());
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Browser);
        assert_eq!(ws.browser_pane.error, Some(BrowserPaneError::Blank));
        assert!(crate::workspace_actions::browser_pane::view::workspace_blocks_browser_pane(ws));
    });
    click(&mut vcx, "tool-tab-browser");
    assert!(vcx.debug_bounds("portal-browser-pane").is_some());
    click(&mut vcx, "tool-tab-files");
    assert!(vcx.debug_bounds("files-pane").is_some());
    // The Browser shortcut brings a covered Browser forward instead of closing it.
    act(
        &win,
        &mut vcx,
        crate::workspace_keys_extra::toggle_browser_pane,
    );
    assert!(vcx.debug_bounds("portal-browser-pane").is_some());
    click(&mut vcx, "tool-tab-browser-close");
    act(&win, &mut vcx, |ws, _, _| {
        assert_eq!(ws.browser_pane.mode, RightPaneMode::Closed)
    });
}

#[gpui::test]
fn add_menu_opens_tools_from_overview(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, _, cx| {
        ws.shell.overview_open = true;
        cx.notify();
    });
    let add_btn = vcx.debug_bounds("overview-add-tool").expect("overview +");
    assert_eq!(add_btn.size.width, px(24.0), "overview + width");
    assert_eq!(add_btn.size.height, px(24.0), "overview + height");
    click(&mut vcx, "overview-add-tool");
    let menu = vcx.debug_bounds("tool-panel-add-menu").expect("add menu");
    assert!(
        vcx.debug_bounds("tool-panel-add-heading").is_some(),
        "add menu renders 'Open in this panel' heading"
    );
    assert_eq!(menu.right(), add_btn.right(), "menu align=end");
    assert_eq!(menu.top(), add_btn.bottom() + px(6.0), "menu sideOffset=6");
    click(&mut vcx, "tool-add-files");
    assert!(vcx.debug_bounds("files-pane").is_some());
    assert!(vcx.debug_bounds("tool-panel-add-menu").is_none());
    let tool_add = vcx.debug_bounds("tool-panel-add").expect("tool +");
    assert_eq!(tool_add.size.width, px(24.0), "tool + width");
    let tool_more = vcx.debug_bounds("overview-more").expect("tool more");
    assert_eq!(tool_more.size.width, px(24.0), "tool more width");
    assert!(vcx.debug_bounds("tool-panel-hide").is_none());
    click(&mut vcx, "tool-tab-overview");
    assert!(vcx.debug_bounds("portal-overview").is_some());
    assert!(vcx.debug_bounds("tool-tab-files").is_some());
    click(&mut vcx, "overview-more");
    assert!(vcx.debug_bounds("overview-more-menu").is_some());
    click(&mut vcx, "overview-more-hide");
    assert!(vcx.debug_bounds("files-pane").is_none());
    assert!(vcx.debug_bounds("portal-overview").is_none());
}

#[gpui::test]
fn width_follows_the_sash_within_bounds(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| {
        w.resize(gpui::size(px(1_600.0), px(900.0)));
        open(ws, Tool::Files, w, cx);
    });
    let sash = vcx.debug_bounds("tool-panel-sash").expect("sash");
    let from = sash.center();
    let to = point(from.x - px(100.0), from.y);
    vcx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::default());
    for x in [10.0, 50.0, 100.0] {
        let at = point(from.x - px(x), from.y);
        vcx.simulate_mouse_move(at, gpui::MouseButton::Left, Modifiers::default());
    }
    vcx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::default());
    let width = act(&win, &mut vcx, |ws, _, _| state(ws).width());
    assert!((width - DEFAULT_WIDTH - 90.0).abs() <= 10.0, "{width}");
    act(&win, &mut vcx, |ws, _, cx| resize(ws, Some(9_999.0), cx));
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| state(ws).width()),
        MAX_RIGHT_PANE_WIDTH
    );
    act(&win, &mut vcx, |ws, _, cx| resize(ws, None, cx));
    assert_eq!(
        act(&win, &mut vcx, |ws, _, _| state(ws).width()),
        DEFAULT_WIDTH
    );
}

#[gpui::test]
fn confirmation_expires_when_the_chat_changes(cx: &mut TestAppContext) {
    let (gateway, dir) = (Gateway::start(), Dir::new());
    dir.write("keep.txt", "x");
    let (win, mut vcx) = open_window(cx, &gateway, &dir.str());
    act(&win, &mut vcx, |ws, w, cx| open(ws, Tool::Files, w, cx));
    let entry = files::api::Entry {
        name: "keep.txt".into(),
        path: dir.path("keep.txt"),
        is_dir: false,
    };
    let ask = entry.clone();
    act(&win, &mut vcx, move |ws, w, cx| {
        confirm::ask(ws, confirm::Action::TrashFile(ask), w, cx);
    });
    assert!(vcx.debug_bounds("tool-confirm").is_some());
    settle(&win, &mut vcx);
    gateway.forget();
    act(&win, &mut vcx, |ws, _, cx| {
        show_chat(ws, "s2", "/elsewhere");
        cx.notify();
    });
    act(&win, &mut vcx, |ws, _, cx| confirm::answer(ws, true, cx));
    settle(&win, &mut vcx);
    assert!(gateway.seen("/api/fs/stat").is_empty());
    assert!(dir.0.join("keep.txt").exists());

    // Escape declines, and keys never reach the tree underneath.
    act(&win, &mut vcx, move |ws, w, cx| {
        confirm::ask(ws, confirm::Action::TrashFile(entry), w, cx);
        let event = KeyDownEvent {
            keystroke: Keystroke::parse("escape").expect("key"),
            is_held: false,
            prefer_character_input: false,
        };
        assert!(confirm::handle_key(ws, &event, cx));
        assert!(state(ws).confirm.is_none());
        let _ = ws.render(w, cx);
    });
}
