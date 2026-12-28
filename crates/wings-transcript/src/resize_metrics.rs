//! Anchored, bounded-memory width and scale transitions for [`WindowMetrics`].
//!
//! When the scroll container narrows/widens (window resize, sidebar/right-panel toggle, drag) or
//! `scale::cache_key()` changes (page text size / interface zoom), the current width's measured
//! heights are stashed in a bounded per-metric [`WidthHeightCache`] (never reused as proven at a
//! different width), the first visible message is captured as a [`ResizeAnchor`], and the next
//! frame restores a matching `(width, backing_scale, scale_key)` snapshot or seeds estimated
//! heights so rebuilding stays `O(visible)`. The existing [`Hold`] + [`WindowMetrics::hold_delta`]
//! pipeline shifts the scroll handle before prepaint so the anchor stays pinned from frame 1.

use gpui::{Bounds, ListOffset, Pixels, point};
use wings_ui::scale::{design, px};

use super::super::BLOCK_THRESHOLD;
use super::prepend::{Hold, current_scale_key, row_id};
use super::warm_heights::{
    SAVED_WIDTH_EPS_PX, SavedHeights, capture_inner, restore_inner_for_resize, seed_estimated_inner,
};
use super::{CappedColumn, WIDTH_MATCH_EPS_PX, WindowMetrics, WindowMetricsInner};
use crate::model::{TranscriptMessage, TranscriptState};
use crate::row_facts::RowFacts;

/// Maximum per-chat width/scale snapshots retained for instant round-trip resizing.
pub(super) const MAX_WIDTH_SNAPSHOTS: usize = 4;
/// Byte cap for a single [`WindowMetrics`]'s width-history cache (strictly within the app-wide
/// 4 MiB `MAX_SAVED_HEIGHT_BYTES` warm-open budget).
pub(super) const MAX_WIDTH_CACHE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(super) enum ResizeAnchor {
    Top,
    FollowEnd,
    Row {
        id: u64,
        hint_idx: usize,
        body_in_vp: f32,
        end_in_vp: f32,
        body_offset: f32,
    },
}

#[derive(Clone, Debug, Default)]
pub(super) struct WidthHeightCache {
    entries: Vec<(SavedHeights, usize, u16)>,
    bytes: usize,
}

impl WidthHeightCache {
    fn matches(s: &SavedHeights, width: f32, backing: f32, scale_key: u64) -> bool {
        (s.measured_width - width).abs() <= SAVED_WIDTH_EPS_PX
            && s.backing_scale.to_bits() == backing.to_bits()
            && s.scale_key == scale_key
    }

    fn insert(&mut self, saved: SavedHeights, chat_pct: u16) {
        let proven = saved.proven_count();
        let entry_bytes = saved.bytes();
        if proven == 0 || entry_bytes > MAX_WIDTH_CACHE_BYTES {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|(s, _, _)| {
            Self::matches(
                s,
                saved.measured_width,
                saved.backing_scale,
                saved.scale_key,
            )
        }) {
            let (old, _, _) = self.entries.remove(pos);
            self.bytes = self.bytes.saturating_sub(old.bytes());
        }
        self.entries.push((saved, proven, chat_pct));
        self.bytes = self.bytes.saturating_add(entry_bytes);
        while self.entries.len() > MAX_WIDTH_SNAPSHOTS || self.bytes > MAX_WIDTH_CACHE_BYTES {
            let newest = self.entries.len() - 1;
            // Protect the most-measured snapshot so a 20-step drag never evicts the starting width.
            let richest = self
                .entries
                .iter()
                .enumerate()
                .max_by_key(|&(_, (_, p, _))| *p)
                .map_or(0, |(i, _)| i);
            let victim = (0..self.entries.len())
                .find(|&i| i != newest && i != richest)
                .unwrap_or(0);
            let (old, _, _) = self.entries.remove(victim);
            self.bytes = self.bytes.saturating_sub(old.bytes());
        }
    }

    fn take_matching(&mut self, width: f32, backing: f32, scale_key: u64) -> Option<SavedHeights> {
        let pos = self
            .entries
            .iter()
            .rposition(|(s, _, _)| Self::matches(s, width, backing, scale_key))?;
        let (saved, _, _) = self.entries.remove(pos);
        self.bytes = self.bytes.saturating_sub(saved.bytes());
        Some(saved)
    }

    fn take_richest(&mut self, len: usize) -> Option<(SavedHeights, u16)> {
        let pos = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, (s, _, _))| s.len() == len)
            .max_by_key(|&(_, (_, p, _))| *p)
            .map(|(i, _)| i)?;
        let (saved, _, pct) = self.entries.remove(pos);
        self.bytes = self.bytes.saturating_sub(saved.bytes());
        Some((saved, pct))
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

#[derive(Clone, Debug)]
pub(super) struct ResizeState {
    cache: WidthHeightCache,
    pub(super) pending_anchor: Option<ResizeAnchor>,
    pub(super) include_row_margins: bool,
    pub(super) last_probe_width: f32,
    pub(super) col_top_inset: f32,
    pub(super) last_chat_pct: u16,
    interface_scale: f32,
    resizing: Option<ResizeAnchor>,
}

impl Default for ResizeState {
    fn default() -> Self {
        Self {
            cache: WidthHeightCache::default(),
            pending_anchor: None,
            include_row_margins: true,
            last_probe_width: 0.0,
            col_top_inset: 0.0,
            last_chat_pct: wings_ui::scale::DEFAULT_CHAT_TEXT_PERCENT,
            interface_scale: wings_ui::scale::interface_scale(),
            resizing: None,
        }
    }
}

impl ResizeState {
    pub(super) fn clear_all(&mut self) {
        self.cache.clear();
        self.pending_anchor = None;
        self.last_probe_width = 0.0;
    }
}

impl WindowMetrics {
    /// Marks this handle as wrapping row top gaps inside each probed child (e.g. group rooms).
    pub(crate) fn set_inner_row_margins(&self) {
        self.0.borrow_mut().resize.include_row_margins = false;
    }

    /// Returns `true` while a width/scale resize captured an anchor awaiting the next frame.
    pub fn has_pending_resize(&self) -> bool {
        self.0.borrow().resize.pending_anchor.is_some()
    }

    /// Number of snapshots retained in this handle's per-width height cache.
    #[doc(hidden)]
    pub fn width_cache_len(&self) -> usize {
        self.0.borrow().resize.cache.entries.len()
    }

    /// Total byte footprint of this handle's per-width height cache.
    #[doc(hidden)]
    pub fn width_cache_bytes(&self) -> usize {
        self.0.borrow().resize.cache.bytes
    }

    /// Number of currently proven (non-guess) rows recorded for the active width.
    #[doc(hidden)]
    pub fn proven_len(&self) -> usize {
        self.0.borrow().rows.iter().filter(|r| !r.guess).count()
    }
}

impl WindowMetricsInner {
    fn backing_scale(&self) -> f32 {
        self.scale_watch
            .as_ref()
            .map_or(1.0, super::prepend::ScaleWatch::measured_scale)
    }

    pub(super) fn clear(&mut self) {
        self.resize.clear_all();
        self.clear_active();
    }

    /// Records the laid-out width of the first emitted row for Frame-1 resize detection, and
    /// restores `capped` after a non-resizing partial frame when every row stays proven (so e.g.
    /// toggling sticky-pin above the cap width still hits the capped fast path on the next resize).
    pub(super) fn finish_prepaint_resize(
        &mut self,
        plan: &super::WindowRenderPlan,
        children: &[Bounds<Pixels>],
        capped: Option<CappedColumn>,
        resized: bool,
        col_rel_vp_top: f32,
    ) {
        let (has_leading, count) = (plan.has_leading, plan.count);
        if let Some(first) = children.get(usize::from(has_leading)) {
            let w = design(first.size.width);
            if w.is_finite() && w > 0.0 {
                self.resize.last_probe_width = w;
            }
        }
        if let Some(scroll) = &self.scroll {
            let off_y = design(scroll.offset().y);
            let inset = col_rel_vp_top - off_y;
            if inset.is_finite() && (0.0..=200.0).contains(&inset) {
                self.resize.col_top_inset = inset;
            }
        }
        self.resize.last_chat_pct = wings_ui::scale::chat_text_percent();
        self.resize.interface_scale = wings_ui::scale::interface_scale();
        if !resized
            && self.capped.is_none()
            && self.rows.len() == count
            && self.rows.iter().all(|r| !r.guess)
        {
            self.capped = capped.filter(|c| c.matches(children));
        }
    }

    pub(super) fn stash_current_width(&mut self) {
        let backing = self.backing_scale();
        if let Some(saved) = capture_inner(self, backing, 0) {
            let pct = self.resize.last_chat_pct;
            self.resize.cache.insert(saved, pct);
        }
    }

    pub(super) fn capture_resize_anchor(
        &self,
        anchor: Option<ListOffset>,
        messages: &[TranscriptMessage],
        facts: &RowFacts,
    ) -> ResizeAnchor {
        if let Some(target) = self.resize.resizing {
            return target;
        }
        let Some(anchor) = anchor else {
            return ResizeAnchor::FollowEnd;
        };
        // The scroll handle is still in window pixels from the previous paint. The
        // cached row ends belong to that scale, even though the new zoom is live.
        let top = f32::from(anchor.offset_in_item) / self.resize.interface_scale;
        if !top.is_finite() || top <= 0.5 {
            return ResizeAnchor::Top;
        }
        let col_top = (top - self.resize.col_top_inset).max(0.0);
        let limit = self
            .rows
            .len()
            .min(messages.len())
            .min(facts.children.len());
        let start = self.rows[..limit].partition_point(|r| r.end <= col_top + 1.0);
        // A room restore or scale change can land deep inside a tall row. Its
        // estimate may be shorter than the part above the viewport; in that
        // case a width correction must not anchor to the next row instead.
        let pinned = self
            .prepend
            .pinned_anchor
            .map(|p| p.0)
            .filter(|&i| i < limit);
        let Some(idx) = pinned.or_else(|| {
            (start..limit).find(|&i| facts.children[i] > 0 && self.rows[i].height > 0.0)
        }) else {
            return ResizeAnchor::Top;
        };
        let use_margins = self.resize.include_row_margins;
        let body_offset =
            if use_margins && self.rows[idx].guess && self.rows[idx].body_offset == 0.0 {
                facts.tops.get(idx).copied().unwrap_or(0.0)
            } else {
                self.rows[idx].body_offset
            };
        let inset = self.resize.col_top_inset;
        let y = (self.row_top_offset(idx) + body_offset) - top + inset;
        let body_in_vp =
            y * self.resize.interface_scale / wings_ui::scale::interface_scale() - inset;
        ResizeAnchor::Row {
            id: row_id(&messages[idx]),
            hint_idx: idx,
            end_in_vp: (self.rows[idx].end - top + inset) * self.resize.interface_scale
                / wings_ui::scale::interface_scale()
                - inset,
            body_in_vp,
            body_offset,
        }
    }

    pub(super) fn resolve_effective_width(&mut self, req_w: f32, key: (u64, u64)) -> f32 {
        // A prepend or any change in messages, scale, font, direction or row state
        // retires the full measurement even if the edited rows are already visible.
        if self.looks_of != Some(key) {
            self.capped = None;
        }
        if req_w <= 0.0 {
            if !self.rows.is_empty() || self.measured_width != 0.0 {
                self.clear_active();
            }
            0.0
        } else if self.measured_width > 0.0
            && (req_w - self.measured_width).abs() <= WIDTH_MATCH_EPS_PX
        {
            self.measured_width
        } else {
            self.clear_active();
            self.measured_width = req_w;
            req_w
        }
    }

    /// Handles width or `scale::cache_key()` transitions inside `begin_window_frame`, preserving
    /// old-width heights in the bounded cache, restoring matching snapshots or seeding estimates
    /// for `O(visible)` work, and anchoring the first visible row via `Prepend::hold`.
    pub(super) fn apply_resize_transition(
        &mut self,
        req_w: f32,
        view_anchor: Option<ListOffset>,
        state: &TranscriptState,
        facts: &RowFacts,
    ) -> Option<ListOffset> {
        self.resize.resizing = None;
        let count = state.messages.len();
        if count < BLOCK_THRESHOLD || !req_w.is_finite() || req_w <= 0.0 {
            self.resize.pending_anchor = None;
            return view_anchor;
        }
        let cur_scale = current_scale_key();
        let width_changed = !self.rows.is_empty()
            && self.measured_width > 0.0
            && (req_w - self.measured_width).abs() > WIDTH_MATCH_EPS_PX;
        let scale_changed =
            !self.rows.is_empty() && self.prepend.scale_key().is_some_and(|k| k != cur_scale);
        let pending = self.resize.pending_anchor.is_some();
        if !width_changed && !scale_changed && !pending {
            return view_anchor;
        }
        if !self.rows.is_empty() && self.resize.pending_anchor.is_none() {
            let captured = self.capture_resize_anchor(view_anchor, &state.messages, facts);
            self.stash_current_width();
            self.clear_active();
            self.resize.pending_anchor = Some(captured);
        }
        let anchor = self.resize.pending_anchor.take();
        let backing = self.backing_scale();
        let restored = self
            .resize
            .cache
            .take_matching(req_w, backing, cur_scale)
            .is_some_and(|saved| {
                restore_inner_for_resize(self, &saved, state, facts, req_w, cur_scale, backing)
            });
        if !restored {
            let prior = self.resize.cache.take_richest(count);
            seed_estimated_inner(
                self,
                req_w,
                state,
                facts,
                prior.as_ref().map(|(s, pct)| (s, *pct)),
            );
            if let Some((saved, pct)) = prior {
                self.resize.cache.insert(saved, pct);
            }
        }
        self.resize.interface_scale = wings_ui::scale::interface_scale();
        self.resize.last_probe_width = 0.0;
        match anchor {
            Some(ResizeAnchor::Top) => Some(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.0),
            }),
            Some(ResizeAnchor::FollowEnd) => {
                if let Some(scroll) = &self.scroll {
                    scroll.scroll_to_bottom();
                }
                None
            }
            Some(ResizeAnchor::Row {
                id,
                hint_idx,
                body_in_vp,
                body_offset,
                ..
            }) => {
                let msgs = &state.messages;
                let idx = if hint_idx < count && row_id(&msgs[hint_idx]) == id {
                    hint_idx
                } else if let Some(found) = msgs.iter().position(|m| row_id(m) == id) {
                    found
                } else {
                    hint_idx.min(count - 1)
                };
                // Keep the target mounted even if its estimated height is shorter
                // than the part above the viewport. Prepaint has its real size.
                let slot = self.row_top_offset(idx) + body_offset;
                let mut target_top = (slot - body_in_vp).max(0.0);
                if self.resize.include_row_margins && body_in_vp < -1.0 {
                    self.resize.resizing = anchor;
                    target_top = target_top.min((self.rows[idx].end - 2.).max(slot));
                }
                if let Some(scroll) = &self.scroll {
                    let at = scroll.offset();
                    scroll.set_offset(point(at.x, -px(target_top)));
                }
                self.prepend
                    .set_pinned_anchor(idx, self.resize.include_row_margins, body_offset);
                Some(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(target_top),
                })
            }
            None => view_anchor,
        }
    }

    pub(super) fn reflow_correction(&self, idx: usize, height: f32) -> f32 {
        let Some(ResizeAnchor::Row {
            hint_idx,
            body_offset,
            body_in_vp,
            end_in_vp,
            ..
        }) = self.resize.resizing
        else {
            return 0.;
        };
        let Some(scroll) = self.scroll.as_ref() else {
            return 0.;
        };
        if idx != hint_idx || height <= 0. {
            return 0.;
        }
        // If a shorter row would disappear entirely, keep its visible lower edge
        // in place instead of scrolling past the following messages.
        let wanted = if body_in_vp + height + self.resize.col_top_inset <= 1. {
            (end_in_vp - height).min(0.)
        } else {
            body_in_vp
        };
        self.row_top_offset(idx) + body_offset + design(scroll.offset().y) - wanted
    }

    /// Arms a passive single-frame [`Hold`] that fires in [`WindowMetrics::hold_delta`] only when
    /// the first emitted row's laid-out width changed during this frame's layout pass, preventing a
    /// visible jump on Frame 1 before the deferred re-seeded frame runs.
    pub(super) fn passive_resize_hold(
        &self,
        drawn: usize,
        known: usize,
        anchor: ListOffset,
        margins: &[f32],
        children: &[u8],
    ) -> Option<Hold> {
        let prev_w = self.resize.last_probe_width;
        if prev_w <= 0.0 || self.rows.len() < BLOCK_THRESHOLD {
            return None;
        }
        let top = design(anchor.offset_in_item);
        if !top.is_finite() || top <= 0.5 {
            return None;
        }
        let col_top = (top - self.resize.col_top_inset).max(0.0);
        let first = (drawn..known).find(|&i| children[i] > 0)?;
        let target =
            (drawn..known).find(|&i| children[i] > 0 && self.rows[i].end > col_top + 1.0)?;
        let use_margins = self.resize.include_row_margins;
        let m_first = if use_margins { margins[first] } else { 0.0 };
        let body_off = if use_margins {
            if self.rows[target].guess && self.rows[target].body_offset == 0.0 {
                margins[target]
            } else {
                self.rows[target].body_offset
            }
        } else {
            0.0
        };
        let expected =
            (self.row_top_offset(target) + body_off) - (self.row_top_offset(first) + m_first);
        Some(Hold {
            first,
            last: target,
            use_body_top: true,
            expected,
            only_if_width_changed_from: Some(prev_w),
            top: Default::default(),
            bottom: Default::default(),
        })
    }

    /// Keep the existing deferred pass and retire old position lookups either way.
    /// When only the margins changed, the pass can still use the measured slots.
    pub(super) fn resize(
        &mut self,
        width: f32,
        children: &[Bounds<Pixels>],
        planned_anchor: Option<ResizeAnchor>,
    ) {
        if self.capped.is_some_and(|column| column.matches(children)) {
            self.measured_width = width;
            self.metrics.width = px(width);
            self.generation = self.generation.wrapping_add(1);
        } else {
            self.stash_current_width();
            if self.resize.pending_anchor.is_none() {
                self.resize.pending_anchor = planned_anchor;
            }
            self.clear_active();
        }
    }
}
