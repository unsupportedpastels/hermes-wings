//! Pure vertical budget allocation for the above-composer status stack tray so
//! section headers and pinned rows remain visible while expanded bodies scroll.

use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div,
};
use wings_protocol::core::status_stack::todo_tree;
use wings_ui::Theme;

#[cfg(test)]
use super::SCROLL_MAX_H;
use super::{
    ROW_MIN_H, SECTION_BODY_PB_PX, STATUS_TRAY_HEIGHT_PX, STATUS_TRAY_MAX_HEIGHT_PX, active_todos,
    col, control_row_count, render_status_tray_content_with_budgets, render_status_tray_with_max,
    visible_previews,
};
use crate::model::{ActionHandler, ComposerState};
use crate::status_stack_subagents::{subagent_body_min, subagent_body_want};

/// Viewport height fraction for `composer-status-stack` (`max-h-[40vh]`,
/// Desktop `6ecdb1f` `status-stack/index.tsx:422`).
pub(crate) const STATUS_TRAY_VIEWPORT_FRACTION: f32 = 0.40;
const VIEWPORT_TRAY_ELEMENT_ID: &str = "composer-status-stack-viewport";

/// Builds a block-layout `overflow_y_scroll()` viewport (never `.flex().flex_col()`).
pub(crate) fn block_scroll(id: &'static str, max_h: f32) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .min_h_0()
        .max_h(px(max_h))
        .overflow_y_scroll()
}

/// Builds a bounded section body container (`overflow_y_scroll()` for flat lists,
/// `overflow_hidden()` when the child manages its own inner scroll viewports).
pub(crate) fn render_section_body(
    body_id: &'static str,
    max_h: f32,
    scroll: bool,
    items: Vec<AnyElement>,
) -> Stateful<Div> {
    let sel = || "status-section-body".to_owned();
    if scroll {
        let inner = col().pb(px(SECTION_BODY_PB_PX)).children(items);
        block_scroll(body_id, max_h)
            .debug_selector(sel)
            .child(inner)
    } else {
        col()
            .id(body_id)
            .min_h_0()
            .max_h(px(max_h))
            .px(px(4.0))
            .pb(px(SECTION_BODY_PB_PX))
            .overflow_hidden()
            .debug_selector(sel)
            .children(items)
    }
}

/// Top border and bottom padding of the tray card.
const TRAY_FRAME_PX: f32 = 2.0;

/// Visible row/section counts used to partition [`SCROLL_MAX_H`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TraySlots {
    pub(crate) control_rows: usize,
    /// Height of the red error line above the goal, loop and heartbeat sections.
    pub(crate) control_error_h: f32,
    /// `true` while one of those sections is open: it grows with its text, so the tray scrolls.
    pub(crate) control_open: bool,
    /// Reserved height for the pinned `DetachedWorkerPause` (`DetachedHoldPause`) row
    /// when a held detached-worker admission is present (`0.0` when absent).
    pub(crate) detached_worker_pause_h: f32,
    pub(crate) has_live_todos: bool,
    pub(crate) live_todo_rows: usize,
    /// Simple mode's "2 tasks running" line.
    pub(crate) has_tasks: bool,
    pub(crate) has_subagents: bool,
    pub(crate) subagent_want: f32,
    pub(crate) subagent_min: f32,
    pub(crate) has_bg: bool,
    pub(crate) bg_rows: usize,
    pub(crate) has_retained_todos: bool,
    pub(crate) retained_todo_rows: usize,
    pub(crate) has_queue: bool,
    pub(crate) queue_rows: usize,
    pub(crate) preview_rows: usize,
}

/// Allocated maximum heights for every scrollable body slot inside the tray.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TrayBudgets {
    #[cfg(test)]
    pub(crate) pinned_h: f32,
    /// Pinned height reserved for the active detached-worker pause row (also included
    /// in `pinned_h` so a full tray never clips it; added back when invoking
    /// `queue::render_queue_section`, which subtracts it from its `body_max_h`).
    pub(crate) detached_worker_pause: f32,
    pub(crate) todos: f32,
    pub(crate) subagents: f32,
    pub(crate) background: f32,
    pub(crate) retained_todos: f32,
    pub(crate) queue: f32,
    pub(crate) previews: f32,
    /// `true` only when pinned rows plus minimum slot floors exceed [`SCROLL_MAX_H`],
    /// switching the outer tray wrapper to block-layout scroll instead of clipping.
    pub(crate) overflows_tray: bool,
}

impl TrayBudgets {
    /// Sum of every allocated scrollable body slot height.
    #[cfg(test)]
    pub(crate) fn total_body_h(self) -> f32 {
        self.todos
            + self.subagents
            + self.background
            + self.retained_todos
            + self.queue
            + self.previews
    }
}

/// Distributes `total` pixels across `wants` via water-filling, granting each
/// slot at most its requested height so `sum(out) <= total`.
pub(crate) fn allocate_body_budgets<const N: usize>(total: f32, wants: [f32; N]) -> [f32; N] {
    let mut out = [0.0; N];
    let mut active = [false; N];
    let mut count = 0usize;
    for i in 0..N {
        if wants[i] > 0.0 {
            active[i] = true;
            count += 1;
        }
    }
    let mut rem = total.max(0.0);
    while count > 0 {
        let share = rem / count as f32;
        let mut settled = false;
        for i in 0..N {
            if active[i] && wants[i] <= share {
                out[i] = wants[i];
                rem = (rem - wants[i]).max(0.0);
                active[i] = false;
                count -= 1;
                settled = true;
            }
        }
        if !settled {
            let each = (rem / count as f32).floor();
            for i in 0..N {
                if active[i] {
                    out[i] = each;
                }
            }
            break;
        }
    }
    out
}

fn list_want(rows: usize) -> f32 {
    if rows == 0 {
        0.0
    } else {
        rows as f32 * ROW_MIN_H + SECTION_BODY_PB_PX
    }
}

/// Queued messages take two lines each.
fn queue_want(rows: usize) -> f32 {
    if rows == 0 {
        return 0.0;
    }
    rows as f32 * super::queue::QUEUE_ROW_WANT_PX + SECTION_BODY_PB_PX
}

fn list_floor(rows: usize) -> f32 {
    list_want(rows.min(1))
}

/// Computes the outer tray `max_h` from a window viewport height (`max-h-[40vh]`),
/// flooring at [`STATUS_TRAY_MAX_HEIGHT_PX`] when the viewport is compact or absent.
pub(crate) fn viewport_tray_max_h(viewport_h: f32) -> f32 {
    if viewport_h.is_finite() && viewport_h > 0.0 {
        (viewport_h * STATUS_TRAY_VIEWPORT_FRACTION)
            .floor()
            .max(STATUS_TRAY_MAX_HEIGHT_PX)
    } else {
        STATUS_TRAY_MAX_HEIGHT_PX
    }
}

/// Returns `true` when the tray should size against `window.viewport_size().height`
/// (expanded subagents section so `LiveSubagentDetailRow` + transcript match `max-h-[40vh]`).
pub(crate) fn uses_viewport_tray(state: &ComposerState) -> bool {
    (super::tasks::has_subagents(state) && state.subagents.expanded)
        || control_open(state)
        || (state.queue_expanded && !state.queued_messages.is_empty())
}

/// `true` while a goal, loop or heartbeat section that exists is open.
fn control_open(state: &ComposerState) -> bool {
    let (ui, control) = (&state.status_ui, &state.status_stack.control);
    control.snapshot.as_ref().is_some_and(|s| {
        (s.goal.is_some() && ui.goal_open)
            || (s.loop_ctl.is_some() && ui.loop_open)
            || (s.heartbeat.is_some() && ui.heartbeat_open)
    })
}

fn detached_worker_pause_height(state: &ComposerState) -> f32 {
    state
        .queued_messages
        .iter()
        .find_map(|item| item.detached_hold.as_ref())
        .map_or(0.0, super::queue::detached_hold::pause_reserved_h)
}

/// Returns `true` when the tray should render at the fixed collapsed single-row height.
pub(crate) fn is_single_tray_row(state: &ComposerState) -> bool {
    let (todos, hist) = active_todos(state);
    let live_todos_open = !todos.is_empty() && !hist && state.todos_expanded;
    let subagents_open = super::tasks::has_subagents(state) && state.subagents.expanded;
    let queue_open =
        super::queue::is_queue_section_open(state) || detached_worker_pause_height(state) > 0.0;
    let stack_open = (super::has_visible_bg(state) || (!todos.is_empty() && hist))
        && state.status_stack_expanded;
    !queue_open
        && !live_todos_open
        && !subagents_open
        && !stack_open
        && !control_open(state)
        && super::controls::visible_error(state).is_none()
        && visible_previews(state).is_empty()
        && super::collapsed_tray_row_count(state) <= 1
}

/// Builds the bounded inner wrapper hosting pinned headers and per-section scroll bodies
/// inside `scroll_max_h`, switching to block-layout scroll only when floors overflow.
pub(crate) fn render_tray_scroll(
    state: &ComposerState,
    scroll_max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let budgets = tray_budgets_for_state_with_max(state, scroll_max_h);
    let content =
        render_status_tray_content_with_budgets(state, budgets, scroll_max_h, theme, handler);
    let wrap = if budgets.overflows_tray {
        block_scroll("composer-status-stack-scroll", scroll_max_h).min_h(px(ROW_MIN_H))
    } else {
        col()
            .id("composer-status-stack-scroll")
            .min_h(px(ROW_MIN_H))
            .max_h(px(scroll_max_h))
            .overflow_hidden()
    };
    wrap.debug_selector(|| "status-stack-scroll".to_owned())
        .child(content)
}

/// Renders the outer `StatusTrayCard` bounded to `max_h`, keeping `h(26px)` only when collapsed
/// with a single section row.
pub(crate) fn render_tray_card(
    state: &ComposerState,
    border_color: Hsla,
    max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let mut el = col()
        .flex_none()
        .min_h(px(STATUS_TRAY_HEIGHT_PX))
        .max_h(px(max_h));
    if is_single_tray_row(state) {
        el = el.h(px(STATUS_TRAY_HEIGHT_PX));
    }
    let scroll_max = (max_h - TRAY_FRAME_PX).max(ROW_MIN_H);
    el.pb(px(1.0))
        .rounded_t(px(wings_tokens::generated::radius::PORTAL_RADIUS_COMPOSER))
        .rounded_b(px(0.0))
        .bg(theme.composer_fill())
        .border_t_1()
        .border_l_1()
        .border_r_1()
        .border_b_0()
        .border_color(border_color)
        .overflow_hidden()
        .debug_selector(|| "composer-status-stack".to_owned())
        .child(render_tray_scroll(state, scroll_max, theme, handler))
}

/// Renders the tray for `wrap_composer_with_status_stack`, using a viewport-aware
/// `max-h-[40vh]` element when the subagents section is expanded.
pub(crate) fn render_dock_tray(
    state: &ComposerState,
    border_color: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    if uses_viewport_tray(state) {
        ViewportStatusTray {
            state: state.clone(),
            border_color,
            theme: *theme,
            handler: Rc::clone(handler),
            bounds: crate::steer_input::current_bounds(),
        }
        .into_any_element()
    } else {
        super::render_status_tray(state, border_color, theme, handler).into_any_element()
    }
}

struct ViewportStatusTray {
    state: ComposerState,
    border_color: Hsla,
    theme: Theme,
    handler: ActionHandler,
    bounds: Option<crate::menus::TriggerBounds>,
}

impl Element for ViewportStatusTray {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(SharedString::new_static(
            VIEWPORT_TRAY_ELEMENT_ID,
        )))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let max_h = viewport_tray_max_h(design(window.viewport_size().height));
        let mut child = crate::steer_input::with_bounds(self.bounds.clone(), || {
            render_status_tray_with_max(
                &self.state,
                self.border_color,
                max_h,
                &self.theme,
                &self.handler,
            )
            .into_any_element()
        });
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

/// Computes per-section body `max_h` budgets leaving every section header and
/// session-control row pinned inside `scroll_max_h`, reserving each slot's
/// minimum floor first and flagging `overflows_tray` when floors alone exceed
/// `scroll_max_h`.
pub(crate) fn compute_tray_budgets_with_max(slots: TraySlots, scroll_max_h: f32) -> TrayBudgets {
    let control_h = if slots.control_rows == 0 {
        0.0
    } else {
        slots.control_rows as f32 * ROW_MIN_H + slots.control_error_h
    };
    let pause_h = if slots.detached_worker_pause_h.is_finite() {
        slots.detached_worker_pause_h.max(0.0)
    } else {
        0.0
    };
    let header_count = usize::from(slots.has_live_todos)
        + usize::from(slots.has_tasks)
        + usize::from(slots.has_subagents)
        + usize::from(slots.has_bg)
        + usize::from(slots.has_retained_todos)
        + usize::from(slots.has_queue);
    let pinned_h = control_h + pause_h + header_count as f32 * ROW_MIN_H;
    let previews_pad = if slots.preview_rows > 0 {
        SECTION_BODY_PB_PX
    } else {
        0.0
    };
    let previews_want = list_want(slots.preview_rows) + previews_pad;
    let wants = [
        list_want(slots.live_todo_rows),
        slots.subagent_want.max(0.0),
        list_want(slots.bg_rows),
        list_want(slots.retained_todo_rows),
        queue_want(slots.queue_rows),
        previews_want,
    ];
    let raw_floors = [
        list_floor(slots.live_todo_rows),
        slots.subagent_min.max(0.0),
        list_floor(slots.bg_rows),
        list_floor(slots.retained_todo_rows),
        list_floor(slots.queue_rows),
        list_floor(slots.preview_rows),
    ];
    let mut floors = [0.0; 6];
    let mut extra_wants = [0.0; 6];
    let mut floor_sum = 0.0;
    for i in 0..6 {
        let floor = raw_floors[i].min(wants[i]);
        floors[i] = floor;
        extra_wants[i] = (wants[i] - floor).max(0.0);
        floor_sum += floor;
    }
    let overflows_tray = slots.control_open || pinned_h + floor_sum > scroll_max_h;
    let remaining = (scroll_max_h - pinned_h - floor_sum).max(0.0);
    let extras = allocate_body_budgets(remaining, extra_wants);
    TrayBudgets {
        #[cfg(test)]
        pinned_h,
        detached_worker_pause: pause_h,
        todos: floors[0] + extras[0],
        subagents: floors[1] + extras[1],
        background: floors[2] + extras[2],
        retained_todos: floors[3] + extras[3],
        queue: floors[4] + extras[4],
        previews: floors[5] + extras[5],
        overflows_tray,
    }
}

/// Computes per-section body `max_h` budgets inside the default [`SCROLL_MAX_H`].
#[cfg(test)]
pub(crate) fn compute_tray_budgets(slots: TraySlots) -> TrayBudgets {
    compute_tray_budgets_with_max(slots, SCROLL_MAX_H)
}

/// Computes per-section vertical budgets directly from `state` inside `scroll_max_h`.
pub(crate) fn tray_budgets_for_state_with_max(
    state: &ComposerState,
    scroll_max_h: f32,
) -> TrayBudgets {
    let (todos, hist) = active_todos(state);
    let (has_live, has_ret) = (!todos.is_empty() && !hist, !todos.is_empty() && hist);
    let bg_count = super::bg_count(state);
    let has_sub = super::tasks::has_subagents(state);
    let (sub_want, sub_min) = if has_sub && state.subagents.expanded {
        (
            subagent_body_want(&state.subagents, scroll_max_h + TRAY_FRAME_PX),
            subagent_body_min(&state.subagents),
        )
    } else {
        (0.0, 0.0)
    };
    let todo_len = if (has_live && state.todos_expanded) || (has_ret && state.status_stack_expanded)
    {
        todo_tree(todos).len()
    } else {
        0
    };
    let pause_h = detached_worker_pause_height(state);
    let panel_count = super::queue::panel_items(state).len();
    compute_tray_budgets_with_max(
        TraySlots {
            control_rows: control_row_count(state),
            control_error_h: super::controls::visible_error(state)
                .map_or(0.0, |_| super::controls::CONTROL_ERROR_H_PX),
            control_open: control_open(state),
            detached_worker_pause_h: pause_h,
            has_live_todos: has_live,
            live_todo_rows: usize::from(has_live) * todo_len,
            has_tasks: super::tasks::shown(state),
            has_subagents: has_sub,
            subagent_want: sub_want,
            subagent_min: sub_min,
            has_bg: bg_count > 0,
            bg_rows: usize::from(bg_count > 0 && state.status_stack_expanded) * bg_count.max(1),
            has_retained_todos: has_ret,
            retained_todo_rows: usize::from(has_ret) * todo_len,
            has_queue: panel_count > 0,
            queue_rows: usize::from(state.queue_expanded) * panel_count,
            preview_rows: visible_previews(state).len(),
        },
        scroll_max_h,
    )
}

/// Computes per-section vertical budgets directly from `state` inside [`SCROLL_MAX_H`].
#[cfg(test)]
pub(crate) fn tray_budgets_for_state(state: &ComposerState) -> TrayBudgets {
    tray_budgets_for_state_with_max(state, SCROLL_MAX_H)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use wings_protocol::core::queue::detached_hold::state::{DetachedHoldView, HoldCheck};
    use wings_protocol::core::status_stack::{StatusStack, TodoItem, TodoStatus};

    use super::*;
    use crate::model::QueuedMessageItem;

    fn hold_view(compact: bool) -> DetachedHoldView {
        DetachedHoldView {
            admission_id: "adm-hold".into(),
            duration: Duration::from_secs(30),
            deadline: Instant::now(),
            check: HoldCheck::Idle,
            compact,
            progress: None,
            enabled: true,
        }
    }

    fn queued(id: &str, hold: Option<DetachedHoldView>) -> QueuedMessageItem {
        QueuedMessageItem {
            id: id.into(),
            preview: format!("msg {id}"),
            is_lost: hold.is_some(),
            detached_hold: hold,
            ..QueuedMessageItem::default()
        }
    }

    #[test]
    fn detached_worker_pause_reserves_pinned_height_and_triggers_overflow_in_full_tray() {
        let expanded_h = super::super::queue::detached_hold::pause_reserved_h(&hold_view(false));
        let compact_h = super::super::queue::detached_hold::pause_reserved_h(&hold_view(true));
        assert!(expanded_h > compact_h && compact_h == ROW_MIN_H);

        // Sole held admission reserves only pause height (no phantom queue panel header).
        let sole_hold = ComposerState {
            queued_messages: vec![queued("h1", Some(hold_view(false)))],
            ..ComposerState::default()
        };
        let sb = tray_budgets_for_state(&sole_hold);
        assert_eq!(sb.detached_worker_pause, expanded_h);
        assert_eq!(sb.pinned_h, expanded_h);
        assert_eq!(sb.queue, 0.0);
        assert!(!is_single_tray_row(&sole_hold));

        // Even if `is_lost` were false, an active pause row never clamps the tray to 26px.
        let mut not_lost = sole_hold.clone();
        not_lost.queued_messages[0].is_lost = false;
        assert!(!is_single_tray_row(&not_lost));

        // Held admission + unrelated expanded queue rows: pause height is pinned separately,
        // and queue body gets the remaining budget without overflowing `SCROLL_MAX_H`.
        let mut with_peers = ComposerState {
            queue_expanded: true,
            queued_messages: vec![queued("h1", Some(hold_view(false)))],
            ..ComposerState::default()
        };
        for i in 0..10 {
            with_peers
                .queued_messages
                .push(queued(&format!("q-{i}"), None));
        }
        let pb = tray_budgets_for_state(&with_peers);
        assert_eq!(pb.detached_worker_pause, expanded_h);
        assert_eq!(pb.pinned_h, expanded_h + ROW_MIN_H);
        assert_eq!(pb.queue, SCROLL_MAX_H - expanded_h - ROW_MIN_H);
        assert!(!pb.overflows_tray);

        // Compact hold reserves `ROW_MIN_H`.
        with_peers.queued_messages[0].detached_hold = Some(hold_view(true));
        let cb = tray_budgets_for_state(&with_peers);
        assert_eq!(cb.detached_worker_pause, compact_h);
        assert_eq!(cb.pinned_h, compact_h + ROW_MIN_H);

        // Full tray where sibling floors fit without the pause row flips to `overflows_tray`
        // once the expanded detached-worker pause row is present.
        let base_slots = TraySlots {
            control_rows: 1,
            has_live_todos: true,
            live_todo_rows: 5,
            has_bg: true,
            bg_rows: 5,
            has_queue: true,
            queue_rows: 5,
            preview_rows: 2,
            ..TraySlots::default()
        };
        let tight_max = 220.0;
        let without_pause = compute_tray_budgets_with_max(base_slots, tight_max);
        assert!(!without_pause.overflows_tray);
        let with_pause = compute_tray_budgets_with_max(
            TraySlots {
                detached_worker_pause_h: expanded_h,
                ..base_slots
            },
            tight_max,
        );
        assert!(with_pause.overflows_tray);
        assert_eq!(with_pause.pinned_h, without_pause.pinned_h + expanded_h);
        assert!(with_pause.queue >= ROW_MIN_H + SECTION_BODY_PB_PX);

        // Non-finite or negative heights are sanitized to 0.0.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0] {
            let b = compute_tray_budgets(TraySlots {
                detached_worker_pause_h: bad,
                ..TraySlots::default()
            });
            assert_eq!(b.detached_worker_pause, 0.0);
            assert_eq!(b.pinned_h, 0.0);
        }

        // Crowded state with todos + expanded hold stays accounted for in pinned_h.
        let crowded = ComposerState {
            todos_expanded: true,
            queued_messages: vec![queued("h1", Some(hold_view(false))), queued("q1", None)],
            status_stack: StatusStack {
                todos: vec![TodoItem {
                    id: "t1".into(),
                    content: "Work".into(),
                    parent: None,
                    status: TodoStatus::Pending,
                }],
                ..StatusStack::default()
            },
            ..ComposerState::default()
        };
        let cr = tray_budgets_for_state(&crowded);
        assert_eq!(cr.pinned_h, expanded_h + 2.0 * ROW_MIN_H);
        assert!(!cr.overflows_tray);
    }
}
