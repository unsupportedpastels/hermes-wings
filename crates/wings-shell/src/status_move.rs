//! Moving a chip of the status bar by pointer or keyboard (`SortableStatusChip`).

use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext, Context, DragMoveEvent, Empty, FocusHandle, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, RenderOnce, Role, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::model::{ShellAction, ShellActionHandler, ShellState};
use crate::status_bar::STATUS_BAR_CMD_PREFIX;

/// Puts the chips back in their shipped order.
pub const STATUS_BAR_CMD_RESET_ORDER: &str = "statusbar:reset-order";
/// Puts the lifted chip back.
pub const STATUS_BAR_CMD_CANCEL_MOVE: &str = "statusbar:cancel-move";
const DROP: &str = "statusbar:drop";
const CARRY_LEFT: &str = "statusbar:carry-left";
const CARRY_RIGHT: &str = "statusbar:carry-right";
const LIFT: &str = "lift:";
const PAST_LEFT: &str = "past-left:";
const PAST_RIGHT: &str = "past-right:";

/// Applies a command that moves a chip, or returns `None` for any other command.
pub(crate) fn apply(state: &mut ShellState, cmd: &str) -> Option<bool> {
    let place = |state: &ShellState, id: &str| {
        let shown = state.shown_status_chips();
        shown.iter().position(|at| at == id)
    };
    match cmd {
        STATUS_BAR_CMD_RESET_ORDER => state.status_order.clear(),
        STATUS_BAR_CMD_CANCEL_MOVE => state.status_lift = None,
        DROP => {
            state.drop_status_chip();
        }
        CARRY_LEFT => {
            state.carry_status_chip(-1);
        }
        CARRY_RIGHT => {
            state.carry_status_chip(1);
        }
        _ => {
            let rest = cmd.strip_prefix(STATUS_BAR_CMD_PREFIX)?;
            if let Some(id) = rest.strip_prefix(LIFT) {
                return Some(state.lift_status_chip(id));
            }
            let (over, right) = match rest.strip_prefix(PAST_RIGHT) {
                Some(over) => (over, true),
                None => (rest.strip_prefix(PAST_LEFT)?, false),
            };
            // One move of the pointer can pass several chips, and each of them says so.
            let lifted = state.status_lift.as_ref().map(|lift| lift.id.clone());
            let from = lifted.and_then(|id| place(state, &id));
            let to = place(state, over);
            if let (Some(from), Some(to)) = (from, to)
                && (to > from) == right
            {
                state.carry_status_chip_to(over);
            }
        }
    }
    Some(true)
}

fn send(cmd: String, handler: &ShellActionHandler, window: &mut Window, cx: &mut App) {
    handler(ShellAction::RunCommand(cmd), window, cx);
}

struct StatusDrag {
    id: String,
}

/// Follows the pointer unseen; the chip itself moves along the bar.
struct Carried;

impl Render for Carried {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// One chip in the box that carries it. The box is a Tab stop of its own: Space or Enter lifts
/// the chip and drops it, the arrows carry it and Escape puts it back.
#[derive(IntoElement)]
pub(crate) struct MovableChip {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) lifted: bool,
    /// The one chip that gives way in a narrow window.
    pub(crate) shrinks: bool,
    pub(crate) chip: AnyElement,
    pub(crate) theme: Theme,
    pub(crate) handler: ShellActionHandler,
}

impl RenderOnce for MovableChip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let name = SharedString::from(format!("portal-status-bar-move-{}", self.id));
        let focus = window.use_keyed_state(name.clone(), cx, |_, cx| -> FocusHandle {
            cx.focus_handle().tab_index(0).tab_stop(true)
        });
        let focus = focus.read(cx).clone();
        let (at, lifted, keys) = (focus.clone(), self.lifted, Rc::clone(&self.handler));
        let id = self.id.clone();
        let on_key = move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
            let m = event.keystroke.modifiers;
            // A key for the chip's own button is that button's.
            if !at.is_focused(window) || m.control || m.alt || m.platform {
                return;
            }
            let cmd = match (event.keystroke.key.as_str(), lifted) {
                ("space" | "enter", false) => format!("{STATUS_BAR_CMD_PREFIX}{LIFT}{id}"),
                ("space" | "enter", true) => DROP.to_owned(),
                ("left", true) => CARRY_LEFT.to_owned(),
                ("right", true) => CARRY_RIGHT.to_owned(),
                ("escape", true) => STATUS_BAR_CMD_CANCEL_MOVE.to_owned(),
                _ => return,
            };
            cx.stop_propagation();
            send(cmd, &keys, window, cx);
        };
        let (over, passed) = (self.id.clone(), Rc::clone(&self.handler));
        let on_pass =
            move |event: &DragMoveEvent<StatusDrag>, window: &mut Window, cx: &mut App| {
                if event.drag(cx).id == over {
                    return;
                }
                let right = event.event.position.x > event.bounds.center().x;
                let side = if right { PAST_RIGHT } else { PAST_LEFT };
                let cmd = format!("{STATUS_BAR_CMD_PREFIX}{side}{over}");
                send(cmd, &passed, window, cx);
            };
        let (dragged, ring) = (Rc::clone(&self.handler), self.theme.focus_ring());
        let shrinks = self.shrinks;
        div()
            .id(name.clone())
            .debug_selector(move || name.to_string())
            .track_focus(&focus)
            .role(Role::Button)
            .aria_label(format!(
                "{}. {}",
                self.label,
                strings::REDESIGN_PORTAL_STATUS_BAR_REORDER_INSTRUCTIONS
            ))
            .flex()
            .map(|el| {
                if shrinks {
                    el.min_w_0().flex_shrink(1.0)
                } else {
                    el.flex_none()
                }
            })
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .focus_visible(move |s| {
                s.border(px(spacing::PORTAL_FOCUS_RING_WIDTH))
                    .border_color(ring)
            })
            .when(lifted, |el| el.cursor_grabbing())
            .on_key_down(on_key)
            .on_drag(StatusDrag { id: self.id }, move |drag, _, window, cx| {
                let lift = format!("{STATUS_BAR_CMD_PREFIX}{LIFT}{}", drag.id);
                send(lift, &dragged, window, cx);
                let (dropped, window) = (Rc::clone(&dragged), window.window_handle());
                cx.new(|cx| {
                    // Wherever the pointer lets go, the chip stays where it was carried.
                    cx.on_release(move |_: &mut Carried, cx| {
                        cx.defer(move |cx| {
                            let _ = window.update(cx, |_, window, cx| {
                                send(DROP.to_owned(), &dropped, window, cx);
                            });
                        });
                    })
                    .detach();
                    Carried
                })
            })
            .on_drag_move::<StatusDrag>(on_pass)
            .child(self.chip)
    }
}

#[cfg(test)]
#[path = "status_move_tests.rs"]
mod tests;
