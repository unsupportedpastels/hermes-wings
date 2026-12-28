//! Shared Desktop tooltip delays and warm-skip ("no second wait") state.
//!
//! Matches `apps/desktop/src/components/ui/tooltip.tsx:14-40` and `sidebar.tsx:111`:
//! - [`TIP_DELAY_DEFAULT`]: `200 ms` (`TIP_DELAY_MS`)
//! - [`TIP_DELAY_INSTANT`]: `0 ms` (sidebar `TooltipProvider delayDuration={0}`)
//! - [`TIP_DELAY_HOVERABLE`]: `350 ms` (`HOVERABLE_TIP_DELAY_MS` / `OVERFLOW_TIP_DELAY_MS`)
//! - [`TIP_SKIP_DELAY`]: `300 ms` (`TIP_SKIP_DELAY_MS` warm window across adjacent controls)

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyView, App, AppContext, BorrowAppContext, Context, ElementId, Global, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, Task, Window, canvas, div,
};

/// Default hover-open delay (`TIP_DELAY_MS` in Desktop `tooltip.tsx:17`).
pub const TIP_DELAY_DEFAULT: Duration = Duration::from_millis(200);
/// Instant hover-open delay used inside the sidebar (`sidebar.tsx:111`).
pub const TIP_DELAY_INSTANT: Duration = Duration::ZERO;
/// Deliberate-hover delay for composer controls and hoverable/overflow tips (`tooltip.tsx:27`).
pub const TIP_DELAY_HOVERABLE: Duration = Duration::from_millis(350);
/// Warm-skip window after a tooltip closes before the next hover waits again (`tooltip.tsx:23`).
pub const TIP_SKIP_DELAY: Duration = Duration::from_millis(300);

/// Timing tier for a tooltip, each backed by one shared Desktop constant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TipKind {
    #[default]
    Default,
    Instant,
    Hoverable,
}

impl TipKind {
    /// Returns the cold (unwarmed) hover delay for this tooltip kind.
    pub const fn delay(self) -> Duration {
        match self {
            Self::Default => TIP_DELAY_DEFAULT,
            Self::Instant => TIP_DELAY_INSTANT,
            Self::Hoverable => TIP_DELAY_HOVERABLE,
        }
    }
}

thread_local! {
    /// Mirrors `WarmTooltipState::warm` for element builders that do not take `&App`.
    static WARM_FLAG: Cell<bool> = const { Cell::new(false) };
}

#[derive(Default)]
struct WarmTooltipState {
    next_gen: u64,
    open_ids: HashMap<ElementId, u64>,
    open_anon: usize,
    warm: bool,
    cooldown: Option<Task<()>>,
}

impl WarmTooltipState {
    fn is_empty(&self) -> bool {
        self.open_ids.is_empty() && self.open_anon == 0
    }
}

impl Global for WarmTooltipState {}

impl Drop for WarmTooltipState {
    fn drop(&mut self) {
        self.cooldown = None;
        WARM_FLAG.set(false);
    }
}

fn set_warm(state: &mut WarmTooltipState, next: bool) -> bool {
    if state.warm == next {
        return false;
    }
    state.warm = next;
    WARM_FLAG.set(next);
    true
}

/// Returns `true` while a tooltip is visible or within [`TIP_SKIP_DELAY`] of the last close.
pub fn is_warm() -> bool {
    WARM_FLAG.get()
}

/// Returns the delay to apply when mounting a tooltip right now (`0 ms` while warm).
pub fn effective_delay(kind: TipKind) -> Duration {
    if is_warm() {
        Duration::ZERO
    } else {
        kind.delay()
    }
}

fn mark_open(id: Option<ElementId>, cx: &mut App) -> u64 {
    if !cx.has_global::<WarmTooltipState>() {
        cx.set_global(WarmTooltipState::default());
    }
    let (generation, became_warm) = cx.update_global::<WarmTooltipState, _>(|state, _| {
        state.next_gen = state.next_gen.wrapping_add(1);
        let seq = state.next_gen;
        match id {
            Some(id) => {
                state.open_ids.insert(id, seq);
            }
            None => state.open_anon += 1,
        }
        state.cooldown = None;
        (seq, set_warm(state, true))
    });
    if became_warm {
        cx.refresh_windows();
    }
    generation
}

fn mark_closed(id: Option<&ElementId>, expected_gen: Option<u64>, cx: &mut App) {
    if !cx.has_global::<WarmTooltipState>() {
        WARM_FLAG.set(false);
        return;
    }
    let start_cooldown = cx.update_global::<WarmTooltipState, _>(|state, _| {
        let removed = match id {
            Some(id) => match (state.open_ids.get(id).copied(), expected_gen) {
                (Some(cur), Some(want)) if cur != want => false,
                (Some(_), _) => state.open_ids.remove(id).is_some(),
                (None, _) => false,
            },
            None => {
                let had = state.open_anon > 0;
                state.open_anon = state.open_anon.saturating_sub(1);
                had
            }
        };
        removed && state.is_empty() && state.warm
    });
    if !start_cooldown {
        return;
    }
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(TIP_SKIP_DELAY).await;
        cx.update(|cx| {
            if !cx.has_global::<WarmTooltipState>() {
                WARM_FLAG.set(false);
                return;
            }
            let cooled = cx.update_global::<WarmTooltipState, _>(|state, _| {
                state.cooldown = None;
                state.is_empty() && set_warm(state, false)
            });
            if cooled {
                cx.refresh_windows();
            }
        });
    });
    cx.update_global::<WarmTooltipState, _>(|state, _| {
        if state.is_empty() {
            state.cooldown = Some(task);
        }
    });
}

struct TrackedTooltip {
    inner: AnyView,
    id: Option<ElementId>,
    seq: u64,
}

impl Render for TrackedTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI lays out a tooltip before running `check_visible_and_update`, then only runs
        // `prepaint` when it stays visible (`window.rs:4600-4644`). The `canvas` prepaint
        // callback distinguishes still-visible frames from hidden ones without touching
        // the trigger's single `on_hover` slot.
        let prepainted = Rc::new(Cell::new(false));
        let mark = Rc::clone(&prepainted);
        let id = self.id.clone();
        let seq = self.seq;
        window.defer(cx, move |_, cx| {
            if !prepainted.get() {
                mark_closed(id.as_ref(), Some(seq), cx);
            }
        });
        div()
            .child(self.inner.clone())
            .child(canvas(move |_, _, _| mark.set(true), |_, _, _, _| {}).size_0())
    }
}

/// Wraps a tooltip view so its lifetime drives the shared warm-skip window.
pub fn track_tooltip(inner: AnyView, cx: &mut App) -> AnyView {
    track_with_id(inner, None, cx)
}

/// Like [`track_tooltip`] for the tooltip of the control `id`.
pub fn track_tooltip_for(inner: AnyView, id: ElementId, cx: &mut App) -> AnyView {
    track_with_id(inner, Some(id), cx)
}

fn track_with_id(inner: AnyView, id: Option<ElementId>, cx: &mut App) -> AnyView {
    let seq = mark_open(id.clone(), cx);
    let release_id = id.clone();
    cx.new(|cx| {
        cx.on_release(move |_: &mut TrackedTooltip, cx| {
            mark_closed(release_id.as_ref(), Some(seq), cx)
        })
        .detach();
        TrackedTooltip { inner, id, seq }
    })
    .into()
}

/// Attaches a tooltip using Desktop's shared delay constants and warm-skip window.
pub trait TooltipTimingExt: StatefulInteractiveElement + Sized {
    /// Registers a tooltip with `kind`'s shared delay, skipping the wait while warm.
    fn timed_tooltip(
        mut self,
        kind: TipKind,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        let id = self.interactivity().element_id.clone();
        self.tooltip_show_delay(effective_delay(kind))
            .tooltip(move |window, cx| track_with_id(build(window, cx), id.clone(), cx))
    }
}

impl<E: StatefulInteractiveElement + Sized> TooltipTimingExt for E {}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{
        InteractiveElement, Modifiers, ParentElement, Styled, TestAppContext, VisualTestContext,
        div, px,
    };

    use super::*;

    struct Bar {
        shown_a: Rc<Cell<usize>>,
        shown_b: Rc<Cell<usize>>,
        shown_h: Rc<Cell<usize>>,
    }

    struct EmptyTip;
    impl Render for EmptyTip {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size(px(4.0))
        }
    }

    impl Render for Bar {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (a, b, h) = (
                Rc::clone(&self.shown_a),
                Rc::clone(&self.shown_b),
                Rc::clone(&self.shown_h),
            );
            div()
                .size_full()
                .flex()
                .gap(px(4.0))
                .child(
                    div()
                        .id("btn-a")
                        .debug_selector(|| "btn-a".into())
                        .size(px(40.0))
                        .timed_tooltip(TipKind::Default, move |_, cx| {
                            a.set(a.get() + 1);
                            cx.new(|_| EmptyTip).into()
                        }),
                )
                .child(
                    div()
                        .id("btn-b")
                        .debug_selector(|| "btn-b".into())
                        .size(px(40.0))
                        .timed_tooltip(TipKind::Default, move |_, cx| {
                            b.set(b.get() + 1);
                            cx.new(|_| EmptyTip).into()
                        }),
                )
                .child(
                    div()
                        .id("btn-h")
                        .debug_selector(|| "btn-h".into())
                        .size(px(40.0))
                        .timed_tooltip(TipKind::Hoverable, move |_, cx| {
                            h.set(h.get() + 1);
                            cx.new(|_| EmptyTip).into()
                        }),
                )
        }
    }

    #[gpui::test]
    fn tooltip_delays_and_warm_skip_match_desktop(cx: &mut TestAppContext) {
        assert_eq!(TipKind::Default.delay(), Duration::from_millis(200));
        assert_eq!(TipKind::Instant.delay(), Duration::ZERO);
        assert_eq!(TipKind::Hoverable.delay(), Duration::from_millis(350));
        assert_eq!(TIP_SKIP_DELAY, Duration::from_millis(300));

        let shown_a = Rc::new(Cell::new(0));
        let shown_b = Rc::new(Cell::new(0));
        let shown_h = Rc::new(Cell::new(0));
        let (sa, sb, sh) = (
            Rc::clone(&shown_a),
            Rc::clone(&shown_b),
            Rc::clone(&shown_h),
        );
        let win = cx.add_window(|_, _| Bar {
            shown_a: sa,
            shown_b: sb,
            shown_h: sh,
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.run_until_parked();

        let ba = vcx.debug_bounds("btn-a").expect("a");
        let bb = vcx.debug_bounds("btn-b").expect("b");
        let bh = vcx.debug_bounds("btn-h").expect("h");

        // Cold default waits 200 ms.
        vcx.simulate_mouse_move(ba.center(), None, Modifiers::none());
        vcx.background_executor
            .advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
        assert_eq!(shown_a.get(), 0);
        vcx.background_executor
            .advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
        assert_eq!(shown_a.get(), 1);
        assert!(is_warm());

        // Gliding directly to neighbor opens immediately (0 ms wait).
        vcx.simulate_mouse_move(bb.center(), None, Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(shown_b.get(), 1);

        // Moving off and returning to hoverable within 300 ms also opens immediately.
        vcx.simulate_mouse_move(gpui::point(px(300.0), px(300.0)), None, Modifiers::none());
        vcx.run_until_parked();
        vcx.background_executor
            .advance_clock(Duration::from_millis(150));
        vcx.run_until_parked();
        vcx.simulate_mouse_move(bh.center(), None, Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(shown_h.get(), 1);

        // Waiting past 300 ms cools down; hoverable waits 350 ms again.
        vcx.simulate_mouse_move(gpui::point(px(300.0), px(300.0)), None, Modifiers::none());
        vcx.run_until_parked();
        vcx.background_executor
            .advance_clock(Duration::from_millis(350));
        vcx.run_until_parked();
        assert!(!is_warm());

        vcx.simulate_mouse_move(bh.center(), None, Modifiers::none());
        vcx.background_executor
            .advance_clock(Duration::from_millis(250));
        vcx.run_until_parked();
        assert_eq!(shown_h.get(), 1);
        vcx.background_executor
            .advance_clock(Duration::from_millis(100));
        vcx.run_until_parked();
        assert_eq!(shown_h.get(), 2);
    }
}
