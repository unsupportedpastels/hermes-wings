//! Per-tab transcript row heights, row tops outside the window and the leading sticky prompt.

use std::cell::{Cell, RefCell};
use std::{ops::Range, rc::Rc};
use wings_ui::scale::{design, px};

use gpui::{Bounds, Pixels, ScrollHandle, size};

use super::{
    BLOCK_THRESHOLD, Metrics, Viewport, WindowSliceSnapshot, compute_fingerprints, snapshot_of,
};
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::reply_header::{RowTopsSink, record_row_tops};
use crate::row_facts::{self, Shared};
use crate::scheduled_report_view::delivered;
use crate::timeline_data::MessageTops;
use crate::view::resize_column::CappedColumn;
use crate::view::sticky_prompt::{
    ColumnChildMeta, StickyChildSample, StickySamples, StickyUserEntry, is_valid_viewport,
    prompt_pins,
};
use crate::view::{is_chip_only_turn, wait_anim::should_show_tail_wait_row};
use crate::widgets::MessageBottoms;
use crate::windowing::row_looks::state_key;

/// Default estimated slot height (px) used before any row has been measured.
pub const DEFAULT_ESTIMATED_ROW_HEIGHT_PX: f32 = 64.0;
#[cfg(test)]
#[path = "sticky_pin_tests.rs"]
mod sticky_pin_tests;
#[path = "window_tops.rs"]
mod tops;
pub(crate) use tops::WindowTops;
#[path = "warm_heights.rs"]
mod warm_heights;
pub use warm_heights::{RestoreOutcome, SAVED_ROW_BYTES, SavedHeights};

const WIDTH_MATCH_EPS_PX: f32 = 0.5;
const HEIGHT_CHANGE_EPS_PX: f32 = 0.01;
const LEADING_STICKY_PREFIX: &str = "sticky-window-lead";
#[path = "window_prepend.rs"]
mod prepend;
#[path = "resize_metrics.rs"]
mod resize;
pub(crate) use prepend::{is_windowed, planned_window, probe_row};

#[derive(Clone, Copy, Debug, Default)]
struct RowGeom {
    height: f32,
    end: f32,
    body_offset: f32,
    sticky_height: f32,
    /// Not drawn yet: `height` is an estimate.
    guess: bool,
}

#[derive(Clone, Debug, Default)]
struct WindowMetricsInner {
    metrics: Metrics,
    scale_watch: Option<prepend::ScaleWatch>,
    measured_width: f32,
    capped: Option<CappedColumn>,
    rows: Vec<RowGeom>,
    fingerprints: Vec<u64>,
    /// What [`Self::fingerprints`] were worked out from: the chat's revision and the rest.
    looks_of: Option<(u64, u64)>,
    last_slice: Option<WindowSliceSnapshot>,
    generation: u64,
    needs_remeasure: bool,
    prepend: prepend::Prepend,
    resize: resize::ResizeState,
    /// What the chat scrolls in.
    scroll: Option<ScrollHandle>,
}

impl WindowMetricsInner {
    pub(super) fn clear_active(&mut self) {
        self.capped = None;
        self.metrics.clear();
        self.measured_width = 0.0;
        self.rows.clear();
        self.fingerprints.clear();
        self.looks_of = None;
        self.last_slice = None;
        self.needs_remeasure = false;
        self.prepend = Default::default();
        self.generation = self.generation.wrapping_add(1);
    }

    fn estimated_row_height(&self) -> f32 {
        prepend::estimated_row_height(&self.rows)
    }

    fn row_top_offset(&self, index: usize) -> f32 {
        if index == 0 {
            return 0.0;
        }
        let known = self.rows.len();
        if index <= known {
            return self.rows[index - 1].end;
        }
        let base = known
            .checked_sub(1)
            .map_or(0.0_f64, |i| f64::from(self.rows[i].end));
        let est = f64::from(self.estimated_row_height());
        let total = (base + (index - known) as f64 * est) as f32;
        if total.is_finite() { total } else { f32::MAX }
    }

    fn row_visual_top(&self, index: usize) -> f32 {
        let top = self.row_top_offset(index);
        let sum = top + self.rows.get(index).map_or(0.0, |r| r.body_offset);
        if sum.is_finite() { sum } else { top }
    }

    fn rebuild_ends_from(&mut self, start: usize) {
        let mut acc = start
            .checked_sub(1)
            .map_or(0.0_f64, |i| f64::from(self.rows[i].end));
        for i in start..self.rows.len() {
            acc += f64::from(non_neg(self.rows[i].height));
            let prev = i.checked_sub(1).map_or(0.0, |p| self.rows[p].end);
            let val = acc as f32;
            self.rows[i].end = if val.is_finite() {
                val.max(prev)
            } else {
                f32::MAX
            };
        }
    }

    fn sync_metrics(&mut self, width: f32, keep: usize) {
        let ends: Vec<f32> = self.rows[..keep].iter().map(|r| r.end).collect();
        self.metrics.set_ends(px(width), &ends);
        self.metrics.small = self.prepend.keeps_small();
    }
}

/// Shared interior-mutable handle persisting [`Metrics`] and row heights for one tab.
#[derive(Clone, Debug, Default)]
pub struct WindowMetrics(Rc<RefCell<WindowMetricsInner>>);

impl WindowMetrics {
    /// Creates an empty [`WindowMetrics`] handle.
    pub fn new() -> Self {
        Self::default()
    }
    /// Clears all cached measurements, fingerprints, and width state.
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
    /// Clears cached measurements when `count` drops below [`BLOCK_THRESHOLD`].
    pub fn reset_if_below_threshold(&self, count: usize) {
        if count < BLOCK_THRESHOLD {
            self.clear();
        }
    }
    /// Returns `true` when no row heights are currently cached.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().rows.is_empty()
    }
    /// Returns the number of rows currently backed by measured heights.
    pub fn measured_len(&self) -> usize {
        self.0.borrow().rows.len()
    }
    /// Returns the cached layout width associated with the recorded heights.
    pub fn measured_width(&self) -> Pixels {
        px(self.0.borrow().measured_width)
    }
    /// Returns the total cached height (px) across all measured rows.
    pub fn total_height(&self) -> f32 {
        self.0.borrow().rows.last().map_or(0.0, |r| r.end)
    }
    /// Returns the cumulative slot-top offset (px) for `index`, estimating unmeasured rows.
    pub fn row_top_offset(&self, index: usize) -> f32 {
        self.0.borrow().row_top_offset(index)
    }
    /// Returns where the message itself starts inside row `index`, from the top of the column.
    pub fn row_body_top(&self, index: usize) -> f32 {
        self.0.borrow().row_visual_top(index)
    }
    /// Returns the current estimated row height (px) used for unmeasured rows.
    pub fn estimated_row_height(&self) -> f32 {
        self.0.borrow().estimated_row_height()
    }
    /// Returns the [`WindowSliceSnapshot`] from the most recent windowed render pass.
    pub fn last_slice(&self) -> Option<WindowSliceSnapshot> {
        self.0.borrow().last_slice
    }
    /// Returns and clears the mid-frame resize remeasure flag.
    pub fn take_needs_remeasure(&self) -> bool {
        std::mem::take(&mut self.0.borrow_mut().needs_remeasure)
    }
    /// Returns `true` when `self` and `other` point to the same underlying allocation.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    /// Populates contiguous measured slot heights at `width` (used by deterministic tests).
    pub fn record_slot_heights(&self, width: Pixels, heights: &[f32]) {
        let mut inner = self.0.borrow_mut();
        let w = non_neg(design(width));
        inner.capped = None;
        inner.measured_width = w;
        inner.rows = heights
            .iter()
            .map(|&raw| {
                let h = non_neg(raw);
                RowGeom {
                    height: h,
                    sticky_height: h,
                    ..RowGeom::default()
                }
            })
            .collect();
        inner.rebuild_ends_from(0);
        let len = inner.rows.len();
        inner.sync_metrics(w, len);
        inner.needs_remeasure = false;
    }

    pub(crate) fn with_inner_metrics<R>(&self, f: impl FnOnce(&mut Metrics) -> R) -> R {
        f(&mut self.0.borrow_mut().metrics)
    }

    pub(crate) fn fill_missing_tops(
        &self,
        generation: u64,
        col_y: f32,
        vp_top: f32,
        user_ids: &[(usize, String)],
        sink: &MessageTops,
    ) {
        let inner = self.0.borrow();
        if inner.generation != generation {
            return;
        }
        let mut out = sink.borrow_mut();
        for (idx, id) in user_ids {
            if !out.contains_key(id) {
                let rel = col_y + inner.row_visual_top(*idx) - vp_top;
                if rel.is_finite() {
                    out.insert(id.clone(), rel);
                }
            }
        }
    }
}

pub(crate) type LeadingSampleCell = Rc<RefCell<Option<StickyChildSample>>>;
pub(crate) type ColOriginCell = Rc<Cell<Option<f32>>>;
pub(crate) type WindowFrameStart = (Viewport, WindowFrameGuard, (u64, ColOriginCell));

struct LeadingStickySpec {
    entry: Option<StickyUserEntry>,
    top_offset: f32,
    bottom_offset: f32,
    row_height: f32,
    sample: LeadingSampleCell,
}

/// Handoff from `attach_transcript_trackers` to `optional_sticky_prompt` for a pinned
/// user message located above `win.visible.start`.
pub(crate) struct LeadingStickyHandle {
    pub(crate) entry: StickyUserEntry,
    pub(crate) sample: LeadingSampleCell,
    pub(crate) fallback_samples: Option<StickySamples>,
}

/// Per-frame window layout plan consumed once by `attach_transcript_trackers`.
pub(crate) struct WindowRenderPlan {
    metrics: WindowMetrics,
    probes: prepend::Probes,
    generation: u64,
    count: usize,
    known_count: usize,
    requested_width: f32,
    has_leading: bool,
    has_trailing: bool,
    has_tail_wait: bool,
    first_visible_mt: f32,
    leading_px: Pixels,
    trailing_px: Pixels,
    visible: Range<usize>,
    unmeasured: Range<usize>,
    facts: Shared,
    child_counts: Vec<u8>,
    row_weights: Vec<usize>,
    expected_min_children: usize,
    col_origin_y: Rc<Cell<Option<f32>>>,
    leading: Option<LeadingStickySpec>,
    resize_anchor: Option<resize::ResizeAnchor>,
}

thread_local! {
    static PENDING_PLAN: RefCell<Option<WindowRenderPlan>> = const { RefCell::new(None) };
    static PENDING_STICKY: RefCell<Option<LeadingStickyHandle>> = const { RefCell::new(None) };
}

fn restore_tls<T>(key: &'static std::thread::LocalKey<RefCell<Option<T>>>, slot: &mut Option<T>) {
    let prev = slot.take();
    let old = key
        .try_with(|c| {
            c.try_borrow_mut()
                .ok()
                .map(|mut s| std::mem::replace(&mut *s, prev))
        })
        .ok()
        .flatten();
    drop(old);
}

/// RAII guard restoring frame-scoped windowing thread-locals after a render call.
pub(crate) struct WindowFrameGuard {
    prev_plan: Option<WindowRenderPlan>,
    prev_sticky: Option<LeadingStickyHandle>,
}

impl Drop for WindowFrameGuard {
    fn drop(&mut self) {
        restore_tls(&PENDING_PLAN, &mut self.prev_plan);
        restore_tls(&PENDING_STICKY, &mut self.prev_sticky);
    }
}

/// Prepares `metrics` for a windowed render of `state` (`messages.len() >= BLOCK_THRESHOLD`)
/// and installs the frame-scoped [`WindowRenderPlan`] for `attach_transcript_trackers`.
pub(crate) fn begin_window_frame(
    metrics: &WindowMetrics,
    state: &TranscriptState,
    viewport: Viewport,
) -> WindowFrameStart {
    let msgs = &state.messages;
    let count = msgs.len();
    let shared = row_facts::of(msgs);
    let facts = shared.borrow();
    let (child_counts, first_mts) = (facts.children.clone(), &facts.tops);
    let key = (msgs.revision(), state_key(state));

    let (eff_vp, plan, generation, col_origin_y) = {
        let mut inner = metrics.0.borrow_mut();
        let req_w = non_neg(design(viewport.size.width));
        let (eff_w, eff_anchor) = inner.prepare_width(req_w, key, viewport, state, &facts);
        inner.needs_remeasure = false;
        let eff_vp = Viewport {
            size: size(px(eff_w), viewport.size.height),
            anchor: eff_anchor,
        };
        inner.rows.truncate(count);
        let from = inner.fingerprint_from(state, &facts, key.1, req_w);
        let new_fps = compute_fingerprints(state, &facts.runs, first_mts, from);
        wings_ui::work::count(|w| w.rows_planned += new_fps.len() as u64);
        if inner.fingerprints.is_empty() && !inner.rows.is_empty() {
            inner.fingerprints.clone_from(&new_fps);
        }
        // Keep the final row in `unmeasured` so `view.rs` preserves `MessageBottoms` and
        // `ScrollPillState`'s 48px/16px hysteresis even when scrolled inside overscan.
        let mut keep = inner.rows.len().min(count.saturating_sub(1));
        inner.sync_metrics(eff_w, keep);
        let mut win = inner.metrics.peek_window(0, count, eff_vp);
        let bad = (from..keep).find(|&i| {
            let was = inner.fingerprints.get(i).copied();
            !inner.rows[i].guess && was != Some(new_fps[i - from]) && !win.visible.contains(&i)
        });
        if let Some(cut) = bad {
            inner.rows.truncate(cut);
            keep = cut;
            inner.sync_metrics(eff_w, keep);
            win = inner.metrics.peek_window(0, count, eff_vp);
        }
        let body_limit = inner.cover_guesses(&mut win, keep, eff_vp, &child_counts);
        inner.fingerprints.truncate(from);
        inner.fingerprints.extend(new_fps);
        inner.looks_of = Some(key);
        inner.last_slice = Some(snapshot_of(count, keep, &win));
        let generation = inner.generation;
        let leading = if state.prompt_ui.unpinned {
            None
        } else {
            build_leading_sticky(msgs, &inner, win.visible.start)
        };
        let col_origin_y = Rc::new(Cell::new(None));
        let (has_leading, has_trailing) = (win.leading > px(0.0), win.trailing > px(0.0));
        let has_tail_wait = should_show_tail_wait_row(state);
        let first_visible_mt = if has_leading {
            0.0
        } else {
            win.visible
                .clone()
                .chain(win.unmeasured.clone())
                .find(|&idx| child_counts[idx] > 0)
                .map_or(0.0, |idx| first_mts[idx])
        };
        let expected_min_children = usize::from(has_leading)
            + usize::from(has_trailing)
            + sum_children(&child_counts, &win.visible)
            + sum_children(&child_counts, &win.unmeasured);
        let plan = WindowRenderPlan {
            metrics: metrics.clone(),
            // Capture before note_frame consumes the one-shot pinned row.
            resize_anchor: (!inner.rows.is_empty())
                .then(|| inner.capture_resize_anchor(eff_vp.anchor, msgs, &facts)),
            probes: inner.note_frame(msgs, &win, body_limit, eff_vp, first_mts, &child_counts),
            generation,
            count,
            known_count: keep,
            requested_width: req_w,
            has_leading,
            has_trailing,
            has_tail_wait,
            first_visible_mt,
            leading_px: win.leading,
            trailing_px: win.trailing,
            visible: win.visible,
            unmeasured: win.unmeasured,
            child_counts,
            row_weights: facts.weights.clone(),
            facts: Rc::clone(&shared),
            expected_min_children,
            col_origin_y: Rc::clone(&col_origin_y),
            leading,
        };
        (eff_vp, plan, generation, col_origin_y)
    };

    let guard = WindowFrameGuard {
        prev_plan: PENDING_PLAN.with(|c| c.borrow_mut().replace(plan)),
        prev_sticky: PENDING_STICKY.with(|c| c.borrow_mut().take()),
    };
    (eff_vp, guard, (generation, col_origin_y))
}

/// Consumes the active [`WindowRenderPlan`] during `attach_transcript_trackers` and stages
/// any off-window leading sticky prompt for `optional_sticky_prompt`.
pub(crate) fn take_window_plan(
    has_sticky_samples: bool,
) -> (Option<WindowRenderPlan>, Option<StickySamples>) {
    let Some(mut plan) = PENDING_PLAN.with(|c| c.borrow_mut().take()) else {
        return (None, None);
    };
    let mut fallback = None;
    if let Some(ls) = plan.leading.as_mut()
        && let Some(entry) = ls.entry.take()
    {
        let fb = (!has_sticky_samples).then(StickySamples::default);
        fallback = fb.clone();
        let handle = LeadingStickyHandle {
            entry,
            sample: Rc::clone(&ls.sample),
            fallback_samples: fb,
        };
        let _ = PENDING_STICKY.with(|c| c.borrow_mut().replace(handle));
    }
    (Some(plan), fallback)
}

/// Consumes the staged off-window leading sticky prompt inside `optional_sticky_prompt`.
pub(crate) fn take_leading_sticky() -> Option<LeadingStickyHandle> {
    PENDING_STICKY.with(|c| c.borrow_mut().take())
}

struct MeasureCursor {
    index: usize,
    prev_bottom: f32,
    first_changed: Option<usize>,
}

fn is_plain_empty(meta: &ColumnChildMeta) -> bool {
    meta.weight == 0 && meta.sticky_entry.is_none()
}

impl WindowRenderPlan {
    fn is_direct_tops_match(
        &self,
        children_len: usize,
        metas: &[ColumnChildMeta],
        tops: &RowTopsSink,
    ) -> bool {
        let k = self.expected_min_children;
        let expected = k + usize::from(self.has_tail_wait);
        if self.has_leading
            || self.has_trailing
            || self.visible != (0..self.known_count)
            || self.unmeasured != (self.known_count..self.count)
            || children_len != expected
            || metas.len() != expected
            || (self.has_tail_wait && !is_plain_empty(&metas[k]))
        {
            return false;
        }
        let slots = &metas[..k];
        tops.matches_metas(slots) && (k == 0 || !tops.matches_metas(&slots[..k - 1]))
    }

    fn fallback_tops(
        &self,
        tops: Option<&RowTopsSink>,
        children: &[Bounds<Pixels>],
        metas: &[ColumnChildMeta],
        vp: Bounds<Pixels>,
    ) {
        if let Some(t) = tops {
            let aligned = self.is_direct_tops_match(children.len(), metas, t);
            let slice = if aligned {
                &children[..self.expected_min_children]
            } else {
                children
            };
            record_row_tops(t, slice, aligned, vp);
        }
    }

    /// Records measured row bounds into [`WindowMetrics`], appends virtualized trailing
    /// weights to `bottoms`, updates the leading sticky sample, and preserves `row_tops`
    /// (`PENDING_ROW_TOPS`) for both rendered and off-window rows. Returns `true` only when
    /// a mid-frame width change requires a deferred redraw of the partial pass.
    pub(crate) fn record_prepaint(
        &self,
        children: &[Bounds<Pixels>],
        metas: &[ColumnChildMeta],
        bottoms: Option<&MessageBottoms>,
        row_tops: Option<&RowTopsSink>,
        vp: Bounds<Pixels>,
        capped: Option<CappedColumn>,
    ) -> bool {
        let expected_children = self.expected_min_children + usize::from(self.has_tail_wait);
        let trailing_ix =
            usize::from(self.has_leading) + sum_children(&self.child_counts, &self.visible);
        let shape_ok = children.len() == expected_children
            && children.len() == metas.len()
            && !children.is_empty()
            && is_valid_viewport(vp)
            && (!self.has_leading || is_plain_empty(&metas[0]))
            && (!self.has_trailing || is_plain_empty(&metas[trailing_ix]))
            && (!self.has_tail_wait || is_plain_empty(&metas[self.expected_min_children]));
        if !shape_ok {
            self.fallback_tops(row_tops, children, metas, vp);
            return false;
        }
        let first_y = design(children[0].origin.y);
        let col_y = if self.has_leading {
            first_y
        } else {
            first_y - self.first_visible_mt
        };
        if !col_y.is_finite() {
            self.fallback_tops(row_tops, children, metas, vp);
            return false;
        }
        let actual_w = design(vp.size.width);
        let full_pass = self.visible.is_empty() && self.unmeasured == (0..self.count);
        let resized = self.requested_width > 0.0
            && (actual_w - self.requested_width).abs() > WIDTH_MATCH_EPS_PX;
        let mut inner = self.metrics.0.borrow_mut();
        if inner.generation != self.generation || inner.fingerprints.len() != self.count {
            drop(inner);
            self.fallback_tops(row_tops, children, metas, vp);
            return false;
        }
        if inner.capped != capped {
            inner.capped = None;
        }
        if resized && !full_pass {
            let trigger = !inner.needs_remeasure;
            // A changed visible slot also retires the measurement before we reuse it.
            if inner.capped.is_some() {
                self.record_partial(&mut inner, col_y, children, metas);
            }
            inner.resize(actual_w, children, self.resize_anchor);
            inner.needs_remeasure = true;
            drop(inner);
            self.fallback_tops(row_tops, children, metas, vp);
            return trigger;
        }
        if full_pass {
            self.record_full(&mut inner, actual_w, col_y, children, metas);
            // A cold pass may still be resolving initial fonts or scroll geometry.
            inner.capped =
                capped.filter(|c| self.requested_width > 0.0 && !resized && c.matches(children));
        } else {
            self.record_partial(&mut inner, col_y, children, metas);
        }
        inner.finish_prepaint_resize(self, children, capped, resized, col_y - design(vp.top()));
        let (mw, len) = (inner.measured_width, inner.rows.len());
        inner.sync_metrics(mw, len);
        self.col_origin_y.set(Some(col_y));
        if let Some(sink) = bottoms
            && self.visible.end < self.known_count
        {
            let mut out = sink.borrow_mut();
            for idx in self.visible.end..self.known_count {
                let w = self.row_weights[idx];
                let end_y = col_y + inner.rows[idx].end;
                if w > 0 && end_y.is_finite() {
                    out.push((px(end_y), w));
                }
            }
        }
        if let Some(ls) = &self.leading {
            let (top, bottom) = (col_y + ls.top_offset, col_y + ls.bottom_offset);
            *ls.sample.borrow_mut() =
                (top.is_finite() && bottom.is_finite()).then_some(StickyChildSample {
                    top,
                    bottom,
                    entry_index: Some(0),
                    row_height: ls.row_height,
                });
        }
        if let Some(tops) = row_tops {
            tops.set_window(self.tops(), col_y, vp);
        }
        false
    }

    fn record_full(
        &self,
        inner: &mut WindowMetricsInner,
        actual_w: f32,
        col_y: f32,
        children: &[Bounds<Pixels>],
        metas: &[ColumnChildMeta],
    ) {
        inner.measured_width = actual_w;
        inner.rows.clear();
        inner.rows.reserve(self.count);
        let (mut cur, mut prev_end) = (0usize, 0.0_f32);
        for &count in self.child_counts.iter().take(self.count) {
            let n = usize::from(count);
            if n == 0 {
                inner.rows.push(RowGeom {
                    end: prev_end,
                    ..RowGeom::default()
                });
                continue;
            }
            let last = children[cur + n - 1];
            let raw_end = design(last.bottom()) - col_y;
            let end = if raw_end.is_finite() {
                raw_end.max(prev_end)
            } else {
                prev_end
            };
            inner.rows.push(RowGeom {
                height: non_neg(end - prev_end),
                end,
                body_offset: non_neg(design(last.origin.y) - (col_y + prev_end)),
                sticky_height: metas[cur + n - 1].sticky_height(design(last.size.height)),
                guess: false,
            });
            prev_end = end;
            cur += n;
        }
    }

    fn record_partial(
        &self,
        inner: &mut WindowMetricsInner,
        col_y: f32,
        children: &[Bounds<Pixels>],
        metas: &[ColumnChildMeta],
    ) {
        let prev_bottom = if self.has_leading {
            design(children[0].bottom())
        } else {
            col_y
        };
        let mut st = MeasureCursor {
            index: usize::from(self.has_leading),
            prev_bottom,
            first_changed: None,
        };
        self.apply_range(inner, self.visible.clone(), children, metas, &mut st);
        if self.has_trailing {
            st.prev_bottom = design(children[st.index].bottom());
            st.index += 1;
        }
        self.apply_range(inner, self.unmeasured.clone(), children, metas, &mut st);
        if let Some(start) = st.first_changed {
            inner.capped = None;
            inner.rebuild_ends_from(start);
        }
    }

    fn apply_range(
        &self,
        inner: &mut WindowMetricsInner,
        range: Range<usize>,
        children: &[Bounds<Pixels>],
        metas: &[ColumnChildMeta],
        st: &mut MeasureCursor,
    ) {
        for idx in range {
            let n = usize::from(self.child_counts[idx]);
            let (h, body_off, sticky_h) = if n == 0 {
                (0.0, 0.0, 0.0)
            } else {
                let last = children[st.index + n - 1];
                let end_y = design(last.bottom());
                let g = (
                    non_neg(end_y - st.prev_bottom),
                    non_neg(design(last.origin.y) - st.prev_bottom),
                    metas[st.index + n - 1].sticky_height(design(last.size.height)),
                );
                if end_y.is_finite() {
                    st.prev_bottom = end_y;
                }
                st.index += n;
                g
            };
            if let Some(row) = inner.rows.get_mut(idx) {
                row.guess = false;
                if (h - row.height).abs() > HEIGHT_CHANGE_EPS_PX {
                    row.height = h;
                    st.first_changed = Some(st.first_changed.map_or(idx, |c| c.min(idx)));
                }
                if (body_off - row.body_offset).abs() > HEIGHT_CHANGE_EPS_PX {
                    inner.capped = None;
                    row.body_offset = body_off;
                }
                if (sticky_h - row.sticky_height).abs() > HEIGHT_CHANGE_EPS_PX {
                    inner.capped = None;
                    row.sticky_height = sticky_h;
                }
            } else if idx == inner.rows.len() {
                let prev_end = inner.rows.last().map_or(0.0, |r| r.end);
                let val = (f64::from(prev_end) + f64::from(h)) as f32;
                let end = if val.is_finite() {
                    val.max(prev_end)
                } else {
                    f32::MAX
                };
                inner.rows.push(RowGeom {
                    height: h,
                    end,
                    body_offset: body_off,
                    sticky_height: sticky_h,
                    guess: false,
                });
            }
        }
    }
}

fn non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

impl ColumnChildMeta {
    pub(crate) fn sticky_height(&self, raw: f32) -> f32 {
        self.sticky_entry.as_ref().map_or(0.0, |(_, cell)| {
            non_neg(cell.as_ref().and_then(|c| c.get()).unwrap_or(raw))
        })
    }
}

fn is_pinnable_user(msg: &TranscriptMessage) -> bool {
    msg.role == MessageRole::User && prompt_pins(msg) && delivered(msg).is_none() && {
        let has_body = !msg.content.trim().is_empty();
        has_body || is_chip_only_turn(has_body, &msg.attachments)
    }
}

fn build_leading_sticky(
    msgs: &[TranscriptMessage],
    inner: &WindowMetricsInner,
    visible_start: usize,
) -> Option<LeadingStickySpec> {
    let idx = msgs[..visible_start].iter().rposition(is_pinnable_user)?;
    let row = inner.rows.get(idx)?;
    let top_offset = inner.row_top_offset(idx) + row.body_offset;
    let raw_h = non_neg(row.end - top_offset);
    let row_height = if row.sticky_height.is_finite() && row.sticky_height > 0.0 {
        row.sticky_height
    } else {
        raw_h
    };
    (row_height > 0.0 && top_offset.is_finite() && row.end.is_finite()).then(|| LeadingStickySpec {
        entry: Some(StickyUserEntry {
            sticky_prefix: LEADING_STICKY_PREFIX.to_owned(),
            msg: msgs[idx].clone(),
            covered: Rc::default(),
        }),
        top_offset,
        bottom_offset: row.end,
        row_height,
        sample: Rc::new(RefCell::new(None)),
    })
}

fn sum_children(counts: &[u8], range: &Range<usize>) -> usize {
    range.clone().map(|i| usize::from(counts[i])).sum()
}
