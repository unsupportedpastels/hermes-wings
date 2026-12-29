//! The Mac menu bar (`electron/main.ts` `buildApplicationMenu`), and the pointer and swipe
//! gestures that belong to a whole window.
//!
//! macOS greys out an item whose action nothing handles, so an item that works only sometimes is
//! handled by the window, and only while it works. Desktop shows no menu bar on Windows or Linux.

use gpui::{
    App, Context, Div, InteractiveElement, Menu, MenuItem, MouseButton, MouseDownEvent,
    NavigationDirection, OsAction, PromptButton, PromptLevel, SystemMenuType, Window,
    prelude::FluentBuilder,
};
use wings_composer::edit_menu::{Delete, PasteAndMatchStyle};
use wings_i18n::generated::strings as s;
use wings_shell::model::{EmptyPlace, ShellAction};
use wings_ui::scale::design;

use crate::bootstrap as boot;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane::{self, RightPaneMode};
use crate::{APP_DISPLAY_NAME, keymap_run};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

gpui::actions!(
    wings_menu,
    [
        About,
        CheckForUpdates,
        HideOthers,
        ShowAll,
        OpenFolder,
        CloseTab,
        ReloadPage,
        ToggleFullScreen,
        BringAllToFront,
    ]
);

/// The page that names the installed version and offers a newer one.
pub(crate) const UPDATES_ROUTE: &str = "/settings?tab=about&page=updates";
/// `showAboutPanelFresh`.
const COPYRIGHT: &str = "Copyright © 2026 Nous Research";

/// Handles the items that always work. They must not depend on what has the keyboard.
pub(crate) fn install(cx: &mut App) {
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &BringAllToFront, cx| cx.activate(true));
    cx.on_action(|_: &ToggleFullScreen, cx| {
        boot::with_active_window(cx, |window, _| window.toggle_fullscreen());
    });
    cx.on_action(|_: &About, cx| {
        boot::with_active_workspace(cx, false, |_, window, cx| about(window, cx));
    });
    cx.on_action(|_: &CheckForUpdates, cx| {
        boot::with_active_workspace(cx, true, |ws, window, cx| {
            ws.close_command_palette(false, Some(window), cx);
            if !crate::self_update::open() {
                ws.open_settings_route(UPDATES_ROUTE, window, cx);
            }
        });
    });
    cx.on_action(|_: &CloseTab, cx| {
        boot::with_active_workspace(cx, true, |ws, window, cx| {
            ws.close_command_palette(false, Some(window), cx);
            run(ws, "view.closeTab", window, cx);
        });
    });
}

/// Installs the menu bar. Items show the shortcuts bound at the time of the call.
pub(crate) fn set_app_menus(cx: &App) {
    let named = |verb: &str| format!("{verb} {APP_DISPLAY_NAME}");
    let updates = || MenuItem::action("Check for Updates…", CheckForUpdates);
    cx.set_menus([
        Menu::new(APP_DISPLAY_NAME).items([
            MenuItem::action(named("About"), About),
            updates(),
            MenuItem::separator(),
            MenuItem::action("Settings…", boot::OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(named("Hide"), boot::Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action(named("Quit"), boot::Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Chat", boot::NewChat),
            MenuItem::action("New Tab", boot::NewTab),
            MenuItem::action("New Window", boot::NewWindow),
            MenuItem::action("Open Folder…", OpenFolder),
            MenuItem::separator(),
            MenuItem::action("Reopen Closed Tab", boot::ReopenClosedTab),
            MenuItem::action("Close", CloseTab),
            MenuItem::action("Close Window", boot::CloseWindow),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", boot::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", boot::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", boot::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", boot::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", boot::Paste, OsAction::Paste),
            MenuItem::action("Paste and Match Style", PasteAndMatchStyle),
            MenuItem::action("Delete", Delete),
            MenuItem::os_action("Select All", boot::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Command Palette…", boot::ToggleCommandPalette),
            MenuItem::action("Toggle Sidebar", boot::ToggleSidebar),
            MenuItem::action("Toggle Overview", boot::ToggleOverview),
            MenuItem::separator(),
            MenuItem::action("Reload", ReloadPage),
            MenuItem::separator(),
            MenuItem::action("Actual Size", boot::ZoomReset),
            MenuItem::action("Zoom In", boot::ZoomIn),
            MenuItem::action("Zoom Out", boot::ZoomOut),
            MenuItem::separator(),
            MenuItem::action("Toggle Full Screen", ToggleFullScreen),
        ]),
        // macOS adds its window tiling commands to a menu of this name.
        Menu::new("Window").items([
            MenuItem::action("Minimize", boot::Minimize),
            MenuItem::action("Zoom", boot::Zoom),
            MenuItem::action("Bring All to Front", BringAllToFront),
            MenuItem::separator(),
            MenuItem::action("Previous Tab", boot::PreviousTab),
            MenuItem::action("Next Tab", boot::NextTab),
        ]),
        Menu::new("Help").items([updates()]),
    ]);
}

fn about(window: &mut Window, cx: &mut Cx<'_>) {
    let version = crate::live_project::live_project_glue::version_status::client_app_version();
    let detail = format!("{} {version}\n{COPYRIGHT}", s::COMMAND_CENTER_VERSION_LABEL);
    let buttons = [PromptButton::ok("OK")];
    let shown = window.prompt(
        PromptLevel::Info,
        APP_DISPLAY_NAME,
        Some(&detail),
        &buttons,
        cx,
    );
    cx.background_executor()
        .spawn(async move { shown.await.ok() })
        .detach();
}

fn shows_browser(ws: &Ws) -> bool {
    ws.shell.active_nav.is_native()
        && ws.browser_pane.mode == RightPaneMode::Browser
        && !ws.browser_pane.tools.covers_browser()
}

/// Runs a shortcut action from the menu bar, unless a dialog has the keyboard.
fn run(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) {
    if !keymap_run::keyboard_taken(ws, window, cx) {
        keymap_run::run_menu(ws, id, window, cx);
    }
}

/// Handles the menu items that work only sometimes, empty space, and Back and Forward.
pub(crate) fn attach(ws: &Ws, root: Div, cx: &mut Cx<'_>) -> Div {
    let (back, forward) = (NavigationDirection::Back, NavigationDirection::Forward);
    root.when(ws.is_live_online(cx), |el| {
        el.on_action(cx.listener(|ws, _: &OpenFolder, window, cx| {
            run(ws, "workspace.openFolder", window, cx);
        }))
    })
    .when(shows_browser(ws), |el| {
        el.on_action(cx.listener(|ws, _: &ReloadPage, _, cx| browser_pane::reload(ws, cx)))
    })
    .on_mouse_down(MouseButton::Right, cx.listener(open_empty_menu))
    .on_mouse_down(
        MouseButton::Navigate(back),
        cx.listener(|ws, _, window, cx| travel(ws, "nav.back", window, cx)),
    )
    .on_mouse_down(
        MouseButton::Navigate(forward),
        cx.listener(|ws, _, window, cx| travel(ws, "nav.forward", window, cx)),
    )
}

/// One step through this window's history, or through the page of a browser that has the
/// keyboard (`electron/browser-nav-gestures.ts`).
fn travel(ws: &mut Ws, id: &str, window: &mut Window, cx: &mut Cx<'_>) {
    use gpui::Focusable;
    cx.stop_propagation();
    let address = ws.browser_pane.url_input.focus_handle(cx);
    if shows_browser(ws) && address.is_focused(window) {
        return if id == "nav.back" {
            browser_pane::go_back(ws, cx);
        } else {
            browser_pane::go_forward(ws, cx);
        };
    }
    run(ws, id, window, cx);
}

/// What a click lands on opens its own menu and keeps the click; the rest is empty space.
fn open_empty_menu(ws: &mut Ws, event: &MouseDownEvent, window: &mut Window, cx: &mut Cx<'_>) {
    if !keymap_run::chat_clear(ws) || keymap_run::keyboard_taken(ws, window, cx) {
        return;
    }
    let (x, y) = (design(event.position.x), design(event.position.y));
    ws.handle_shell_action(
        ShellAction::OpenEmptyMenu(EmptyPlace::Chrome, x, y),
        window,
        cx,
    );
}

#[cfg(test)]
#[path = "menu_bar_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "undo_redo_tests.rs"]
mod undo_redo_tests;
