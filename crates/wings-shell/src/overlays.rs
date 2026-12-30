//! Deferred Portal shell overlays: command palette and bottom-right toast stack.
//! Floating surfaces go through `wings_ui::focus` and `z_order::deferred_layer` with `.occlude()`.

use gpui::{
    Anchor, AnyElement, App, Deferred, Div, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Pixels, SharedString, Size, Stateful,
    StatefulInteractiveElement, Styled, Window, accesskit::Role, anchored, div, point,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::MENU_ROW_MIN_HEIGHT;
use wings_ui::scale::{design, px};
use wings_ui::z_order;

pub use crate::command_palette::{
    COMMAND_PALETTE_MAX_WIDTH, COMMAND_PALETTE_TOP_OFFSET, render_command_palette,
    render_command_palette_with_input,
};
use crate::model::{ShellAction, ShellActionHandler, ShellState, ToastItem};
use crate::toast_actions::render_toast_actions;
use crate::toast_deck::render_toast_detail;

#[path = "notification_tray.rs"]
mod notification_tray;

pub use notification_tray::{
    HERMES_MOBILE_URL, NOTIF_CMD_CLOSE, NOTIF_CMD_INTRODUCTION, NOTIF_CMD_MARK_ALL_READ,
    NOTIF_CMD_PREFIX, NOTIFICATION_TRAY_PADDING, NOTIFICATION_TRAY_WIDTH,
    build_notification_tray_surface, notif_activate_command, notif_dismiss_command,
    render_notification_tray,
};

#[path = "overlays_viewport.rs"]
mod viewport;

#[cfg(test)]
use viewport::clamp_rect_delta;
use viewport::{ViewportClamped, effective_margin, finite_non_neg_inset};

pub(crate) const STATUS_BAR_MENU_CHROME_HEIGHT: f32 = 192.0;
pub(crate) const STATUS_BAR_MENU_LIST_DEFAULT_MAX_HEIGHT: f32 = 288.0;

pub(crate) fn status_bar_menu_list_max_height(viewport_h: f32, open: bool) -> f32 {
    if !viewport_h.is_finite() || viewport_h <= 0.0 {
        return STATUS_BAR_MENU_LIST_DEFAULT_MAX_HEIGHT;
    }
    use crate::status_bar as sb;
    let base = if open {
        sb::STATUS_BAR_BAND_HEIGHT
    } else {
        sb::STATUS_BAR_MENU_MARGIN
    };
    let pad = base + sb::STATUS_BAR_MENU_GAP + sb::STATUS_BAR_MENU_MARGIN;
    (viewport_h - pad - STATUS_BAR_MENU_CHROME_HEIGHT).max(MENU_ROW_MIN_HEIGHT)
}

pub(crate) fn status_bar_menu_viewport_heights(viewport_h: f32, open: bool) -> (f32, f32) {
    use crate::status_bar as sb;
    let max_list_h = status_bar_menu_list_max_height(viewport_h, open);
    let est_h = sb::estimated_status_bar_menu_height(sb::STATUS_BAR_ITEMS.len());
    (
        max_list_h,
        est_h.min(max_list_h + STATUS_BAR_MENU_CHROME_HEIGHT),
    )
}

pub(crate) fn clamp_to_viewport(margin: f32, content: impl IntoElement) -> AnyElement {
    ViewportClamped::wrap(margin, content).into_any_element()
}

pub(crate) fn lazy_in_viewport(
    build: impl FnOnce(Size<Pixels>, Option<Pixels>) -> AnyElement + 'static,
) -> AnyElement {
    ViewportClamped::lazy(build).into_any_element()
}

pub(crate) fn viewport_effective_margin(base: f32, inset: Option<Pixels>) -> f32 {
    effective_margin(base, inset)
}

fn render_viewport_status_bar_menu(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    let Some(anchor) = state
        .status_bar_menu
        .filter(|(x, y)| x.is_finite() && y.is_finite())
    else {
        return Vec::new();
    };
    let close = ShellAction::RunCommand(crate::status_bar::STATUS_BAR_CMD_CLOSE.to_owned());
    let z = z_order::POPOVER_BACKDROP;
    let backdrop = transparent_dismiss_backdrop(z, true, close, theme, on_action);
    let surface = crate::status_bar::build_status_bar_menu_surface(state, theme, on_action);
    let open = state.status_bar_open;
    // Clamp in a single round-1 deferred element (nesting `Deferred` pushes hitboxes past peers).
    let menu = ViewportClamped::lazy(move |vp, _| {
        use crate::status_bar as sb;
        let (vw, vh) = (design(vp.width), design(vp.height));
        let (_, capped_h) = status_bar_menu_viewport_heights(vh, open);
        let sz = (sb::STATUS_BAR_MENU_WIDTH, capped_h);
        let (lx, by) = sb::clamp_status_bar_menu_anchor(anchor, sz, (vw, vh), open);
        let m = sb::STATUS_BAR_MENU_MARGIN;
        anchored()
            .anchor(Anchor::BottomLeft)
            .position(point(px(lx), px(by)))
            .snap_to_window_with_margin(px(m))
            .child(ViewportClamped::wrap(m, div().occlude().child(surface)))
            .into_any_element()
    });
    vec![
        backdrop,
        z_order::deferred_layer(menu, z_order::POPOVER + 1),
    ]
}

/// Renders all open shell-level popovers (status bar menu, notification tray, and tab menu).
pub fn render_shell_popovers(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    render_dock_popovers(state, theme, on_action, None, None, 0.0)
}

pub(crate) fn render_dock_popovers(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
    dock: Option<crate::frame::Dock>,
    tab_list_input: Option<gpui::AnyElement>,
    menu_y_offset: f32,
) -> Vec<Deferred> {
    let mut layers = if state.open_chip_menu().is_some() {
        crate::chip_menu::render_chip_menu(state, theme, on_action)
    } else {
        render_viewport_status_bar_menu(state, theme, on_action)
    };
    let menu = match dock {
        Some(dock) => crate::tab_bar::render_dock_menu(
            state,
            theme,
            on_action,
            Some(dock),
            tab_list_input,
            menu_y_offset,
        ),
        None => crate::tab_bar::render_tab_menu(state, theme, on_action),
    };
    let extra = render_notification_tray(state, theme, on_action)
        .into_iter()
        .chain(menu)
        .chain(crate::empty_menu::render(state, theme, on_action))
        .chain(crate::guidance_dialog::render(state, theme, on_action));
    layers.extend(extra.flatten());
    layers
}

/// Edge inset for the bottom-right toast stack (`1rem` / `16px`, `519585b` `portal-shell.css:1665`).
pub const TOAST_EDGE_INSET: f32 = 16.0;
/// Outer width of `.hermes-toast-region` (`24rem` / `384px`, `519585b` `notifications.tsx:202`).
pub const TOAST_REGION_WIDTH: f32 = 384.0;
/// Inner padding of `.hermes-toast-region` (`p-1` / `4px`, yielding a `376px` card).
pub const TOAST_REGION_PADDING: f32 = 4.0;
/// Vertical gap between `.hermes-toast-region` and its floor anchor (`0.75rem` / `12px`, `portal-shell.css:1666`).
pub const TOAST_FLOOR_GAP: f32 = 12.0;
/// Below the title band.
const TOAST_TOP_INSET: f32 = 56.0;

/// Stops bubble-phase mouse-down propagation from floating overlay surfaces so
/// presses inside a popover, menu, or modal never reach its dismiss backdrop.
pub(crate) fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

/// Renders a transparent full-viewport occluding backdrop that dispatches
/// `action` on primary click (and optionally secondary click).
pub(crate) fn transparent_dismiss_backdrop(
    priority: usize,
    dismiss_on_right_click: bool,
    action: ShellAction,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Deferred {
    let left_handler = on_action.clone();
    let left_action = action.clone();
    z_order::deferred_layer(
        div()
            .absolute()
            .inset_0()
            .bg(theme.transparent())
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                left_handler(left_action.clone(), window, cx);
            })
            .when(dismiss_on_right_click, move |el| {
                let right_handler = on_action.clone();
                let right_action = action;
                el.on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    cx.stop_propagation();
                    right_handler(right_action.clone(), window, cx);
                })
            }),
        priority,
    )
}

fn render_toast_body(body: String, theme: &Theme) -> Div {
    // `28e866ada7` `alert.tsx:55` (`text-muted-foreground [&_p]:leading-relaxed` = 12 * 1.625 =
    // 19.5px); `min_h(20)` matches Chromium's ceil'd single-line height (`62px` card, `y=673..734`).
    let mut b = div().min_h(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE));
    b = b.text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE));
    b = b.line_height(relative(1.625));
    b = b.font_weight(Theme::weight_display());
    b.text_color(theme.text_muted()).child(body)
}

fn render_toast_dismiss(
    index: usize,
    dismiss_id: String,
    theme: &Theme,
    handler: ShellActionHandler,
) -> Stateful<Div> {
    // `28e866ada7` `notifications.tsx:354-366` (`icon-xs`, `text-muted-foreground`), `pixel-icon.css:5-8`.
    let (hbg, abg, fg) = (
        theme.control_hover(),
        theme.control_pressed(),
        theme.text_muted(),
    );
    let id = SharedString::from(format!("portal-toast-dismiss-{index}-{dismiss_id}"));
    let mut b = div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center();
    b = b.size(px(24.0)).rounded(px(radius::PORTAL_RADIUS_CONTROL));
    b = b.bg(theme.transparent()).text_color(fg).cursor_pointer();
    b = b.hover(move |s| s.bg(hbg)).active(move |s| s.bg(abg));
    b = b
        .role(Role::Button)
        .aria_label(strings::NOTIFICATIONS_DISMISS);
    b = b.tab_index(0).on_click(move |_, w, cx| {
        cx.stop_propagation();
        handler(ShellAction::DismissToast(dismiss_id.clone()), w, cx);
    });
    b.child(icon(Icon::Close, 14.0, fg))
}

pub(crate) fn render_toast_row(
    index: usize,
    toast: &ToastItem,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let dismiss_id = toast.id.clone();
    let handler = on_action.clone();
    // Matches `28e866ada7` `components/notifications.tsx:37-42` (`tone` table).
    let (glyph, glyph_color) = match toast.tone {
        crate::model::ToastTone::Neutral => (Icon::Info, theme.text_muted()),
        crate::model::ToastTone::Success => (Icon::CheckboxOn, theme.text_brand()),
        crate::model::ToastTone::Warning => (Icon::Warning, theme.text_brand()),
        crate::model::ToastTone::Danger => (Icon::Error, theme.status_danger()),
    };

    // Matches `28e866ada7` `portal-floating.css:442-451`, `alert.tsx:7`, `notifications.tsx:292-367`.
    let mut row = div().w_full().flex().items_start().gap(px(12.0));
    row = row.pl(px(16.0)).pr(px(10.0)).py(px(12.0));
    row = row
        .font_family(wings_ui::faces::body())
        .bg(theme.elevated());
    row = row.rounded(px(radius::PORTAL_RADIUS_FLOATING)).border_1();
    row = row.border_color(theme.border_floating()).occlude();
    row = row.shadow(theme.shadow_floating());
    // `notifications.tsx:292` `marginTop: '0.42ch'` (~3px at 12px Mona Sans).
    let g = icon(glyph, spacing::PORTAL_ICON_SIZE, glyph_color);
    let lead = div().flex_none().pt(px(3.0)).child(g);
    let mut title = div().min_h(px(16.0)).text_color(theme.text_primary());
    title = title.text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE));
    title = title.line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE));
    title = title.font_weight(Theme::weight_medium());
    let title = title.child(toast.title.clone());
    let mut col = div().flex_1().min_w_0().flex().flex_col().child(title);
    col = col.when_some(toast.message.clone(), |el, b| {
        el.child(render_toast_body(b, theme))
    });
    let act = render_toast_actions(index, toast, theme, on_action);
    let act = act.map(|a| {
        a.mt(px(6.0))
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
    });
    let col = col
        .children(render_toast_detail(toast, theme, on_action))
        .children(act);
    row.on_any_mouse_down(stop_mouse_down)
        .child(lead)
        .child(col)
        .when(toast.dismissible, |el| {
            let btn = render_toast_dismiss(index, dismiss_id, theme, handler);
            let btn = div().flex_none().ml_auto().mr(px(-4.0)).child(btn);
            el.child(btn.on_mouse_down(MouseButton::Left, stop_mouse_down))
        })
}

/// Computes `(right_inset_px, bottom_inset_px)` for `.hermes-toast-region` (`portal-shell.css:1663-1681`).
pub(crate) fn toast_region_insets(
    status_bar_open: bool,
    has_overview: bool,
    overview_width: f32,
    floor_height: Option<f32>,
) -> (f32, f32) {
    let ov = has_overview
        .then_some(overview_width)
        .map_or(0.0, finite_non_neg_inset);
    let workspace_right = spacing::PORTAL_WORKSPACE_INSET_END + 1.0 + ov;
    let default_floor = if status_bar_open {
        crate::status_bar::STATUS_BAR_BAND_HEIGHT
    } else {
        spacing::PORTAL_WORKSPACE_INSET_BOTTOM
    };
    let floor = floor_height
        .filter(|h| h.is_finite() && *h >= 0.0)
        .unwrap_or(default_floor);
    (workspace_right + TOAST_EDGE_INSET, floor + TOAST_FLOOR_GAP)
}

fn toast_stack_max_height(viewport_h: f32, bottom_inset: f32, margin: f32) -> f32 {
    (finite_non_neg_inset(viewport_h)
        - finite_non_neg_inset(bottom_inset)
        - finite_non_neg_inset(margin))
    .max(0.0)
}

/// Pins what `build` returns for the height it may take to the window's end corner, at the top or
/// at the bottom.
pub(crate) fn place_toasts(
    insets: impl FnOnce(f32) -> (f32, f32) + 'static,
    at_top: bool,
    build: impl FnOnce(f32) -> AnyElement + 'static,
) -> Deferred {
    let lazy = ViewportClamped::lazy(move |vp, _| {
        let (raw_r, raw_b) = insets(design(vp.width));
        let (r, b) = (finite_non_neg_inset(raw_r), finite_non_neg_inset(raw_b));
        let body = ViewportClamped::new(TOAST_EDGE_INSET, move |vp, ins| {
            let m = effective_margin(TOAST_EDGE_INSET, ins);
            build(toast_stack_max_height(design(vp.height), b, m))
        });
        let el = div().absolute().right(px(r));
        let el = if at_top {
            el.top(px(TOAST_TOP_INSET))
        } else {
            el.bottom(px(b))
        };
        el.w(px(TOAST_REGION_WIDTH)).child(body).into_any_element()
    });
    z_order::deferred_layer(lazy, z_order::TOAST)
}

#[cfg(test)]
#[path = "overlays_tests.rs"]
mod tests;
