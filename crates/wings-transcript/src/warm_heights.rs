//! Compact, detached snapshots of already-measured transcript row heights.
//!
//! Snapshots contain only plain data (no `Rc`, `ScrollHandle`, or GPUI subscriptions) and are
//! restored only when the exact layout width, backing display scale, font/text/interface scale
//! key, and per-row fingerprint match. Unmatched interior rows fall back to `guess` estimates
//! (with `prepend.absorbed = true` so scroll holding corrects them when scrolled into view),
//! while unmatched tail rows stay unmeasured and build normally on the opening frame.

use std::collections::HashMap;
use std::mem::{size_of, size_of_val};

use gpui::{Bounds, ListOffset, Pixels};
use wings_ui::scale::{design, px};

use super::super::{BLOCK_THRESHOLD, Metrics, Viewport, compute_fingerprints, state_key};
use super::prepend::{current_scale_key, row_ids};
use super::{DEFAULT_ESTIMATED_ROW_HEIGHT_PX, RowGeom, WindowMetrics, non_neg};
use crate::model::{TranscriptMessage, TranscriptState};
use crate::row_facts;
use crate::view::sticky_prompt::is_valid_viewport;

/// Exact design-pixel width match tolerance when restoring saved row heights.
pub(super) const SAVED_WIDTH_EPS_PX: f32 = 0.01;
const DUPLICATE_FP: u32 = u32::MAX;

/// One detached row geometry entry paired with the fingerprint that certified it.
#[derive(Clone, Copy, Debug)]
pub(super) struct SavedRow {
    pub(super) fingerprint: u64,
    pub(super) height: f32,
    pub(super) body_offset: f32,
    pub(super) sticky_height: f32,
    pub(super) guess: bool,
}

const _: () = assert!(size_of::<SavedRow>() == 24);

/// Exact in-memory footprint (bytes) of one cached row entry inside [`SavedHeights`].
pub const SAVED_ROW_BYTES: usize = size_of::<SavedRow>();

/// Plain-data snapshot of a tab's measured row heights for reuse across warm tab reopen.
#[derive(Clone, Debug)]
pub struct SavedHeights {
    pub(super) measured_width: f32,
    pub(super) backing_scale: f32,
    pub(super) scale_key: u64,
    pub(super) image_hints_rev: u64,
    pub(super) rows: Box<[SavedRow]>,
}

impl SavedHeights {
    /// Number of proven (measured, non-guess) row entries in this snapshot.
    pub(super) fn proven_count(&self) -> usize {
        self.rows.iter().filter(|r| !r.guess).count()
    }
    /// Total in-memory footprint in bytes (header plus contiguous row slice).
    pub fn bytes(&self) -> usize {
        size_of::<Self>().saturating_add(size_of_val(self.rows.as_ref()))
    }

    /// Number of row entries retained in this snapshot.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Returns `true` when this snapshot holds zero rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    #[doc(hidden)]
    pub fn for_cap_test(count: usize) -> Self {
        Self {
            measured_width: 800.0,
            backing_scale: 2.0,
            scale_key: 0,
            image_hints_rev: 0,
            rows: vec![
                SavedRow {
                    fingerprint: 1,
                    height: 40.0,
                    body_offset: 0.0,
                    sticky_height: 0.0,
                    guess: false,
                };
                count
            ]
            .into_boxed_slice(),
        }
    }

    fn estimated_height(&self) -> f32 {
        let mut hs: Vec<f32> = self
            .rows
            .iter()
            .filter(|r| !r.guess && r.height.is_finite() && r.height > 0.0)
            .map(|r| r.height)
            .collect();
        if hs.is_empty() {
            hs = self
                .rows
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
}

/// Result of attempting to seed an empty [`WindowMetrics`] from a [`SavedHeights`] snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// Snapshot was incompatible or did not prove the requested anchor; metrics left untouched.
    Rejected,
    /// Snapshot hydrated `metrics` for the opening frame.
    Applied {
        /// Rows backed by exact fingerprint-matched measured heights (`guess == false`).
        proven: usize,
        /// Rows carried as estimated placeholders (`guess == true`) for hold-on-scroll correction.
        guessed: usize,
        /// Trailing rows left unmeasured to be laid out on the opening frame.
        unmeasured_tail: usize,
    },
}

fn has_dynamic_image(msg: &TranscriptMessage, state: &TranscriptState) -> bool {
    msg.attachments
        .iter()
        .any(|att| att.is_image && !state.attachment_images.contains_key(&att.id))
        || msg.content.contains("![")
}

// Keep the running sum at the same precision as rebuild_ends_from(). Rounding
// every estimated row before a later prepend can move a distant reader by pixels.
fn next_end(sum: &mut f64, height: f32) -> f32 {
    *sum += f64::from(non_neg(height));
    (*sum).min(f64::from(f32::MAX)) as f32
}

fn row_top(rows: &[RowGeom], index: usize) -> f32 {
    if index == 0 { 0.0 } else { rows[index - 1].end }
}

fn build_unique_index(saved: &[SavedRow]) -> HashMap<u64, u32> {
    let mut map = HashMap::with_capacity(saved.len());
    for (idx, row) in saved.iter().enumerate() {
        if row.guess {
            continue;
        }
        let Ok(slot) = u32::try_from(idx) else {
            continue;
        };
        map.entry(row.fingerprint)
            .and_modify(|prev| *prev = DUPLICATE_FP)
            .or_insert(slot);
    }
    map
}

fn match_row(
    idx: usize,
    fp: u64,
    saved: &[SavedRow],
    allow_proven: bool,
    by_fp: &mut Option<HashMap<u64, u32>>,
) -> Option<SavedRow> {
    if let Some(&direct) = saved.get(idx)
        && direct.fingerprint == fp
        && (direct.guess || allow_proven)
    {
        return Some(direct);
    }
    if !allow_proven {
        return None;
    }
    let table = by_fp.get_or_insert_with(|| build_unique_index(saved));
    let &slot = table.get(&fp)?;
    if slot == DUPLICATE_FP {
        return None;
    }
    let matched = saved[slot as usize];
    (!matched.guess).then_some(matched)
}

impl WindowMetrics {
    /// Returns the monotonic geometry generation counter (bumps on clear or hydration).
    pub fn generation(&self) -> u64 {
        self.0.borrow().generation
    }

    /// Captures a detached snapshot of this tab's measured row heights when every invariant is
    /// known and at least one row has a proven (`!guess`) measurement.
    pub fn capture_saved_heights(
        &self,
        backing_scale: f32,
        image_hints_rev: u64,
    ) -> Option<SavedHeights> {
        capture_inner(&self.0.borrow(), backing_scale, image_hints_rev)
    }

    /// Seeds an empty handle from `saved` when width, backing scale, font/text/interface scale
    /// key, and per-row fingerprints match. When `anchor` is `Some((idx, row_y))`, also requires
    /// every row in the opening visible band through `idx` to be proven (`!guess`) so the first
    /// painted frame places `idx` at `row_y` without post-layout drift.
    pub fn restore_saved_heights(
        &self,
        saved: &SavedHeights,
        state: &TranscriptState,
        bounds: Bounds<Pixels>,
        backing_scale: f32,
        image_hints_rev: u64,
        anchor: Option<(usize, f32)>,
    ) -> RestoreOutcome {
        let count = state.messages.len();
        if !self.is_empty()
            || saved.is_empty()
            || count < BLOCK_THRESHOLD
            || state.busy
            || state.selection.is_used()
            || state.find.open
            || state.error_banner.is_some()
            || state.active_tool_card.is_some()
            || state.prompt_ui.editing.is_some()
            || !is_valid_viewport(bounds)
            || !backing_scale.is_finite()
            || backing_scale.to_bits() != saved.backing_scale.to_bits()
        {
            return RestoreOutcome::Rejected;
        }
        let req_w = design(bounds.size.width);
        let scale_key = current_scale_key();
        if !req_w.is_finite()
            || req_w <= 0.0
            || (req_w - saved.measured_width).abs() > SAVED_WIDTH_EPS_PX
            || scale_key != saved.scale_key
        {
            return RestoreOutcome::Rejected;
        }
        let shared = row_facts::of(&state.messages);
        let facts = shared.borrow();
        let fps = compute_fingerprints(state, &facts.runs, &facts.tops, 0);
        let hints_changed = image_hints_rev != saved.image_hints_rev;
        let mut by_fp: Option<HashMap<u64, u32>> = None;
        let mut matched: Vec<Option<SavedRow>> = Vec::with_capacity(count);
        let mut last_matched: Option<usize> = None;
        let mut proven = 0usize;
        for (idx, (msg, &fp)) in state.messages.iter().zip(fps.iter()).enumerate() {
            let allow_proven =
                !msg.facts.editing && (!hints_changed || !has_dynamic_image(msg, state));
            let hit = match_row(idx, fp, &saved.rows, allow_proven, &mut by_fp);
            if let Some(row) = hit {
                last_matched = Some(idx);
                if !row.guess {
                    proven += 1;
                }
            }
            matched.push(hit);
        }
        let Some(last) = last_matched else {
            return RestoreOutcome::Rejected;
        };
        if proven == 0 {
            return RestoreOutcome::Rejected;
        }
        let keep_len = last + 1;
        let est = saved.estimated_height();
        let mut rows = Vec::with_capacity(keep_len);
        let mut guessed = 0usize;
        let mut sum = 0.0_f64;
        for (idx, slot) in matched.into_iter().take(keep_len).enumerate() {
            let geom = match slot {
                Some(r) if !r.guess => RowGeom {
                    height: r.height,
                    end: 0.0,
                    body_offset: r.body_offset,
                    sticky_height: r.sticky_height,
                    guess: false,
                },
                Some(r) => {
                    guessed += 1;
                    RowGeom {
                        height: if facts.children[idx] == 0 {
                            0.0
                        } else {
                            r.height
                        },
                        end: 0.0,
                        body_offset: r.body_offset,
                        sticky_height: r.sticky_height,
                        guess: true,
                    }
                }
                None => {
                    guessed += 1;
                    RowGeom {
                        height: if facts.children[idx] == 0 { 0.0 } else { est },
                        end: 0.0,
                        body_offset: 0.0,
                        sticky_height: 0.0,
                        guess: true,
                    }
                }
            };
            let end = next_end(&mut sum, geom.height);
            rows.push(RowGeom { end, ..geom });
        }
        drop(facts);
        if let Some((idx, row_y)) = anchor {
            if !row_y.is_finite() || idx >= rows.len() || rows[idx].guess {
                return RestoreOutcome::Rejected;
            }
            let body_top = row_top(&rows, idx) + rows[idx].body_offset;
            if !body_top.is_finite() {
                return RestoreOutcome::Rejected;
            }
            let target_top = (body_top - row_y).max(0.0);
            if row_y < 0.0 && (!rows[idx].end.is_finite() || rows[idx].end <= target_top) {
                return RestoreOutcome::Rejected;
            }
            let known = rows.len().min(count.saturating_sub(1));
            let ends: Vec<f32> = rows[..known].iter().map(|r| r.end).collect();
            let mut probe = Metrics::default();
            probe.set_ends(px(req_w), &ends);
            probe.small = state.has_older || guessed > 0;
            let vp = Viewport {
                size: bounds.size,
                anchor: Some(ListOffset {
                    item_ix: 0,
                    offset_in_item: px(target_top),
                }),
            };
            let win = probe.peek_window(0, count, vp);
            if win.visible.start > idx || rows[win.visible.start..=idx].iter().any(|r| r.guess) {
                return RestoreOutcome::Rejected;
            }
        }
        let ids = row_ids(&state.messages);
        let looks = (state.messages.revision(), state_key(state));
        let mut inner = self.0.borrow_mut();
        inner.capped = None;
        inner.measured_width = req_w;
        inner.rows = rows;
        inner.fingerprints = fps;
        inner.looks_of = Some(looks);
        inner.last_slice = None;
        inner.needs_remeasure = false;
        inner
            .prepend
            .seed_saved(ids, state.has_older, guessed > 0, scale_key);
        let known = inner.rows.len();
        inner.sync_metrics(req_w, known);
        inner.generation = inner.generation.wrapping_add(1);
        RestoreOutcome::Applied {
            proven,
            guessed,
            unmeasured_tail: count - keep_len,
        }
    }

    /// Peeks the `(visible, unmeasured)` slice ranges for `count` at `viewport` without mutating
    /// cached row heights or scheduling prepaint tracking.
    pub fn peek_window_slice(
        &self,
        count: usize,
        viewport: Viewport,
    ) -> Option<super::super::BlockWindow> {
        let inner = self.0.borrow();
        if count < BLOCK_THRESHOLD || inner.rows.is_empty() {
            return None;
        }
        Some(inner.metrics.peek_window(0, count, viewport))
    }

    /// Seeds estimated (`guess: true`) row heights when this metrics instance is empty or its
    /// measured width changed, so cold opens and resizes of long lists stay `O(visible)` instead
    /// of building all `count` rows on the first frame. Reuses [`DEFAULT_ESTIMATED_ROW_HEIGHT_PX`]
    /// and `WindowMetrics`'s existing prepend/prepaint refinement pipeline.
    pub fn seed_estimated_heights(&self, width: Pixels, state: &TranscriptState) {
        let count = state.messages.len();
        let req_w = non_neg(design(width));
        if count < BLOCK_THRESHOLD || !req_w.is_finite() || req_w <= 0.0 {
            return;
        }
        {
            let inner = self.0.borrow();
            if !inner.rows.is_empty()
                && (inner.measured_width - req_w).abs() <= super::WIDTH_MATCH_EPS_PX
            {
                return;
            }
        }
        let shared = row_facts::of(&state.messages);
        let facts = shared.borrow();
        seed_estimated_inner(&mut self.0.borrow_mut(), req_w, state, &facts, None);
    }
}

pub(super) fn capture_inner(
    inner: &super::WindowMetricsInner,
    backing_scale: f32,
    image_hints_rev: u64,
) -> Option<SavedHeights> {
    if !backing_scale.is_finite() || backing_scale <= 0.0 {
        return None;
    }
    if inner.rows.len() < BLOCK_THRESHOLD
        || inner.rows.len() != inner.fingerprints.len()
        || !inner.measured_width.is_finite()
        || inner.measured_width <= 0.0
    {
        return None;
    }
    if inner.scale_watch.as_ref().is_some_and(|w| !w.unchanged()) {
        return None;
    }
    let scale_key = inner.prepend.scale_key()?;
    let mut rows = Vec::with_capacity(inner.rows.len());
    let mut has_proven = false;
    for (geom, &fp) in inner.rows.iter().zip(inner.fingerprints.iter()) {
        if !geom.height.is_finite()
            || !geom.body_offset.is_finite()
            || !geom.sticky_height.is_finite()
        {
            return None;
        }
        if !geom.guess {
            has_proven = true;
        }
        rows.push(SavedRow {
            fingerprint: fp,
            height: non_neg(geom.height),
            body_offset: non_neg(geom.body_offset),
            sticky_height: non_neg(geom.sticky_height),
            guess: geom.guess,
        });
    }
    if !has_proven {
        return None;
    }
    Some(SavedHeights {
        measured_width: inner.measured_width,
        backing_scale,
        scale_key,
        image_hints_rev,
        rows: rows.into_boxed_slice(),
    })
}

pub(super) fn restore_inner_for_resize(
    inner: &mut super::WindowMetricsInner,
    saved: &SavedHeights,
    state: &TranscriptState,
    facts: &row_facts::RowFacts,
    req_w: f32,
    scale_key: u64,
    backing_scale: f32,
) -> bool {
    let count = state.messages.len();
    if count < BLOCK_THRESHOLD
        || saved.is_empty()
        || !req_w.is_finite()
        || req_w <= 0.0
        || (req_w - saved.measured_width).abs() > SAVED_WIDTH_EPS_PX
        || saved.scale_key != scale_key
        || saved.backing_scale.to_bits() != backing_scale.to_bits()
    {
        return false;
    }
    let fps = compute_fingerprints(state, &facts.runs, &facts.tops, 0);
    let mut by_fp: Option<HashMap<u64, u32>> = None;
    let mut rows = Vec::with_capacity(count);
    let mut proven = 0usize;
    let mut guessed = 0usize;
    let mut sum = 0.0_f64;
    for (idx, (msg, &fp)) in state.messages.iter().zip(fps.iter()).enumerate() {
        let hit = match_row(idx, fp, &saved.rows, !msg.facts.editing, &mut by_fp);
        let geom = if facts.children[idx] == 0 {
            RowGeom {
                height: 0.0,
                end: 0.0,
                body_offset: 0.0,
                sticky_height: 0.0,
                guess: false,
            }
        } else if let Some(r) = hit
            && !r.guess
        {
            proven += 1;
            RowGeom {
                height: r.height,
                end: 0.0,
                body_offset: r.body_offset,
                sticky_height: r.sticky_height,
                guess: false,
            }
        } else {
            guessed += 1;
            let height = hit
                .map(|r| r.height)
                .filter(|h| h.is_finite() && *h > 0.0)
                .unwrap_or_else(|| estimate_message_height(msg, req_w));
            RowGeom {
                height,
                end: 0.0,
                body_offset: 0.0,
                sticky_height: 0.0,
                guess: true,
            }
        };
        rows.push(RowGeom {
            end: next_end(&mut sum, geom.height),
            ..geom
        });
    }
    if proven == 0 {
        return false;
    }
    let ids = row_ids(&state.messages);
    let looks = (state.messages.revision(), state_key(state));
    inner.capped = None;
    inner.measured_width = req_w;
    inner.rows = rows;
    inner.fingerprints = fps;
    inner.looks_of = Some(looks);
    inner.last_slice = None;
    inner.needs_remeasure = false;
    inner
        .prepend
        .seed_saved(ids, state.has_older, guessed > 0, scale_key);
    let known = inner.rows.len();
    inner.sync_metrics(req_w, known);
    inner.generation = inner.generation.wrapping_add(1);
    true
}

pub(super) fn seed_estimated_inner(
    inner: &mut super::WindowMetricsInner,
    req_w: f32,
    state: &TranscriptState,
    facts: &row_facts::RowFacts,
    prior: Option<(&SavedHeights, u16)>,
) {
    let count = state.messages.len();
    let fps = compute_fingerprints(state, &facts.runs, &facts.tops, 0);
    let mut sum = 0.0_f64;
    let mut rows = Vec::with_capacity(count);
    let cur_pct = wings_ui::scale::chat_text_percent();
    for (idx, (msg, &children)) in state.messages.iter().zip(&facts.children).enumerate() {
        let height = if children == 0 {
            0.0
        } else {
            let est_new = estimate_message_height_at(msg, req_w, cur_pct);
            if let Some((old, old_pct)) = prior
                && let Some(prev) = old.rows.get(idx)
                && !prev.guess
                && prev.height.is_finite()
                && prev.height > 0.0
            {
                let est_old = estimate_message_height_at(msg, old.measured_width, old_pct);
                if est_old > 0.0 {
                    (prev.height * (est_new / est_old)).clamp(16.0, 4800.0)
                } else {
                    est_new
                }
            } else {
                est_new
            }
        };
        rows.push(RowGeom {
            height,
            end: next_end(&mut sum, height),
            body_offset: 0.0,
            sticky_height: 0.0,
            guess: true,
        });
    }
    let ids = row_ids(&state.messages);
    let scale_key = current_scale_key();
    let looks = (state.messages.revision(), state_key(state));
    inner.capped = None;
    inner.measured_width = req_w;
    inner.rows = rows;
    inner.fingerprints = fps;
    inner.looks_of = Some(looks);
    inner.last_slice = None;
    inner.needs_remeasure = false;
    inner
        .prepend
        .seed_saved(ids, state.has_older, true, scale_key);
    let known = inner.rows.len();
    inner.sync_metrics(req_w, known);
    inner.generation = inner.generation.wrapping_add(1);
}

pub(super) fn estimate_message_height(msg: &TranscriptMessage, width_px: f32) -> f32 {
    estimate_message_height_at(msg, width_px, wings_ui::scale::chat_text_percent())
}

fn estimate_message_height_at(msg: &TranscriptMessage, width_px: f32, chat_pct: u16) -> f32 {
    let text_scale = (f32::from(chat_pct) / f32::from(wings_ui::scale::DEFAULT_CHAT_TEXT_PERCENT))
        .clamp(0.5, 3.0);
    let char_w = 7.5 * text_scale;
    let line_h = 14.0 * text_scale;
    let cols = ((width_px.min(820.0) - 96.0) / char_w).max(20.0) as usize;
    let mut lines = 0usize;
    for raw in msg.content.split('\n') {
        lines += raw.len().max(1).div_ceil(cols);
    }
    let extra = lines.saturating_sub(1) as f32;
    (DEFAULT_ESTIMATED_ROW_HEIGHT_PX * text_scale.sqrt() + extra * line_h)
        .clamp(DEFAULT_ESTIMATED_ROW_HEIGHT_PX, 3200.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(height: f32, guess: bool) -> SavedRow {
        SavedRow {
            fingerprint: 1,
            height,
            body_offset: 0.0,
            sticky_height: 0.0,
            guess,
        }
    }

    #[test]
    fn estimated_height_uses_median_of_measured_rows() {
        let saved = SavedHeights {
            measured_width: 800.0,
            backing_scale: 2.0,
            scale_key: 0,
            image_hints_rev: 0,
            rows: vec![
                row(40.0, false),
                row(50.0, false),
                row(60.0, false),
                row(70.0, false),
                row(9000.0, false),
                row(500.0, true),
            ]
            .into_boxed_slice(),
        };
        assert_eq!(saved.estimated_height(), 60.0);
        assert_eq!(saved.bytes(), size_of::<SavedHeights>() + 6 * 24);
    }

    #[test]
    fn for_cap_test_rows_are_measured_not_guesses() {
        let s = SavedHeights::for_cap_test(10);
        assert!(s.rows.iter().all(|r| !r.guess));
        assert_eq!(s.len(), 10);
    }

    #[test]
    fn restored_rows_stay_measured_not_guesses() {
        let count = BLOCK_THRESHOLD + 8;
        let mut state = TranscriptState::default();
        let msgs: Vec<TranscriptMessage> = (0..count)
            .map(|i| TranscriptMessage {
                id: format!("m-{i}"),
                role: if i % 2 == 0 {
                    crate::model::MessageRole::User
                } else {
                    crate::model::MessageRole::Assistant
                },
                content: format!("Row {i} with **markdown** and `code`"),
                ..Default::default()
            })
            .collect();
        state.messages = msgs.clone().into();
        let shared = row_facts::of(&state.messages);
        let facts = shared.borrow();
        let fps = compute_fingerprints(&state, &facts.runs, &facts.tops, 0);
        drop(facts);
        let bounds = Bounds::new(
            gpui::point(px(0.0), px(0.0)),
            gpui::size(px(800.0), px(600.0)),
        );
        let saved = SavedHeights {
            measured_width: 800.0,
            backing_scale: 2.0,
            scale_key: current_scale_key(),
            image_hints_rev: 0,
            rows: fps
                .iter()
                .map(|&fp| SavedRow {
                    fingerprint: fp,
                    height: 84.0,
                    body_offset: 8.0,
                    sticky_height: 0.0,
                    guess: false,
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        };
        let metrics = WindowMetrics::new();
        assert_eq!(
            metrics.restore_saved_heights(&saved, &state, bounds, 2.0, 0, Some((20, 12.0))),
            RestoreOutcome::Applied {
                proven: count,
                guessed: 0,
                unmeasured_tail: 0,
            }
        );
        {
            let inner = metrics.0.borrow();
            assert_eq!(inner.rows.len(), count);
            assert!(inner.rows.iter().all(|r| !r.guess));
            assert!(!inner.prepend.keeps_small());
        }
        // Editing one offscreen row (index 2) keeps every other row measured (`!guess`).
        let mut edited = msgs;
        edited[2].content = "Changed offscreen row".into();
        state.messages = edited.into();
        let metrics2 = WindowMetrics::new();
        assert_eq!(
            metrics2.restore_saved_heights(&saved, &state, bounds, 2.0, 0, Some((20, 12.0))),
            RestoreOutcome::Applied {
                proven: count - 1,
                guessed: 1,
                unmeasured_tail: 0,
            }
        );
        let inner2 = metrics2.0.borrow();
        assert!(inner2.rows[2].guess);
        assert!(
            inner2
                .rows
                .iter()
                .enumerate()
                .all(|(i, r)| i == 2 || !r.guess)
        );
        assert!(inner2.prepend.keeps_small());
    }
}
