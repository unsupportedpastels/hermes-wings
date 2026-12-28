//! The menu of a right-click on nothing in particular: window commands on the app's own chrome
//! (`context-menu/shell-menu-items.tsx`), and a pane's commands inside a pane (`tree-group.tsx`).

use gpui::{
    Anchor, Deferred, Div, InteractiveElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, anchored, div, point,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::menu::{
    CONTEXT_MENU_MIN_WIDTH, MENU_MIN_WIDTH, MENU_VIEWPORT_MARGIN, menu_row, menu_separator,
    menu_surface,
};
use wings_ui::scale::{design, px};
use wings_ui::z_order;

use crate::model::{EmptyPlace, ShellAction, ShellActionHandler, ShellState};
use crate::overlays::{clamp_to_viewport, stop_mouse_down, transparent_dismiss_backdrop};

/// `(test name, label, icon, command)`; `None` divides the menu. No command opens the palette.
type Entry = Option<(&'static str, &'static str, Icon, &'static str)>;

const NEW_CHAT: Entry = Some((
    "portal-empty-menu-new-chat",
    s::COMMAND_CENTER_NAV_NEW_CHAT_TITLE,
    Icon::Plus,
    "palette:action:session.new",
));
const TOGGLE_TABS: Entry = Some((
    "portal-empty-menu-toggle-tabs",
    s::KEYBINDS_ACTIONS_VIEW_TOGGLE_TAB_STRIP,
    Icon::Layout,
    "palette:tabs",
));
const SETTINGS: Entry = Some((
    "portal-empty-menu-settings",
    s::COMMAND_CENTER_SETTINGS,
    Icon::Settings,
    "palette:action:nav.settings",
));

/// The status bar and agent rail switches of Desktop's classic look are not in its redesign.
const CHROME: [Entry; 5] = [
    NEW_CHAT,
    Some((
        "portal-empty-menu-new-window",
        s::KEYBINDS_ACTIONS_SESSION_NEW_WINDOW,
        Icon::AppWindows,
        "palette:action:session.newWindow",
    )),
    Some((
        "portal-empty-menu-palette",
        s::COMMAND_CENTER_PALETTE_TITLE,
        Icon::Search,
        "",
    )),
    None,
    SETTINGS,
];

/// Pointer-only way back to a hidden tab strip (`context-menu/shell-menu-items.tsx:179-189`),
/// included only on native views where Wings honors `show_tab_bar`.
const CHROME_WITH_TABS: [Entry; 6] = [CHROME[0], CHROME[1], CHROME[2], None, TOGGLE_TABS, SETTINGS];

const fn reload(command: &'static str) -> Entry {
    Some((
        "portal-empty-menu-reload",
        s::ZONES_RELOAD,
        Icon::UpdatesSync,
        command,
    ))
}

const CHAT: [Entry; 4] = [reload("palette:reload-chat"), None, NEW_CHAT, SETTINGS];

const CHAT_LIST: [Entry; 5] = [
    reload("palette:reload-list"),
    Some((
        "portal-empty-menu-minimize",
        s::ZONES_MINIMIZE,
        Icon::ChevronDown,
        "palette:sidebar",
    )),
    None,
    NEW_CHAT,
    SETTINGS,
];

const fn entries(place: EmptyPlace, show_tab_toggle: bool) -> &'static [Entry] {
    match place {
        EmptyPlace::Chrome if show_tab_toggle => &CHROME_WITH_TABS,
        EmptyPlace::Chrome => &CHROME,
        EmptyPlace::Chat => &CHAT,
        EmptyPlace::ChatList => &CHAT_LIST,
    }
}

/// Opens the menu of `place` for a right-click that nothing inside `el` took.
pub(crate) fn opens(el: Div, place: EmptyPlace, on_action: &ShellActionHandler) -> Div {
    let handler = on_action.clone();
    el.on_mouse_down(MouseButton::Right, move |event, window, cx| {
        cx.stop_propagation();
        let (x, y) = (design(event.position.x), design(event.position.y));
        handler(ShellAction::OpenEmptyMenu(place, x, y), window, cx);
    })
}

fn surface(
    place: EmptyPlace,
    show_tab_toggle: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let width = match place {
        EmptyPlace::Chrome => MENU_MIN_WIDTH,
        EmptyPlace::Chat | EmptyPlace::ChatList => CONTEXT_MENU_MIN_WIDTH,
    };
    let mid = "portal-empty-menu";
    let hover_bg = theme.floating_hover();
    let mut menu = menu_surface(theme)
        .debug_selector(|| "portal-empty-menu".to_owned())
        .w(px(width))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .on_any_mouse_down(stop_mouse_down);
    for entry in entries(place, show_tab_toggle) {
        let Some((id, label, glyph, command)) = *entry else {
            menu = menu.child(menu_separator(theme));
            continue;
        };
        let handler = on_action.clone();
        let nav_handler = on_action.clone();
        let item = menu_row(id, label, Some(glyph), false, theme)
            .debug_selector(move || id.to_owned())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                handler(ShellAction::DismissEmptyMenu, window, cx);
                let act = if command.is_empty() {
                    ShellAction::OpenCommandPalette
                } else {
                    ShellAction::RunCommand(command.to_owned())
                };
                handler(act, window, cx);
            });
        menu = menu.child(wings_ui::menu_nav::item(
            mid,
            label,
            hover_bg,
            move |window, cx| {
                nav_handler(ShellAction::DismissEmptyMenu, window, cx);
                let act = if command.is_empty() {
                    ShellAction::OpenCommandPalette
                } else {
                    ShellAction::RunCommand(command.to_owned())
                };
                nav_handler(act, window, cx);
            },
            item,
        ));
    }
    menu.child(wings_ui::menu_nav::marker(mid))
}

pub(crate) fn render(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<[Deferred; 2]> {
    let (place, x, y) = state.empty_menu?;
    // Where Chromium puts each kind of menu beside the pointer.
    let (dx, dy) = match place {
        EmptyPlace::Chrome => (0.0, 4.0),
        EmptyPlace::Chat | EmptyPlace::ChatList => (2.0, 0.0),
    };
    let close = ShellAction::DismissEmptyMenu;
    let z = z_order::POPOVER_BACKDROP;
    let backdrop = transparent_dismiss_backdrop(z, true, close, theme, on_action);
    let surface = div().occlude().child(surface(
        place,
        state.active_nav.is_native(),
        theme,
        on_action,
    ));
    let menu = anchored()
        .anchor(Anchor::TopLeft)
        .position(point(px(x + dx), px(y + dy)))
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
        .child(clamp_to_viewport(MENU_VIEWPORT_MARGIN, surface));
    let menu = z_order::deferred_layer(menu, z_order::POPOVER + 1);
    Some([backdrop, menu])
}
