//! Keeps measured heights when older messages arrive above them, and the reader where they are.
//!
//! The new rows get an estimated height until they are drawn. When a drawn row above the reader
//! turns out taller or shorter, [`WindowMetrics::hold_delta`] tells by how much before the scroll
//! container is placed, so the correction happens in the same frame.

use std::cell::Cell;
#[cfg(test)]
use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Window,
};
use wings_ui::scale::{cache_key, design, px};

use super::super::{BLOCK_THRESHOLD, BlockWindow};
use super::{
    DEFAULT_ESTIMATED_ROW_HEIGHT_PX, RowGeom, Viewport, WindowMetrics, WindowMetricsInner,
};
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::row_facts::{RowFacts, redo_from};
use crate::turn_layout::plan_rows;
use crate::windowing::row_looks::fingerprints_in;
use crate::work_runs::work_runs;

/// Rows at the old top that may have merged into an older message.
const MERGED_ROWS: usize = 8;
/// Conservative minimum slot height (px) for a non-folded guessed row (e.g. a single-line summary).
const MIN_GUESS_ROW_PX: f32 = 16.0;
/// Cap on extra visible rows mounted in one frame to cover an over-estimated guessed stretch.
const MAX_GUESS_COVER_ROWS: usize = 64;

type LayoutSlot = Rc<Cell<Option<LayoutId>>>;

#[derive(Clone, Debug, Default)]
pub(super) struct Prepend {
    ids: Vec<u64>,
    has_older: bool,
    absorbed: bool,
    /// First previously measured message at the join, for the arriving page only.
    join: Option<usize>,
    /// Contiguous previously measured seam rows flagged `guess` only to re-check their turn.
    join_measured: Range<usize>,
    /// Hash of `scale::cache_key()` for the cached row heights.
    scale_key: Option<u64>,
    can_shift: bool,
    shifted: Option<ShiftedPlan>,
    hold: Option<Hold>,
    /// One-shot target row `(index, include_row_margins, body_offset)` to anchor against the first
    /// emitted row on the next frame (reuses [`Hold`] + [`WindowMetrics::hold_delta`]).
    pub(super) pinned_anchor: Option<(usize, bool, f32)>,
}

/// Candidate for the next frame only. IDs position the slots, not their contents.
#[derive(Clone, Debug)]
struct ShiftedPlan {
    key: (u64, u64),
    added: usize,
    cut: usize,
}

impl Prepend {
    /// A chat that can still grow upwards is measured from its first row on.
    pub(super) fn keeps_small(&self) -> bool {
        self.has_older || self.absorbed
    }

    pub(super) fn scale_key(&self) -> Option<u64> {
        self.scale_key
    }

    pub(super) fn set_pinned_anchor(&mut self, index: usize, include_row_margins: bool, body: f32) {
        self.pinned_anchor = Some((index, include_row_margins, body));
    }

    pub(super) fn seed_saved(
        &mut self,
        ids: Vec<u64>,
        has_older: bool,
        absorbed: bool,
        scale_key: u64,
    ) {
        self.ids = ids;
        self.has_older = has_older;
        self.absorbed = absorbed;
        self.join = None;
        self.join_measured = 0..0;
        self.scale_key = Some(scale_key);
        self.can_shift = false;
        self.shifted = None;
        self.hold = None;
        self.pinned_anchor = None;
    }
}

/// Two rows whose distance is known by estimate, and by layout once the frame is laid out.
#[derive(Clone, Debug)]
pub(super) struct Hold {
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) use_body_top: bool,
    pub(super) expected: f32,
    pub(super) only_if_width_changed_from: Option<f32>,
    pub(super) top: LayoutSlot,
    pub(super) bottom: LayoutSlot,
}

pub(super) struct Probes {
    hold: Option<Hold>,
    watch_scale: bool,
}

pub(super) fn row_id(m: &TranscriptMessage) -> u64 {
    let mut h = DefaultHasher::new();
    m.id.hash(&mut h);
    h.finish()
}

pub(super) fn row_ids(messages: &[TranscriptMessage]) -> Vec<u64> {
    messages.iter().map(row_id).collect()
}

pub(super) fn current_scale_key() -> u64 {
    let mut h = DefaultHasher::new();
    cache_key().hash(&mut h);
    h.finish()
}

/// Median positive height of measured rows (falling back to guessed rows, then the default),
/// so a single giant reply cannot inflate every prepended row estimate by an order of magnitude.
pub(super) fn estimated_row_height(rows: &[RowGeom]) -> f32 {
    let mut hs: Vec<f32> = rows
        .iter()
        .filter(|r| !r.guess && r.height.is_finite() && r.height > 0.0)
        .map(|r| r.height)
        .collect();
    if hs.is_empty() {
        hs = rows
            .iter()
            .filter(|r| r.height.is_finite() && r.height > 0.0)
            .map(|r| r.height)
            .collect();
    }
    let n = hs.len();
    if n == 0 {
        DEFAULT_ESTIMATED_ROW_HEIGHT_PX
    } else {
        *hs.select_nth_unstable_by(n / 2, f32::total_cmp).1
    }
}

/// Whether `state` is drawn through `metrics` instead of as a whole.
pub(crate) fn is_windowed(state: &TranscriptState, metrics: &WindowMetrics) -> bool {
    let mut inner = metrics.0.borrow_mut();
    inner.prepend.has_older = state.has_older;
    state.messages.len() >= BLOCK_THRESHOLD || inner.prepend.keeps_small()
}

impl WindowMetrics {
    /// Whether a transcript of `count` messages is drawn through these metrics.
    pub fn windows(&self, count: usize) -> bool {
        count >= BLOCK_THRESHOLD || self.0.borrow().prepend.keeps_small()
    }

    /// Takes in rows that `messages` has above the measured ones. Returns the estimated height
    /// they add above the row the reader was at, `0` when nothing was added.
    pub fn absorb_older(&self, messages: &[TranscriptMessage]) -> f32 {
        let mut inner = self.0.borrow_mut();
        let (old, known) = (&inner.prepend.ids, inner.rows.len());
        if known == 0 || messages.len() <= old.len() || old.len() < known {
            return 0.0;
        }
        let new = row_ids(messages);
        if new[0] == old[0] {
            return 0.0;
        }
        let found = (0..known.min(MERGED_ROWS)).find_map(|gone| {
            let at = new.iter().position(|id| *id == old[gone])?;
            let same = new.len() - at >= old.len() - gone && new[at..].starts_with(&old[gone..]);
            (same && at > gone).then_some((gone, at))
        });
        let Some((gone, at)) = found else {
            return 0.0;
        };
        // A turn that was cut off at the old top folds differently now that it is whole.
        let turn = messages[at..]
            .iter()
            .position(|m| m.role != MessageRole::Assistant);
        let head_end = turn.map_or(messages.len(), |n| (at + n + 1).min(messages.len()));
        let plans = plan_rows(&messages[..head_end], &work_runs(&messages[..head_end]));
        let est = inner.estimated_row_height();
        let added = (0..at).map(|i| {
            let hidden = plans[i].summary.is_none() && !plans[i].shown;
            RowGeom {
                height: if hidden { 0.0 } else { est },
                guess: true,
                ..RowGeom::default()
            }
        });
        let before = gone.checked_sub(1).map_or(0.0, |i| inner.rows[i].end);
        let kept = inner.rows[gone];
        inner.prepend.join = (!kept.guess && kept.height > 0.0).then_some(at);
        inner.rows.splice(..gone, added);
        inner.fingerprints.splice(..gone, vec![0; at]);
        let prior = inner.looks_of.take();
        let cut = turn.map_or(inner.rows.len(), |n| (at + n + 1).min(inner.rows.len()));
        let join_start = (at..cut).find(|&i| !inner.rows[i].guess).unwrap_or(cut);
        let join_end = (join_start..cut)
            .find(|&i| inner.rows[i].guess)
            .unwrap_or(cut);
        inner.prepend.join_measured = join_start..join_end;
        for row in &mut inner.rows[at..cut] {
            row.guess = true;
        }
        inner.prepend.shifted = prior
            .filter(|_| gone == 0 && inner.prepend.can_shift)
            .map(|key| ShiftedPlan {
                key,
                added: at,
                cut,
            });
        inner.rebuild_ends_from(0);
        inner.prepend.ids = new;
        inner.prepend.absorbed = true;
        inner.rows[at - 1].end - before
    }

    /// Arms a one-shot [`Hold`] anchoring row `index` against the first emitted row on the next
    /// framed render (reusing [`Self::hold_delta`] and the caller's pre-scroll `ScrollHold`).
    pub fn arm_row_hold(&self, index: usize, include_row_margins: bool) {
        self.0
            .borrow_mut()
            .prepend
            .set_pinned_anchor(index, include_row_margins, 0.0);
    }

    /// How much taller the rows drawn above the reader are than estimated. Call it in prepaint,
    /// before the scroll container.
    pub fn hold_delta(&self, window: &mut Window) -> f32 {
        let Some(hold) = self.0.borrow_mut().prepend.hold.take() else {
            return 0.0;
        };
        let (Some(top), Some(bottom)) = (hold.top.take(), hold.bottom.take()) else {
            return 0.0;
        };
        if let Some(prev_w) = hold.only_if_width_changed_from {
            let cur_w = design(window.layout_bounds(top).size.width);
            if !cur_w.is_finite() || (cur_w - prev_w).abs() <= super::WIDTH_MATCH_EPS_PX {
                return 0.0;
            }
        }
        let last = window.layout_bounds(bottom);
        let edge = if hold.use_body_top {
            last.top()
        } else {
            last.bottom()
        };
        let drawn = edge - window.layout_bounds(top).origin.y;
        let delta = design(drawn) - hold.expected
            + self
                .0
                .borrow()
                .reflow_correction(hold.last, design(last.size.height));
        if delta.is_finite() { delta } else { 0.0 }
    }
}

impl WindowMetricsInner {
    /// Refresh the new head through the first intact prompt (its gap may change).
    /// The regular suffix pass handles the last intact turn and the reprojected tail.
    pub(super) fn fingerprint_from(
        &mut self,
        state: &TranscriptState,
        facts: &RowFacts,
        key: u64,
        width: f32,
    ) -> usize {
        let msgs = &state.messages;
        // Runs are ordered. On both frames allow Work only in a final assistant
        // stretch: it follows every prompt, so the suffix pass covers it in full.
        self.prepend.can_shift = width == self.measured_width
            && width > 0.
            && facts
                .runs
                .first()
                .is_none_or(|run| run.turn.1 == msgs.len())
            && !state.busy
            && !state.find.open
            && !state.selection.has_selection()
            && !state.selection.is_dragging()
            && state.expanded_notices.is_empty()
            && state.expanded_errors.is_empty();
        if let Some(plan) = self.prepend.shifted.take()
            && self.prepend.can_shift
            && key == plan.key.1
            && let Some(kept) = msgs.shifted_from(plan.key.0, plan.added)
            && kept.end <= self.fingerprints.len()
            && kept.start + 1 == plan.cut
            && msgs[kept.start].role == MessageRole::User
        {
            // Timeline entries are prompts. Missing ticks can only shorten reuse.
            let cut = plan.cut;
            let n = facts
                .timeline
                .partition_point(|t| t.message_index < kept.end);
            if let Some(last) = facts.timeline[..n].last()
                && last.message_index > cut
            {
                // All slots before cut were marked guesses in absorb_older.
                let head = fingerprints_in(state, &facts.runs, &facts.tops, 0..cut);
                self.fingerprints[..cut].copy_from_slice(&head);
                wings_ui::work::count(|w| w.rows_planned += head.len() as u64);
                return last.message_index;
            }
        }
        self.looks_of
            .filter(|(_, rest)| *rest == key)
            .map_or(0, |(revision, _)| redo_from(msgs, revision))
    }

    /// Widens `win.visible` across over-estimated `guess` rows so a fast scroll or jump into
    /// unmeasured older pages cannot leave the leading or trailing spacer exposed after layout and
    /// `hold_delta` shrink those rows. Returns the unexpanded upper bound for `note_frame`'s
    /// measured-body anchor search so newly pulled trailing rows do not hijack the anchor.
    pub(super) fn cover_guesses(
        &self,
        win: &mut BlockWindow,
        keep: usize,
        viewport: Viewport,
        children: &[u8],
    ) -> usize {
        let orig_end = if design(win.trailing) <= 0.0 && win.unmeasured.start == win.visible.end {
            win.unmeasured.end
        } else {
            win.visible.end
        };
        let Some(anchor) = viewport.anchor else {
            return orig_end;
        };
        let mut start = win.visible.start;
        let mut end = win.visible.end.min(keep);
        if !self.prepend.absorbed
            || start >= end
            || end > self.rows.len()
            || !self.rows[start..end].iter().any(|r| r.guess)
        {
            return orig_end;
        }
        let height = design(viewport.size.height);
        if !height.is_finite() || height <= 0.0 {
            return orig_end;
        }
        let total = self.row_top_offset(keep);
        let top = design(anchor.offset_in_item)
            .max(0.0)
            .min((total - height).max(0.0));
        let floor = |i: usize| -> f32 {
            if children[i] == 0 {
                0.0
            } else if !self.rows[i].guess {
                self.rows[i].height.max(0.0)
            } else {
                self.rows[i].height.clamp(0.0, MIN_GUESS_ROW_PX)
            }
        };
        let known = orig_end.min(self.rows.len());
        let at_top = (start..known)
            .find(|&i| self.rows[i].end > top)
            .unwrap_or(known);
        let join = &self.prepend.join_measured;
        let body = (at_top..known).find(|&i| {
            children[i] > 0
                && (!self.rows[i].guess || (join.contains(&i) && self.rows[i].height > 0.0))
        });
        let mut added = 0usize;
        if let Some(mid) = body {
            let mid_top = self.row_top_offset(mid);
            let need_above = mid_top - top;
            if need_above > 0.0 {
                let mut sum: f32 = (start..mid.min(keep)).map(floor).sum();
                while start > 0 && sum < need_above + 1.0 && added < MAX_GUESS_COVER_ROWS {
                    start -= 1;
                    if children[start] > 0 {
                        sum += floor(start);
                        added += 1;
                    }
                }
            }
            let need_below = top + height - mid_top;
            if need_below > 0.0 && mid < keep {
                let mut sum: f32 = (mid..end).map(floor).sum();
                while end < keep && sum < need_below + 1.0 && added < MAX_GUESS_COVER_ROWS {
                    if children[end] > 0 {
                        sum += floor(end);
                        added += 1;
                    }
                    end += 1;
                }
            }
        } else {
            let first = (start..known).find(|&i| children[i] > 0);
            let has_above = first.is_some_and(|f| (f..at_top).any(|i| children[i] > 0));
            let base = if has_above { at_top.min(keep) } else { start };
            let y_base = self.row_top_offset(base) - top;
            let need_below = height - y_base + 1.0;
            let mut sum: f32 = (base..end).map(floor).sum();
            while end < keep && sum < need_below && added < MAX_GUESS_COVER_ROWS {
                if children[end] > 0 {
                    sum += floor(end);
                    added += 1;
                }
                end += 1;
            }
        }
        if start != win.visible.start || end != win.visible.end {
            win.visible = start..end;
            win.leading = px(self.row_top_offset(start));
            win.trailing = px((total - self.row_top_offset(end)).max(0.0));
        }
        orig_end
    }

    /// Remembers the rows of this frame and, when some above the reader are only estimated,
    /// which two rows tell how far off the estimate is.
    pub(super) fn note_frame(
        &mut self,
        messages: &[TranscriptMessage],
        win: &BlockWindow,
        body_limit: usize,
        viewport: Viewport,
        margins: &[f32],
        children: &[u8],
    ) -> Probes {
        self.prepend.ids = row_ids(messages);
        self.prepend.scale_key = Some(current_scale_key());
        let _ = self.prepend.join.take();
        let join = std::mem::take(&mut self.prepend.join_measured);
        let end = if design(win.trailing) <= 0.0 && win.unmeasured.start == win.visible.end {
            win.unmeasured.end
        } else {
            win.visible.end
        };
        let known = end.min(self.rows.len());
        let drawn = win.visible.start;
        if let Some((target, use_margins, body_off)) = self.prepend.pinned_anchor.take()
            && viewport.anchor.is_some()
            && target >= drawn
            && target < known
            && let Some(first) = (drawn..=target).find(|&i| children[i] > 0)
        {
            let m_first = if use_margins { margins[first] } else { 0.0 };
            let b_off = if use_margins && body_off == 0.0 && self.rows[target].guess {
                margins[target]
            } else {
                body_off
            };
            let expected =
                (self.row_top_offset(target) + b_off) - (self.row_top_offset(first) + m_first);
            self.prepend.hold = Some(Hold {
                first,
                last: target,
                use_body_top: true,
                expected,
                only_if_width_changed_from: None,
                top: LayoutSlot::default(),
                bottom: LayoutSlot::default(),
            });
        } else if let Some(anchor) = viewport.anchor
            && self.prepend.absorbed
            && let Some(first) = (drawn..known).find(|&i| children[i] > 0)
        {
            let top = design(anchor.offset_in_item);
            let at_top = (drawn..known)
                .find(|&i| self.rows[i].end > top)
                .unwrap_or(known);
            // Hold the first rendered row at or below the viewport top that already has
            // a measured height (including survivors of the joined turn). That absorbs
            // both folded zero-child rows (`children[i] == 0`) and estimated rows that a
            // fast scroll crosses past, plus any gap the joined row gained.
            let measured =
                |i: usize| !self.rows[i].guess || (join.contains(&i) && self.rows[i].height > 0.0);
            let body_end = body_limit.min(known);
            let body = (at_top..body_end).find(|&i| children[i] > 0 && measured(i));
            let above = (first..at_top).rev().find(|&i| children[i] > 0);
            let target = body.map(|i| (i, true)).or(above.map(|i| (i, false)));
            if let Some((last, use_body_top)) = target {
                let checked = if use_body_top { last + 1 } else { at_top };
                if self.rows[drawn..checked].iter().any(|r| r.guess) {
                    let start = self.row_top_offset(drawn);
                    let edge = if use_body_top {
                        self.row_visual_top(last)
                    } else {
                        // Rows in `last + 1..at_top` emit zero children, so `last`'s
                        // bottom edge also ends their slots.
                        self.row_top_offset(at_top)
                    };
                    let m_first = if self.resize.include_row_margins {
                        margins[first]
                    } else {
                        0.0
                    };
                    self.prepend.hold = Some(Hold {
                        first,
                        last,
                        use_body_top,
                        // `first` skips folded zero-child rows after `drawn`, so its bounds
                        // start right below the leading spacer plus its own top margin.
                        expected: edge - start - m_first,
                        only_if_width_changed_from: None,
                        top: LayoutSlot::default(),
                        bottom: LayoutSlot::default(),
                    });
                }
            }
        }
        if self.prepend.hold.is_none()
            && let Some(anchor) = viewport.anchor
        {
            self.prepend.hold = self.passive_resize_hold(drawn, known, anchor, margins, children);
        }
        Probes {
            hold: self.prepend.hold.clone(),
            watch_scale: self.scale_watch.is_none(),
        }
    }
}

/// Returns the precomputed [`BlockWindow`] staged by `begin_window_frame` when `count` matches.
pub(crate) fn planned_window(count: usize) -> Option<BlockWindow> {
    super::PENDING_PLAN.with(|c| {
        c.borrow()
            .as_ref()
            .filter(|p| p.count == count)
            .map(|p| BlockWindow {
                leading: p.leading_px,
                visible: p.visible.clone(),
                trailing: p.trailing_px,
                unmeasured: p.unmeasured.clone(),
            })
    })
}

/// Lets [`WindowMetrics::hold_delta`] find the laid-out row `idx`. Adds nothing to the layout.
pub(crate) fn probe_row(idx: usize, el: impl IntoElement) -> AnyElement {
    let el = el.into_any_element();
    let slots = super::PENDING_PLAN.with_borrow_mut(|plan| {
        let plan = plan.as_mut()?;
        let probes = &mut plan.probes;
        let watch = std::mem::take(&mut probes.watch_scale).then(|| plan.metrics.clone());
        let hold = probes.hold.as_ref();
        let top = hold.filter(|h| idx == h.first).map(|h| Rc::clone(&h.top));
        let bottom = hold.filter(|h| idx == h.last).map(|h| Rc::clone(&h.bottom));
        (watch.is_some() || top.is_some() || bottom.is_some()).then_some((watch, top, bottom))
    });
    match slots {
        None => el,
        Some((watch, top, bottom)) => RowProbe {
            el,
            watch,
            top,
            bottom,
        }
        .into_any_element(),
    }
}

// The Window first becomes available at layout. Observe its backing scale once,
// then check it before choosing a slice, even when the logical width didn't move.
#[derive(Clone, Debug)]
pub(super) struct ScaleWatch {
    measured: f32,
    current: Rc<Cell<f32>>,
    _subscription: gpui::Entity<gpui::Subscription>,
}

impl ScaleWatch {
    pub(super) fn unchanged(&self) -> bool {
        self.measured.to_bits() == self.current.get().to_bits()
    }

    pub(super) fn measured_scale(&self) -> f32 {
        self.measured
    }
}

impl WindowMetrics {
    /// Current backing scale bits observed for this window, if a scale watcher is attached.
    pub(crate) fn scale_bits(&self) -> Option<u32> {
        self.0
            .borrow()
            .scale_watch
            .as_ref()
            .map(|w| w.current.get().to_bits())
    }

    fn watch_scale(&self, window: &mut Window, cx: &mut App) {
        let measured = window.scale_factor();
        let current = Rc::new(Cell::new(measured));
        let scale = Rc::clone(&current);
        let subscription = cx
            .new(|cx| cx.observe_window_bounds(window, move |_, w, _| scale.set(w.scale_factor())));
        self.0.borrow_mut().scale_watch = Some(ScaleWatch {
            measured,
            current,
            _subscription: subscription,
        });
    }
}

impl WindowMetricsInner {
    pub(super) fn prepare_width(
        &mut self,
        width: f32,
        key: (u64, u64),
        view: Viewport,
        state: &TranscriptState,
        facts: &RowFacts,
    ) -> (f32, Option<gpui::ListOffset>) {
        self.prepend.hold = None;
        if let Some(watch) = &mut self.scale_watch
            && watch.measured != watch.current.get()
        {
            watch.measured = watch.current.get();
            let same_width = self.measured_width > 0.0
                && (width - self.measured_width).abs() <= super::WIDTH_MATCH_EPS_PX;
            let same_scale = self.prepend.scale_key == Some(current_scale_key());
            let hold = if same_width
                && same_scale
                && !self.rows.is_empty()
                && !state.messages.is_empty()
            {
                self.scale_hold(view, state, facts)
            } else if !self.rows.is_empty() && view.anchor.is_none() {
                if let Some(scroll) = &self.scroll {
                    scroll.scroll_to_bottom();
                }
                None
            } else {
                None
            };
            self.clear_active();
            self.measured_width = width;
            self.prepend.has_older = state.has_older;
            self.prepend.hold = hold;
            return (width, view.anchor);
        }
        let eff_anchor = self.apply_resize_transition(width, view.anchor, state, facts);
        (self.resolve_effective_width(width, key), eff_anchor)
    }

    // A different pixel grid can move a row by many lines, and earlier prepended rows
    // may still be estimated. Because the scroll offset shares those estimates, measuring
    // the anchor's new distance from the first emitted row before prepaint corrects both
    // the scale shift and any estimated prefix on the first frame.
    fn scale_hold(
        &self,
        view: Viewport,
        state: &TranscriptState,
        facts: &RowFacts,
    ) -> Option<Hold> {
        let Some(anchor) = view.anchor else {
            self.scroll.as_ref()?.scroll_to_bottom();
            return None;
        };
        let top = design(anchor.offset_in_item);
        let height = design(view.size.height);
        let bottom = top + height;
        if !top.is_finite() || top <= 0.0 || !bottom.is_finite() || height <= 0.0 {
            return None;
        }
        let messages = &state.messages;
        let first = facts.children.iter().position(|&n| n > 0)?;
        let limit = self
            .rows
            .len()
            .min(messages.len())
            .min(facts.children.len());
        let clean_before = self.looks_of.map_or(0, |(rev, _)| {
            messages.changed_since(rev).unwrap_or(usize::MAX)
        });
        let usable = |i: usize| {
            i >= first
                && i < limit
                && facts.children[i] > 0
                && self.rows[i].height > 0.0
                && (!self.rows[i].guess || self.prepend.join_measured.contains(&i))
                && (i < clean_before
                    || (!messages[i].id.is_empty()
                        && self.prepend.ids.get(i) == Some(&row_id(&messages[i]))))
        };
        let start = self.rows[..limit].partition_point(|r| r.end <= top);
        let join = self.prepend.join.filter(|&i| {
            usable(i)
                && self.row_top_offset(i) - super::HEIGHT_CHANGE_EPS_PX <= top
                && top < self.rows[i].end
        });
        let visible = (start..limit).take_while(|&i| self.row_top_offset(i) < bottom);
        let last = join
            .or_else(|| {
                visible
                    .clone()
                    .find(|&i| messages[i].role == MessageRole::Assistant && usable(i))
            })
            .or_else(|| visible.clone().find(|&i| usable(i)))?;
        Some(Hold {
            first,
            last,
            use_body_top: true,
            expected: self.row_visual_top(last) - facts.tops[first],
            only_if_width_changed_from: None,
            top: LayoutSlot::default(),
            bottom: LayoutSlot::default(),
        })
    }
}

struct RowProbe {
    el: AnyElement,
    watch: Option<WindowMetrics>,
    top: Option<LayoutSlot>,
    bottom: Option<LayoutSlot>,
}

impl Element for RowProbe {
    type RequestLayoutState = ();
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
    ) -> (LayoutId, ()) {
        if let Some(metrics) = self.watch.take() {
            metrics.watch_scale(window, cx);
        }
        let id = self.el.request_layout(window, cx);
        if let Some(top) = &self.top {
            // A turn header and its row share an index; the header comes first.
            top.set(top.get().or(Some(id)));
        }
        if let Some(bottom) = &self.bottom {
            bottom.set(Some(id));
        }
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.el.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.el.paint(window, cx);
    }
}

#[cfg(test)]
#[path = "window_prepend_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "device_scale_tests.rs"]
mod device_scale_tests;
