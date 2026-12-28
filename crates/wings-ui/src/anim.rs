//! Shared 24 Hz-aligned animation clock and paint-gated stepped animation elements.
//!
//! All stepped non-SVG animations (subagent braille spinners, streaming reasoning
//! shimmer, pending picture sketches) share one epoch and at most one pending timer
//! per window. Animations register for the next tick only inside `paint()` when the
//! window is visible, not covered by a full-screen overlay, `reduce_motion` is off,
//! and the element's bounds intersect the active content mask.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BorrowAppContext, Bounds, Element, ElementId, EntityId, Global,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Styled,
    Window, WindowId, div,
};

/// Maximum idle animation step rate matching Hermes Desktop (`24` steps/s).
pub const SHARED_ANIM_MAX_FPS: f32 = 24.0;

const MIN_24HZ_NS: u128 = 1_000_000_000 / 24;
const DEFAULT_REFRESH: Duration = Duration::from_nanos(16_666_667);
const MIN_REFRESH: Duration = Duration::from_millis(1);
const MAX_REFRESH: Duration = Duration::from_millis(200);
const MIN_LEAD: Duration = Duration::from_millis(1);
const MAX_LEAD: Duration = Duration::from_millis(6);
const DEFAULT_LEAD: Duration = Duration::from_millis(4);
const MIN_WAKE_DELAY: Duration = Duration::from_millis(1);

thread_local! {
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    static INDICATOR_FPS: Cell<f32> = const { Cell::new(SHARED_ANIM_MAX_FPS) };
}

struct ScopeGuard(bool, f32);
impl Drop for ScopeGuard {
    fn drop(&mut self) {
        PAUSED.with(|p| p.set(self.0));
        INDICATOR_FPS.with(|fps| fps.set(self.1));
    }
}

/// Returns `true` when ambient animations are paused in the current render scope
/// (e.g. hidden/minimized window or covered by a full-screen lightbox).
pub fn is_paused() -> bool {
    PAUSED.with(Cell::get)
}

/// Returns the scene-animation FPS cap for the active render scope.
///
/// Outside [`with_scope`] this defaults to [`SHARED_ANIM_MAX_FPS`] (`24.0`).
/// On a 60 Hz display it rounds down to the 3-frame slot (`~20.0` Hz) so GPUI's
/// `FramePacer` cannot slip a second present right before a `100 ms` stepped tick.
pub fn indicator_fps() -> f32 {
    INDICATOR_FPS.with(Cell::get)
}

/// Returns the scene-animation FPS cap derived from [`base_slot`]`(refresh)`.
pub fn display_indicator_fps(refresh: Option<Duration>) -> f32 {
    let slot_ns = base_slot(refresh).as_nanos().max(1) as f64;
    (1_000_000_000.0 / slot_ns).min(f64::from(SHARED_ANIM_MAX_FPS)) as f32
}

/// Runs `f` with [`is_paused`] set to `paused`, restoring the prior value on exit.
pub fn with_paused<R>(paused: bool, f: impl FnOnce() -> R) -> R {
    let prev_paused = PAUSED.with(|p| p.replace(paused));
    let prev_fps = INDICATOR_FPS.with(Cell::get);
    let _guard = ScopeGuard(prev_paused, prev_fps);
    f()
}

/// Runs `f` with [`is_paused`] and [`indicator_fps`] set, restoring the prior values on exit.
pub fn with_scope<R>(paused: bool, fps: f32, f: impl FnOnce() -> R) -> R {
    let prev_paused = PAUSED.with(|p| p.replace(paused));
    let prev_fps = INDICATOR_FPS.with(|cur| cur.replace(fps));
    let _guard = ScopeGuard(prev_paused, prev_fps);
    f()
}

#[derive(Default)]
struct WindowClock {
    anchor: Option<Instant>,
    scheduled_at: Option<Instant>,
    token: u64,
    views: Vec<EntityId>,
    paused: bool,
}

struct SharedClock {
    epoch: Instant,
    windows: HashMap<WindowId, WindowClock>,
}

impl Global for SharedClock {}

fn clock_epoch(cx: &mut App) -> Instant {
    if let Some(clock) = cx.try_global::<SharedClock>() {
        return clock.epoch;
    }
    let epoch = cx.background_executor().now();
    cx.set_global(SharedClock {
        epoch,
        windows: HashMap::new(),
    });
    cx.on_window_closed(|cx, id| {
        if cx.has_global::<SharedClock>() {
            cx.update_global::<SharedClock, _>(|clock, _| {
                clock.windows.remove(&id);
            });
        }
    })
    .detach();
    epoch
}

/// Returns the display's coarsest frame interval at or below [`SHARED_ANIM_MAX_FPS`].
///
/// Defaults to 60 Hz (`16.667 ms` -> `50 ms` / `20 Hz`) when the platform reports no
/// refresh interval, avoiding an unaligned beat against a 60 Hz display link. At 120 Hz
/// (`8.333 ms`) this returns `~41.667 ms` (`24 Hz`).
pub fn base_slot(refresh: Option<Duration>) -> Duration {
    let r = match refresh {
        Some(r) if (MIN_REFRESH..=MAX_REFRESH).contains(&r) => r,
        _ => DEFAULT_REFRESH,
    };
    let r_ns = r.as_nanos().max(1);
    let target = MIN_24HZ_NS.saturating_sub(10_000);
    let mult = target.div_ceil(r_ns).max(1);
    let ns = r_ns.saturating_mul(mult).min(u64::MAX as u128) as u64;
    Duration::from_nanos(ns)
}

/// Rounds `requested` up to a whole multiple of [`base_slot`]`(refresh)` so stepped
/// elements wake on the same display-aligned grid as SVG `TimedTransformation`s.
pub fn aligned_step(requested: Duration, refresh: Option<Duration>) -> Duration {
    let slot = base_slot(refresh);
    let slot_ns = slot.as_nanos().max(1);
    let mult = requested.as_nanos().max(1).div_ceil(slot_ns).max(1);
    let ns = slot_ns.saturating_mul(mult).min(u64::MAX as u128) as u64;
    Duration::from_nanos(ns)
}

/// Computes the next grid-aligned instant strictly after `now` for `epoch` and `step`.
pub fn next_deadline(epoch: Instant, now: Instant, step: Duration) -> Instant {
    let step_ns = step.as_nanos().max(1);
    let elapsed = now.saturating_duration_since(epoch).as_nanos();
    let k = elapsed / step_ns + 1;
    let offset = k.saturating_mul(step_ns).min(u64::MAX as u128) as u64;
    epoch + Duration::from_nanos(offset)
}

/// Snaps `now + delay` down onto `window`'s active 24 Hz-capped slot grid (with wake lead)
/// while keeping the result at or after `now + min_delay` and never past `now + delay`.
pub fn snap_delay_to_slot(
    window: &Window,
    cx: &mut App,
    delay: Duration,
    min_delay: Duration,
) -> Instant {
    let epoch = clock_epoch(cx);
    let now = cx.background_executor().now();
    let raw = now + delay;
    let refresh = window.refresh_interval(cx);
    let slot_ns = base_slot(refresh).as_nanos().max(1);
    let lead = wake_lead(refresh);
    let win_id = window.window_handle().window_id();
    let anchor = cx
        .try_global::<SharedClock>()
        .and_then(|c| c.windows.get(&win_id))
        .and_then(|wc| wc.anchor)
        .unwrap_or(epoch);
    let elapsed = raw.saturating_duration_since(anchor).as_nanos();
    let k = elapsed / slot_ns;
    let snapped =
        anchor + Duration::from_nanos(k.saturating_mul(slot_ns).min(u64::MAX as u128) as u64);
    let wake = snapped.checked_sub(lead).unwrap_or(snapped);
    let floor = now + min_delay.min(delay);
    if wake >= floor && wake <= raw {
        wake
    } else if snapped >= floor && snapped <= raw {
        snapped
    } else {
        raw
    }
}

/// Returns normalized progress in `[0.0, 1.0)` at `now`, optionally quantized to `steps`.
pub fn delta_at(epoch: Instant, now: Instant, period: Duration, steps: Option<usize>) -> f32 {
    let period_ns = period.as_nanos();
    if period_ns == 0 {
        return 0.0;
    }
    let elapsed = now.saturating_duration_since(epoch).as_nanos() % period_ns;
    let frac = elapsed as f64 / period_ns as f64;
    match steps {
        Some(n) if n > 0 => ((frac * n as f64).floor() as usize % n) as f32 / n as f32,
        _ => frac as f32,
    }
}

fn wake_lead(refresh: Option<Duration>) -> Duration {
    refresh.map_or(DEFAULT_LEAD, |r| (r / 4).clamp(MIN_LEAD, MAX_LEAD))
}

/// Records whether `window` is currently covered or paused across child entity renders.
pub fn set_window_paused(window: &Window, paused: bool, cx: &mut App) {
    let win_id = window.window_handle().window_id();
    let _ = clock_epoch(cx);
    cx.update_global::<SharedClock, _>(|clock, _| {
        let wc = clock.windows.entry(win_id).or_default();
        wc.paused = paused;
        if paused {
            wc.scheduled_at = None;
            wc.token = wc.token.wrapping_add(1);
            wc.views.clear();
        }
    });
}

/// Returns `true` when ambient animations are paused via [`with_paused`] or [`set_window_paused`].
pub fn is_window_paused(window: &Window, cx: &App) -> bool {
    if is_paused() {
        return true;
    }
    let win_id = window.window_handle().window_id();
    cx.try_global::<SharedClock>()
        .and_then(|clock| clock.windows.get(&win_id))
        .is_some_and(|wc| wc.paused)
}

fn sample_delta(window: &Window, cx: &mut App, period: Duration, steps: Option<usize>) -> f32 {
    if !window.is_visible()
        || is_window_paused(window, cx)
        || cx.reduce_motion()
        || period.is_zero()
    {
        return 0.0;
    }
    let epoch = clock_epoch(cx);
    let now = cx.background_executor().now();
    let lead = wake_lead(window.refresh_interval(cx));
    let sample_at = if now.saturating_duration_since(epoch) > lead {
        now + lead
    } else {
        now
    };
    delta_at(epoch, sample_at, period, steps)
}

fn register_if_visible(
    bounds: Bounds<Pixels>,
    min_step: Duration,
    period: Duration,
    window: &mut Window,
    cx: &mut App,
) {
    if period.is_zero()
        || min_step.is_zero()
        || !window.is_visible()
        || is_window_paused(window, cx)
        || cx.reduce_motion()
    {
        return;
    }
    if bounds.intersect(&window.content_mask().bounds).is_empty() {
        return;
    }
    let refresh = window.refresh_interval(cx);
    let step = aligned_step(min_step, refresh);
    let lead = wake_lead(refresh);
    let _ = clock_epoch(cx);
    let now = cx.background_executor().now();
    let win_id = window.window_handle().window_id();
    let view = window.current_view();
    let (spawn_token, delay) = cx.update_global::<SharedClock, _>(|clock, _| {
        let wc = clock.windows.entry(win_id).or_default();
        if wc.anchor.is_none() || wc.scheduled_at.is_none() {
            wc.anchor = Some(now);
        }
        let anchor = wc.anchor.unwrap_or(now);
        let deadline = next_deadline(anchor, now + lead, step);
        let wake_at = deadline
            .checked_sub(lead.min(step / 2))
            .unwrap_or(deadline)
            .max(now + MIN_WAKE_DELAY);
        let delay = wake_at.saturating_duration_since(now).max(MIN_WAKE_DELAY);
        if !wc.views.contains(&view) {
            wc.views.push(view);
        }
        if wc.scheduled_at.is_none_or(|prev| wake_at < prev) {
            wc.scheduled_at = Some(wake_at);
            wc.token = wc.token.wrapping_add(1);
            (Some(wc.token), delay)
        } else {
            (None, delay)
        }
    });
    if let Some(token) = spawn_token {
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(delay).await;
                let _ = cx.update(|window, cx| {
                    let visible = window.is_visible();
                    let views = cx.try_global::<SharedClock>().is_some().then(|| {
                        cx.update_global::<SharedClock, _>(|clock, _| {
                            let Some(wc) = clock.windows.get_mut(&win_id) else {
                                return Vec::new();
                            };
                            if wc.token != token {
                                return Vec::new();
                            }
                            wc.scheduled_at = None;
                            std::mem::take(&mut wc.views)
                        })
                    });
                    if visible && let Some(views) = views {
                        for entity in views {
                            cx.notify(entity);
                        }
                    }
                });
            })
            .detach();
    }
}

/// Returns how many windows currently have a pending shared-clock animation timer.
pub fn active_timer_count(cx: &App) -> usize {
    cx.try_global::<SharedClock>().map_or(0, |clock| {
        clock
            .windows
            .values()
            .filter(|wc| wc.scheduled_at.is_some())
            .count()
    })
}

/// Returns how many views are queued on `window_id`'s pending shared-clock tick.
pub fn pending_view_count(window_id: WindowId, cx: &App) -> usize {
    cx.try_global::<SharedClock>().map_or(0, |clock| {
        clock.windows.get(&window_id).map_or(0, |wc| wc.views.len())
    })
}

/// Builds an element driven by the shared 24 Hz-aligned clock, scheduled only when
/// `paint()` sees non-empty unclipped bounds in a visible, unpaused window.
pub fn stepped(
    period: Duration,
    min_step: Duration,
    steps: Option<usize>,
    build: impl FnOnce(f32) -> AnyElement + 'static,
) -> AnyElement {
    SteppedElement {
        period,
        min_step,
        steps,
        paused: is_paused(),
        build: Some(Box::new(build)),
    }
    .into_any_element()
}

/// Wraps `child` in an opacity container animated by the shared 24 Hz-aligned clock.
pub fn stepped_opacity(
    period: Duration,
    min_step: Duration,
    child: impl IntoElement + 'static,
    opacity_for: impl FnOnce(f32) -> f32 + 'static,
) -> AnyElement {
    let inner = child.into_any_element();
    stepped(period, min_step, None, move |delta| {
        div()
            .opacity(opacity_for(delta))
            .child(inner)
            .into_any_element()
    })
}

struct SteppedElement {
    period: Duration,
    min_step: Duration,
    steps: Option<usize>,
    paused: bool,
    build: Option<Box<dyn FnOnce(f32) -> AnyElement>>,
}

impl Element for SteppedElement {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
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
        let delta = if self.paused {
            0.0
        } else {
            sample_delta(window, cx, self.period, self.steps)
        };
        let mut child = self
            .build
            .take()
            .map_or_else(|| div().into_any_element(), |f| f(delta));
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
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
        if !self.paused {
            register_if_visible(bounds, self.min_step, self.period, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_slot_and_aligned_step_match_24hz_grid() {
        let r60 = Some(Duration::from_micros(16_667));
        let r120 = Some(Duration::from_micros(8_333));
        assert_eq!(base_slot(r60), Duration::from_micros(50_001));
        assert_eq!(base_slot(r120), Duration::from_micros(41_665));
        assert_eq!(
            aligned_step(Duration::from_millis(80), r60),
            Duration::from_micros(100_002)
        );
        assert_eq!(
            aligned_step(Duration::from_millis(100), r60),
            Duration::from_micros(100_002)
        );
        assert_eq!(
            aligned_step(Duration::from_millis(80), None),
            Duration::from_nanos(100_000_002)
        );
    }

    #[test]
    fn delta_and_deadline_advance_on_grid() {
        let epoch = Instant::now();
        let step = Duration::from_millis(100);
        assert_eq!(next_deadline(epoch, epoch, step), epoch + step);
        assert_eq!(
            next_deadline(epoch, epoch + Duration::from_millis(99), step),
            epoch + step
        );
        assert_eq!(
            next_deadline(epoch, epoch + step, step),
            epoch + Duration::from_millis(200)
        );
        assert_eq!(
            delta_at(epoch, epoch, Duration::from_millis(800), Some(10)),
            0.0
        );
        assert_eq!(
            delta_at(
                epoch,
                epoch + Duration::from_millis(160),
                Duration::from_millis(800),
                Some(10)
            ),
            0.2
        );
    }

    #[gpui::test]
    fn closed_windows_are_removed_from_shared_clock(cx: &mut gpui::TestAppContext) {
        struct Blank;
        impl gpui::Render for Blank {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
            }
        }
        let main = cx.add_window(|_, _| Blank);
        let _ = main.update(cx, |_, w, cx| set_window_paused(w, false, cx));
        for _ in 0..15 {
            let win = cx.add_window(|_, _| Blank);
            let _ = win.update(cx, |_, w, cx| {
                set_window_paused(w, true, cx);
                set_window_paused(w, false, cx);
                w.remove_window();
            });
            cx.run_until_parked();
        }
        let count = cx.read(|cx| {
            cx.try_global::<SharedClock>()
                .map_or(0, |c| c.windows.len())
        });
        assert_eq!(
            count, 1,
            "only the live main window should remain in SharedClock"
        );
    }
}
