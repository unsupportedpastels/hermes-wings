//! One tick of the thread timeline rail: press, keyboard, name, and the loading bar.
use super::{TimelineState, build_timeline_bar};
use crate::model::{ActionHandler, TranscriptAction, on_click_action};
use crate::timeline_data::{TIMELINE_RAIL_INSET_PX, TIMELINE_TICK_PITCH_PX, TimelineEntry};
use gpui::{
    App, InteractiveElement, IntoElement, MouseButton, MouseUpEvent, ParentElement, Pixels, Point,
    Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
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
    index: usize,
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
        .tab_index(0)
        .w_full()
        .h(px(TIMELINE_TICK_PITCH_PX))
        .pr(px(TIMELINE_RAIL_INSET_PX))
        .flex()
        .items_center()
        .justify_end()
        .cursor_pointer();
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
        .on_key_down(|event, window, cx| {
            match event.keystroke.key.as_str() {
                "up" => window.focus_prev(cx),
                "down" => window.focus_next(cx),
                _ => return,
            }
            cx.stop_propagation();
        })
        .on_click(move |event, window, cx| {
            clicked.0.borrow_mut().pressed = None;
            jump(event, window, cx);
        })
        .child(bar)
}
