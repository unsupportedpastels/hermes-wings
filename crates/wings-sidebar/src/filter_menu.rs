//! Portal sidebar filter funnel trigger, deferred dropdown menu, and active filter bar.
//!
//! Mirrors `28e866ada7` `apps/desktop/src/app/chat/sidebar/portal/portal-filter-menu.tsx`,
//! `portal-sidebar-head.tsx:91-118`, and `portal-sidebar.css:100-145`.

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, AnyElement, AnyView, App, AppContext, Bounds, Context, Deferred, Div, Entity,
    FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, Render, RenderOnce, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_CHECK_SIZE_PX, MENU_PADDING, MENU_ROW_MIN_HEIGHT, MENU_VIEWPORT_MARGIN,
    deferred_attached_menu, deferred_menu, menu_heading, menu_row, menu_row_base, menu_surface,
};
use wings_ui::z_order;

use crate::context_menu::{build_context_menu_separator, resolved_context_menu_max_height};
use crate::filter::{SidebarFilterState, SidebarOrdering, SidebarStatusBucket};
#[cfg(test)]
use crate::model::SidebarState;
use crate::model::{SidebarAction, SidebarActionHandler, on_click_action};
use crate::state::render_flags::SidebarRenderFlags;

/// Horizontal gap between filter and search buttons (`gap-1`, `portal-sidebar-head.tsx:91`).
pub(crate) const HEAD_ACTIONS_GAP_PX: f32 = 4.0;
/// Minimum dropdown width (`min-w-52` = `13rem` = `208px`, `portal-filter-menu.tsx:124`).
pub(crate) const FILTER_MENU_MIN_WIDTH_PX: f32 = 208.0;
const FILTER_MENU_OFFSET_Y_PX: f32 = 4.0;
const FILTER_MENU_STATE_KEY: &str = "portal-sidebar-filter-menu-state";
const STATUS_DOT_ACTIVE_PX: f32 = 6.0;
const STATUS_DOT_IDLE_PX: f32 = 4.0;
const MENU_DARK_BORDER_Y_PX: f32 = 2.0;

pub(crate) struct FilterMenuUiState {
    trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    was_open: bool,
}

struct FilterTooltip {
    theme: Theme,
}

impl Render for FilterTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        filter_tooltip_surface(&self.theme)
    }
}

pub(crate) fn filter_tooltip_surface(theme: &Theme) -> Div {
    div()
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(strings::SIDEBAR_FILTER_FILTERS)
}

fn filter_tooltip(theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| FilterTooltip { theme }).into()
}

fn is_valid_bounds(r: &Bounds<Pixels>) -> bool {
    let [x, y, w, h] = [r.origin.x, r.origin.y, r.size.width, r.size.height].map(design);
    [x, y, w, h, x + w, y + h].into_iter().all(f32::is_finite) && w >= 0.0 && h >= 0.0
}

fn bounds_contains_point(r: Bounds<Pixels>, p: Point<Pixels>) -> bool {
    let [x, y] = [p.x, p.y].map(design);
    let [ox, oy, w, h] = [r.origin.x, r.origin.y, r.size.width, r.size.height].map(design);
    is_valid_bounds(&r)
        && x.is_finite()
        && y.is_finite()
        && x >= ox
        && x < ox + w
        && y >= oy
        && y < oy + h
}

fn is_escape_keystroke(event: &KeyDownEvent) -> bool {
    let m = event.keystroke.modifiers;
    event.keystroke.key == "escape"
        && !m.control
        && !m.alt
        && !m.shift
        && !m.platform
        && !m.function
}

fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

fn restore_previous_focus(ui: &Entity<FilterMenuUiState>, window: &mut Window, cx: &mut App) {
    let restore = ui.update(cx, |s, _| Some((s.focus.clone(), s.previous_focus.take())));
    if let Some((focus, Some(prev))) = restore
        && focus.is_focused(window)
    {
        window.focus(&prev, cx);
    }
}

/// Builds the 30x30px filter funnel toggle button (`portal-sidebar.css:100-122`).
pub(crate) fn render_filter_toggle(active: bool, theme: &Theme) -> Stateful<Div> {
    let (rest_bg, hover_bg, icon_color) = if active {
        (
            theme.sidebar_press(),
            theme.sidebar_press(),
            theme.text_primary(),
        )
    } else {
        (
            theme.sidebar_action(),
            theme.sidebar_hover(),
            theme.text_secondary(),
        )
    };
    let press_bg = theme.sidebar_press();
    let tip_theme = *theme;
    div()
        .id("sidebar-filter-toggle")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(spacing::PORTAL_SIDEBAR_SEARCH_BUTTON))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(rest_bg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .debug_selector(|| "portal-sidebar-filter-toggle".to_owned())
        .tooltip(move |_, cx| filter_tooltip(tip_theme, cx))
        .child(icon(Icon::Filter, spacing::PORTAL_ICON_SIZE, icon_color))
}

fn ordering_icon(ordering: SidebarOrdering) -> Icon {
    // Matches `portal-filter-menu.tsx:93-97` (`pixel-icons.ts:183,227,240,361,407`).
    match ordering {
        SidebarOrdering::Updated => Icon::Clock,
        SidebarOrdering::Created => Icon::Plus,
        SidebarOrdering::Status => Icon::Activity,
        SidebarOrdering::Tokens => Icon::Hash,
        SidebarOrdering::Cost => Icon::CreditCard,
    }
}

fn render_status_dot_slot(bucket: SidebarStatusBucket, theme: &Theme) -> Div {
    // Mirrors `session-status-dot.tsx:26-84` and `portal-filter-menu.tsx:99-105`.
    let mark = match bucket {
        SidebarStatusBucket::NeedsInput => div()
            .size(px(STATUS_DOT_ACTIVE_PX))
            .rounded_full()
            .bg(theme.status_warning()),
        SidebarStatusBucket::Working => div()
            .size(px(STATUS_DOT_ACTIVE_PX))
            .rounded_full()
            .bg(theme.text_brand()),
        SidebarStatusBucket::Unread => div()
            .size(px(STATUS_DOT_ACTIVE_PX))
            .rounded_full()
            .bg(theme.status_success()),
        SidebarStatusBucket::Draft => div()
            .size(px(STATUS_DOT_ACTIVE_PX))
            .rounded_full()
            .border_1()
            .border_color(theme.text_quaternary()),
        SidebarStatusBucket::Idle => div()
            .size(px(STATUS_DOT_IDLE_PX))
            .rounded_full()
            .bg(theme.text_muted()),
    };
    div()
        .flex_none()
        .size(px(spacing::PORTAL_ICON_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .child(mark)
}

fn render_status_row(
    bucket: SidebarStatusBucket,
    checked: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    let check_color = theme.text_primary();
    let key = bucket.key();
    menu_row_base(theme)
        .id(SharedString::from(format!("sidebar-filter-status-{key}")))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(move || format!("sidebar-filter-status-{key}"))
        .on_click(on_click_action(
            handler,
            SidebarAction::ToggleStatusFilter(bucket),
        ))
        .child(render_status_dot_slot(bucket, theme))
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .child(SharedString::new_static(bucket.label())),
        )
        .when(checked, |el| {
            el.child(
                div()
                    .flex_none()
                    .ml_auto()
                    .pl(px(8.0))
                    .flex()
                    .items_center()
                    .child(icon(Icon::Check, MENU_CHECK_SIZE_PX, check_color)),
            )
        })
}

/// Builds the floating filter dropdown surface (`portal-filter-menu.tsx:124-199`).
pub(crate) fn build_filter_menu_surface(
    filter: &SidebarFilterState,
    has_cost: bool,
    messaging_eligible: bool,
    max_height_px: f32,
    theme: &Theme,
    ui: Option<Entity<FilterMenuUiState>>,
    handler: &SidebarActionHandler,
) -> Div {
    let customized = filter.is_customized(messaging_eligible);
    let mut orderings = vec![
        SidebarOrdering::Updated,
        SidebarOrdering::Created,
        SidebarOrdering::Status,
        SidebarOrdering::Tokens,
    ];
    if has_cost || filter.ordering == SidebarOrdering::Cost {
        orderings.push(SidebarOrdering::Cost);
    }

    let mid = "sidebar-filter-menu";
    let hover_bg = theme.floating_hover();
    let wrap = |label: &'static str, action: SidebarAction, el: Stateful<Div>| {
        let h = Rc::clone(handler);
        wings_ui::menu_nav::item(
            mid,
            label,
            hover_bg,
            move |w, cx| h(action.clone(), w, cx),
            el,
        )
    };
    let mut items = div()
        .w_full()
        .min_w_0()
        .px(px(MENU_PADDING))
        .flex()
        .flex_col()
        .child(menu_heading(strings::SIDEBAR_FILTER_ORDERING, theme));

    for ordering in orderings {
        let key = ordering.key();
        let checked = filter.ordering == ordering;
        let act = SidebarAction::SetSidebarOrdering(ordering);
        let r = menu_row(
            SharedString::from(format!("sidebar-filter-order-{key}")),
            ordering.label(),
            Some(ordering_icon(ordering)),
            checked,
            theme,
        )
        .debug_selector(move || format!("sidebar-filter-order-{key}"))
        .on_click(on_click_action(handler, act.clone()));
        items = items.child(wrap(ordering.label(), act, r));
    }

    items = items
        .child(build_context_menu_separator(theme))
        .child(menu_heading(strings::SIDEBAR_FILTER_STATUS, theme));

    for &bucket in SidebarStatusBucket::ALL {
        let checked = filter.status_filter.contains(&bucket);
        let r = render_status_row(bucket, checked, theme, handler);
        items = items.child(wrap(
            bucket.label(),
            SidebarAction::ToggleStatusFilter(bucket),
            r,
        ));
    }

    let archived_row = menu_row(
        "sidebar-filter-archived",
        strings::SIDEBAR_FILTER_ARCHIVED,
        Some(Icon::Archive),
        filter.show_archived,
        theme,
    )
    .debug_selector(|| "sidebar-filter-archived".to_owned())
    .on_click(on_click_action(handler, SidebarAction::ToggleShowArchived));
    items = items.child(build_context_menu_separator(theme)).child(wrap(
        strings::SIDEBAR_FILTER_ARCHIVED,
        SidebarAction::ToggleShowArchived,
        archived_row,
    ));

    if messaging_eligible {
        let msg_row = menu_row(
            "sidebar-filter-hide-messaging",
            strings::SIDEBAR_FILTER_HIDE_MESSAGING_CHATS,
            None,
            filter.hide_messaging,
            theme,
        )
        .debug_selector(|| "sidebar-filter-hide-messaging".to_owned())
        .on_click(on_click_action(handler, SidebarAction::ToggleHideMessaging));
        items = items
            .child(build_context_menu_separator(theme))
            .child(menu_heading(strings::SIDEBAR_FILTER_SOURCE, theme))
            .child(wrap(
                strings::SIDEBAR_FILTER_HIDE_MESSAGING_CHATS,
                SidebarAction::ToggleHideMessaging,
                msg_row,
            ));
    }

    if customized {
        let reset_handler = Rc::clone(handler);
        let reset_ui = ui.clone();
        let reset_row = menu_row(
            "sidebar-filter-reset",
            strings::SIDEBAR_FILTER_RESET_TO_DEFAULTS,
            None,
            false,
            theme,
        )
        .debug_selector(|| "sidebar-filter-reset".to_owned())
        .on_click(move |_, window, cx| {
            if let Some(ref ui_state) = reset_ui {
                restore_previous_focus(ui_state, window, cx);
            }
            reset_handler(SidebarAction::ResetSidebarFilters, window, cx);
        });
        let nav_reset_h = Rc::clone(handler);
        let nav_reset_ui = ui.clone();
        items = items
            .child(build_context_menu_separator(theme))
            .child(wings_ui::menu_nav::item(
                mid,
                strings::SIDEBAR_FILTER_RESET_TO_DEFAULTS,
                hover_bg,
                move |window, cx| {
                    if let Some(ref ui_state) = nav_reset_ui {
                        restore_previous_focus(ui_state, window, cx);
                    }
                    nav_reset_h(SidebarAction::ResetSidebarFilters, window, cx);
                },
                reset_row,
            ));
    }

    let border_y = if theme.is_dark() {
        MENU_DARK_BORDER_Y_PX
    } else {
        0.0
    };
    let outer_max_h = if max_height_px.is_finite() {
        max_height_px.max(MENU_ROW_MIN_HEIGHT)
    } else {
        MENU_ROW_MIN_HEIGHT * 12.0
    };
    let scroll_max_h = (outer_max_h - border_y).max(MENU_ROW_MIN_HEIGHT);
    // Keep `overflow_y_scroll()` on a block container wrapping the inner flex column.
    let scroll = div()
        .mx(px(-MENU_PADDING))
        .my(px(-MENU_PADDING))
        .min_w_0()
        .min_h_0()
        .child(wings_ui::menu_nav::scroll_box(
            mid,
            "sidebar-filter-menu-scroll",
            scroll_max_h,
            div().py(px(MENU_PADDING)).child(items),
        ));

    let mut surface = menu_surface(theme)
        .min_w(px(FILTER_MENU_MIN_WIDTH_PX))
        .max_h(px(outer_max_h))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .debug_selector(|| "portal-sidebar-filter-menu".to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_mouse_down(MouseButton::Right, stop_mouse_down)
        .child(scroll);

    if let Some(ui_state) = ui {
        let dismiss_handler = Rc::clone(handler);
        surface = surface.on_mouse_down_out(move |event, window, cx| {
            let trigger = ui_state.read(cx).trigger_bounds.get();
            let on_trigger = event.button == MouseButton::Left
                && trigger.is_some_and(|rect| bounds_contains_point(rect, event.position));
            if !on_trigger {
                restore_previous_focus(&ui_state, window, cx);
                dismiss_handler(SidebarAction::DismissFilterMenu, window, cx);
            }
        });
    }
    surface
}

fn wrap_filter_deferred(
    trigger_bounds: Option<Bounds<Pixels>>,
    surface: Div,
    focus: &FocusHandle,
    ui: Entity<FilterMenuUiState>,
    handler: &SidebarActionHandler,
) -> Deferred {
    let esc_handler = Rc::clone(handler);
    let keyed = div()
        .track_focus(focus)
        .on_key_down(move |event, window, cx| {
            if is_escape_keystroke(event) {
                cx.stop_propagation();
                restore_previous_focus(&ui, window, cx);
                esc_handler(SidebarAction::DismissFilterMenu, window, cx);
            } else if wings_ui::menu_nav::handle_key(event, window, cx) {
                cx.stop_propagation();
            }
        })
        .child(wings_ui::menu_nav::shell("sidebar-filter-menu", surface));
    match trigger_bounds.filter(is_valid_bounds) {
        Some(target) => deferred_attached_menu(
            target,
            Anchor::BottomRight,
            Anchor::TopRight,
            Some(point(px(0.0), px(FILTER_MENU_OFFSET_Y_PX))),
            keyed,
            z_order::POPOVER,
        ),
        None => deferred_menu(keyed, z_order::POPOVER),
    }
}

#[derive(IntoElement)]
struct PortalFilterMenu {
    filter: SidebarFilterState,
    has_cost: bool,
    messaging_eligible: bool,
    theme: Theme,
    handler: SidebarActionHandler,
}

impl RenderOnce for PortalFilterMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ui = window.use_keyed_state(FILTER_MENU_STATE_KEY, cx, |_, cx| FilterMenuUiState {
            trigger_bounds: Rc::new(Cell::new(None)),
            focus: cx.focus_handle(),
            previous_focus: None,
            was_open: false,
        });
        let (bounds_cell, focus, was_open) = {
            let guard = ui.read(cx);
            (
                guard.trigger_bounds.clone(),
                guard.focus.clone(),
                guard.was_open,
            )
        };
        let is_open = self.filter.menu_open;
        if was_open != is_open {
            let current_focus = window.focused(cx).filter(|h| h != &focus);
            ui.update(cx, |s, _| {
                s.was_open = is_open;
                if is_open && s.previous_focus.is_none() {
                    s.previous_focus = current_focus;
                }
            });
            if is_open && !focus.is_focused(window) {
                let focus_target = focus.clone();
                window.defer(cx, move |w, cx| w.focus(&focus_target, cx));
            } else if !is_open {
                restore_previous_focus(&ui, window, cx);
            }
        }

        let customized = self.filter.is_customized(self.messaging_eligible);
        let toggle_ui = ui.clone();
        let toggle_focus = focus.clone();
        let toggle_handler = Rc::clone(&self.handler);
        let trigger = render_filter_toggle(is_open || customized, &self.theme)
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(move |_, window, cx| {
                if is_open {
                    restore_previous_focus(&toggle_ui, window, cx);
                } else {
                    let prev = window.focused(cx).filter(|h| h != &toggle_focus);
                    toggle_ui.update(cx, |s, _| s.previous_focus = prev);
                    window.focus(&toggle_focus, cx);
                }
                toggle_handler(SidebarAction::ToggleFilterMenu, window, cx);
            });

        let record_bounds = bounds_cell.clone();
        let current_bounds = bounds_cell.get();
        div()
            .flex_none()
            .flex()
            .items_center()
            .on_children_prepainted(move |children, window, cx| {
                let next = children.first().copied().filter(is_valid_bounds);
                let prev = record_bounds.replace(next);
                if is_open && prev != next {
                    window.defer(cx, |w, _| w.refresh());
                }
            })
            .child(trigger)
            .when(is_open, |el| {
                let max_h = resolved_context_menu_max_height(
                    design(window.viewport_size().height) - MENU_VIEWPORT_MARGIN,
                    window.client_inset().map(design),
                );
                let surface = build_filter_menu_surface(
                    &self.filter,
                    self.has_cost,
                    self.messaging_eligible,
                    max_h,
                    &self.theme,
                    Some(ui.clone()),
                    &self.handler,
                );
                el.child(wrap_filter_deferred(
                    current_bounds,
                    surface,
                    &focus,
                    ui,
                    &self.handler,
                ))
            })
    }
}

/// Resolves `(has_cost, messaging_eligible)` for the filter menu, invoking scans only when needed.
pub(crate) fn resolve_filter_menu_flags(
    filter: &SidebarFilterState,
    has_cost: impl FnOnce() -> bool,
    has_messaging: impl FnOnce() -> bool,
) -> (bool, bool) {
    let cost = filter.menu_open && has_cost();
    let messaging = (filter.menu_open || filter.hide_messaging) && has_messaging();
    (cost, messaging)
}

/// Resolves messaging eligibility for the active filter bar, skipping scans when default or hidden.
pub(crate) fn resolve_active_filter_messaging(
    filter: &SidebarFilterState,
    has_messaging: impl FnOnce() -> bool,
) -> Option<bool> {
    if *filter == SidebarFilterState::default() {
        return None;
    }
    let eligible = filter.hide_messaging && has_messaging();
    filter.is_customized(eligible).then_some(eligible)
}

fn build_filter_menu_element(
    filter: &SidebarFilterState,
    has_cost: bool,
    messaging_eligible: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    PortalFilterMenu {
        filter: filter.clone(),
        has_cost,
        messaging_eligible,
        theme: *theme,
        handler: Rc::clone(handler),
    }
    .into_any_element()
}

/// Renders the `PortalFilterMenu` trigger and its optional deferred popover.
#[cfg(test)]
pub(crate) fn render_filter_menu(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    let (has_cost, messaging_eligible) = resolve_filter_menu_flags(
        &state.filter,
        || state.has_any_cost(),
        || state.has_any_messaging_source(),
    );
    build_filter_menu_element(&state.filter, has_cost, messaging_eligible, theme, handler)
}

/// Renders the `PortalFilterMenu` reusing precomputed [`SidebarRenderFlags`].
pub(crate) fn render_filter_menu_with_flags(
    filter: &SidebarFilterState,
    flags: SidebarRenderFlags<'_>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> AnyElement {
    let (has_cost, messaging_eligible) =
        resolve_filter_menu_flags(filter, || flags.has_cost, || flags.has_messaging);
    build_filter_menu_element(filter, has_cost, messaging_eligible, theme, handler)
}

/// Renders the compact active filter summary bar when filters or ordering are customized
/// (`portal-filter-menu.tsx:204-263`, `portal-sidebar.css:128-145`).
#[cfg(test)]
pub(crate) fn render_active_filter_bar(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    let eligible =
        resolve_active_filter_messaging(&state.filter, || state.has_any_messaging_source())?;
    Some(build_active_filter_bar(
        &state.filter,
        eligible,
        theme,
        handler,
    ))
}

/// Renders the active filter summary bar reusing precomputed [`SidebarRenderFlags`].
pub(crate) fn render_active_filter_bar_with_flags(
    filter: &SidebarFilterState,
    flags: SidebarRenderFlags<'_>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    let eligible = resolve_active_filter_messaging(filter, || flags.has_messaging)?;
    Some(build_active_filter_bar(filter, eligible, theme, handler))
}

fn build_active_filter_bar(
    filter: &SidebarFilterState,
    eligible: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let summary = filter.summary_parts(eligible).join(" · ");
    let hover_bg = theme.sidebar_hover();
    let hover_ink = theme.text_primary();
    div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_y(px(4.0))
        .gap_x(px(spacing::PORTAL_SPACE_COMPACT))
        .px(px(spacing::PORTAL_SIDEBAR_ACTION_PAD))
        .py(px(spacing::PORTAL_SIDEBAR_CHATS_PAD))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.sidebar_action())
        .text_color(theme.text_secondary())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .debug_selector(|| "portal-sidebar-filter-bar".to_owned())
        .child(div().min_w_0().flex_1().child(SharedString::from(summary)))
        .child(
            div()
                .id("sidebar-filter-bar-reset")
                .flex_none()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
                .debug_selector(|| "portal-sidebar-filter-reset".to_owned())
                .on_click(on_click_action(handler, SidebarAction::ResetSidebarFilters))
                .child(strings::SIDEBAR_FILTER_RESET_TO_DEFAULTS),
        )
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn ordering_icons_match_portal_filter_menu() {
        assert_eq!(ordering_icon(SidebarOrdering::Updated), Icon::Clock);
        assert_eq!(ordering_icon(SidebarOrdering::Created), Icon::Plus);
        assert_eq!(ordering_icon(SidebarOrdering::Status), Icon::Activity);
        assert_eq!(ordering_icon(SidebarOrdering::Tokens), Icon::Hash);
        assert_eq!(ordering_icon(SidebarOrdering::Cost), Icon::CreditCard);
    }
}
