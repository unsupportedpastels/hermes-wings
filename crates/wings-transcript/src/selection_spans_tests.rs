//! Regression tests for aligned and truncated wrapped-line selection spans.

use std::sync::Arc;

use crate::model::ReplyToAuthor;
use gpui::{
    Bounds, FontId, GlyphId, LineLayout, Pixels, ShapedGlyph, ShapedRun, TextAlign, TextOverflow,
    WrappedLineLayout, point, px, size,
};

use super::{SpanOverflow, extract_wrapped_spans_aligned};
use crate::selection::{BlockKind, SelectableBlock, SelectionBlockId, VisualSpan};
use crate::selection_overlay::closest_index_in_span;

fn mono_layout(text: &str, glyph_w: f32) -> Arc<WrappedLineLayout> {
    let mut glyphs = Vec::new();
    let mut x = 0.0f32;
    for (idx, _) in text.char_indices() {
        glyphs.push(ShapedGlyph {
            id: GlyphId(idx as u32),
            position: point(px(x), px(0.0)),
            index: idx,
            is_emoji: false,
        });
        x += glyph_w;
    }
    Arc::new(WrappedLineLayout {
        unwrapped_layout: Arc::new(LineLayout {
            font_size: px(14.0),
            width: px(x),
            ascent: px(10.0),
            descent: px(3.0),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: glyphs.into_iter().collect(),
            }],
            len: text.len(),
        }),
        wrap_boundaries: Default::default(),
        wrap_width: None,
    })
}

fn empty_runs_layout(len: usize, width: f32) -> Arc<WrappedLineLayout> {
    Arc::new(WrappedLineLayout {
        unwrapped_layout: Arc::new(LineLayout {
            font_size: px(12.0),
            width: px(width),
            ascent: px(9.0),
            descent: px(3.0),
            runs: Vec::new(),
            len,
        }),
        wrap_boundaries: Default::default(),
        wrap_width: None,
    })
}

fn block_for(text: &str, spans: Vec<VisualSpan>) -> SelectableBlock {
    let bounds: Bounds<Pixels> = Bounds::new(point(px(0.0), px(0.0)), size(px(268.0), px(19.25)));
    SelectableBlock {
        id: SelectionBlockId {
            msg_idx: 0,
            block_seq: 0,
        },
        msg_idx: 0,
        msg_id: Arc::from("m1"),
        author: ReplyToAuthor::Assistant,
        can_reply: true,
        is_reply_content: true,
        kind: BlockKind::TableCell { row: 0, col: 0 },
        text: Arc::from(text),
        bounds,
        clip_mask: bounds,
        hitbox: None,
        spans,
        links: Vec::new(),
    }
}

#[test]
fn right_and_center_aligned_table_cells_shift_span_origin_and_select_range() {
    let layout = mono_layout("42", 8.28);
    let w = f32::from(layout.unwrapped_layout.width);
    let box_w = 268.0f32;
    for (align, expected_x) in [
        (TextAlign::Right, box_w - w),
        (TextAlign::Center, (box_w - w) * 0.5),
    ] {
        let spans = extract_wrapped_spans_aligned(
            &[Arc::clone(&layout)],
            "42",
            point(px(0.0), px(0.0)),
            px(19.25),
            align,
            Some(px(box_w)),
            None,
        );
        assert_eq!(spans.len(), 1);
        assert!((f32::from(spans[0].origin.x) - expected_x).abs() < 0.01);
        let blk = block_for("42", spans.clone());
        let start = closest_index_in_span(&blk, &spans[0], expected_x + 0.25);
        let end = closest_index_in_span(&blk, &spans[0], expected_x + w - 0.25);
        assert_eq!(start..end, 0..2);
    }
}

#[test]
fn truncated_ellipsis_maps_endpoint_to_full_source_length_including_utf8() {
    let raw = "E".repeat(100);
    let shown = format!("{}…", "E".repeat(34));
    let overflow = TextOverflow::Truncate("…".into());

    // Empty runs (synthetic layout width/len only): right edge reaches full 100 bytes.
    let synth = empty_runs_layout(shown.len(), 260.0);
    let spans = extract_wrapped_spans_aligned(
        &[synth],
        &raw,
        point(px(0.0), px(0.0)),
        px(19.25),
        TextAlign::Left,
        Some(px(268.0)),
        Some(SpanOverflow {
            overflow: &overflow,
            displayed: Some(&shown),
        }),
    );
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].text_range, 0..100);
    let blk = block_for(&raw, spans.clone());
    assert_eq!(closest_index_in_span(&blk, &spans[0], 260.1), 100);

    // Shaped glyphs: prefix maps to 0..34, ellipsis maps to 34..100 (never 37).
    let shaped = mono_layout(&shown, 7.0);
    let spans = extract_wrapped_spans_aligned(
        &[shaped],
        &raw,
        point(px(0.0), px(0.0)),
        px(19.25),
        TextAlign::Left,
        Some(px(268.0)),
        Some(SpanOverflow {
            overflow: &overflow,
            displayed: Some(&shown),
        }),
    );
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].text_range, 0..34);
    assert_eq!(spans[1].text_range, 34..100);
    let blk = block_for(&raw, spans.clone());
    let ell_left = f32::from(spans[1].origin.x);
    let ell_w = f32::from(spans[1].width);
    assert_eq!(closest_index_in_span(&blk, &spans[1], ell_left + 0.5), 34);
    assert_eq!(
        closest_index_in_span(&blk, &spans[1], ell_left + ell_w * 0.75),
        100
    );

    // Multi-byte UTF-8 prefix: "ééé" (6 bytes) truncated to "é…" (5 bytes) preserves "é" (0..2).
    let utf8_raw = "ééé";
    let utf8_shown = "é…";
    let utf8_layout = mono_layout(utf8_shown, 8.0);
    let utf8_spans = extract_wrapped_spans_aligned(
        &[utf8_layout],
        utf8_raw,
        point(px(0.0), px(0.0)),
        px(19.25),
        TextAlign::Left,
        Some(px(30.0)),
        Some(SpanOverflow {
            overflow: &overflow,
            displayed: Some(utf8_shown),
        }),
    );
    assert_eq!(utf8_spans.len(), 2);
    assert_eq!(utf8_spans[0].text_range, 0..2);
    assert_eq!(utf8_spans[1].text_range, 2..utf8_raw.len());
}

#[test]
fn equal_or_longer_utf8_ellipsis_display_still_maps_atomically() {
    let shown = format!("{}…", "W".repeat(32));
    assert_eq!(shown.len(), 35);
    let layout = mono_layout(&shown, 8.0);
    let overflow = TextOverflow::Truncate("…".into());

    for n in [34usize, 35, 36] {
        let raw = "W".repeat(n);
        let spans = extract_wrapped_spans_aligned(
            &[Arc::clone(&layout)],
            &raw,
            point(px(0.0), px(0.0)),
            px(19.25),
            TextAlign::Left,
            Some(px(268.0)),
            Some(SpanOverflow {
                overflow: &overflow,
                displayed: Some(&shown),
            }),
        );
        assert_eq!(spans.len(), 2, "raw={n}");
        assert_eq!(spans[0].text_range, 0..32, "raw={n}");
        assert_eq!(spans[1].text_range, 32..n, "raw={n}");
        let blk = block_for(&raw, spans.clone());
        assert_eq!(closest_index_in_span(&blk, &spans[1], 258.0), 32);
        assert_eq!(closest_index_in_span(&blk, &spans[1], 262.0), n);
    }

    // Without displayed text, a longer synthetic ellipsis (35 > 34) still triggers truncation.
    let raw34 = "W".repeat(34);
    let spans34 = extract_wrapped_spans_aligned(
        &[Arc::clone(&layout)],
        &raw34,
        point(px(0.0), px(0.0)),
        px(19.25),
        TextAlign::Left,
        Some(px(268.0)),
        Some(SpanOverflow {
            overflow: &overflow,
            displayed: None,
        }),
    );
    assert_eq!(spans34.len(), 2);
    assert_eq!(spans34[1].text_range, 32..34);

    // An untruncated source that literally ends with '…' stays a single normal span.
    let literal = extract_wrapped_spans_aligned(
        &[layout],
        &shown,
        point(px(0.0), px(0.0)),
        px(19.25),
        TextAlign::Left,
        Some(px(268.0)),
        Some(SpanOverflow {
            overflow: &overflow,
            displayed: Some(&shown),
        }),
    );
    assert_eq!(literal.len(), 1);
    assert_eq!(literal[0].text_range, 0..shown.len());
}
