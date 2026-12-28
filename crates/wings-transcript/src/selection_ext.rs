//! Pass 2 transcript selection extensions: hit-testing, word/block-granular drag,
//! edge auto-scroll, pinned-endpoint extraction, and one-shot `JumpToReply` highlight pulses.

use std::sync::Arc;
use std::time::{Duration, Instant};
use wings_ui::scale::{design, px};

use gpui::{App, Bounds, Corners, Pixels, Point, ScrollHandle, Task, Window, fill, point, size};
use wings_tokens::generated::{colors, radius};
use wings_ui::Theme;

use crate::model::ReplyToAuthor;
use crate::reply_header::REPLY_HIGHLIGHT_MS;
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBlockId, SelectionInner, SelectionPoint,
    TranscriptSelection, VisualSpan,
};
use crate::selection_overlay::{
    block_point, closest_index_in_span, find_hovered_block_idx, intersect_bounds, is_finite_point,
    rect_distance, word_bounds,
};
use crate::view::display_text::has_finite_non_neg_bounds;

#[path = "selection_cache.rs"]
mod cache;
#[path = "selection_margin.rs"]
pub(crate) mod margin;

#[cfg(test)]
pub(crate) use cache::refresh_cached_text_with;
pub(crate) use cache::{
    CacheState, CachedBlock, CachedMessage, extract_selected_text, refresh_cached_text,
    snapshot_endpoint_blocks, sync_window,
};

/// The number the next selectable text of the message being built gets.
pub(crate) fn block_seq() -> u32 {
    let next = |s: &super::ActiveTranscript| s.msg.as_ref().map(|m| m.next_seq);
    super::ACTIVE_SCOPE.with_borrow(|slot| slot.as_ref().and_then(next).unwrap_or(0))
}

/// Leaves out the numbers of `texts` selectable texts that are not built.
pub(crate) fn skip_blocks(texts: u32) {
    super::ACTIVE_SCOPE.with_borrow_mut(|slot| {
        if let Some(m) = slot.as_mut().and_then(|s| s.msg.as_mut()) {
            m.next_seq = m.next_seq.saturating_add(texts);
        }
    });
}

impl TranscriptSelection {
    /// Whether prepaint finished registering hit targets since the last clear.
    /// A finished frame can legitimately have no selectable text.
    pub fn has_prepainted_frame(&self) -> bool {
        self.0.borrow().sealed
    }

    /// Whether everything was selected at once, and nothing has changed that since.
    pub fn is_select_all(&self) -> bool {
        self.0.borrow().select_all
    }

    /// Whether the user is selecting text or has selected some.
    pub(crate) fn is_used(&self) -> bool {
        let inner = self.0.borrow();
        inner.select_all
            || inner.anchor.is_some()
            || inner.pending_down.is_some()
            || inner.context_menu.is_some()
    }

    /// Returns `(blocks, extra_blocks, spans, text_bytes, span_bytes)` retained by selection.
    pub fn debug_selection_stats(&self) -> (usize, usize, usize, usize, usize) {
        let inner = self.0.borrow();
        let blocks = inner.blocks.len();
        let extra = inner.find_marks.extra_blocks.len();
        let spans: usize = inner.blocks.iter().map(|b| b.spans.len()).sum();
        let text_bytes: usize = inner.blocks.iter().map(|b| b.text.len()).sum();
        let span_bytes = spans * std::mem::size_of::<crate::selection::VisualSpan>();
        (blocks, extra, spans, text_bytes, span_bytes)
    }
}
/// Viewport top/bottom inset (logical px) that triggers drag-edge auto-scroll.
pub(crate) const EDGE_SCROLL_ZONE_PX: f32 = 28.0;
/// Minimum scroll-top delta (logical px) per tick at the inner edge of the zone.
pub(crate) const EDGE_SCROLL_MIN_STEP_PX: f32 = 4.0;
/// Maximum scroll-top delta (logical px) per tick at or past the outer edge.
pub(crate) const EDGE_SCROLL_MAX_STEP_PX: f32 = 24.0;
/// Tick interval (ms) while dragging inside an active edge auto-scroll zone.
pub(crate) const EDGE_SCROLL_INTERVAL_MS: u64 = 16;

/// Full-intensity plateau (ms) at the start of a `JumpToReply` highlight pulse.
pub(crate) const REPLY_HIGHLIGHT_HOLD_MS: u64 = 200;
/// Frame-step interval (ms) while fading a `JumpToReply` highlight pulse (~30 Hz).
const REPLY_HIGHLIGHT_FRAME_MS: u64 = 33;
/// Padding (logical px) added around a pulsed reply target's bounds.
const REPLY_HIGHLIGHT_PAD_X_PX: f32 = 6.0;
const REPLY_HIGHLIGHT_PAD_Y_PX: f32 = 3.0;

/// Active pointer drag granularity latched on left mouse-down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DragGranularity {
    #[default]
    Char,
    Word,
    Block,
}

/// One-shot highlight pulse state armed when jumping to a replied-to message.
#[derive(Clone, Debug)]
pub(crate) struct ReplyHighlightPulse {
    pub msg_id: Arc<str>,
    pub started_at: Option<Instant>,
    pub epoch: u64,
}

fn point_key(p: &SelectionPoint) -> (SelectionBlockId, usize) {
    (p.id, p.byte)
}

pub(super) fn byte_for_point_in_block(block: &SelectableBlock, pos: Point<Pixels>) -> usize {
    if !is_finite_point(pos) || block.text.is_empty() {
        return 0;
    }
    let (x, y) = (design(pos.x), design(pos.y));
    if block.spans.is_empty() {
        return if y < design(block.bounds.origin.y) {
            0
        } else {
            block.text.len()
        };
    }
    let (mut min_top, mut max_bot) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut best: Option<((f32, f32), &VisualSpan)> = None;
    for span in &block.spans {
        let sb = Bounds::new(span.origin, size(span.width, span.line_height));
        if !has_finite_non_neg_bounds(sb) {
            continue;
        }
        let top = design(sb.origin.y);
        (min_top, max_bot) = (min_top.min(top), max_bot.max(top + design(sb.size.height)));
        let dist = rect_distance(pos, sb);
        if best.is_none_or(|(bd, _)| dist < bd) {
            best = Some((dist, span));
        }
    }
    if !min_top.is_finite() || y < min_top {
        0
    } else if y >= max_bot {
        block.text.len()
    } else {
        best.map_or(0, |(_, s)| closest_index_in_span(block, s, x))
    }
}

pub(crate) fn hit_test_hovered(
    inner: &SelectionInner,
    pos: Point<Pixels>,
    window: &Window,
) -> Option<SelectionPoint> {
    let block = &inner.blocks[find_hovered_block_idx(inner, pos, window)?];
    Some(block_point(block, byte_for_point_in_block(block, pos)))
}

pub(crate) fn hit_test_nearest(
    inner: &SelectionInner,
    pos: Point<Pixels>,
) -> Option<SelectionPoint> {
    if !is_finite_point(pos) {
        return None;
    }
    let y = design(pos.y);
    let (mut first, mut last) = (None, None);
    let (mut min_top, mut max_bot) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut best: Option<((f32, f32), &SelectableBlock)> = None;
    for block in &inner.blocks {
        let Some(vis) = intersect_bounds(block.bounds, block.clip_mask)
            .filter(|b| design(b.size.width) > 0.0 && design(b.size.height) > 0.0)
        else {
            continue;
        };
        first.get_or_insert(block);
        last = Some(block);
        let top = design(vis.origin.y);
        (min_top, max_bot) = (min_top.min(top), max_bot.max(top + design(vis.size.height)));
        let dist = rect_distance(pos, vis);
        if best.is_none_or(|(bd, _)| dist < bd) {
            best = Some((dist, block));
        }
    }
    let (first, last) = (first?, last?);
    if y < min_top {
        Some(block_point(first, 0))
    } else if y >= max_bot {
        Some(block_point(last, last.text.len()))
    } else {
        best.map(|(_, b)| block_point(b, byte_for_point_in_block(b, pos)))
    }
}

fn unit_bounds_for_point(
    inner: &SelectionInner,
    pt: &SelectionPoint,
    gran: DragGranularity,
) -> (SelectionPoint, SelectionPoint) {
    let Some(block) = inner.blocks.iter().find(|b| b.id == pt.id) else {
        return (pt.clone(), pt.clone());
    };
    let range = match gran {
        DragGranularity::Char => {
            let b = block.text.floor_char_boundary(pt.byte);
            b..b
        }
        DragGranularity::Word => word_bounds(&block.text, pt.byte),
        DragGranularity::Block => 0..block.text.len(),
    };
    (
        block_point(block, range.start),
        block_point(block, range.end),
    )
}

/// Latches a double-click (`Word`) or triple-click (`Block`) selection and arms `pending_down`
/// so dragging snaps both ends to unit boundaries while retaining the original anchor unit.
pub(crate) fn begin_granular_select(
    inner: &mut SelectionInner,
    pos: Point<Pixels>,
    pt: SelectionPoint,
    gran: DragGranularity,
) {
    let _ = inner.clear_semantic();
    let (lo, hi) = unit_bounds_for_point(inner, &pt, gran);
    (inner.anchor, inner.head) = (Some(lo.clone()), Some(hi.clone()));
    (inner.granularity, inner.suppress_next_click) = (gran, true);
    (inner.anchor_span, inner.pending_down) = (Some((lo.clone(), hi)), Some((pos, lo)));
    refresh_cached_text(inner);
}

/// Updates `anchor`/`head` for `pt` using the latched drag granularity, keeping the initial
/// `anchor_span` selected across forward, backward, and cross-block drags.
pub(crate) fn apply_drag_point(inner: &mut SelectionInner, pt: SelectionPoint) -> bool {
    let (next_anchor, next_head) = match (inner.granularity, inner.anchor_span.as_ref()) {
        (DragGranularity::Char, _) | (_, None) => {
            (inner.anchor.clone().unwrap_or_else(|| pt.clone()), pt)
        }
        (gran, Some((a_lo, a_hi))) => {
            let (u_lo, u_hi) = unit_bounds_for_point(inner, &pt, gran);
            match (
                point_key(&u_lo) < point_key(a_lo),
                point_key(&u_hi) > point_key(a_hi),
            ) {
                (true, true) => (u_lo, u_hi),
                (true, false) => (a_hi.clone(), u_lo),
                (false, true) => (a_lo.clone(), u_hi),
                (false, false) => (a_lo.clone(), a_hi.clone()),
            }
        }
    };
    let changed =
        inner.anchor.as_ref() != Some(&next_anchor) || inner.head.as_ref() != Some(&next_head);
    if changed {
        (inner.anchor, inner.head) = (Some(next_anchor), Some(next_head));
    }
    changed
}

/// Computes the signed scroll-top delta (`< 0` up, `> 0` down, `0.0` outside edge zones).
pub(crate) fn edge_scroll_delta(pointer_y: f32, viewport: Bounds<Pixels>) -> f32 {
    if !pointer_y.is_finite() || !has_finite_non_neg_bounds(viewport) {
        return 0.0;
    }
    let (top, h) = (design(viewport.origin.y), design(viewport.size.height));
    let zone = EDGE_SCROLL_ZONE_PX.min(h * 0.5);
    if !zone.is_finite() || zone <= 0.0 {
        return 0.0;
    }
    let (bottom, span) = (top + h, EDGE_SCROLL_MAX_STEP_PX - EDGE_SCROLL_MIN_STEP_PX);
    if pointer_y < top + zone {
        -(EDGE_SCROLL_MIN_STEP_PX + span * ((top + zone - pointer_y) / zone).clamp(0.0, 1.0))
    } else if pointer_y > bottom - zone {
        EDGE_SCROLL_MIN_STEP_PX + span * ((pointer_y - (bottom - zone)) / zone).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn scroll_viewport(scroll: &ScrollHandle, vp: Option<Bounds<Pixels>>) -> Option<Bounds<Pixels>> {
    let sb = scroll.bounds();
    if has_finite_non_neg_bounds(sb) && design(sb.size.width) > 0.0 && design(sb.size.height) > 0.0
    {
        vp.and_then(|v| intersect_bounds(sb, v)).or(Some(sb))
    } else {
        vp
    }
}

fn next_edge_scroll_top(inner: &SelectionInner, ptr: Point<Pixels>) -> Option<(ScrollHandle, f32)> {
    if !inner.dragging || !is_finite_point(ptr) {
        return None;
    }
    let scroll = inner.scroll_handle.as_ref()?;
    let delta = edge_scroll_delta(design(ptr.y), scroll_viewport(scroll, inner.viewport)?);
    let max_y = design(scroll.max_offset().y);
    if delta == 0.0 || !max_y.is_finite() || max_y <= 0.0 {
        return None;
    }
    let (cur, y) = (-design(scroll.offset().y), 0.0f32);
    let cur_top = if cur.is_finite() {
        cur.clamp(y, max_y)
    } else {
        y
    };
    let next_top = (cur_top + delta).clamp(0.0, max_y);
    ((next_top - cur_top).abs() >= 0.01).then(|| (scroll.clone(), next_top))
}

fn step_edge_scroll(inner: &mut SelectionInner, ptr: Point<Pixels>) -> bool {
    let Some((scroll, next_top)) = next_edge_scroll_top(inner, ptr) else {
        return false;
    };
    let ny = if next_top == 0.0 { 0.0 } else { -next_top };
    scroll.set_offset(point(scroll.offset().x, px(ny)));
    inner.auto_scroll_dirty = true;
    if let Some(pt) = hit_test_nearest(inner, ptr) {
        let _ = apply_drag_point(inner, pt);
    }
    true
}

pub(crate) fn clear_drag_state(inner: &mut SelectionInner) -> Option<Task<()>> {
    (inner.granularity, inner.anchor_span) = (DragGranularity::Char, None);
    inner.stop_auto_scroll()
}

pub(crate) fn detach_scroll_handle(inner: &mut SelectionInner) -> Option<Task<()>> {
    if inner.dragging {
        inner.stop_auto_scroll()
    } else {
        clear_drag_state(inner)
    }
}

/// Sorts newly prepainted frame blocks and consumes any pending auto-scroll re-hit-test,
/// finalizing and caching a drag whose mouse-up arrived between the final scroll tick and prepaint.
pub(crate) fn seal_prepaint(inner: &mut SelectionInner) -> Option<Task<()>> {
    inner.blocks.sort_by_key(|b| b.id);
    inner.find_marks.seal_prepaint();
    inner.sealed = true;
    if !std::mem::take(&mut inner.auto_scroll_dirty) {
        return None;
    }
    let pos = if inner.dragging {
        inner.last_drag_pos
    } else {
        inner.last_drag_pos.take()
    };
    if (inner.dragging || inner.anchor.is_some())
        && let Some(pos) = pos
        && let Some(pt) = hit_test_nearest(inner, pos)
    {
        let _ = apply_drag_point(inner, pt);
    }
    if inner.dragging {
        return None;
    }
    let dropped = clear_drag_state(inner);
    inner.update_cached_text();
    if matches!(inner.cached_state, CacheState::Exact { complete: true, .. }) {
        inner.cached_messages.clear();
    }
    dropped
}

pub(crate) fn finish_edge_scroll_step(
    inner: &mut SelectionInner,
    has_more: bool,
) -> (bool, Option<Task<()>>) {
    if has_more {
        (true, None)
    } else {
        (false, inner.stop_auto_scroll_timer())
    }
}

fn tick_edge_scroll(state: &TranscriptSelection, epoch: u64, window: &mut Window) -> bool {
    let (cont, done) = {
        let mut inner = state.0.borrow_mut();
        if !inner.dragging || inner.auto_scroll_gen != epoch {
            (false, None)
        } else if let Some(pos) = inner.last_drag_pos
            && step_edge_scroll(&mut inner, pos)
        {
            window.refresh();
            let has_more = next_edge_scroll_top(&inner, pos).is_some();
            finish_edge_scroll_step(&mut inner, has_more)
        } else {
            (false, inner.stop_auto_scroll_timer())
        }
    };
    drop(done);
    cont
}

/// Starts, keeps running, or stops drag-edge auto-scroll for `ptr`. Returns `true` if scrolled now.
pub(crate) fn drive_edge_scroll(
    state: &TranscriptSelection,
    ptr: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let (stepped, spawn_epoch, dropped): (bool, Option<u64>, Option<Task<()>>) = {
        let mut inner = state.0.borrow_mut();
        if next_edge_scroll_top(&inner, ptr).is_none() {
            (false, None, inner.stop_auto_scroll_timer())
        } else if inner.auto_scroll_task.is_some() {
            (false, None, None)
        } else if step_edge_scroll(&mut inner, ptr) && next_edge_scroll_top(&inner, ptr).is_some() {
            inner.auto_scroll_gen = inner.auto_scroll_gen.wrapping_add(1);
            (true, Some(inner.auto_scroll_gen), None)
        } else {
            (
                inner.auto_scroll_dirty,
                None,
                inner.stop_auto_scroll_timer(),
            )
        }
    };
    drop(dropped);
    let Some(epoch) = spawn_epoch else {
        return stepped;
    };
    let (st, tick) = (
        state.clone(),
        Duration::from_millis(EDGE_SCROLL_INTERVAL_MS),
    );
    let task = window.spawn(cx, async move |cx| {
        loop {
            cx.background_executor().timer(tick).await;
            if !cx
                .update(|w, _| tick_edge_scroll(&st, epoch, w))
                .unwrap_or(false)
            {
                break;
            }
        }
    });
    let stale = {
        let mut i = state.0.borrow_mut();
        if i.dragging && i.auto_scroll_gen == epoch {
            i.auto_scroll_task.replace(task)
        } else {
            Some(task)
        }
    };
    drop(stale);
    stepped
}

pub(crate) fn arm_reply_highlight(
    state: &TranscriptSelection,
    msg_id: Arc<str>,
    started_at: Option<Instant>,
) -> bool {
    if msg_id.is_empty() {
        return false;
    }
    let prev = {
        let mut inner = state.0.borrow_mut();
        inner.reply_highlight_gen = inner.reply_highlight_gen.wrapping_add(1);
        let epoch = inner.reply_highlight_gen;
        inner.reply_highlight = Some(ReplyHighlightPulse {
            msg_id,
            started_at,
            epoch,
        });
        inner.reply_highlight_task.take()
    };
    drop(prev);
    true
}

pub(crate) fn reply_highlight_intensity(inner: &SelectionInner, now: Instant) -> f32 {
    inner.reply_highlight.as_ref().map_or(0.0, |p| {
        p.started_at.map_or(1.0, |s| {
            reply_highlight_intensity_for(now.saturating_duration_since(s))
        })
    })
}

/// Returns normalized `JumpToReply` pulse opacity in `0.0..=1.0` for `elapsed`.
pub(crate) fn reply_highlight_intensity_for(elapsed: Duration) -> f32 {
    let total = Duration::from_millis(REPLY_HIGHLIGHT_MS);
    if elapsed >= total {
        return 0.0;
    }
    let hold = Duration::from_millis(REPLY_HIGHLIGHT_HOLD_MS);
    if elapsed <= hold {
        return 1.0;
    }
    let fade_ms = REPLY_HIGHLIGHT_MS
        .saturating_sub(REPLY_HIGHLIGHT_HOLD_MS)
        .max(1) as f32;
    (1.0 - ((elapsed - hold).as_secs_f32() * 1000.0 / fade_ms)).clamp(0.0, 1.0)
}

fn pulse_bounds_for_message(inner: &SelectionInner, msg_id: &str) -> Option<Bounds<Pixels>> {
    let has_reply = inner
        .blocks
        .iter()
        .any(|b| b.msg_id.as_ref() == msg_id && b.is_reply_content);
    let mut union: Option<(f32, f32, f32, f32)> = None;
    for b in &inner.blocks {
        if b.msg_id.as_ref() != msg_id || (has_reply && !b.is_reply_content) {
            continue;
        }
        let Some(vis) = inner
            .viewport
            .map_or(Some(b.bounds), |vp| intersect_bounds(b.bounds, vp))
        else {
            continue;
        };
        let (l, t) = (design(vis.origin.x), design(vis.origin.y));
        let (r, bt) = (l + design(vis.size.width), t + design(vis.size.height));
        union = Some(union.map_or((l, t, r, bt), |(a, b, c, d)| {
            (a.min(l), b.min(t), c.max(r), d.max(bt))
        }));
    }
    let (l, t, r, bt) = union?;
    let (px_pad, py_pad) = (REPLY_HIGHLIGHT_PAD_X_PX, REPLY_HIGHLIGHT_PAD_Y_PX);
    let padded = Bounds::new(
        point(px(l - px_pad), px(t - py_pad)),
        size(px((r - l) + px_pad * 2.0), px((bt - t) + py_pad * 2.0)),
    );
    inner
        .viewport
        .and_then(|vp| intersect_bounds(padded, vp))
        .or(Some(padded))
}

fn tick_reply_highlight(
    state: &TranscriptSelection,
    epoch: u64,
    started: Instant,
    window: &mut Window,
    cx: &App,
) -> bool {
    let total = Duration::from_millis(REPLY_HIGHLIGHT_MS);
    let (cont, done) = {
        let mut inner = state.0.borrow_mut();
        let active = inner
            .reply_highlight
            .as_ref()
            .is_some_and(|p| p.epoch == epoch);
        if !active {
            (false, None)
        } else if cx
            .background_executor()
            .now()
            .saturating_duration_since(started)
            >= total
        {
            inner.reply_highlight = None;
            window.refresh();
            (false, inner.reply_highlight_task.take())
        } else {
            window.refresh();
            (true, None)
        }
    };
    drop(done);
    cont
}

fn store_reply_task(state: &TranscriptSelection, epoch: u64, task: Task<()>) {
    let stale = {
        let mut inner = state.0.borrow_mut();
        if inner
            .reply_highlight
            .as_ref()
            .is_some_and(|p| p.epoch == epoch)
        {
            inner.reply_highlight_task.replace(task)
        } else {
            Some(task)
        }
    };
    drop(stale);
}

/// Paints the active one-shot `JumpToReply` highlight pulse and schedules a bounded fade timer.
pub(crate) fn paint_reply_highlight(
    state: &TranscriptSelection,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    let now = cx.background_executor().now();
    let total = Duration::from_millis(REPLY_HIGHLIGHT_MS);
    let reduce = cx.reduce_motion();
    let (paint_info, spawn_info, dropped) = {
        let mut inner = state.0.borrow_mut();
        let Some(ref mut pulse) = inner.reply_highlight else {
            return;
        };
        let started = *pulse.started_at.get_or_insert(now);
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= total {
            inner.reply_highlight = None;
            (None, None, inner.reply_highlight_task.take())
        } else {
            let alpha = if reduce {
                1.0
            } else {
                reply_highlight_intensity_for(elapsed)
            };
            let (epoch, msg_id) = (pulse.epoch, Arc::clone(&pulse.msg_id));
            let rect = (alpha > 0.0)
                .then(|| pulse_bounds_for_message(&inner, &msg_id))
                .flatten();
            let arm = inner
                .reply_highlight_task
                .is_none()
                .then_some((epoch, started));
            (rect.map(|r| (r, alpha)), arm, None)
        }
    };
    drop(dropped);
    if let Some((rect, alpha)) = paint_info {
        let mut bg = theme.token_color("ui-selection-background", colors::UI_SELECTION_BACKGROUND);
        bg.a *= alpha;
        window.paint_quad(
            fill(rect, bg).corner_radii(Corners::all(px(radius::PORTAL_RADIUS_CONTROL))),
        );
    }
    let Some((epoch, started)) = spawn_info else {
        return;
    };
    let st = state.clone();
    let frame = Duration::from_millis(REPLY_HIGHLIGHT_FRAME_MS);
    let task = window.spawn(cx, async move |cx| {
        loop {
            let elapsed = cx
                .background_executor()
                .now()
                .saturating_duration_since(started);
            let Some(rem) = total.checked_sub(elapsed).filter(|d| !d.is_zero()) else {
                break;
            };
            cx.background_executor()
                .timer(if reduce { rem } else { rem.min(frame) })
                .await;
            if !cx
                .update(|w, cx| tick_reply_highlight(&st, epoch, started, w, cx))
                .unwrap_or(false)
            {
                break;
            }
        }
    });
    store_reply_task(state, epoch, task);
}

/// The reply a double-click at `position` puts a heart on: its prose, not its code or links.
pub(crate) fn heart_target(
    inner: &SelectionInner,
    msg_id: &str,
    position: Point<Pixels>,
) -> Option<String> {
    let at = |b: &&SelectableBlock| *b.msg_id == *msg_id && b.bounds.contains(&position);
    let block = inner.blocks.iter().find(at)?;
    let link = block.links.iter().any(|l| l.bounds.contains(&position));
    let reply = block.author == ReplyToAuthor::Assistant && block.can_reply;
    (reply && !link && block.kind != BlockKind::CodeLine).then(|| msg_id.to_owned())
}

impl TranscriptSelection {
    /// A click at `position` belongs to selected text or to a link, not to the message.
    pub fn takes_click(&self, position: Option<Point<Pixels>>) -> bool {
        let inner = self.0.borrow();
        let mut links = inner.blocks.iter().flat_map(|b| &b.links);
        inner.has_selection() || position.is_some_and(|at| links.any(|l| l.bounds.contains(&at)))
    }
}

/// A piece of a reply's text and how far below the top of the view it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct LineAnchor {
    msg_id: Arc<str>,
    seq: u32,
    kind: BlockKind,
    text: Arc<str>,
    y: f32,
}

impl LineAnchor {
    /// A later paragraph of the reply, not a fixed code line or a table cell.
    pub fn is_prose_continuation(&self) -> bool {
        self.seq > 0 && self.kind == BlockKind::Flow
    }
}

impl TranscriptSelection {
    /// The first reply text reaching into `view`. Prompts are left out: they stick to the top.
    pub fn first_line(&self, view: Bounds<Pixels>) -> Option<LineAnchor> {
        let inner = self.0.borrow();
        let seen = |b: &&SelectableBlock| {
            b.author != ReplyToAuthor::User
                && b.bounds.bottom() > view.top()
                && b.bounds.top() < view.bottom()
        };
        let top = |b: &&SelectableBlock| design(b.bounds.top());
        let shown = inner.blocks.iter().filter(seen);
        let block = shown.min_by(|a, b| top(a).total_cmp(&top(b)))?;
        Some(LineAnchor {
            msg_id: block.msg_id.clone(),
            seq: block.id.block_seq,
            kind: block.kind,
            text: block.text.clone(),
            y: design(block.bounds.top() - view.top()),
        })
    }

    /// How far `line` has moved down since it was noted, if it is still drawn.
    pub fn line_moved(&self, line: &LineAnchor, view: Bounds<Pixels>) -> Option<f32> {
        let inner = self.0.borrow();
        let block = inner.blocks.iter().find(|b| {
            // A reply still being written adds to its last piece of text.
            b.id.block_seq == line.seq && b.msg_id == line.msg_id && b.text.starts_with(&*line.text)
        })?;
        let by = design(block.bounds.top() - view.top()) - line.y;
        by.is_finite().then_some(by)
    }
}
