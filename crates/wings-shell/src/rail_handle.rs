//! The rail's edge: drag to resize, click to fold, arrow keys when the keyboard is on it, and the
//! "Release to collapse" preview (`portal-nav-resize-handle`).

use gpui::{
    App, Deferred, Entity, FocusHandle, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, RenderOnce, Role, Styled, Window,
    canvas, div, prelude::FluentBuilder,
};
use gpui::{CursorStyle, StatefulInteractiveElement};
use wings_i18n::rail as copy;
use wings_tokens::generated::{colors, font_size, radius, spacing, z_index};
use wings_ui::scale::{design, px};
use wings_ui::{
    Theme,
    tooltip::{TipKind, TooltipTimingExt as _},
    z_order,
};

use crate::model::{ShellAction, ShellActionHandler, ShellState};
use crate::nav_rail::{RAIL_COLLAPSED_WIDTH, nav_tooltip_surface, text_tooltip};
use crate::rail_size::{RailAction, RailDrag};

pub(crate) const HANDLE_ID: &str = "portal-rail-handle";
/// Width of the strip that takes the pointer, half of it on each side of the edge.
pub(crate) const HANDLE_WIDTH: f32 = 6.0;
const LINE_WIDTH: f32 = 2.0;
const LINE_INSET: f32 = 8.0;
const OUTLINE_INSET: f32 = 6.0;
const PILL_HEIGHT: f32 = 26.0;
/// The pill stays this far from the top and bottom of the rail.
const PILL_EDGE: f32 = 24.0;
const LAYER: usize = z_index::PORTAL_LAYER_NAV_RESIZE as usize;

struct Held {
    focus: FocusHandle,
    pressed: bool,
    /// Escape closed the hint the keyboard had opened.
    hint_closed: bool,
}

#[derive(IntoElement)]
pub(crate) struct RailHandle {
    collapsed: bool,
    width: f32,
    dragging: bool,
    /// Letting go now would fold the rail.
    folding: Option<RailDrag>,
    muted: bool,
    theme: Theme,
    on_action: ShellActionHandler,
}

fn send(
    held: &Entity<Held>,
    on_action: &ShellActionHandler,
    action: RailAction,
    window: &mut Window,
    cx: &mut App,
) {
    held.update(cx, |held, _| {
        held.pressed = !matches!(action, RailAction::Release);
    });
    on_action(ShellAction::Rail(action), window, cx);
}

fn on_key(
    collapsed: bool,
    held: &Entity<Held>,
    on_action: &ShellActionHandler,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let mods = event.keystroke.modifiers;
    if mods.control || mods.platform || mods.alt {
        return;
    }
    let action = match event.keystroke.key.as_str() {
        "enter" | "space" | "[" => ShellAction::ToggleRail,
        "right" => ShellAction::Rail(RailAction::Wider),
        "left" if !collapsed => ShellAction::Rail(RailAction::Narrower),
        "escape" => {
            held.update(cx, |held, cx| {
                held.hint_closed = true;
                cx.notify();
            });
            return;
        }
        _ => return,
    };
    cx.stop_propagation();
    on_action(action, window, cx);
}

impl RenderOnce for RailHandle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            collapsed,
            width,
            dragging,
            folding,
            muted,
            theme,
            on_action,
        } = self;
        let held = window.use_keyed_state(HANDLE_ID, cx, |_, cx| Held {
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            pressed: false,
            hint_closed: false,
        });
        let focus = held.read(cx).focus.clone();
        let focused = focus.is_focused(window) && window.last_input_was_keyboard();
        if !focused && held.read(cx).hint_closed {
            held.update(cx, |held, _| held.hint_closed = false);
        }
        let hint = if collapsed {
            copy::EDGE_HINT_FOLDED
        } else {
            copy::EDGE_HINT_UNFOLDED
        };
        let show_hint = focused && !dragging && !held.read(cx).hint_closed;
        let line = if dragging {
            theme.brand()
        } else {
            theme.transparent()
        };
        let line_hover: Hsla = if muted || dragging {
            line
        } else {
            theme.nav_handle_hover()
        };
        let watch = {
            let (held, on_action) = (held.clone(), on_action.clone());
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    if dragging {
                        window.set_window_cursor_style(CursorStyle::ResizeColumn);
                    }
                    let (moved, handler) = (held.clone(), on_action.clone());
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if !phase.capture() || !moved.read(cx).pressed {
                            return;
                        }
                        // The button may have gone up where this window could not see it.
                        let action = if event.pressed_button == Some(MouseButton::Left) {
                            RailAction::Drag {
                                x: design(event.position.x),
                                y: design(event.position.y),
                            }
                        } else {
                            RailAction::Release
                        };
                        send(&moved, &handler, action, window, cx);
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase.capture()
                            && event.button == MouseButton::Left
                            && held.read(cx).pressed
                        {
                            send(&held, &on_action, RailAction::Release, window, cx);
                        }
                    });
                },
            )
            .size_0()
        };
        let group = HANDLE_ID;
        let ring = theme.focus_ring();
        let (press, leave, keys) = (on_action.clone(), on_action.clone(), on_action);
        let (press_held, key_held) = (held.clone(), held);
        let height = design(window.viewport_size().height);
        let strip = div()
            .id(HANDLE_ID)
            .group(group)
            .debug_selector(|| HANDLE_ID.to_owned())
            .track_focus(&focus)
            .relative()
            .size_full()
            .flex()
            .justify_center()
            .py(px(LINE_INSET - 1.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(theme.transparent())
            .focus_visible(move |s| s.border_color(ring))
            .role(Role::Splitter)
            .aria_label(if collapsed {
                copy::EDGE_NAME_FOLDED
            } else {
                copy::EDGE_NAME_UNFOLDED
            })
            .cursor_col_resize()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                let action = RailAction::Press {
                    x: design(event.position.x),
                    y: design(event.position.y),
                };
                send(&press_held, &press, action, window, cx);
            })
            .when(muted, |el| {
                el.on_hover(move |inside, window, cx| {
                    if !inside {
                        leave(ShellAction::Rail(RailAction::Leave), window, cx);
                    }
                })
            })
            .on_key_down(move |event, window, cx| {
                on_key(collapsed, &key_held, &keys, event, window, cx);
            })
            .when(!dragging && !muted, |el| {
                el.timed_tooltip(TipKind::Default, move |_, cx| text_tooltip(hint, theme, cx))
            })
            .child(
                div()
                    .w(px(LINE_WIDTH))
                    .h_full()
                    .rounded_full()
                    .bg(line)
                    .group_hover(group, move |s| s.bg(line_hover)),
            )
            .child(watch);
        div()
            .relative()
            .size_full()
            .child(strip)
            .when(show_hint, |el| {
                let surface = nav_tooltip_surface(hint, &theme)
                    .debug_selector(|| "portal-rail-handle-hint".to_owned());
                el.child(z_order::deferred_layer(
                    div()
                        .absolute()
                        .top_1_2()
                        .left(px(HANDLE_WIDTH + spacing::PORTAL_SPACE_TIGHT))
                        .child(surface),
                    z_order::POPOVER,
                ))
            })
            .when_some(folding, |el, drag| {
                el.children(preview(drag, width - HANDLE_WIDTH / 2.0, height, &theme))
            })
    }
}

/// The pill's middle, kept clear of the rail's top and bottom.
fn pill_y(y: f32, height: f32) -> f32 {
    let inset = PILL_EDGE.min(height / 2.0).max(0.0);
    let y = if y.is_finite() { y } else { inset };
    y.clamp(inset, (height - inset).max(inset)).round()
}

/// Drawn from the handle's own box, which starts at `left` in the window.
fn preview(drag: RailDrag, left: f32, height: f32, theme: &Theme) -> [Deferred; 2] {
    let outline = theme.token_color(
        "portal-nav-collapse-outline",
        colors::PORTAL_NAV_COLLAPSE_OUTLINE,
    );
    let tint = theme.token_color("portal-nav-collapse-tint", colors::PORTAL_NAV_COLLAPSE_TINT);
    let pill = div()
        .debug_selector(|| "portal-rail-pill".to_owned())
        .h(px(PILL_HEIGHT))
        .flex()
        .items_center()
        .px(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .text_color(theme.text_primary())
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .whitespace_nowrap()
        .child(copy::RELEASE_TO_COLLAPSE);
    [
        z_order::deferred_layer(
            div()
                .absolute()
                .top(px(OUTLINE_INSET))
                .bottom(px(OUTLINE_INSET))
                .left(px(-left))
                .w(px(RAIL_COLLAPSED_WIDTH))
                .border_r_1()
                .border_dashed()
                .border_color(outline)
                .bg(tint),
            LAYER,
        ),
        z_order::deferred_layer(
            div()
                .absolute()
                .top(px(pill_y(drag.y, height) - PILL_HEIGHT / 2.0))
                .left(px(drag.width.round() + spacing::PORTAL_SPACE_TIGHT - left))
                .child(pill),
            z_order::POPOVER,
        ),
    ]
}

/// The rail's edge and its previews, a layer for the shell's root.
pub(crate) fn rail_edge(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Deferred {
    let width = state.rail_width();
    let handle = RailHandle {
        collapsed: state.rail_collapsed,
        width,
        dragging: state.rail.drag.is_some(),
        folding: state.rail.folds_on_release(),
        muted: state.rail.muted,
        theme: *theme,
        on_action: on_action.clone(),
    };
    z_order::deferred_layer(
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(width - HANDLE_WIDTH / 2.0))
            .w(px(HANDLE_WIDTH))
            .child(handle),
        LAYER,
    )
}

#[cfg(test)]
#[path = "rail_handle_tests.rs"]
mod tests;
