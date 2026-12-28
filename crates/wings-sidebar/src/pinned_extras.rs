//! The Pinned section's details toggle and resize handle.

use std::borrow::Cow;
use std::rc::Rc;
use wings_ui::scale::{design, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AppContext, Context, Div, DragMoveEvent, Empty, InteractiveElement, IntoElement, ParentElement,
    Render, Role, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::model::{ChatRowModel, SidebarAction, SidebarActionHandler, SidebarState};
use crate::scroll_focus::observe_row;
use crate::sidebar_layout::{LayoutAction, PINNED_HEIGHT};
use crate::tip::tip;

/// Share of the column Pinned takes at most until it is dragged.
pub(crate) const PINNED_MAX_HEIGHT_FRACTION: f32 = 0.45;
const SECTION_GROUP: &str = "sidebar-pinned-section";
const HANDLE_HEIGHT_PX: f32 = 7.0;
const HANDLE_LINE_PX: f32 = 1.0;
/// One row, for the arrow keys.
const KEY_STEP_PX: f32 = 28.0;

struct ResizePins;

impl Render for ResizePins {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Pinned rows without their agent while details are hidden.
pub(crate) fn rows<'a>(
    state: &SidebarState,
    rows: Cow<'a, [ChatRowModel]>,
) -> Cow<'a, [ChatRowModel]> {
    if !state.layout.pins_compact {
        return rows;
    }
    let mut rows = rows.into_owned();
    for row in &mut rows {
        row.agent_label = None;
    }
    Cow::Owned(rows)
}

fn details_toggle(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let hidden = state.layout.pins_compact;
    let label = if hidden {
        strings::SIDEBAR_SHOW_PINNED_DETAILS
    } else {
        strings::SIDEBAR_HIDE_PINNED_DETAILS
    };
    let (hover, ring) = (theme.sidebar_hover(), theme.focus_ring());
    let toggle = Rc::clone(handler);
    let button = div()
        .id("sidebar-pinned-details")
        .debug_selector(|| "sidebar-pinned-details".to_owned())
        .flex_none()
        .size(px(spacing::PORTAL_TARGET_MIN))
        // Out of the heading's flow, so the heading keeps its width.
        .ml(px(-spacing::PORTAL_TARGET_MIN))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .focus(move |s| s.opacity(1.0).border_color(ring))
        .timed_tooltip(TipKind::Instant, tip(label, theme))
        .on_click(move |_, window, cx| {
            // The heading under it would fold the section.
            cx.stop_propagation();
            let action = LayoutAction::TogglePinDetails;
            toggle(SidebarAction::Layout(action), window, cx);
        })
        .child(icon(
            if hidden { Icon::EyeOff } else { Icon::Eye },
            spacing::PORTAL_ICON_SIZE,
            theme.sidebar_meta(),
        ));
    if hidden {
        button
    } else {
        button
            .opacity(0.0)
            .group_hover(SECTION_GROUP, |s| s.opacity(1.0))
    }
}

/// The Pinned heading with its details toggle at the end.
pub(crate) fn heading(
    toggle: impl IntoElement,
    state: Option<&SidebarState>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .child(div().flex_1().min_w_0().child(toggle))
        .children(state.map(|state| details_toggle(state, theme, handler)))
}

/// Applies the dragged height to `section` and adds the handle under it.
pub(crate) fn resizable(
    section: Div,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let height = state.layout.pins_height;
    let section = section.w_full().flex_shrink(1.0).max_h_full();
    let set = |handler: &SidebarActionHandler| {
        let handler = Rc::clone(handler);
        move |height: Option<f32>, window: &mut Window, cx: &mut gpui::App| {
            let action = LayoutAction::SetPinsHeight(height);
            handler(SidebarAction::Layout(action), window, cx);
        }
    };
    let (drag, reset, keys) = (set(handler), set(handler), set(handler));
    let ring = theme.focus_ring();
    let line = theme.border_floating();
    let handle = div()
        .id("sidebar-pinned-resize")
        .debug_selector(|| "sidebar-pinned-resize".to_owned())
        .group("sidebar-pinned-resize")
        // Centered in the gap under the section, and takes no room of its own.
        .relative()
        .top(px(
            (spacing::PORTAL_SIDEBAR_SECTION_GAP - HANDLE_HEIGHT_PX) / 2.0
        ))
        .mb(px(-HANDLE_HEIGHT_PX))
        .flex_none()
        .w_full()
        .h(px(HANDLE_HEIGHT_PX))
        .flex()
        .items_center()
        .cursor_row_resize()
        .role(Role::Splitter)
        .aria_label(strings::SIDEBAR_PINNED)
        .tab_index(0)
        .on_drag(ResizePins, |_, _, _, cx| cx.new(|_| ResizePins))
        .on_click(move |event, window, cx| {
            if event.click_count() == 2 {
                reset(None, window, cx);
            }
        })
        .on_key_down(move |event, window, cx| {
            let from = height.unwrap_or(*PINNED_HEIGHT.start() * 3.0);
            let next = match event.keystroke.key.as_str() {
                "up" => Some(from - KEY_STEP_PX),
                "down" => Some(from + KEY_STEP_PX),
                "home" => Some(*PINNED_HEIGHT.start()),
                "escape" | "delete" => None,
                _ => return,
            };
            cx.stop_propagation();
            keys(next, window, cx);
        })
        .child(
            div()
                .w_full()
                .h(px(HANDLE_LINE_PX))
                .bg(theme.transparent())
                .group_hover("sidebar-pinned-resize", move |s| s.bg(line)),
        )
        .focus(move |s| s.border_1().border_color(ring));
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_shrink(1.0)
        .w_full()
        .min_w_0()
        .min_h_0()
        .map(|el| match height {
            Some(height) => el.max_h(px(height)),
            None => el.max_h(relative(PINNED_MAX_HEIGHT_FRACTION)),
        })
        .group(SECTION_GROUP)
        .on_drag_move::<ResizePins>(move |event: &DragMoveEvent<ResizePins>, window, cx| {
            let top = event.bounds.top();
            drag(Some(design(event.event.position.y - top)), window, cx);
        })
        .child(section)
        .child(observe_row("focus-pinned-resize".into(), handle))
}
