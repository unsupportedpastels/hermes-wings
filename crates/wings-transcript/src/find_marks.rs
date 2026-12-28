//! Zero-layout inline find-in-page match highlights, ephemeral sub-scroller tracking,
//! and active-match target mapping (`apps/desktop/src/lib/find-in-page-scope.ts`).
//!
//! When the find bar is closed, every hook exits on a single thread-local `None` check
//! with zero allocations and zero layout or height change. While open, [`FindMarksOverlay`]
//! paints marks only for visible blocks using already-shaped [`gpui::LineLayout`] glyphs
//! (zero text re-shaping and zero chat-pane rebuilds when typing or stepping in view).

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

use gpui::{Bounds, Hsla, Pixels, Point, ScrollHandle, ShapedLine, SharedString, Window};
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::model::{TranscriptMessage, TranscriptState};
use crate::selection::{SelectableBlock, SpanMetric, TranscriptSelection, VisualSpan};
use crate::turn_layout::{folds_call, folds_note, folds_thought};
use crate::view::display_text::has_finite_non_neg_bounds;
use crate::work_runs::{WorkRun, runs_in};

use super::search::{CompiledQuery, for_each_searchable_segment, is_message_reasoning_visible};
use super::{FindMatch, MAX_FIND_MATCHES};

#[path = "find_md_hidden.rs"]
mod md_hidden;
#[path = "find_marks_paint.rs"]
mod paint;
#[path = "find_marks_track.rs"]
mod track;

pub(super) use md_hidden::{HiddenMdFilter, is_markdown_segment};

pub(super) use paint::resolve_intra_offset_px;
pub use paint::{FindMarksOverlay, overlay, resolve_active_rect, reveal_sub_scrollers};
pub use track::track_sub_scroll;
pub(crate) use track::{track_find_inline_link, track_find_styled, track_find_text};

const ATOMIC_INACTIVE_OPACITY: f32 = 0.35;
const ATOMIC_ACTIVE_OPACITY: f32 = 0.45;

/// Token-backed palette used for inline find-in-page highlights in both light and dark modes.
///
/// Uses high-contrast yellow/orange/black find-in-page highlights from generated raw tokens:
/// opaque `PORTAL_RAW_YELLOW` (`#f2f200`) for all matches and `PORTAL_RAW_ORANGE` (`#f27900`)
/// with a `PORTAL_RAW_ORANGE_DEEP` (`#a33f00`) border for the active match, repainting the
/// matched glyphs in `PORTAL_RAW_BLACK` (`#000000`) for WCAG AAA readability on light/dark
/// surfaces, over the amber selection fill, and across syntax-highlighted code blocks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FindMarkColors {
    pub inactive_bg: Hsla,
    pub active_bg: Hsla,
    pub active_border: Hsla,
    pub ink: Hsla,
    pub atomic_inactive_bg: Hsla,
    pub atomic_active_bg: Hsla,
}

/// Resolves the inline find-mark colors from `theme` without raw color literals.
pub fn mark_colors(theme: &Theme) -> FindMarkColors {
    let inactive_bg = theme.token_color("portal-raw-yellow", colors::PORTAL_RAW_YELLOW);
    let active_bg = theme.token_color("portal-raw-orange", colors::PORTAL_RAW_ORANGE);
    let active_border = theme.token_color("portal-raw-orange-deep", colors::PORTAL_RAW_ORANGE_DEEP);
    let ink = theme.token_color("portal-raw-black", colors::PORTAL_RAW_BLACK);
    FindMarkColors {
        inactive_bg,
        active_bg,
        active_border,
        ink,
        atomic_inactive_bg: inactive_bg.opacity(ATOMIC_INACTIVE_OPACITY),
        atomic_active_bg: active_bg.opacity(ATOMIC_ACTIVE_OPACITY),
    }
}

/// One painted inline find-in-page highlight slice recorded for mounted inspection/tests.
#[derive(Clone, Debug, PartialEq)]
pub struct FindMark {
    pub msg_idx: usize,
    pub bounds: Bounds<Pixels>,
    pub active: bool,
    pub bg: Hsla,
    pub ink: Hsla,
}

/// Identifies the active find occurrence inside one message for block-level matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveFindTarget {
    pub msg_idx: usize,
    pub msg_id: String,
    pub is_reply_content: bool,
    pub occ: usize,
    pub seg_total: usize,
    pub hidden_in_markdown: bool,
}

/// Immutable per-frame snapshot consumed by [`FindMarksOverlay`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindOverlaySnapshot {
    pub query: String,
    pub matching_messages: Vec<usize>,
    pub active: Option<ActiveFindTarget>,
}

impl FindOverlaySnapshot {
    /// Builds a snapshot for the 1:1 transcript, returning `None` when find is closed or empty.
    pub fn from_transcript(state: &TranscriptState) -> Option<Self> {
        let find = &state.find;
        if !find.open || find.query.is_empty() || find.matches.is_empty() {
            return None;
        }
        Some(Self {
            query: find.query.clone(),
            matching_messages: unique_message_indices(&find.matches),
            active: find.active_match().map(|hit| active_target_for(state, hit)),
        })
    }
}

fn unique_message_indices(matches: &[FindMatch]) -> Vec<usize> {
    let mut out = Vec::new();
    for hit in matches {
        if out.last().copied() != Some(hit.message_index) {
            out.push(hit.message_index);
        }
    }
    out
}

/// Computes the occurrence-based active target for `hit` inside `state.messages[hit.message_index]`.
pub fn active_target_for(state: &TranscriptState, hit: &FindMatch) -> ActiveFindTarget {
    let Some(msg) = state.messages.get(hit.message_index) else {
        return ActiveFindTarget {
            msg_idx: hit.message_index,
            msg_id: hit.message_id.clone(),
            is_reply_content: true,
            occ: 0,
            seg_total: 1,
            hidden_in_markdown: false,
        };
    };
    let facts = crate::row_facts::of(&state.messages);
    let facts = facts.borrow();
    let runs = runs_in(&facts.runs, hit.message_index);
    let has_prose = msg.error_card.is_none()
        && !msg.content.trim().is_empty()
        && !folds_note(hit.message_index, runs);
    let is_reply_content = has_prose && hit.byte_end <= msg.content.len();
    let compiled = CompiledQuery::new(&state.find.query);
    let show_reasoning = msg.reasoning_summary.is_some()
        && !folds_thought(hit.message_index, runs)
        && is_message_reasoning_visible(state, hit.message_index);
    let (mut base, mut had_seg, mut occ, mut seg_total, mut hidden_hit) =
        (0usize, false, 0usize, 0usize, false);
    for_each_searchable_segment(msg, show_reasoning, hit.message_index, runs, |seg| {
        if had_seg {
            base += 1;
        }
        had_seg = true;
        let seg_is_reply = has_prose && base == 0;
        if seg_is_reply == is_reply_content {
            let mut filter = HiddenMdFilter::new(is_markdown_segment(msg, base, seg));
            compiled.find_ranges_in(
                seg,
                MAX_FIND_MATCHES,
                |s, e| {
                    let is_hidden = filter.is_hidden(seg, s, e);
                    if base + s == hit.byte_start {
                        hidden_hit = is_hidden;
                    }
                    if is_hidden {
                        return;
                    }
                    if base + s < hit.byte_start {
                        occ += 1;
                    }
                    seg_total += 1;
                },
                || {},
            );
        }
        base += seg.len();
    });
    ActiveFindTarget {
        msg_idx: hit.message_index,
        msg_id: msg.id.clone(),
        is_reply_content,
        occ,
        seg_total: seg_total.max(1),
        hidden_in_markdown: hidden_hit,
    }
}

/// Returns the tool call ID if `hit` falls inside a collapsed (non-folded, non-dismissed)
/// tool drawer body (`command`, `summary_lines`, `stdout`, `stderr`, `inline_diff`, `clarify_qa`).
pub fn match_collapsed_tool_id(state: &TranscriptState, hit: &FindMatch) -> Option<String> {
    let msg = state.messages.get(hit.message_index)?;
    if msg.tool_calls.is_empty() {
        return None;
    }
    let facts = crate::row_facts::of(&state.messages);
    let facts = facts.borrow();
    let runs = runs_in(&facts.runs, hit.message_index);
    let show_reasoning =
        msg.reasoning_summary.is_some() && is_message_reasoning_visible(state, hit.message_index);
    let show_diff = !crate::cards::tool_drawer_prefs().hide_code_diffs;
    collapsed_tool_for_range(msg, show_reasoning, hit.message_index, runs, show_diff, hit)
}

fn advance_seg(base: &mut usize, had: &mut bool, raw: &str) {
    if raw.trim().is_empty() {
        return;
    }
    if *had {
        *base += 1;
    }
    *had = true;
    *base += raw.len();
}

fn collapsed_tool_for_range(
    msg: &TranscriptMessage,
    reasoning_expanded: bool,
    row: usize,
    runs: &[WorkRun],
    show_diff: bool,
    hit: &FindMatch,
) -> Option<String> {
    let (mut base, mut had) = (0usize, false);
    if let Some(err) = msg.error_card.as_ref() {
        advance_seg(&mut base, &mut had, &err.title);
        advance_seg(&mut base, &mut had, &err.body);
    } else if !folds_note(row, runs) {
        advance_seg(&mut base, &mut had, &msg.content);
    }
    if reasoning_expanded
        && !folds_thought(row, runs)
        && let Some(summary) = msg.reasoning_summary.as_deref()
    {
        advance_seg(&mut base, &mut had, summary);
    }
    for (i, tool) in msg.tool_calls.iter().enumerate() {
        if tool.dismissed || folds_call(row, i, tool, runs) {
            continue;
        }
        advance_seg(&mut base, &mut had, &tool.title);
        if let Some(sub) = tool.subtitle.as_deref() {
            advance_seg(&mut base, &mut had, sub);
        }
        let body_start = base;
        crate::cards::visit_drawer_search_text(tool, show_diff, |seg| {
            advance_seg(&mut base, &mut had, seg);
        });
        let body_end = base;
        if !tool.expanded && hit.byte_start >= body_start && hit.byte_start < body_end {
            return Some(tool.id.clone());
        }
    }
    None
}

const MAX_PINNED_SCROLLERS: usize = 64;

/// Shaped text span captured from an inline-link widget so find marks repaint it crisply
/// with opaque yellow/orange + black ink instead of falling back to translucent atomic tint.
pub(super) struct InlineLinkSpan {
    pub(super) msg_idx: usize,
    pub(super) span: VisualSpan,
}

/// Ephemeral per-transcript state stored inside [`crate::selection::SelectionInner`].
///
/// Remains completely empty whenever the find bar is closed (except `pinned_scrollers`,
/// which retains only non-zero scroll offsets explicitly reached via find so closing the bar
/// preserves reading position).
#[derive(Default)]
pub(crate) struct FindMarksStore {
    pub(super) find_open: bool,
    pub(super) find_frame_active: bool,
    pub(super) sub_scrollers: Vec<(usize, u64, ScrollHandle)>,
    pub(super) seen_scrollers: Vec<u64>,
    pub(super) pinned_scrollers: Vec<(u64, ScrollHandle)>,
    pub(crate) extra_blocks: Vec<SelectableBlock>,
    pub(super) link_spans: Vec<InlineLinkSpan>,
    pub(super) last_painted: Vec<FindMark>,
    pub(super) next_extra_seq: u32,
}

fn is_scrolled(h: &ScrollHandle) -> bool {
    let o = h.offset();
    f32::from(o.x).abs() > 0.5 || f32::from(o.y).abs() > 0.5
}

impl FindMarksStore {
    pub(crate) fn begin_prepaint(&mut self) {
        self.extra_blocks.clear();
        self.link_spans.clear();
        self.next_extra_seq = 0;
        self.find_frame_active = self.find_open;
        if !self.find_open {
            self.promote_scrolled_to_pinned();
            self.seen_scrollers.clear();
        }
    }

    pub(crate) fn seal_prepaint(&mut self) {
        if self.find_open && !self.sub_scrollers.is_empty() {
            let seen = &self.seen_scrollers;
            self.sub_scrollers.retain(|(_, k, _)| seen.contains(k));
        }
        self.extra_blocks.sort_by_key(|b| b.id);
    }

    fn promote_scrolled_to_pinned(&mut self) {
        for (_, k, h) in self.sub_scrollers.drain(..) {
            if is_scrolled(&h) {
                if let Some(slot) = self.pinned_scrollers.iter_mut().find(|(pk, _)| *pk == k) {
                    slot.1 = h;
                } else {
                    if self.pinned_scrollers.len() >= MAX_PINNED_SCROLLERS {
                        self.pinned_scrollers.remove(0);
                    }
                    self.pinned_scrollers.push((k, h));
                }
            }
        }
        self.pinned_scrollers.retain(|(_, h)| is_scrolled(h));
    }

    fn clear_closed(&mut self) {
        self.find_open = false;
        self.find_frame_active = false;
        self.promote_scrolled_to_pinned();
        self.seen_scrollers.clear();
        self.extra_blocks.clear();
        self.link_spans.clear();
        self.last_painted.clear();
        self.next_extra_seq = 0;
    }

    fn is_empty_closed(&self) -> bool {
        !self.find_open
            && !self.find_frame_active
            && self.sub_scrollers.is_empty()
            && self.seen_scrollers.is_empty()
            && self.extra_blocks.is_empty()
            && self.link_spans.is_empty()
            && self.last_painted.is_empty()
    }
}

pub(super) struct ActiveFindScope {
    pub(super) selection: TranscriptSelection,
    pub(super) msg: Option<(usize, Arc<str>)>,
    pub(super) pinned_only: bool,
}

thread_local! {
    pub(super) static FIND_SCOPE: RefCell<Option<ActiveFindScope>> = const { RefCell::new(None) };
}

/// Binding captured during `render` by non-selectable text elements (such as `FadeText`)
/// only while the find bar is open.
#[derive(Clone)]
pub(crate) struct FindTextBinding {
    pub(super) selection: TranscriptSelection,
    pub(super) msg_idx: usize,
    pub(super) msg_id: Arc<str>,
    pub(super) seq: u32,
}

impl FindTextBinding {
    pub(crate) fn record_line(
        &self,
        bounds: Bounds<Pixels>,
        line_height: Pixels,
        text: &SharedString,
        line: &ShapedLine,
        window: &Window,
    ) {
        if text.is_empty() || !has_finite_non_neg_bounds(bounds) {
            return;
        }
        let mut inner = self.selection.0.borrow_mut();
        if inner.sealed || !inner.find_marks.find_open {
            return;
        }
        let span = VisualSpan {
            origin: bounds.origin,
            line_height,
            width: line.width().max(px(0.0)),
            text_range: Range {
                start: 0,
                end: text.len(),
            },
            metric: SpanMetric::Shaped(Arc::new(line.clone())),
        };
        inner.find_marks.extra_blocks.push(track::extra_block(
            self.msg_idx,
            self.seq,
            Arc::clone(&self.msg_id),
            Arc::from(text.as_ref()),
            bounds,
            window.content_mask().bounds,
            vec![span],
        ));
    }
}

pub(super) fn take_find_binding() -> Option<FindTextBinding> {
    FIND_SCOPE.with(|cell| {
        let slot = cell.borrow();
        let scope = slot.as_ref()?;
        if scope.pinned_only {
            return None;
        }
        let (msg_idx, msg_id) = scope.msg.as_ref()?;
        let mut inner = scope.selection.0.borrow_mut();
        let seq = inner.find_marks.next_extra_seq;
        inner.find_marks.next_extra_seq = seq.saturating_add(1);
        drop(inner);
        Some(FindTextBinding {
            selection: scope.selection.clone(),
            msg_idx: *msg_idx,
            msg_id: Arc::clone(msg_id),
            seq,
        })
    })
}

/// Captures a lightweight find-only text binding if and only if the find bar is open.
pub(crate) fn capture_text_binding() -> Option<FindTextBinding> {
    take_find_binding()
}

/// Returns `true` while the transcript's last painted frame had find tracking enabled.
pub fn has_find_frame(selection: &TranscriptSelection) -> bool {
    selection.0.borrow().find_marks.find_frame_active
}

/// Returns `true` when `selection` has any mounted blocks (selectable or find-only) for `msg_idx`.
pub fn has_mounted_find_blocks(selection: &TranscriptSelection, msg_idx: usize) -> bool {
    let inner = selection.0.borrow();
    inner.blocks.iter().any(|b| b.msg_idx == msg_idx)
        || inner
            .find_marks
            .extra_blocks
            .iter()
            .any(|b| b.msg_idx == msg_idx)
}

/// Returns `true` when any find-scrolled inner container handle is currently pinned.
pub fn has_pinned_scrollers(selection: &TranscriptSelection) -> bool {
    !selection.0.borrow().find_marks.pinned_scrollers.is_empty()
}

/// Drops all pinned sub-scroller handles (called on chat, tab, profile, preset, or connection change).
pub fn clear_pinned(selection: &TranscriptSelection) {
    let mut inner = selection.0.borrow_mut();
    inner.find_marks.pinned_scrollers.clear();
}

/// Clears all find tracking state when the find bar is closed, promoting only non-zero
/// scrolled sub-scroller handles into `pinned_scrollers` (cap 64) so positions do not snap back.
pub fn clear_closed(selection: &TranscriptSelection) {
    let mut inner = selection.0.borrow_mut();
    if !inner.find_marks.is_empty_closed() {
        inner.find_marks.clear_closed();
    }
}

/// Clears the last recorded painted marks (called when clearing the query while find stays open).
pub fn clear_painted_marks(selection: &TranscriptSelection) {
    let mut inner = selection.0.borrow_mut();
    inner.find_marks.last_painted.clear();
}

/// Returns the find-in-page marks painted in the most recent frame (for mounted tests).
#[doc(hidden)]
pub fn debug_painted_marks(selection: &TranscriptSelection) -> Vec<FindMark> {
    selection.0.borrow().find_marks.last_painted.clone()
}

/// Returns the number of currently pinned (non-zero scrolled) sub-scroller handles (for tests).
#[doc(hidden)]
pub fn debug_pinned_scroller_count(selection: &TranscriptSelection) -> usize {
    selection.0.borrow().find_marks.pinned_scrollers.len()
}

/// Returns the current horizontal/vertical scroll offsets of tracked inner scrollers (for tests).
#[doc(hidden)]
pub fn debug_sub_scroller_offsets(selection: &TranscriptSelection) -> Vec<Point<Pixels>> {
    let inner = selection.0.borrow();
    let fm = &inner.find_marks;
    if !fm.sub_scrollers.is_empty() {
        fm.sub_scrollers
            .iter()
            .map(|(_, _, h)| h.offset())
            .collect()
    } else {
        fm.pinned_scrollers
            .iter()
            .map(|(_, h)| h.offset())
            .collect()
    }
}

struct ScopeGuard(Option<ActiveFindScope>);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let _ = FIND_SCOPE.try_with(|c| {
            if let Ok(mut slot) = c.try_borrow_mut() {
                *slot = prev;
            }
        });
    }
}

struct MsgGuard(Option<(usize, Arc<str>)>);

impl Drop for MsgGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let _ = FIND_SCOPE.try_with(|c| {
            if let Ok(mut slot) = c.try_borrow_mut()
                && let Some(scope) = slot.as_mut()
            {
                scope.msg = prev;
            }
        });
    }
}

/// Activates find-mark tracking for the duration of `f` when `open` is `true`.
pub(crate) fn with_find_open<R>(
    selection: &TranscriptSelection,
    open: bool,
    f: impl FnOnce() -> R,
) -> R {
    if !open {
        let (needs_clear, has_pinned) = {
            let inner = selection.0.borrow();
            (
                !inner.find_marks.is_empty_closed(),
                !inner.find_marks.pinned_scrollers.is_empty(),
            )
        };
        if needs_clear {
            selection.0.borrow_mut().find_marks.clear_closed();
        }
        let keep_pinned = has_pinned
            || (needs_clear && !selection.0.borrow().find_marks.pinned_scrollers.is_empty());
        if !keep_pinned {
            return f();
        }
        let next = ActiveFindScope {
            selection: selection.clone(),
            msg: None,
            pinned_only: true,
        };
        let _guard = ScopeGuard(FIND_SCOPE.with(|c| c.borrow_mut().replace(next)));
        return f();
    }
    {
        let mut inner = selection.0.borrow_mut();
        inner.find_marks.find_open = true;
        inner.find_marks.seen_scrollers.clear();
        inner.find_marks.next_extra_seq = 0;
    }
    let next = ActiveFindScope {
        selection: selection.clone(),
        msg: None,
        pinned_only: false,
    };
    let _guard = ScopeGuard(FIND_SCOPE.with(|c| c.borrow_mut().replace(next)));
    f()
}

/// Sets the owning message identity for find-only text and sub-scrollers inside `f`.
pub(crate) fn with_find_message<R>(msg_idx: usize, msg_id: &str, f: impl FnOnce() -> R) -> R {
    if !FIND_SCOPE.with(|c| c.borrow().is_some()) {
        return f();
    }
    let prev = FIND_SCOPE.with(|c| {
        c.borrow_mut()
            .as_mut()
            .and_then(|s| s.msg.replace((msg_idx, Arc::from(msg_id))))
    });
    let _guard = MsgGuard(prev);
    f()
}

#[cfg(test)]
mod store_tests {
    use super::*;
    use gpui::point;

    #[test]
    fn pinned_scrollers_cap_at_64_drop_unscrolled_and_hold_no_text() {
        let mut store = FindMarksStore {
            find_open: true,
            ..Default::default()
        };
        // Unscrolled handle (0, 0) must not be pinned.
        store.sub_scrollers.push((0, 999, ScrollHandle::new()));
        // 70 scrolled handles -> cap 64, evicting oldest 6 (keys 0..6).
        for k in 0..70u64 {
            let h = ScrollHandle::new();
            h.set_offset(point(px(-((k + 1) as f32)), px(0.0)));
            store.sub_scrollers.push((0, k, h));
        }
        store.clear_closed();
        assert!(store.is_empty_closed());
        assert_eq!(store.pinned_scrollers.len(), MAX_PINNED_SCROLLERS);
        assert_eq!(store.pinned_scrollers.first().map(|(k, _)| *k), Some(6));
        assert_eq!(store.pinned_scrollers.last().map(|(k, _)| *k), Some(69));
        assert!(!store.pinned_scrollers.iter().any(|(k, _)| *k == 999));
        // Type assertion: pinned entries store only `(u64, ScrollHandle)` (no message text).
        let _: &[(u64, ScrollHandle)] = &store.pinned_scrollers;
        // Scrolling a pinned handle back to 0 drops it on the next close.
        store.pinned_scrollers[0]
            .1
            .set_offset(point(px(0.0), px(0.0)));
        store.promote_scrolled_to_pinned();
        assert_eq!(store.pinned_scrollers.len(), MAX_PINNED_SCROLLERS - 1);
    }
}
