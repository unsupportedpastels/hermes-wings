//! Wrapped-line visual span extraction with GPUI text alignment and truncation mapping.

use std::sync::Arc;
use wings_ui::scale::{design, px};

use gpui::{Pixels, Point, TextAlign, TextOverflow, WrappedLineLayout};

use crate::selection::{SpanMetric, VisualSpan};
use crate::selection_overlay::is_finite_point;
use crate::view::display_text::finite_origin;

fn finite_non_neg(v: Pixels) -> Pixels {
    let f = design(v);
    px(if f.is_finite() { f.max(0.0) } else { 0.0 })
}

fn aligned_offset_x(align: TextAlign, align_width: Option<Pixels>, line_width: Pixels) -> f32 {
    let Some(aw) = align_width.map(design).filter(|w| w.is_finite()) else {
        return 0.0;
    };
    let lw = design(line_width);
    if !lw.is_finite() {
        return 0.0;
    }
    match align {
        TextAlign::Left => 0.0,
        TextAlign::Center => (aw - lw) * 0.5,
        TextAlign::Right => aw - lw,
    }
}

/// Slices `WrappedLineLayout` paragraphs along public `wrap_boundaries` into flat [`VisualSpan`]s.
#[cfg(test)]
pub(crate) fn extract_wrapped_spans(
    layouts: &[Arc<WrappedLineLayout>],
    text: &str,
    origin: Point<Pixels>,
    line_height: Pixels,
) -> Vec<VisualSpan> {
    extract_wrapped_spans_aligned(
        layouts,
        text,
        origin,
        line_height,
        TextAlign::Left,
        None,
        None,
    )
}

/// Optional overflow mode paired with the shaped text GPUI actually laid out,
/// so truncation is detected even when a synthetic ellipsis preserves or grows
/// UTF-8 byte length.
#[derive(Clone, Copy)]
pub(crate) struct SpanOverflow<'a> {
    pub overflow: &'a TextOverflow,
    pub displayed: Option<&'a str>,
}

struct SpanClip<'a> {
    align: TextAlign,
    align_width: Option<Pixels>,
    text_overflow: Option<SpanOverflow<'a>>,
    clip_y: Option<(f32, f32)>,
}

/// Extracts wrapped visual spans for `SelectableText`, clipping out-of-viewport rows
/// when Find-in-Page is inactive so long scrollable outputs do not retain hundreds of spans.
pub(crate) fn extract_for_selectable(
    layout: &gpui::TextLayout,
    text: &str,
    bounds: gpui::Bounds<Pixels>,
    clip_mask: gpui::Bounds<Pixels>,
    style: &gpui::TextStyle,
    selection: &crate::selection::TranscriptSelection,
) -> Vec<VisualSpan> {
    if !crate::view::display_text::bounds_intersect(bounds, clip_mask) {
        return Vec::new();
    }
    let line_layouts = layout.line_layouts();
    let shaped = (style.text_overflow.is_some() && !line_layouts.is_empty()).then(|| layout.text());
    let text_overflow = style.text_overflow.as_ref().map(|overflow| SpanOverflow {
        overflow,
        displayed: shaped.as_deref(),
    });
    let clip_y = (!crate::find::marks::has_find_frame(selection)).then(|| {
        let top = design(clip_mask.origin.y);
        (top, top + design(clip_mask.size.height))
    });
    extract_wrapped_spans_clipped(
        &line_layouts,
        text,
        bounds.origin,
        layout.line_height(),
        SpanClip {
            align: style.text_align,
            align_width: Some(bounds.size.width),
            text_overflow,
            clip_y,
        },
    )
}

/// Like [`extract_wrapped_spans`], applying GPUI per-line horizontal alignment (`Center`/`Right`)
/// and mapping truncated final-line endpoints back to the full omitted source text length.
pub(crate) fn extract_wrapped_spans_aligned(
    layouts: &[Arc<WrappedLineLayout>],
    text: &str,
    origin: Point<Pixels>,
    line_height: Pixels,
    align: TextAlign,
    align_width: Option<Pixels>,
    text_overflow: Option<SpanOverflow<'_>>,
) -> Vec<VisualSpan> {
    extract_wrapped_spans_clipped(
        layouts,
        text,
        origin,
        line_height,
        SpanClip {
            align,
            align_width,
            text_overflow,
            clip_y: None,
        },
    )
}

fn extract_wrapped_spans_clipped(
    layouts: &[Arc<WrappedLineLayout>],
    text: &str,
    origin: Point<Pixels>,
    line_height: Pixels,
    opts: SpanClip<'_>,
) -> Vec<VisualSpan> {
    let SpanClip {
        align,
        align_width,
        text_overflow,
        clip_y,
    } = opts;
    let lh = design(line_height);
    if !is_finite_point(origin) || !lh.is_finite() || lh <= 0.0 {
        return Vec::new();
    }
    let init_cap = match clip_y {
        Some((t, b)) => ((((b - t).max(0.0) / lh).ceil() as usize) + 2).min(layouts.len().max(1)),
        None => layouts.len(),
    };
    let (mut spans, mut text_offset, mut row_idx) = (Vec::with_capacity(init_cap), 0usize, 0usize);
    let origin_y = design(origin.y);
    for (para_idx, wrapped) in layouts.iter().enumerate() {
        let clamped_off = text.floor_char_boundary(text_offset.min(text.len()));
        let para_end = text
            .floor_char_boundary(
                text_offset
                    .saturating_add(wrapped.unwrapped_layout.len)
                    .min(text.len()),
            )
            .max(clamped_off);
        let para_slice = &text[clamped_off..para_end];
        let (mut local_start, mut start_x) = (0usize, px(0.0));
        let mut push_row = |l_start: usize, l_end: usize, sx: Pixels, ex: Pixels, row: usize| {
            let dy = lh * row as f32;
            if let Some((c_top, c_bot)) = clip_y
                && (origin_y + dy + lh < c_top || origin_y + dy > c_bot)
            {
                return;
            }
            let width = finite_non_neg(ex - sx);
            let dx = aligned_offset_x(align, align_width, width);
            if let Some(row_origin) = finite_origin(origin, dx, dy) {
                spans.push(VisualSpan {
                    origin: row_origin,
                    line_height,
                    width,
                    text_range: (clamped_off + l_start)..(clamped_off + l_end),
                    metric: SpanMetric::Wrapped {
                        layout: Arc::clone(wrapped),
                        local_range: l_start..l_end,
                        start_x: sx,
                    },
                });
            }
        };
        for boundary in &wrapped.wrap_boundaries {
            let Some(glyph) = wrapped
                .unwrapped_layout
                .runs
                .get(boundary.run_ix)
                .and_then(|run| run.glyphs.get(boundary.glyph_ix))
            else {
                continue;
            };
            let local_end = para_slice.floor_char_boundary(glyph.index).max(local_start);
            let gx = design(glyph.position.x);
            let end_x = if gx.is_finite() { px(gx) } else { start_x };
            push_row(local_start, local_end, start_x, end_x, row_idx);
            (local_start, start_x, row_idx) = (local_end, end_x, row_idx + 1);
        }
        let is_last = para_idx + 1 == layouts.len();
        let line_end_x = wrapped.unwrapped_layout.width;
        let shaped_end = text_offset.saturating_add(wrapped.unwrapped_layout.len);
        if is_last
            && let Some(info) = text_overflow
            && info
                .displayed
                .map_or(para_end < text.len() || shaped_end > text.len(), |s| {
                    s != text
                })
        {
            let dy = lh * row_idx as f32;
            let visible = clip_y
                .is_none_or(|(c_top, c_bot)| origin_y + dy + lh >= c_top && origin_y + dy <= c_bot);
            if visible {
                push_truncated_tail(
                    &mut spans,
                    TruncTail {
                        wrapped,
                        text,
                        clamped_off,
                        local_start,
                        para_slice_len: para_slice.len(),
                        start_x,
                        line_end_x,
                        origin,
                        dy,
                        line_height,
                        align,
                        align_width,
                        overflow: info.overflow,
                    },
                );
            }
        } else {
            push_row(
                local_start,
                para_slice.len().max(local_start),
                start_x,
                line_end_x,
                row_idx,
            );
        }
        row_idx += 1;
        text_offset = para_end.saturating_add(1);
    }
    spans
}

struct TruncTail<'a> {
    wrapped: &'a Arc<WrappedLineLayout>,
    text: &'a str,
    clamped_off: usize,
    local_start: usize,
    para_slice_len: usize,
    start_x: Pixels,
    line_end_x: Pixels,
    origin: Point<Pixels>,
    dy: f32,
    line_height: Pixels,
    align: TextAlign,
    align_width: Option<Pixels>,
    overflow: &'a TextOverflow,
}

fn push_truncated_tail(spans: &mut Vec<VisualSpan>, t: TruncTail<'_>) {
    let total_w = finite_non_neg(t.line_end_x - t.start_x);
    let dx = aligned_offset_x(t.align, t.align_width, total_w);
    let Some(row_origin) = finite_origin(t.origin, dx, t.dy) else {
        return;
    };
    let raw_start = t.clamped_off + t.local_start;
    let raw_end = t.text.len().max(raw_start);
    if let TextOverflow::Truncate(affix) = t.overflow
        && !affix.is_empty()
    {
        let raw_prefix = t.wrapped.unwrapped_layout.len.saturating_sub(affix.len());
        let tail = &t.text[t.clamped_off..];
        let prefix_end = tail
            .floor_char_boundary(raw_prefix.min(tail.len()))
            .max(t.local_start);
        if prefix_end > t.local_start {
            let prefix_x = t.wrapped.unwrapped_layout.x_for_index(prefix_end);
            let prefix_w = finite_non_neg(prefix_x - t.start_x);
            let ell_w = finite_non_neg(t.line_end_x - prefix_x);
            if design(ell_w) > 0.0
                && let Some(ell_origin) = finite_origin(row_origin, design(prefix_w), 0.0)
            {
                spans.push(VisualSpan {
                    origin: row_origin,
                    line_height: t.line_height,
                    width: prefix_w,
                    text_range: raw_start..(t.clamped_off + prefix_end),
                    metric: SpanMetric::Wrapped {
                        layout: Arc::clone(t.wrapped),
                        local_range: t.local_start..prefix_end,
                        start_x: t.start_x,
                    },
                });
                spans.push(VisualSpan {
                    origin: ell_origin,
                    line_height: t.line_height,
                    width: ell_w,
                    text_range: (t.clamped_off + prefix_end)..raw_end,
                    metric: SpanMetric::Atomic,
                });
                return;
            }
        }
        let metric = if prefix_end == t.local_start {
            SpanMetric::Atomic
        } else {
            SpanMetric::Wrapped {
                layout: Arc::clone(t.wrapped),
                local_range: t.local_start..t.para_slice_len.max(t.local_start),
                start_x: t.start_x,
            }
        };
        spans.push(VisualSpan {
            origin: row_origin,
            line_height: t.line_height,
            width: total_w,
            text_range: raw_start..raw_end,
            metric,
        });
        return;
    }
    spans.push(VisualSpan {
        origin: row_origin,
        line_height: t.line_height,
        width: total_w,
        text_range: raw_start..raw_end,
        metric: SpanMetric::Atomic,
    });
}

#[cfg(test)]
#[path = "selection_spans_tests.rs"]
mod tests;
