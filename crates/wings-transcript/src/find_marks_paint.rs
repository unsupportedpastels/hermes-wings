//! Geometry resolution, inner sub-scroller reveal, and overlay painting for inline find marks.

use std::ops::Range;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Corners, DecorationRun, Edges, Element, ElementId,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, ScrollHandle, Style,
    TextAlign, Window, fill, point, size,
};
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use crate::selection::{SelectableBlock, SelectionBlockId, TranscriptSelection, VisualSpan};
use crate::selection_overlay::span_selection_rect;
use crate::text_effect::{is_byte_ordered, span_layout};
use crate::view::display_text::{bounds_intersect, has_finite_non_neg_bounds};

use super::super::search::CompiledQuery;
use super::super::{FindMatch, MAX_FIND_MATCHES};
use super::{
    ActiveFindTarget, FindMark, FindMarkColors, FindOverlaySnapshot, InlineLinkSpan,
    active_target_for, mark_colors,
};

const MARK_RADIUS_PX: f32 = 2.0;
const ACTIVE_BORDER_PX: f32 = 1.0;
const ACTIVE_PAD_X_PX: f32 = 1.0;
const SUB_SCROLL_PAD_X_PX: f32 = 24.0;
const SUB_SCROLL_PAD_Y_PX: f32 = 16.0;
const SUB_SCROLL_EPS_PX: f32 = 0.5;
const CLIP_EPS_PX: f32 = 1.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveBlockKey {
    is_extra: bool,
    id: SelectionBlockId,
    range: Range<usize>,
}

fn block_matches_target(b: &SelectableBlock, target: &ActiveFindTarget) -> bool {
    b.msg_idx == target.msg_idx
        && (target.msg_id.is_empty() || b.msg_id.is_empty() || b.msg_id.as_ref() == target.msg_id)
        && has_finite_non_neg_bounds(b.bounds)
}

fn collect_target_hits<'a>(
    blocks: &'a [SelectableBlock],
    extra: &'a [SelectableBlock],
    target: &ActiveFindTarget,
    compiled: &CompiledQuery,
    filter_reply: Option<bool>,
) -> Vec<(bool, &'a SelectableBlock, Range<usize>)> {
    let mut out = Vec::new();
    for (is_extra, slice) in [(false, blocks), (true, extra)] {
        for b in slice {
            if !block_matches_target(b, target) {
                continue;
            }
            if let Some(want) = filter_reply
                && b.is_reply_content != want
            {
                continue;
            }
            let cap = MAX_FIND_MATCHES.saturating_sub(out.len());
            if cap == 0 {
                return out;
            }
            compiled.find_ranges_in(&b.text, cap, |s, e| out.push((is_extra, b, s..e)), || {});
        }
    }
    out
}

fn find_active_block_key<'a>(
    blocks: &'a [SelectableBlock],
    extra: &'a [SelectableBlock],
    target: &ActiveFindTarget,
    compiled: &CompiledQuery,
) -> Option<(ActiveBlockKey, &'a SelectableBlock)> {
    if target.hidden_in_markdown {
        return None;
    }
    let mut hits = collect_target_hits(
        blocks,
        extra,
        target,
        compiled,
        Some(target.is_reply_content),
    );
    if hits.is_empty() {
        hits = collect_target_hits(blocks, extra, target, compiled, None);
    }
    if hits.is_empty() {
        return None;
    }
    let idx = target.occ.min(hits.len() - 1);
    let (is_extra, block, range) = hits.swap_remove(idx);
    Some((
        ActiveBlockKey {
            is_extra,
            id: block.id,
            range,
        },
        block,
    ))
}

fn block_range_rect(block: &SelectableBlock, range: &Range<usize>) -> Bounds<Pixels> {
    for span in &block.spans {
        if let Some(r) = span_selection_rect(span, range) {
            return r;
        }
    }
    let len = block.text.len().max(1) as f64;
    let frac = (range.start as f64 / len).clamp(0.0, 1.0) as f32;
    let end_frac = (range.end as f64 / len).clamp(f64::from(frac), 1.0) as f32;
    let bx = design(block.bounds.origin.x);
    let by = design(block.bounds.origin.y);
    let bw = design(block.bounds.size.width).max(0.0);
    let bh = design(block.bounds.size.height).max(1.0);
    let w = (bw * (end_frac - frac)).max(4.0).min(bw.max(4.0));
    Bounds::new(point(px(bx + bw * frac), px(by)), size(px(w), px(bh)))
}

/// Resolves the window-space bounds and clip mask of the active match, if its row is mounted.
pub fn resolve_active_rect(
    selection: &TranscriptSelection,
    query: &str,
    target: &ActiveFindTarget,
) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
    if query.is_empty() {
        return None;
    }
    let compiled = CompiledQuery::new(query);
    let inner = selection.0.borrow();
    let (key, block) = find_active_block_key(
        &inner.blocks,
        &inner.find_marks.extra_blocks,
        target,
        &compiled,
    )?;
    Some((block_range_rect(block, &key.range), block.clip_mask))
}

/// Resolves the intra-row vertical offset (px) for `hit` from mounted blocks, if available.
pub(crate) fn resolve_intra_offset_px(
    state: &crate::model::TranscriptState,
    hit: &FindMatch,
) -> Option<f32> {
    if state.find.query.is_empty() {
        return None;
    }
    let target = active_target_for(state, hit);
    let compiled = CompiledQuery::new(&state.find.query);
    let inner = state.selection.0.borrow();
    let first_y = inner
        .blocks
        .iter()
        .chain(inner.find_marks.extra_blocks.iter())
        .filter(|b| block_matches_target(b, &target))
        .map(|b| design(b.bounds.origin.y))
        .min_by(f32::total_cmp)?;
    let (key, block) = find_active_block_key(
        &inner.blocks,
        &inner.find_marks.extra_blocks,
        &target,
        &compiled,
    )?;
    let rect = block_range_rect(block, &key.range);
    Some((design(rect.origin.y) - first_y).max(0.0))
}

fn nearest_scroll_axis(
    cur: f32,
    max: f32,
    m_lo: f32,
    m_hi: f32,
    v_lo: f32,
    v_hi: f32,
    pad: f32,
) -> f32 {
    if max <= 0.0 {
        return cur;
    }
    let p = pad.min((v_hi - v_lo).max(0.0) * 0.25);
    let delta = if m_lo < v_lo + p {
        (v_lo + p) - m_lo
    } else if m_hi > v_hi - p {
        (v_hi - p) - m_hi
    } else {
        0.0
    };
    (cur + delta).clamp(-max, 0.0)
}

/// Scrolls any tracked inner scrollable container (code block, table, tool output/diff) so
/// `target` lands inside its viewport. Returns `true` if any inner scroll offset changed.
pub fn reveal_sub_scrollers(
    selection: &TranscriptSelection,
    query: &str,
    target: &ActiveFindTarget,
) -> bool {
    let Some((mr, clip)) = resolve_active_rect(selection, query, target) else {
        return false;
    };
    let handles: Vec<ScrollHandle> = selection
        .0
        .borrow()
        .find_marks
        .sub_scrollers
        .iter()
        .filter(|(m, _, _)| *m == target.msg_idx)
        .map(|(_, _, h)| h.clone())
        .collect();
    if handles.is_empty() {
        return false;
    }
    let (cl, ct, cr, cb) = (
        design(clip.origin.x),
        design(clip.origin.y),
        design(clip.right()),
        design(clip.bottom()),
    );
    let clip_non_empty = [cl, ct, cr, cb].into_iter().all(f32::is_finite) && cr > cl && cb > ct;
    let (ml, mt, mr_r, mb) = (
        design(mr.origin.x),
        design(mr.origin.y),
        design(mr.right()),
        design(mr.bottom()),
    );
    let mut moved = false;
    for handle in handles {
        let vb = handle.bounds();
        let (vl, vt, vw, vh) = (
            design(vb.origin.x),
            design(vb.origin.y),
            design(vb.size.width),
            design(vb.size.height),
        );
        if ![vl, vt, vw, vh].into_iter().all(f32::is_finite) || vw <= 0.0 || vh <= 0.0 {
            continue;
        }
        let max = handle.max_offset();
        let (max_x, max_y) = (design(max.x).max(0.0), design(max.y).max(0.0));
        if max_x <= 0.0 && max_y <= 0.0 {
            continue;
        }
        let (vr, vbot) = (vl + vw, vt + vh);
        let contains = if clip_non_empty {
            cl >= vl - CLIP_EPS_PX
                && cr <= vr + CLIP_EPS_PX
                && ct >= vt - CLIP_EPS_PX
                && cb <= vbot + CLIP_EPS_PX
        } else {
            // An off-viewport child inside `overflow_hidden` (such as a scrolled-off table cell)
            // gets an empty intersected content mask; match by owning row + orthogonal overlap.
            (max_x > 0.0 && mb > vt - CLIP_EPS_PX && mt < vbot + CLIP_EPS_PX)
                || (max_y > 0.0 && mr_r > vl - CLIP_EPS_PX && ml < vr + CLIP_EPS_PX)
        };
        if !contains {
            continue;
        }
        let cur = handle.offset();
        let (cur_x, cur_y) = (design(cur.x), design(cur.y));
        let next_x = nearest_scroll_axis(cur_x, max_x, ml, mr_r, vl, vr, SUB_SCROLL_PAD_X_PX);
        let next_y = nearest_scroll_axis(cur_y, max_y, mt, mb, vt, vbot, SUB_SCROLL_PAD_Y_PX);
        if (next_x - cur_x).abs() > SUB_SCROLL_EPS_PX || (next_y - cur_y).abs() > SUB_SCROLL_EPS_PX
        {
            handle.set_offset(point(px(next_x), px(next_y)));
            moved = true;
        }
    }
    moved
}

/// Builds the zero-layout overlay element painting inline find marks for `snapshot`.
///
/// Returns `None` when `snapshot` is `None` (find bar closed, empty query, or zero matches).
pub fn overlay(
    selection: TranscriptSelection,
    scroll: ScrollHandle,
    snapshot: Option<FindOverlaySnapshot>,
    theme: Theme,
) -> Option<AnyElement> {
    let Some(snapshot) = snapshot else {
        if !selection.0.borrow().find_marks.last_painted.is_empty() {
            selection.0.borrow_mut().find_marks.last_painted.clear();
        }
        return None;
    };
    Some(
        FindMarksOverlay {
            selection,
            scroll,
            snapshot,
            theme,
        }
        .into_any_element(),
    )
}

/// Paints only visible inline find marks after the cached chat pane without touching layout.
pub struct FindMarksOverlay {
    selection: TranscriptSelection,
    scroll: ScrollHandle,
    snapshot: FindOverlaySnapshot,
    theme: Theme,
}

fn intersect_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let left = design(a.origin.x).max(design(b.origin.x));
    let top = design(a.origin.y).max(design(b.origin.y));
    let right = design(a.right()).min(design(b.right()));
    let bottom = design(a.bottom()).min(design(b.bottom()));
    let (w, h) = (right - left, bottom - top);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        .then(|| Bounds::new(point(px(left), px(top)), size(px(w), px(h))))
}

fn clip_below_sticky(
    clip: Bounds<Pixels>,
    msg_idx: usize,
    sticky: Option<(usize, f32)>,
) -> Option<Bounds<Pixels>> {
    let Some((sticky_idx, sticky_bottom)) = sticky else {
        return Some(clip);
    };
    if msg_idx == sticky_idx || !sticky_bottom.is_finite() {
        return Some(clip);
    }
    let top = design(clip.origin.y).max(sticky_bottom);
    let bottom = design(clip.bottom());
    let h = bottom - top;
    (h.is_finite() && h > 0.0)
        .then(|| Bounds::new(point(clip.origin.x, px(top)), size(clip.size.width, px(h))))
}

fn paint_quad_mark(
    rect: Bounds<Pixels>,
    bg: gpui::Hsla,
    border: Option<gpui::Hsla>,
    window: &mut Window,
) {
    let mut quad = fill(rect, bg).corner_radii(Corners::all(px(MARK_RADIUS_PX)));
    if let Some(bc) = border {
        quad = quad
            .border_widths(Edges::all(px(ACTIVE_BORDER_PX)))
            .border_color(bc);
    }
    window.paint_quad(quad);
}

fn find_inline_link_span<'a>(
    msg_idx: usize,
    span: &VisualSpan,
    link_spans: &'a [InlineLinkSpan],
) -> Option<&'a VisualSpan> {
    if link_spans.is_empty() {
        return None;
    }
    let want_len = span.text_range.len();
    let sx0 = design(span.origin.x) - 1.0;
    let sy0 = design(span.origin.y) - 1.0;
    let sx1 = sx0 + design(span.width) + 2.0;
    let sy1 = sy0 + design(span.line_height) + 2.0;
    link_spans
        .iter()
        .find(|ls| {
            ls.msg_idx == msg_idx
                && ls.span.text_range.len() == want_len
                && span_layout(&ls.span).is_some_and(|(l, _, _)| is_byte_ordered(l))
                && {
                    let cx = design(ls.span.origin.x) + design(ls.span.width) * 0.5;
                    let cy = design(ls.span.origin.y) + design(ls.span.line_height) * 0.5;
                    cx >= sx0 && cx <= sx1 && cy >= sy0 && cy <= sy1
                }
        })
        .map(|ls| &ls.span)
}

fn pad_active_rect(rect: Bounds<Pixels>, active: bool) -> Bounds<Pixels> {
    if !active {
        return rect;
    }
    let pad = px(ACTIVE_PAD_X_PX);
    Bounds::new(
        point(rect.origin.x - pad, rect.origin.y),
        size(rect.size.width + pad * 2.0, rect.size.height),
    )
}

struct PaintMarkCtx<'a> {
    msg_idx: usize,
    clip: Bounds<Pixels>,
    active: bool,
    colors: &'a FindMarkColors,
    link_spans: &'a [InlineLinkSpan],
}

fn paint_span_mark(
    span: &VisualSpan,
    range: &Range<usize>,
    ctx: &PaintMarkCtx<'_>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Bounds<Pixels>, gpui::Hsla)> {
    let seg_s = range.start.max(span.text_range.start);
    let seg_e = range.end.min(span.text_range.end);
    if seg_s >= seg_e {
        return None;
    }
    let own_repaint = span_layout(span).filter(|(layout, _, _)| is_byte_ordered(layout));
    let (draw_span, draw_range, repaint) = if own_repaint.is_some() {
        (span, seg_s..seg_e, own_repaint)
    } else if let Some(ls) = find_inline_link_span(ctx.msg_idx, span, ctx.link_spans) {
        let local_s = ls.text_range.start + (seg_s - span.text_range.start);
        let local_e = ls.text_range.start + (seg_e - span.text_range.start);
        (ls, local_s..local_e, span_layout(ls))
    } else {
        (span, seg_s..seg_e, None)
    };
    let rect = span_selection_rect(draw_span, &draw_range)?;
    let quad_rect = pad_active_rect(rect, ctx.active);
    let clipped = intersect_bounds(quad_rect, ctx.clip)?;
    let border = ctx.active.then_some(ctx.colors.active_border);
    let bg = if repaint.is_some() {
        if ctx.active {
            ctx.colors.active_bg
        } else {
            ctx.colors.inactive_bg
        }
    } else if ctx.active {
        ctx.colors.atomic_active_bg
    } else {
        ctx.colors.atomic_inactive_bg
    };
    window.with_content_mask(Some(ContentMask { bounds: clipped }), |window| {
        paint_quad_mark(quad_rect, bg, border, window);
        if let Some((layout, base, _)) = repaint {
            let from = (base + draw_range.start - draw_span.text_range.start).min(layout.len);
            let to = (base + draw_range.end - draw_span.text_range.start).min(layout.len);
            if from < to {
                let x0 = layout.x_for_index(base.min(layout.len));
                let glyphs = layout.split_at(to).0.split_at(from).1;
                let origin = point(
                    draw_span.origin.x + layout.x_for_index(from) - x0,
                    draw_span.origin.y,
                );
                let run = DecorationRun {
                    len: u32::try_from(glyphs.len).unwrap_or(u32::MAX),
                    color: ctx.colors.ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let _ = glyphs.paint(
                    origin,
                    draw_span.line_height,
                    TextAlign::Left,
                    None,
                    &[run],
                    window,
                    cx,
                );
            }
        }
    });
    Some((clipped, bg))
}

impl Element for FindMarksOverlay {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            flex_shrink: 0.0,
            ..Default::default()
        };
        (window.request_layout(style, None, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let vp = self.scroll.bounds();
        if !has_finite_non_neg_bounds(vp)
            || design(vp.size.width) <= 0.0
            || design(vp.size.height) <= 0.0
            || self.snapshot.query.is_empty()
        {
            self.selection
                .0
                .borrow_mut()
                .find_marks
                .last_painted
                .clear();
            return;
        }
        let colors = mark_colors(&self.theme);
        let compiled = CompiledQuery::new(&self.snapshot.query);
        let mut painted = Vec::new();
        {
            let inner = self.selection.0.borrow();
            let sticky = inner.effects.sticky_cover();
            let active_key = self.snapshot.active.as_ref().and_then(|target| {
                find_active_block_key(
                    &inner.blocks,
                    &inner.find_marks.extra_blocks,
                    target,
                    &compiled,
                )
                .map(|(k, _)| k)
            });
            for (is_extra, slice) in [
                (false, inner.blocks.as_slice()),
                (true, inner.find_marks.extra_blocks.as_slice()),
            ] {
                for block in slice {
                    if block.spans.is_empty()
                        || self
                            .snapshot
                            .matching_messages
                            .binary_search(&block.msg_idx)
                            .is_err()
                    {
                        continue;
                    }
                    let Some(clip) = intersect_bounds(block.clip_mask, vp)
                        .and_then(|c| clip_below_sticky(c, block.msg_idx, sticky))
                    else {
                        continue;
                    };
                    if !bounds_intersect(block.bounds, clip) {
                        continue;
                    }
                    compiled.find_ranges_in(
                        &block.text,
                        MAX_FIND_MATCHES.saturating_sub(painted.len()),
                        |s, e| {
                            let is_active = active_key.as_ref().is_some_and(|k| {
                                k.is_extra == is_extra && k.id == block.id && k.range == (s..e)
                            });
                            let ctx = PaintMarkCtx {
                                msg_idx: block.msg_idx,
                                clip,
                                active: is_active,
                                colors: &colors,
                                link_spans: &inner.find_marks.link_spans,
                            };
                            for span in &block.spans {
                                if let Some((bounds, bg)) =
                                    paint_span_mark(span, &(s..e), &ctx, window, cx)
                                {
                                    painted.push(FindMark {
                                        msg_idx: block.msg_idx,
                                        bounds,
                                        active: is_active,
                                        bg,
                                        ink: colors.ink,
                                    });
                                }
                            }
                        },
                        || {},
                    );
                }
            }
        }
        self.selection.0.borrow_mut().find_marks.last_painted = painted;
    }
}
