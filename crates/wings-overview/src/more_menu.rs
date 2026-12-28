//! The three-dot menu at the end of the Overview header (`portal-tab-overflow.tsx`,
//! `PortalPanelMoreMenu`). Desktop's "Layout editor" row has no counterpart here.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{
    Anchor, Bounds, Deferred, Div, InteractiveElement, IntoElement, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, WindowId, anchored, div, point,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::menu::{MENU_VIEWPORT_MARGIN, menu_row_base, menu_surface};
use wings_ui::menu_nav;
use wings_ui::scale::px;
use wings_ui::z_order;

use crate::model::{ActionHandler, OverviewAction, on_click_action};

/// Square size of right-panel header tool buttons (`size="icon-xs"` / `24px`, `portal-tab-overflow.tsx:338`).
pub const PANEL_TOOL_BUTTON_PX: f32 = 24.0;
/// Vertical gap between a right-panel header trigger and its menu (`sideOffset={6}`).
pub const MENU_GAP_PX: f32 = 6.0;
const MORE_ICON_PX: f32 = 13.0;
const MENU_ICON_PX: f32 = 16.0;

thread_local! {
    static ADD_TOOL_BOUNDS: RefCell<HashMap<WindowId, Bounds<Pixels>>> = RefCell::new(HashMap::new());
}

/// Records the rendered bounds of the right-panel `+` trigger so the add-tool menu opens
/// `align="end" sideOffset={6}` directly below it instead of at the pointer.
pub fn track_add_tool_trigger(button: impl IntoElement) -> Div {
    div()
        .flex_none()
        .on_children_prepainted(|children, window, _| {
            if let Some(&bounds) = children.first() {
                let id = window.window_handle().window_id();
                ADD_TOOL_BOUNDS.with(|map| {
                    map.borrow_mut().insert(id, bounds);
                });
            }
        })
        .child(button)
}

/// Returns the `Anchor::TopRight` point for the add-tool menu in `window` (`align="end" sideOffset={6}`).
pub fn add_tool_anchor(window: &Window) -> Option<Point<Pixels>> {
    let id = window.window_handle().window_id();
    let bounds = ADD_TOOL_BOUNDS.with(|map| map.borrow().get(&id).copied())?;
    Some(point(bounds.right(), bounds.bottom() + px(MENU_GAP_PX)))
}

/// Renders the button and, while `open`, its menu.
pub fn render_more_menu(open: bool, theme: &Theme, handler: &ActionHandler) -> Div {
    let toggle = OverviewAction::ToggleMore;
    let button = icon_button(
        "overview-more",
        Icon::MoreHorizontal,
        MORE_ICON_PX,
        PANEL_TOOL_BUTTON_PX,
        theme,
    )
    .debug_selector(|| "overview-more".to_owned())
    .on_click(on_click_action(handler, toggle));
    let root = div()
        .flex_none()
        .relative()
        .child(menu_nav::track_trigger("overview-more-menu", button));
    root.when(open, |el| el.child(menu(theme, handler)))
}

fn menu(theme: &Theme, handler: &ActionHandler) -> Deferred {
    let hover = theme.floating_hover();
    let hide = menu_row_base(theme)
        .id("overview-more-hide")
        .debug_selector(|| "overview-more-hide".to_owned())
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(on_click_action(handler, OverviewAction::Close))
        .child(icon(
            Icon::SidebarRight,
            MENU_ICON_PX,
            theme.text_tertiary(),
        ))
        .child(s::TITLEBAR_HIDE_RIGHT_SIDEBAR);
    let hide = menu_nav::item(
        "overview-more-menu",
        s::TITLEBAR_HIDE_RIGHT_SIDEBAR,
        hover,
        menu_nav::weak_action(handler, OverviewAction::Close),
        hide,
    );
    let outside = handler.clone();
    let surface = menu_surface(theme)
        .id("overview-more-menu")
        .debug_selector(|| "overview-more-menu".to_owned())
        .occlude()
        .on_mouse_down_out(move |_, window, cx| {
            // A press on the button itself must not close the menu and open it again.
            cx.stop_propagation();
            outside(OverviewAction::ToggleMore, window, cx);
        })
        .child(hide);
    let menu = anchored()
        .anchor(Anchor::TopRight)
        .offset(point(px(0.0), px(MENU_GAP_PX)))
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
        .child(menu_nav::shell("overview-more-menu", surface));
    // A zero-size anchor point on the button's corner.
    let corner = div().absolute().right_0().bottom_0().size_0();
    z_order::deferred_layer(corner.child(menu), z_order::POPOVER)
}
