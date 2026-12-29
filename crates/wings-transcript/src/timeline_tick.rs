//! One tick of the thread timeline rail: press, keyboard, name, and the loading bar.
use super::{RAIL_MAX_SHARE, TimelineState, build_timeline_bar};
use crate::model::{ActionHandler, TranscriptAction, on_click_action};
use crate::timeline_data::{TIMELINE_RAIL_INSET_PX, TIMELINE_TICK_PITCH_PX, TimelineEntry};
use gpui::{
    App, InteractiveElement, IntoElement, MouseButton, MouseUpEvent, ParentElement, Pixels, Point,
    Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, point,
};
use std::{rc::Rc, time::Duration};
use wings_ui::scale::{design, px};
use wings_ui::{Theme, anim};

/// One way of the `timeline-loading` keyframes (`timeline.css`); the way back takes as long.
const LOADING: Duration = Duration::from_millis(700);

impl TimelineState {
    /// Names the tick whose message is being read, so it shows that something happens.
    pub fn set_loading(&self, id: Option<String>) {
        self.0.borrow_mut().loading = id;
    }

    /// The tick whose message is being read.
    pub fn loading(&self) -> Option<String> {
        self.0.borrow().loading.clone()
    }

    /// Scrolls the rail so that `index` is on it, as little as possible.
    fn bring(&self, index: usize, count: usize) -> Option<()> {
        let s = self.0.borrow();
        let all = count as f32 * TIMELINE_TICK_PITCH_PX;
        let height = (s.pane_height? * RAIL_MAX_SHARE).clamp(TIMELINE_TICK_PITCH_PX, all);
        let top = index as f32 * TIMELINE_TICK_PITCH_PX;
        let at = -design(s.rail_scroll.offset().y);
        let to = at.clamp((top + TIMELINE_TICK_PITCH_PX - height).max(0.0), top);
        let to = to.min(all - height);
        if to != at {
            s.rail_scroll.set_offset(point(px(0.0), px(-to)));
        }
        Some(())
    }

    /// Keeps the active tick on a rail with more ticks than fit, unless the reader is using the
    /// rail (`keepActiveInView` of `timeline-rail.tsx`). Only a change of the active tick, the
    /// number of ticks or the height moves the rail.
    pub fn follow_active(&self, count: usize, window: &Window) {
        let mut s = self.0.borrow_mut();
        let focused = s.keyboard.as_ref().is_some_and(|k| k.1.is_focused(window));
        if !focused && let Some((at, _)) = s.keyboard.take() {
            // The keys showed what this tick is.
            s.hovered_index = s.hovered_index.filter(|h| *h != at || s.rail_hovered);
        }
        let now = (s.active_index, count, s.pane_height.unwrap_or(0.0));
        let busy = s.rail_hovered || s.hovered_index.is_some() || focused;
        if busy || s.followed == Some(now) {
            return;
        }
        s.followed = Some(now);
        drop(s);
        self.bring(now.0, count);
    }

    /// Moves the focus to tick `to`, which may not be built yet.
    fn focus(&self, to: usize, count: usize, window: &mut Window, cx: &mut App) {
        let to = to.min(count.saturating_sub(1));
        let kept = self.0.borrow_mut().keyboard.take().map(|k| k.1);
        let handle = kept.unwrap_or_else(|| cx.focus_handle().tab_index(0).tab_stop(true));
        {
            let mut s = self.0.borrow_mut();
            s.keyboard = Some((to, handle.clone()));
            s.hovered_index = Some(to);
        }
        self.bring(to, count);
        window.focus(&handle, cx);
        window.refresh();
    }

    fn press(&self, id: &str, at: Point<Pixels>) {
        self.0.borrow_mut().pressed = Some((id.to_owned(), at));
    }

    /// The pressed tick, if the pointer stayed about where it was pressed.
    fn release(&self, at: Point<Pixels>) -> Option<String> {
        let (id, from) = self.0.borrow_mut().pressed.take()?;
        let moved = at - from;
        let near = |by: Pixels| design(by).abs() <= TIMELINE_TICK_PITCH_PX;
        (near(moved.x) && near(moved.y)).then_some(id)
    }
}

/// Ends a press that the tick itself did not see: a new prompt or an arriving index moves the
/// ticks under a pointer that holds still, and a tick is only a few pixels high.
pub(super) fn on_release(
    state: &TimelineState,
    handler: &ActionHandler,
) -> impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static {
    let (state, handler) = (state.clone(), Rc::clone(handler));
    move |event, window, cx| {
        if let Some(id) = state.release(event.position) {
            handler(TranscriptAction::JumpToMessage(id), window, cx);
        }
    }
}

pub(super) fn build(
    (index, count): (usize, usize),
    entry: &TimelineEntry,
    look: (usize, Option<f32>, bool),
    state: &TimelineState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<gpui::Div> {
    let (active, hover, expanded) = look;
    let loading = state.0.borrow().loading.as_ref() == Some(&entry.id);
    let bar = build_timeline_bar(index, active, hover, expanded || loading, theme);
    let bar = if loading {
        anim::stepped_opacity(LOADING * 2, LOADING / 12, bar, |t| {
            1.0 - 0.7 * (1.0 - (2.0 * t - 1.0).abs())
        })
    } else {
        bar.into_any_element()
    };
    let (hovers, pressed, clicked) = (state.clone(), state.clone(), state.clone());
    let keys = state.clone();
    let id = entry.id.clone();
    let jump = on_click_action(handler, TranscriptAction::JumpToMessage(entry.id.clone()));
    let mut tick = div()
        .id(SharedString::from(format!(
            "portal-timeline-tick-{}",
            entry.id
        )))
        .role(Role::Button)
        .aria_label(entry.preview.clone())
        .aria_selected(index == active)
        .aria_position_in_set(index + 1)
        .aria_size_of_set(count)
        .w_full()
        .h(px(TIMELINE_TICK_PITCH_PX))
        .pr(px(TIMELINE_RAIL_INSET_PX))
        .flex()
        .items_center()
        .justify_end()
        .cursor_pointer();
    tick = match &state.0.borrow().keyboard {
        Some((at, handle)) if *at == index => tick.track_focus(handle),
        _ => tick.tab_index(0),
    };
    if loading {
        tick = tick.aria_description(wings_i18n::generated::strings::COMMON_LOADING);
    }
    let ring = theme.border_floating();
    tick.focus_visible(move |s| s.bg(ring))
        .on_hover(move |hovered, window, _| {
            let changed = if *hovered {
                hovers.set_hovered_index(Some(index))
            } else {
                hovers.clear_hovered_index(index)
            };
            if changed {
                window.refresh();
            }
        })
        .on_mouse_down(MouseButton::Left, move |event, window, _| {
            // The message field keeps the focus.
            window.prevent_default();
            pressed.press(&id, event.position);
        })
        .on_key_down(move |event, window, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            let to = match event.keystroke.key.as_str() {
                "up" => index.saturating_sub(1),
                "down" => index + 1,
                "home" => 0,
                "end" => count,
                _ => return,
            };
            keys.focus(to, count, window, cx);
            cx.stop_propagation();
        })
        .on_click(move |event, window, cx| {
            clicked.0.borrow_mut().pressed = None;
            jump(event, window, cx);
        })
        .child(bar)
}
