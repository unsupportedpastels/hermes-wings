use gpui::{
    Action, Focusable, Modifiers, TestAppContext, VisualTestContext, WindowHandle, point, px,
};
use wings_shell::model::NavDestination;

use super::*;
use crate::RuntimeOptions;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;

fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext) {
    crate::install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install(cx);
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(Some("fixture".into()));
        let mode = ConnectionMode::Fixture;
        WingsWorkspace::from_loaded(loaded, mode, RuntimeOptions::default(), cx)
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(cx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    (win, vcx)
}

fn works(vcx: &mut VisualTestContext, action: &dyn Action) -> bool {
    vcx.update(|w, cx| w.is_action_available(action, cx))
}

fn nav(win: WindowHandle<Ws>, vcx: &VisualTestContext) -> NavDestination {
    win.read_with(vcx, |ws, _| ws.shell.active_nav).unwrap()
}

#[gpui::test]
fn both_update_items_open_the_updates_page(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, w, cx| ws.toggle_command_palette(w, cx))
        .unwrap();
    vcx.dispatch_action(CheckForUpdates);
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.shell.command_palette_open);
        assert_eq!(ws.shell.active_nav, NavDestination::Settings);
        let route = ws.secondary.active_route.as_deref().unwrap_or_default();
        assert!(route.contains("page=updates"), "{route}");
    })
    .unwrap();
}

#[gpui::test]
fn about_names_the_app_and_its_version(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    assert!(!vcx.has_pending_prompt());
    // It works whatever has the keyboard.
    vcx.update(|w, cx| w.blur(cx));
    vcx.dispatch_action(About);
    vcx.run_until_parked();
    assert!(vcx.has_pending_prompt());
    let (title, detail) = vcx.pending_prompt().unwrap();
    assert_eq!(title, APP_DISPLAY_NAME);
    let version = crate::live_project::live_project_glue::version_status::client_app_version();
    assert!(detail.contains(&version.to_string()) && detail.contains(COPYRIGHT));
}

#[gpui::test]
fn an_item_is_handled_only_while_it_works(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    assert!(works(&mut vcx, &ToggleFullScreen) && works(&mut vcx, &CloseTab));
    assert!(!works(&mut vcx, &ReloadPage), "no browser is shown");
    win.update(&mut vcx, |ws, _, cx| {
        ws.browser_pane.mode = RightPaneMode::Browser;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(works(&mut vcx, &ReloadPage));
    assert!(!works(&mut vcx, &OpenFolder), "no gateway to add it to");
}

#[gpui::test]
fn full_screen_turns_on_and_off(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    let full = |vcx: &mut VisualTestContext| vcx.update(|w, _| w.is_fullscreen());
    let before = full(&mut vcx);
    vcx.dispatch_action(ToggleFullScreen);
    assert_ne!(full(&mut vcx), before);
}

#[gpui::test]
fn mouse_buttons_walk_the_windows_history(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, w, cx| {
        crate::nav_history::attach(ws, cx);
        keymap_run::run_menu(ws, "nav.artifacts", w, cx);
    })
    .unwrap();
    vcx.dispatch_action(CheckForUpdates);
    vcx.run_until_parked();
    assert_eq!(nav(win, &vcx), NavDestination::Settings);
    let at = point(px(500.0), px(12.0));
    let press = |direction, vcx: &mut VisualTestContext| {
        vcx.simulate_mouse_down(at, MouseButton::Navigate(direction), Modifiers::none());
        vcx.run_until_parked();
    };
    press(NavigationDirection::Back, &mut vcx);
    assert_eq!(nav(win, &vcx), NavDestination::Library);
    press(NavigationDirection::Forward, &mut vcx);
    assert_eq!(nav(win, &vcx), NavDestination::Settings);
}

/// Right-clicks at `(x, y)` and returns where the menu says it is.
fn right_click(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    (x, y): (f32, f32),
) -> Option<EmptyPlace> {
    vcx.simulate_mouse_down(point(px(x), px(y)), MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    let menu = win.read_with(vcx, |ws, _| ws.shell.empty_menu).unwrap();
    menu.map(|(place, ..)| place)
}

fn choose(vcx: &mut VisualTestContext, row: &'static str) {
    let row = vcx.debug_bounds(row).unwrap_or_else(|| panic!("no {row}"));
    vcx.simulate_click(row.center(), Modifiers::none());
    vcx.run_until_parked();
}

fn middle(vcx: &mut VisualTestContext, part: &'static str) -> (f32, f32) {
    let at = vcx.debug_bounds(part).unwrap().center();
    (f32::from(at.x), f32::from(at.y))
}

#[gpui::test]
fn empty_space_has_the_menu_of_its_place(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let chat = middle(&mut vcx, "portal-main-content");
    assert_eq!(right_click(win, &mut vcx, chat), Some(EmptyPlace::Chat));
    assert!(vcx.debug_bounds("portal-empty-menu-minimize").is_none());
    vcx.simulate_keystrokes("escape");
    assert!(
        win.read_with(&vcx, |ws, _| ws.shell.empty_menu.is_none())
            .unwrap()
    );

    let height = vcx.update(|w, _| f32::from(w.viewport_size().height));
    let place = right_click(win, &mut vcx, (100.0, height * 0.6));
    assert_eq!(place, Some(EmptyPlace::Chrome));
    choose(&mut vcx, "portal-empty-menu-palette");
    win.read_with(&vcx, |ws, _| {
        assert!(ws.shell.command_palette_open && ws.shell.empty_menu.is_none());
    })
    .unwrap();
    vcx.simulate_keystrokes("escape");

    let (x, _) = middle(&mut vcx, "portal-sidebar-slot");
    let place = right_click(win, &mut vcx, (x, height - 60.0));
    assert_eq!(place, Some(EmptyPlace::ChatList));
    choose(&mut vcx, "portal-empty-menu-minimize");
    assert!(!win.read_with(&vcx, |ws, _| ws.shell.sidebar_open).unwrap());

    assert!(right_click(win, &mut vcx, chat).is_some());
    choose(&mut vcx, "portal-empty-menu-settings");
    assert_eq!(nav(win, &vcx), NavDestination::Settings);
}

#[gpui::test]
fn the_simple_mode_shortcut_switches_the_mode(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let simple =
        |vcx: &mut VisualTestContext| vcx.update(|_, cx| crate::interface_mode::is_simple(cx));
    for want in [true, false] {
        win.update(&mut vcx, |ws, w, cx| {
            keymap_run::run_menu(ws, "view.toggleSimpleMode", w, cx);
        })
        .unwrap();
        vcx.run_until_parked();
        assert_eq!(simple(&mut vcx), want);
    }
}

#[gpui::test]
fn text_items_work_in_the_text_box_that_has_the_keyboard(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    assert!(!works(&mut vcx, &Delete) && !works(&mut vcx, &PasteAndMatchStyle));
    win.update(&mut vcx, |ws, w, cx| {
        let input = ws.composer_input.clone();
        w.focus(&input.focus_handle(cx), cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(works(&mut vcx, &Delete) && works(&mut vcx, &PasteAndMatchStyle));
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string("plain text".into()));
    vcx.dispatch_action(PasteAndMatchStyle);
    vcx.dispatch_action(Delete);
    vcx.run_until_parked();
    let text = |ws: &Ws, cx: &gpui::App| ws.composer_input.read(cx).text().to_owned();
    assert_eq!(win.read_with(&vcx, text).unwrap(), "plain tex");
}

/// GPUI's test platform refuses these calls, which shows that they arrive there.
#[gpui::test]
#[should_panic(expected = "not implemented")]
fn hide_others_asks_the_system(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    vcx.dispatch_action(HideOthers);
}

#[gpui::test]
#[should_panic(expected = "not implemented")]
fn show_all_asks_the_system(cx: &mut TestAppContext) {
    let (_, mut vcx) = open(cx);
    vcx.dispatch_action(ShowAll);
}

#[gpui::test]
fn a_web_page_makes_room_for_the_menu(cx: &mut TestAppContext) {
    use crate::secondary_fallback::workspace_blocks_secondary as makes_room;
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, _, _| {
        ws.shell.active_nav = NavDestination::Settings;
        assert!(!makes_room(ws));
        ws.shell.empty_menu = Some((EmptyPlace::Chrome, 100.0, 400.0));
        assert!(makes_room(ws));
    })
    .unwrap();
}
