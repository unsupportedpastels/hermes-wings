//! Windowing for oversized transcripts and answers.
//!
//! Computes visible slices and leading/trailing spacer heights once the item
//! count reaches [`BLOCK_THRESHOLD`], backed by measured cumulative row ends.
use std::collections::HashMap;
use std::ops::Range;
use wings_ui::scale::{design, px};

use gpui::{Bounds, ListOffset, Pixels, Size};

#[path = "row_looks.rs"]
mod row_looks;
#[path = "warm_layout.rs"]
mod warm_layout;
#[path = "window_metrics.rs"]
mod window_metrics;
#[path = "window_rows.rs"]
mod window_rows;

pub(crate) use row_looks::{compute_fingerprints, state_key};
pub use warm_layout::WarmSavedAnchor;
pub use window_metrics::{DEFAULT_ESTIMATED_ROW_HEIGHT_PX, WindowMetrics};
pub use window_metrics::{RestoreOutcome, SAVED_ROW_BYTES, SavedHeights};
pub(crate) use window_metrics::{
    WindowTops, begin_window_frame, is_windowed, planned_window, probe_row, take_leading_sticky,
    take_window_plan,
};
pub use window_rows::{WindowedRows, render_windowed_rows};

/// Snapshot of the most recent windowed transcript render pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowSliceSnapshot {
    /// Total message count evaluated on that pass.
    pub count: usize,
    /// Number of messages backed by cached heights (`0..known`) passed to [`Metrics`].
    pub known: usize,
    /// Leading spacer height in logical pixels.
    pub leading: f32,
    /// Inclusive start of the rendered measured slice.
    pub visible_start: usize,
    /// Exclusive end of the rendered measured slice.
    pub visible_end: usize,
    /// Trailing spacer height in logical pixels.
    pub trailing: f32,
    /// Inclusive start of the rendered unmeasured tail slice.
    pub unmeasured_start: usize,
    /// Exclusive end of the rendered unmeasured tail slice.
    pub unmeasured_end: usize,
}

impl WindowSliceSnapshot {
    /// Returns the total number of message entries rendered on that pass.
    pub const fn rendered_count(self) -> usize {
        self.visible_end.saturating_sub(self.visible_start)
            + self.unmeasured_end.saturating_sub(self.unmeasured_start)
    }

    /// Returns `true` when at least one message row was replaced by a spacer.
    pub const fn is_virtualized(self) -> bool {
        self.rendered_count() < self.count
    }
}

pub(crate) fn snapshot_of(count: usize, known: usize, win: &BlockWindow) -> WindowSliceSnapshot {
    WindowSliceSnapshot {
        count,
        known,
        leading: design(win.leading),
        visible_start: win.visible.start,
        visible_end: win.visible.end,
        trailing: design(win.trailing),
        unmeasured_start: win.unmeasured.start,
        unmeasured_end: win.unmeasured.end,
    }
}

pub(crate) fn resolve_sticky_with_leading(
    leading: Option<crate::view::sticky_prompt::StickyChildSample>,
    samples: &[crate::view::sticky_prompt::StickyChildSample],
    viewport_top: f32,
    viewport_bottom: f32,
) -> Option<crate::view::sticky_prompt::StickyPromptPlacement> {
    let Some(lead) = leading else {
        return crate::view::sticky_prompt::resolve_sticky_prompt(
            samples,
            viewport_top,
            viewport_bottom,
        );
    };
    let mut combined = Vec::with_capacity(samples.len() + 1);
    combined.push(lead);
    combined.extend_from_slice(samples);
    crate::view::sticky_prompt::resolve_sticky_prompt(&combined, viewport_top, viewport_bottom)
}

/// Maximum number of per-tab [`WindowMetrics`] entries retained per workspace owner.
pub const MAX_TAB_WINDOW_METRICS: usize = 64;

#[derive(Clone, Debug)]
struct TabMetricsEntry {
    session_key: Option<String>,
    metrics: WindowMetrics,
    last_used: u64,
}

/// Chats whose heights are kept after their tab moved on, as many as stay in the warm cache.
const MAX_LEFT_CHATS: usize = 24;

/// Owner-scoped, bounded map of per-tab [`WindowMetrics`] handles (never a global `static`).
///
/// Switching sessions within the same tab keeps the heights of the chat it leaves, while switching
/// between open tabs keeps each tab's measurements until closed or LRU-evicted at
/// [`MAX_TAB_WINDOW_METRICS`].
#[derive(Clone, Debug, Default)]
pub struct TabMetricsMap {
    entries: HashMap<String, TabMetricsEntry>,
    /// Heights of chats a tab has left, the oldest first, for the way back.
    left: Vec<(String, WindowMetrics)>,
    clock: u64,
}

impl TabMetricsMap {
    /// Returns the [`WindowMetrics`] for `tab_id`, resetting it when `session_key` changed.
    pub fn get_or_insert(&mut self, tab_id: &str, session_key: Option<&str>) -> WindowMetrics {
        self.clock = self.clock.saturating_add(1);
        let stamp = self.clock;
        if let Some(entry) = self.entries.get_mut(tab_id) {
            if entry.session_key.as_deref() != session_key {
                let back = session_key.and_then(|key| self.left.iter().position(|(k, _)| k == key));
                let next = back.map(|at| self.left.remove(at).1).unwrap_or_default();
                let old = std::mem::replace(&mut entry.metrics, next);
                if let Some(key) = entry.session_key.take().filter(|_| !old.is_empty()) {
                    self.left.retain(|(k, _)| *k != key);
                    if self.left.len() >= MAX_LEFT_CHATS {
                        self.left.remove(0);
                    }
                    self.left.push((key, old));
                }
                entry.session_key = session_key.map(str::to_owned);
            }
            entry.last_used = stamp;
            return entry.metrics.clone();
        }
        if self.entries.len() >= MAX_TAB_WINDOW_METRICS
            && let Some(evict) = self
                .entries
                .iter()
                .min_by(|(ka, a), (kb, b)| a.last_used.cmp(&b.last_used).then_with(|| ka.cmp(kb)))
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&evict);
        }
        let metrics = WindowMetrics::new();
        self.entries.insert(
            tab_id.to_owned(),
            TabMetricsEntry {
                session_key: session_key.map(str::to_owned),
                metrics: metrics.clone(),
                last_used: stamp,
            },
        );
        metrics
    }

    /// Returns the cached [`WindowMetrics`] for `tab_id` if present.
    pub fn get(&self, tab_id: &str) -> Option<WindowMetrics> {
        self.entries.get(tab_id).map(|e| e.metrics.clone())
    }

    /// Returns the session key currently tracked for `tab_id`, if any.
    pub fn session_of(&self, tab_id: &str) -> Option<&str> {
        self.entries
            .get(tab_id)
            .and_then(|e| e.session_key.as_deref())
    }

    /// Removes `tab_id`, returning `true` when an entry was removed.
    pub fn remove_tab(&mut self, tab_id: &str) -> bool {
        self.entries.remove(tab_id).is_some()
    }

    /// Retains only tab entries for which `keep` returns `true`.
    pub fn retain_tabs(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.entries.retain(|k, _| keep(k));
    }

    /// Retains only tab entries for which `keep` returns `true`, passing each dropped tab's
    /// identifier, session key, and metrics handle to `on_drop`.
    pub fn retain_tabs_with(
        &mut self,
        mut keep: impl FnMut(&str) -> bool,
        mut on_drop: impl FnMut(&str, Option<&str>, WindowMetrics),
    ) {
        let drop_keys: Vec<String> = self.entries.keys().filter(|k| !keep(k)).cloned().collect();
        for key in drop_keys {
            if let Some(entry) = self.entries.remove(&key) {
                on_drop(&key, entry.session_key.as_deref(), entry.metrics);
            }
        }
    }

    /// Retains only parked session metrics for which `keep` returns `true`.
    pub fn retain_left(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.left.retain(|(k, _)| keep(k));
    }

    /// Removes all per-tab entries.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.left.clear();
    }

    /// Returns the number of tracked tabs.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no tabs are tracked.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` when `tab_id` is currently stored.
    pub fn contains_tab(&self, tab_id: &str) -> bool {
        self.entries.contains_key(tab_id)
    }
}

/// Visible viewport dimensions and optional scroll anchor supplied to [`Metrics::window`].
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    /// Viewport width and height in logical pixels.
    pub size: Size<Pixels>,
    /// Scroll anchor (`None` while following the tail so layout walks backward from the end).
    pub anchor: Option<ListOffset>,
}

/// Minimum item count required before transcript windowing activates.
pub const BLOCK_THRESHOLD: usize = 32;

/// Width-keyed cache of cumulative item bottom offsets in logical pixels.
#[derive(Clone, Debug, Default)]
pub struct Metrics {
    width: Pixels,
    ends: Vec<Pixels>,
    /// Fewer than [`BLOCK_THRESHOLD`] items are windowed as well.
    small: bool,
}

/// Computed window slice and leading/trailing spacer heights for one render pass.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockWindow {
    /// Height of the placeholder spacer above [`Self::visible`].
    pub leading: Pixels,
    /// Range of measured items to render inside (plus overscan around) the viewport.
    pub visible: Range<usize>,
    /// Height of the placeholder spacer between [`Self::visible`] and [`Self::unmeasured`].
    pub trailing: Pixels,
    /// Range of trailing items lacking cached measurements (always rendered once to measure).
    pub unmeasured: Range<usize>,
}

fn non_neg_finite(value: Pixels) -> Pixels {
    let raw = design(value);
    if raw.is_finite() && raw > 0.0 {
        px(raw)
    } else {
        px(0.)
    }
}

fn sat_add(a: Pixels, b: Pixels) -> Pixels {
    let sum = design(a) + design(b);
    if sum.is_finite() {
        px(sum)
    } else {
        Pixels::MAX
    }
}

impl Metrics {
    /// Discards cached offsets starting at `keep`.
    pub fn truncate(&mut self, keep: usize) {
        self.ends.truncate(keep);
    }

    /// Clears all cached offsets and resets the cached layout width.
    pub fn clear(&mut self) {
        self.ends.clear();
        self.width = px(0.);
    }

    /// Returns the cached layout width associated with the recorded offsets.
    pub fn width(&self) -> Pixels {
        self.width
    }

    /// Returns the cumulative top offset of `index`, or `None` when past the measured range.
    pub fn offset_of(&self, index: usize) -> Option<Pixels> {
        if index == 0 {
            Some(px(0.))
        } else {
            self.ends.get(index - 1).copied()
        }
    }

    /// Returns the cumulative bottom offset of `index`, or `None` when unmeasured.
    pub fn end_of(&self, index: usize) -> Option<Pixels> {
        self.ends.get(index).copied()
    }

    pub(crate) fn set_ends(&mut self, width: Pixels, ends: &[f32]) {
        self.width = non_neg_finite(width);
        self.ends.clear();
        self.ends.reserve(ends.len());
        let mut prev = 0.0_f32;
        for &raw in ends {
            let next = if raw.is_finite() { raw.max(prev) } else { prev };
            self.ends.push(px(next));
            prev = next;
        }
    }

    fn offset(&self, i: usize) -> Pixels {
        if i == 0 { px(0.) } else { self.ends[i - 1] }
    }

    fn compute_window(
        &self,
        i: usize,
        count: usize,
        known: usize,
        viewport: Viewport,
    ) -> BlockWindow {
        let total = self.offset(known);
        let height = non_neg_finite(viewport.size.height);
        let top = match viewport.anchor {
            Some(a) if i > a.item_ix => px(0.),
            Some(a) if i == a.item_ix => non_neg_finite(a.offset_in_item).min(total - height),
            _ => total - height,
        }
        .max(px(0.));
        let slice = &self.ends[..known];
        let start = slice.partition_point(|y| *y < top - px(160.));
        let end_bound = sat_add(sat_add(top, height), px(160.));
        let end = slice
            .partition_point(|y| *y < end_bound)
            .saturating_add(1)
            .clamp(start, known);
        BlockWindow {
            leading: self.offset(start),
            visible: start..end,
            trailing: non_neg_finite(total - self.offset(end)),
            unmeasured: known..count,
        }
    }

    /// Computes the [`BlockWindow`] that [`Self::window`] would return without mutating state.
    pub fn peek_window(&self, i: usize, count: usize, viewport: Viewport) -> BlockWindow {
        let width = non_neg_finite(viewport.size.width);
        let known = if self.width != width || (count < BLOCK_THRESHOLD && !self.small) {
            0
        } else {
            self.ends.len().min(count)
        };
        self.compute_window(i, count, known, viewport)
    }

    /// Updates cached width/length bounds and returns the active [`BlockWindow`] for `count`.
    pub fn window(&mut self, i: usize, count: usize, viewport: Viewport) -> BlockWindow {
        let width = non_neg_finite(viewport.size.width);
        if self.width != width || (count < BLOCK_THRESHOLD && !self.small) {
            self.ends.clear();
            self.width = width;
        } else if self.ends.len() > count {
            self.ends.truncate(count);
        }
        self.compute_window(i, count, self.ends.len(), viewport)
    }

    /// Records measured bounds starting at `start`, truncating any suffix past `start`.
    pub fn record(&mut self, start: usize, bounds: Vec<Bounds<Pixels>>) {
        if start > self.ends.len() {
            return;
        }
        self.ends.truncate(start);
        let mut y = self.offset(self.ends.len());
        self.ends.extend(bounds.into_iter().map(|b| {
            y = sat_add(y, non_neg_finite(b.size.height));
            y
        }));
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, ListOffset, Pixels, point, px, size};

    use super::{BLOCK_THRESHOLD, Metrics, Viewport};

    fn uniform_bounds(count: usize, height: f32) -> Vec<Bounds<Pixels>> {
        (0..count)
            .map(|_| Bounds::new(point(px(0.), px(0.)), size(px(400.), px(height))))
            .collect()
    }

    #[test]
    fn below_threshold_and_width_change_invalidate_cache() {
        let mut metrics = Metrics::default();
        let viewport = Viewport {
            size: size(px(400.), px(200.)),
            anchor: None,
        };
        let initial = metrics.window(0, 40, viewport);
        assert_eq!(initial.visible, 0..0);
        assert_eq!(initial.unmeasured, 0..40);

        metrics.record(0, uniform_bounds(40, 20.));
        let small = metrics.window(0, BLOCK_THRESHOLD - 1, viewport);
        assert_eq!(small.leading, px(0.));
        assert_eq!(small.visible, 0..0);
        assert_eq!(small.trailing, px(0.));
        assert_eq!(small.unmeasured, 0..(BLOCK_THRESHOLD - 1));
        assert_eq!(metrics.window(0, 40, viewport).unmeasured, 0..40);

        metrics.record(0, uniform_bounds(40, 20.));
        let resized = metrics.window(
            0,
            40,
            Viewport {
                size: size(px(500.), px(200.)),
                anchor: None,
            },
        );
        assert_eq!(resized.visible, 0..0);
        assert_eq!(resized.unmeasured, 0..40);
    }

    #[test]
    fn anchors_and_overscan_select_expected_window() {
        let mut metrics = Metrics::default();
        let base_size = size(px(400.), px(200.));
        let _ = metrics.window(
            1,
            40,
            Viewport {
                size: base_size,
                anchor: None,
            },
        );
        metrics.record(0, uniform_bounds(40, 20.));

        let anchored = metrics.window(
            1,
            40,
            Viewport {
                size: base_size,
                anchor: Some(ListOffset {
                    item_ix: 1,
                    offset_in_item: px(400.),
                }),
            },
        );
        assert_eq!(anchored.leading, px(220.));
        assert_eq!(anchored.visible, 11..38);
        assert_eq!(anchored.trailing, px(40.));
        assert_eq!(anchored.unmeasured, 40..40);

        let after_anchor = metrics.window(
            1,
            40,
            Viewport {
                size: base_size,
                anchor: Some(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(999.),
                }),
            },
        );
        assert_eq!(after_anchor.leading, px(0.));
        assert_eq!(after_anchor.visible, 0..18);
        assert_eq!(after_anchor.trailing, px(440.));

        let following = metrics.window(
            1,
            40,
            Viewport {
                size: base_size,
                anchor: None,
            },
        );
        assert_eq!(following.leading, px(420.));
        assert_eq!(following.visible, 21..40);
        assert_eq!(following.trailing, px(0.));
        assert_eq!(following.unmeasured, 40..40);
    }

    #[test]
    fn truncate_and_record_update_cumulative_offsets() {
        let mut metrics = Metrics::default();
        let viewport = Viewport {
            size: size(px(400.), px(100.)),
            anchor: Some(ListOffset {
                item_ix: 1,
                offset_in_item: px(0.),
            }),
        };
        let _ = metrics.window(2, 32, viewport);
        metrics.record(0, uniform_bounds(32, 10.));
        metrics.truncate(10);
        assert_eq!(metrics.window(2, 35, viewport).unmeasured, 10..35);

        metrics.record(10, uniform_bounds(25, 20.));
        let win = metrics.window(2, 35, viewport);
        assert_eq!(win.leading, px(0.));
        assert_eq!(win.visible, 0..18);
        assert_eq!(win.trailing, px(340.));
        assert_eq!(win.unmeasured, 35..35);
    }

    #[test]
    fn shrinking_count_and_gapped_record_never_exceed_count() {
        let mut metrics = Metrics::default();
        let viewport = Viewport {
            size: size(px(400.), px(200.)),
            anchor: None,
        };
        let _ = metrics.window(0, 48, viewport);
        metrics.record(0, uniform_bounds(48, 20.));

        // Shrinking while staying >= BLOCK_THRESHOLD must truncate cached ends so
        // `visible` stays in `0..count` and `unmeasured` is never inverted.
        let shrunk = metrics.window(0, 36, viewport);
        assert!(shrunk.visible.end <= 36);
        assert_eq!(shrunk.unmeasured, 36..36);
        assert_eq!(shrunk.trailing, px(0.));

        // Stale record starting past the truncated end must not shift indices.
        metrics.truncate(12);
        metrics.record(20, uniform_bounds(10, 50.));
        assert_eq!(metrics.window(0, 36, viewport).unmeasured, 12..36);
    }

    #[test]
    fn empty_list_and_negative_or_non_finite_heights_stay_monotonic() {
        let mut metrics = Metrics::default();
        let vp = |h: f32, offset: Option<f32>| Viewport {
            size: size(px(400.), px(h)),
            anchor: offset.map(|offset_in_item| ListOffset {
                item_ix: 0,
                offset_in_item: px(offset_in_item),
            }),
        };

        let empty = metrics.window(0, 0, vp(200., None));
        assert_eq!(empty.visible, 0..0);
        assert_eq!(empty.unmeasured, 0..0);
        assert_eq!(empty.leading, px(0.));
        assert_eq!(empty.trailing, px(0.));

        let _ = metrics.window(0, BLOCK_THRESHOLD, vp(200., None));
        let mixed: Vec<_> = (0..BLOCK_THRESHOLD)
            .map(|ix| {
                let h = match ix % 4 {
                    0 => 20.,
                    1 => -30.,
                    2 => f32::NAN,
                    _ => f32::INFINITY,
                };
                Bounds::new(point(px(0.), px(0.)), size(px(400.), px(h)))
            })
            .collect();
        metrics.record(0, mixed);

        for height in [-500., -1., 0., 200., f32::NAN, f32::INFINITY] {
            for offset in [None, Some(-50.), Some(10.), Some(f32::NAN)] {
                let win = metrics.window(0, BLOCK_THRESHOLD, vp(height, offset));
                assert!(win.visible.start <= win.visible.end);
                assert!(win.visible.end <= BLOCK_THRESHOLD);
                assert!(win.leading >= px(0.));
                assert!(win.trailing >= px(0.));
            }
        }

        let cleared = metrics.window(0, 0, vp(200., None));
        assert_eq!(cleared.visible, 0..0);
        assert_eq!(cleared.leading, px(0.));
        assert_eq!(cleared.trailing, px(0.));
    }

    #[test]
    fn overflowing_heights_saturate_and_nan_width_does_not_thrash_cache() {
        let mut metrics = Metrics::default();
        let vp_nan = Viewport {
            size: size(px(f32::NAN), px(200.)),
            anchor: None,
        };
        assert_eq!(
            metrics.window(0, BLOCK_THRESHOLD, vp_nan).unmeasured,
            0..BLOCK_THRESHOLD
        );
        metrics.record(0, uniform_bounds(BLOCK_THRESHOLD, 20.));
        // Repeated NaN widths normalize to 0px rather than failing `NaN != NaN` every frame.
        assert_eq!(
            metrics.window(0, BLOCK_THRESHOLD, vp_nan).unmeasured,
            BLOCK_THRESHOLD..BLOCK_THRESHOLD
        );

        let vp_ok = Viewport {
            size: size(px(400.), px(200.)),
            anchor: Some(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }),
        };
        assert_eq!(
            metrics.window(0, BLOCK_THRESHOLD, vp_ok).unmeasured,
            0..BLOCK_THRESHOLD
        );
        metrics.record(0, uniform_bounds(BLOCK_THRESHOLD, 2.0e38));
        assert!(metrics.ends.iter().all(|y| f32::from(*y).is_finite()));
        assert!(metrics.ends.windows(2).all(|w| w[0] <= w[1]));

        let top_win = metrics.window(0, BLOCK_THRESHOLD, vp_ok);
        assert!(f32::from(top_win.leading).is_finite());
        assert!(f32::from(top_win.trailing).is_finite());
        assert!(top_win.trailing > px(0.));
        assert_eq!(top_win.visible, 0..1);

        let tail_win = metrics.window(
            0,
            BLOCK_THRESHOLD,
            Viewport {
                size: size(px(400.), px(200.)),
                anchor: None,
            },
        );
        assert!(f32::from(tail_win.leading).is_finite());
        assert!(f32::from(tail_win.trailing).is_finite());
        assert!(tail_win.visible.start < tail_win.visible.end);
        assert!(tail_win.visible.end <= BLOCK_THRESHOLD);
    }
}

pub(crate) fn compute_row_layout_meta(
    below: &[usize],
    plans: &[crate::turn_layout::RowPlan],
) -> (Vec<u8>, Vec<usize>, Vec<f32>) {
    let n = plans.len();
    let (mut counts, mut weights, mut mts) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    for (idx, plan) in plans.iter().enumerate() {
        let own = if plan.shown { below[idx] } else { 0 };
        let hidden: usize = crate::turn_layout::rows_behind(plans, idx)
            .map(|i| below[i])
            .sum();
        counts.push(u8::from(plan.summary.is_some()) + u8::from(plan.shown));
        weights.push(own + hidden);
        mts.push(plan.summary.map_or(plan.top, |(_, mt)| mt));
    }
    (counts, weights, mts)
}

#[cfg(test)]
#[path = "window_metrics_tests.rs"]
mod metrics_tests;
