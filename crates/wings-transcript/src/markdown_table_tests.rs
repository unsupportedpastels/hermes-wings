//! Unit tests for [`super`] intrinsic markdown table sizing, scrolling, headers, and alignment.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AlignItems, Bounds, IntoElement, JustifyContent, Overflow, Styled, TextAlign, TextOverflow,
    WhiteSpace, point, px, size,
};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;

use super::*;
use crate::markdown::{Block, Inline, parse_markdown, parse_markdown_for_message};
use crate::markdown_render::{block_vertical_margins, collapsed_gap, render_blocks};
use crate::model::{ActionHandler, ReplyToAuthor, TranscriptState};
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBlockId, SelectionPoint, TranscriptSelection,
    take_binding, with_message_scope, with_transcript_selection,
};

#[cfg(test)]
fn txt(s: &str) -> Vec<Inline> {
    vec![Inline::Text(s.into())]
}

#[cfg(test)]
fn run(s: &str) -> crate::markdown_render::inline_flow::InlineTextRun {
    crate::markdown_render::inline_flow::InlineTextRun {
        text: s.into(),
        spans: Vec::new(),
    }
}

#[cfg(test)]
fn resolve_table_widths(tracks: &TableTracks, available_w: f32) -> Vec<f32> {
    let cols = tracks.cols();
    let avail = if available_w.is_finite() {
        available_w.max(0.0)
    } else {
        0.0
    };
    let target = tracks.min_table_width().max(avail);
    let mut out = Vec::with_capacity(cols);
    let (mut sum_min, mut sum_grow) = (0.0f32, 0.0f32);
    for c in 0..cols {
        let t = tracks.get(c);
        sum_min += t.min_w;
        sum_grow += t.grow;
        out.push(t.min_w);
    }
    let free = (target - sum_min).max(0.0);
    if free > 0.0 && sum_grow > 0.0 {
        for (c, slot) in out.iter_mut().enumerate() {
            *slot += free * (tracks.get(c).grow / sum_grow);
        }
    }
    out
}

#[cfg(test)]
fn estimate_wrapped_lines(inlines: &[Inline], col_w: f32) -> usize {
    let inner = (col_w - 2.0 * TABLE_CELL_PAD_X_PX).max(1.0);
    let (_, max_w) = measure_cell_inlines(inlines, false);
    if max_w <= 0.0 {
        1
    } else {
        (max_w / inner).ceil() as usize
    }
}

#[cfg(test)]
fn review_fixture() -> (Vec<Vec<Inline>>, Vec<Vec<Vec<Inline>>>) {
    let md = "\
| # | Opus finding | Origin | Adjudication |
| --- | --- | --- | --- |
| 1 | `parse_config` accepts an empty mapping and skips schema validation when defaults are omitted from `tests/scripts/test_boundary_lint.py`. | Commit 58 | **Accept & fix** — return the default struct only when the key is absent, and validate nested mapping entries eagerly before persisting. |
| 2 | Fallback helper returns `true` for scalar entries instead of reporting an error via `get_type_hints` when a non-mapping value arrives in the payload. | Commits 58/59 | **Accept & fix** — split to return a typed validation diagnostic for non-mappings and add a regression case covering scalar values. *(If you would rather have `true` and other non-mappings also return `default`, say so before push.)* |
| 3 | Unbounded loop over sparse header cells pads missing trailing entries quadratically when a row contains only a single pipe separator. | `1ffed29f8d2d5` | **Already fixed** — trailing cells collapse into one weighted filler matching the missing columns. |
| 4 | Long nested code paths inside table rows force equal-width columns to wrap onto excessive lines and push the bottom row out of the viewport. | Commit 58 | **Accept & fix** — measure intrinsic column min/max bounds and allocate free space proportionally to excess width while preserving word floors. |";
    let blocks = parse_markdown(md);
    match blocks.into_iter().next() {
        Some(Block::Table { headers, rows }) => (headers, rows),
        other => panic!("expected Table block, got {other:?}"),
    }
}

#[test]
fn review_fixture_allocates_content_aware_widths_and_preserves_commit_word() {
    let (headers, rows) = review_fixture();
    let tracks = compute_table_tracks(&headers, &rows);
    let viewport_w = 917.5f32;
    let widths = resolve_table_widths(&tracks, viewport_w);
    assert_eq!(widths.len(), 4);
    let total: f32 = widths.iter().sum();
    assert!((total - viewport_w).abs() < 0.01, "total={total}");

    let shares: Vec<f32> = widths.iter().map(|w| w / total).collect();
    assert!(shares[0] < 0.08, "# share={:.3}", shares[0]);
    assert!(shares[1] > 0.30, "Opus finding share={:.3}", shares[1]);
    assert!(shares[2] < 0.20, "Origin share={:.3}", shares[2]);
    assert!(shares[3] > 0.35, "Adjudication share={:.3}", shares[3]);
    assert!(
        (widths[0] - widths[3]).abs() >= 1.0,
        "must not split equally: {widths:?}"
    );

    let (commit_min, _) = measure_cell_inlines(&txt("Commit"), false);
    assert!(
        widths[2] - 2.0 * TABLE_CELL_PAD_X_PX >= commit_min,
        "Origin inner width {} broke below Commit min {commit_min}",
        widths[2] - 2.0 * TABLE_CELL_PAD_X_PX
    );
    assert!(
        tracks.get(2).min_w - 2.0 * TABLE_CELL_PAD_X_PX >= commit_min,
        "Origin track min_w {} broke below Commit min {commit_min}",
        tracks.get(2).min_w - 2.0 * TABLE_CELL_PAD_X_PX
    );

    // Even a single-row Origin column containing only `"Commit 58"` preserves `"Commit"`.
    let compact_origin_tracks = compute_table_tracks(
        &[txt("#"), txt("Finding"), txt("Origin"), txt("Adjudication")],
        &[vec![
            txt("1"),
            txt(&"word ".repeat(35)),
            txt("Commit 58"),
            txt(&"detail ".repeat(45)),
        ]],
    );
    let compact_w = resolve_table_widths(&compact_origin_tracks, 420.0);
    assert!(compact_w[2] - 2.0 * TABLE_CELL_PAD_X_PX >= commit_min);

    // Total wrapped body lines drop substantially versus equal 25% columns.
    let equal_w = viewport_w / 4.0;
    let auto_lines: usize = rows
        .iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(c, cell)| estimate_wrapped_lines(cell, widths[c]))
                .max()
                .unwrap_or(1)
        })
        .sum();
    let equal_lines: usize = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| estimate_wrapped_lines(cell, equal_w))
                .max()
                .unwrap_or(1)
        })
        .sum();
    assert!(
        auto_lines * 100 < equal_lines * 75,
        "expected >=25% fewer lines: auto={auto_lines}, equal={equal_lines}"
    );
}

#[test]
fn alignment_parsing_and_sibling_metadata_cover_gfm_variants() {
    use TableAlign as A;

    assert_eq!(
        parse_table_alignments("| --- | :--- | :---: | ---: |"),
        Some(vec![A::None, A::Left, A::Center, A::Right])
    );
    assert_eq!(
        parse_table_alignments(":-|-:|:-:|-"),
        Some(vec![A::Left, A::Right, A::Center, A::None])
    );
    assert_eq!(parse_table_alignments("not a delimiter"), None);
    assert_eq!(parse_table_alignments("| : | :: |"), None);
    assert_eq!(parse_table_alignments("| --- | abc |"), None);
    assert!(is_table_delimiter("| :--- | ---: |"));
    assert!(!is_table_delimiter("| :--- | --x-- |"));

    let md = "| A | B | C | D |\n| :--- | :---: | ---: | --- |\n| 1 | 2 | 3 | 4 |";
    let blocks = parse_markdown(md);
    let [Block::Table { headers, rows }] = blocks.as_slice() else {
        panic!("expected single table");
    };
    assert_eq!(
        table_alignments_for(headers, rows),
        vec![A::Left, A::Center, A::Right, A::None]
    );

    // Two identical-content tables with distinct alignments stay distinct.
    let pair = parse_markdown("| X |\n| :--- |\n| 1 |\n\n| X |\n| ---: |\n| 1 |");
    let (
        Some(Block::Table {
            headers: h1,
            rows: r1,
        }),
        Some(Block::Table {
            headers: h2,
            rows: r2,
        }),
    ) = (pair.first(), pair.get(1))
    else {
        panic!("expected two tables");
    };
    assert_eq!(table_alignments_for(h1, r1), vec![A::Left]);
    assert_eq!(table_alignments_for(h2, r2), vec![A::Right]);

    // Streaming parses never evict settled alignments, and cached settled parses recover after eviction.
    let settled_md = "| L | R |\n| :--- | ---: |\n| s | 9 |";
    let settled = parse_markdown_for_message(settled_md, false);
    for i in 0..300 {
        let _ = parse_markdown_for_message(&format!("| K |\n| ---: |\n| {i} |"), true);
    }
    let [
        Block::Table {
            headers: sh,
            rows: sr,
        },
    ] = settled.as_ref()
    else {
        panic!("expected settled table");
    };
    assert_eq!(table_alignments_for(sh, sr), vec![A::Left, A::Right]);

    crate::markdown_render::markdown_table_align::evict_settled_for_test(sh);
    let reloaded = parse_markdown_for_message(settled_md, false);
    assert!(Arc::ptr_eq(&settled, &reloaded));
    assert_eq!(table_alignments_for(sh, sr), vec![A::Left, A::Right]);
}

#[test]
fn header_body_scroll_and_alignment_styles_match_spec() {
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let headers = vec![txt("Left"), txt("Center"), txt("Right"), txt("Default")];
    let rows = vec![vec![txt("a"), txt("b"), txt("c"), txt("d")]];
    let aligns = [
        TableAlign::Left,
        TableAlign::Center,
        TableAlign::Right,
        TableAlign::None,
    ];
    let tracks = compute_table_tracks(&headers, &rows);

    for theme in [Theme::dark(), Theme::light()] {
        let ctx = TableRenderCtx {
            state: &state,
            theme: &theme,
            handler: &handler,
            bounds_sink: None,
        };

        // Header row: vertically centered, 32px inner (34dp total with borders), 16px caption line-height.
        let mut hdr = build_header_row("tbl", &headers, &tracks, &aligns, ctx);
        assert_eq!(hdr.style().align_items, Some(AlignItems::Center));
        assert_eq!(
            hdr.style().size.height,
            Some(px(TABLE_HEADER_ROW_HEIGHT_PX).into())
        );
        assert_eq!(TABLE_HEADER_TOTAL_HEIGHT_PX, 34.0);
        assert_eq!(
            hdr.style().text.line_height,
            Some(px(TABLE_HEADER_LINE_HEIGHT_PX).into())
        );
        assert_eq!(
            hdr.style().text.font_size,
            Some(px(font_size::PORTAL_TYPE_META_SIZE).into())
        );
        assert_eq!(hdr.style().text.font_weight, Some(Theme::weight_medium()));
        let expected_bg = theme
            .token_color("color-muted", colors::COLOR_MUTED)
            .opacity(TABLE_HEADER_MUTED_OPACITY);
        assert_eq!(hdr.style().background, Some(expected_bg.into()));
        let _ = hdr.into_any_element();

        // Header label: single-line nowrap + ellipsis truncation + hidden overflow.
        let mut label = build_header_label(
            &txt("Very long column heading"),
            "th0",
            TableAlign::Left,
            ctx,
        );
        assert_eq!(label.style().text.white_space, Some(WhiteSpace::Nowrap));
        assert!(matches!(
            label.style().text.text_overflow,
            Some(TextOverflow::Truncate(_))
        ));
        assert_eq!(label.style().overflow.x, Some(Overflow::Hidden));
        let _ = label.into_any_element();

        // Alignment maps to both text_align and justify_content on header & body cells.
        for (align, exp_text, exp_justify) in [
            (TableAlign::None, TextAlign::Left, JustifyContent::Start),
            (TableAlign::Left, TextAlign::Left, JustifyContent::Start),
            (
                TableAlign::Center,
                TextAlign::Center,
                JustifyContent::Center,
            ),
            (TableAlign::Right, TextAlign::Right, JustifyContent::End),
        ] {
            let track = tracks.get(0);
            for is_header in [true, false] {
                let mut cell = render_table_cell("c", &txt("v"), track, align, is_header, ctx);
                let s = cell.style();
                assert_eq!(s.text.text_align, Some(exp_text));
                assert_eq!(s.justify_content, Some(exp_justify));
                assert_eq!(s.padding.left, Some(px(10.0).into()));
                assert_eq!(s.padding.top, Some(px(6.0).into()));
                assert_eq!(s.border_widths.left, None);
                assert_eq!(s.flex_shrink, Some(0.0));
                assert_eq!(s.flex_basis, Some(px(track.min_w).into()));
                assert_eq!(s.min_size.width, Some(px(track.min_w).into()));
                assert_eq!(
                    s.align_items,
                    Some(if is_header {
                        AlignItems::Center
                    } else {
                        AlignItems::FlexStart
                    })
                );
                let _ = cell.into_any_element();
            }
        }

        // The first body row carries the header's hairline; the others have none.
        let mut next_row = build_body_row("tbl", 1, &rows[0], &tracks, &aligns, ctx);
        assert_eq!(next_row.style().border_widths.top, None);
        let mut body_row = build_body_row("tbl", 0, &rows[0], &tracks, &aligns, ctx);
        assert_eq!(body_row.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(body_row.style().border_color, Some(theme.border_hairline()));
        assert_eq!(
            body_row.style().text.font_size,
            Some(px(font_size::PORTAL_TYPE_BODY_SIZE).into())
        );
        assert_eq!(
            body_row.style().text.line_height,
            Some(px(TABLE_BODY_LINE_HEIGHT_PX).into())
        );
        let _ = body_row.into_any_element();

        // Inner table enforces 288px min-width and scroll container uses overflow_x_scroll + axis lock.
        let tiny_headers = vec![txt("A"), txt("B")];
        let mut inner = build_table_inner("tiny", &tiny_headers, &[], &[], ctx);
        assert_eq!(inner.style().min_size.width, Some(px(288.0).into()));
        assert_eq!(inner.style().flex_shrink, Some(0.0));
        assert_eq!(inner.style().flex_grow, Some(1.0));
        let mut scroller = build_table_scroll_wrapper("tiny", inner);
        assert_eq!(scroller.style().overflow.x, Some(Overflow::Scroll));
        assert_eq!(scroller.style().restrict_scroll_to_axis, Some(true));
        let _ = scroller.into_any_element();

        // Outer frame keeps 6px radius, 1px hairline border, and overflow_hidden (border stays fixed).
        let mut outer = render_table("tbl", &tiny_headers, &[], ctx);
        assert_eq!(
            outer.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_SURFACE).into())
        );
        assert_eq!(outer.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(outer.style().overflow.x, Some(Overflow::Hidden));
        let _ = outer.into_any_element();
    }

    // Table vertical margin matches Desktop `my-2` (8px top & bottom).
    let p = Block::Paragraph(txt("intro"));
    let tbl = Block::Table { headers, rows };
    assert_eq!(block_vertical_margins(&tbl), (8.0, 8.0));
    assert_eq!(collapsed_gap(&p, &tbl), 8.0);
    assert_eq!(collapsed_gap(&tbl, &p), 12.0);
}

#[test]
fn wide_ragged_and_huge_tables_preserve_bounds_without_quadratic_work() {
    // 12-column table sets scrollable min-width strictly above a 600px viewport.
    let wide_headers: Vec<Vec<Inline>> = (1..=12).map(|i| txt(&format!("Column {i}"))).collect();
    let wide_rows = vec![(1..=12).map(|i| txt(&format!("value-{i}"))).collect()];
    let wide_tracks = compute_table_tracks(&wide_headers, &wide_rows);
    assert!(matches!(wide_tracks, TableTracks::Intrinsic(_)));
    assert!(
        wide_tracks.min_table_width() > 600.0,
        "12-col min_w={} should exceed 600px viewport",
        wide_tracks.min_table_width()
    );
    let resolved_wide = resolve_table_widths(&wide_tracks, 600.0);
    let resolved_sum: f32 = resolved_wide.iter().sum();
    assert!((resolved_sum - wide_tracks.min_table_width()).abs() < 0.01);
    for (c, &w) in resolved_wide.iter().enumerate() {
        assert!(w >= wide_tracks.get(c).min_w);
    }

    // Ragged trailing filler matches the exact sum of missing columns' min_w and grow.
    let ragged_headers = vec![txt("#"), txt("Description"), txt("Owner"), txt("Status")];
    let ragged_rows = vec![
        vec![txt("1"), txt(&"notes ".repeat(20)), txt("Ada"), txt("Open")],
        vec![txt("2")],
        vec![],
        vec![txt("3"), txt("x"), txt("y"), txt("z"), txt("extra")],
    ];
    let rtracks = compute_table_tracks(&ragged_headers, &ragged_rows);
    let (f_min, f_grow) = rtracks.trailing_filler(1);
    let exp_min: f32 = (1..4).map(|c| rtracks.get(c).min_w).sum();
    let exp_grow: f32 = (1..4).map(|c| rtracks.get(c).grow).sum();
    assert!((f_min - exp_min).abs() < 0.001);
    assert!((f_grow - exp_grow).abs() < 0.001);
    assert_eq!(rtracks.trailing_filler(4), (0.0, 0.0));
    assert_eq!(rtracks.trailing_filler(99), (0.0, 0.0));

    let mut filler = build_ragged_filler(f_min, f_grow);
    assert_eq!(filler.style().flex_basis, Some(px(f_min).into()));
    assert_eq!(filler.style().flex_grow, Some(f_grow));
    assert_eq!(filler.style().flex_shrink, Some(0.0));
    let _ = filler.into_any_element();

    // 10,000-column sparse table takes the O(1) uniform fallback with O(1) trailing filler.
    let huge_cols = 10_000usize;
    let huge_headers = vec![Vec::new(); huge_cols];
    let huge_tracks = compute_table_tracks(&huge_headers, &[]);
    assert_eq!(
        huge_tracks,
        TableTracks::Uniform {
            cols: huge_cols,
            col_min_w: TABLE_UNIFORM_COL_MIN_WIDTH_PX,
        }
    );
    let (hf_min, hf_grow) = huge_tracks.trailing_filler(1);
    assert_eq!(hf_min, 9_999.0 * TABLE_UNIFORM_COL_MIN_WIDTH_PX);
    assert_eq!(hf_grow, 9_999.0);

    // Non-finite available_w resolves safely to min_table_width.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -50.0] {
        let sum: f32 = resolve_table_widths(&rtracks, bad).into_iter().sum();
        assert!((sum - rtracks.min_table_width()).abs() < 0.01);
    }

    // Compact table (sum_max <= 480) expands proportionally without dropping grow below 1.0.
    let small = compute_table_tracks(
        &[txt("Key"), txt("Value")],
        &[vec![txt("port"), txt("8080")]],
    );
    let small_grow: f32 = (0..2).map(|c| small.get(c).grow).sum();
    assert!(small_grow >= 1.0);
    let small_w = resolve_table_widths(&small, 900.0);
    assert!((small_w.iter().sum::<f32>() - 900.0).abs() < 0.01);
}

#[test]
fn preserves_table_cell_selection_kinds_and_copy_separators() {
    let sel = TranscriptSelection::default();
    let theme = Theme::dark();
    let state = TranscriptState::default();
    let md = "| K | V |\n| --- | --- |\n| a | 1 |";
    let blocks = parse_markdown(md);

    let (kinds, after_kind, after_seq) =
        with_transcript_selection(&sel, theme.text_primary(), || {
            with_message_scope(0, "m1", ReplyToAuthor::Assistant, true, true, || {
                let b00 = with_table_cell_kind(0, 0, take_binding).expect("0,0");
                let b01 = with_table_cell_kind(0, 1, take_binding).expect("0,1");
                let b10 = with_table_cell_kind(1, 0, take_binding).expect("1,0");
                let b11 = with_table_cell_kind(1, 1, take_binding).expect("1,1");
                let _ = render_blocks(&blocks, "m1", &state, &theme, |_, _, _| {});
                let tail = take_binding().expect("tail");
                (
                    vec![b00.kind, b01.kind, b10.kind, b11.kind],
                    tail.kind,
                    tail.id.block_seq,
                )
            })
        });

    assert_eq!(
        kinds,
        vec![
            BlockKind::TableCell { row: 0, col: 0 },
            BlockKind::TableCell { row: 0, col: 1 },
            BlockKind::TableCell { row: 1, col: 0 },
            BlockKind::TableCell { row: 1, col: 1 },
        ]
    );
    assert_eq!(after_kind, BlockKind::Flow);
    // 4 manual bindings (0..4) + 4 rendered non-empty table cells (4..8) -> tail is 8.
    assert_eq!(after_seq, 8);

    // Mount matching TableCell blocks and confirm tab/newline copy formatting.
    let rect = Bounds::new(point(px(0.0), px(0.0)), size(px(40.0), px(20.0)));
    let mk = |seq: u32, row: usize, col: usize, text: &str| SelectableBlock {
        id: SelectionBlockId {
            msg_idx: 0,
            block_seq: seq,
        },
        msg_idx: 0,
        msg_id: Arc::from("m1"),
        author: ReplyToAuthor::Assistant,
        can_reply: true,
        is_reply_content: true,
        kind: BlockKind::TableCell { row, col },
        text: Arc::from(text),
        bounds: rect,
        clip_mask: rect,
        hitbox: None,
        spans: Vec::new(),
        links: Vec::new(),
    };
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![
            mk(0, 0, 0, "K"),
            mk(1, 0, 1, "V"),
            mk(2, 1, 0, "a"),
            mk(3, 1, 1, "1"),
        ];
        inner.anchor = Some(SelectionPoint {
            id: SelectionBlockId {
                msg_idx: 0,
                block_seq: 0,
            },
            msg_id: Arc::from("m1"),
            byte: 0,
        });
        inner.head = Some(SelectionPoint {
            id: SelectionBlockId {
                msg_idx: 0,
                block_seq: 3,
            },
            msg_id: Arc::from("m1"),
            byte: 1,
        });
    }
    assert_eq!(sel.selected_text(&[]), "K\tV\na\t1");
}

#[test]
fn autolink_and_chip_widths_match_link_breakpoints_without_clipping() {
    let url = "https://example.org/docs/api/v1";
    let link = vec![Inline::Link {
        label: url.into(),
        url: url.into(),
    }];
    let rows = vec![vec![link, txt(&"notes ".repeat(60))]];
    let tracks = compute_table_tracks(&[txt("URL"), txt("Notes")], &rows);
    let widths = resolve_table_widths(&tracks, 598.0);
    let inner_url_w = widths[0] - 2.0 * TABLE_CELL_PAD_X_PX;
    assert!(
        inner_url_w >= 208.80,
        "autolink inner width {inner_url_w:.2} clipped 208.80px URL"
    );
    assert_eq!(tracks.get(0).min_w, tracks.get(0).max_w);

    // Hyphenated and multi-word links still split at renderer breakpoints (not at `/`).
    let spaced = vec![Inline::Link {
        label: "Click here to read documentation".into(),
        url: url.into(),
    }];
    let (spaced_min, spaced_max) = measure_cell_inlines(&spaced, false);
    assert!(spaced_min < spaced_max * 0.6);

    let hyphen_url = "https://example.org/docs/my-long-path-segment";
    let (hyph_min, hyph_max) = measure_cell_inlines(
        &[Inline::Link {
            label: hyphen_url.into(),
            url: hyphen_url.into(),
        }],
        false,
    );
    assert!(hyph_min < hyph_max);

    // Branded host link accounts for leading brand icon chrome once on the first segment.
    let (gh_min, _) = measure_cell_inlines(
        &[Inline::Link {
            label: "https://github.com/nous/repo".into(),
            url: "https://github.com/nous/repo".into(),
        }],
        false,
    );
    let (plain_min, _) = measure_cell_inlines(
        &[Inline::Link {
            label: "https://githob.com/nous/repo".into(),
            url: "https://githob.com/nous/repo".into(),
        }],
        false,
    );
    assert!((gh_min - plain_min - BRAND_LINK_CHROME_W_PX).abs() < 2.0);

    // Huge unsplittable link obeys the 400px atomic safety cap; headers stay capped below it.
    let huge = format!("https://example.org/{}", "a".repeat(200));
    let huge_link = [Inline::Link {
        label: huge.clone(),
        url: huge,
    }];
    assert_eq!(measure_cell_inlines(&huge_link, false).0, 400.0);
    assert!(measure_cell_inlines(&huge_link, true).0 <= TABLE_MAX_TOKEN_MIN_WIDTH_PX);
}

#[test]
fn inline_flow_alignment_offsets_lines_for_mixed_and_code_cells() {
    use crate::markdown_render::inline_flow::{FlowEntry, line_align_offset, pack_inline_flow};

    let runs = [run("xx")];
    let entries = [FlowEntry::Code {
        run_idx: 0,
        code_idx: 0,
        lead_x: 4.0,
        trail_x: 4.0,
        height: 19.0,
    }];
    let packed = pack_inline_flow(&runs, &entries, Some(268.0), 16.0, &|_, a, b| {
        (b - a) as f32 * 7.56
    });
    assert_eq!(packed.lines.len(), 1);
    let lw = packed.lines[0].width;
    assert!((lw - 23.12).abs() < 1e-3, "line width={lw}");
    assert_eq!(line_align_offset(TextAlign::Left, 268.0, lw), 0.0);
    assert!((line_align_offset(TextAlign::Center, 268.0, lw) - 122.44).abs() < 1e-2);
    assert!((line_align_offset(TextAlign::Right, 268.0, lw) - 244.88).abs() < 1e-2);
    for (a, l) in [(20.0, 23.12), (f32::NAN, 10.0), (100.0, f32::INFINITY)] {
        assert_eq!(line_align_offset(TextAlign::Right, a, l), 0.0);
    }

    // Wrapped multi-line mixed flow tracks distinct visual line widths (excluding trailing ws).
    let wrapped = pack_inline_flow(
        &[run("hello "), run("world")],
        &[FlowEntry::Text(0), FlowEntry::Text(1)],
        Some(40.0),
        16.0,
        &|_, a, b| (b - a) as f32 * 7.0,
    );
    assert_eq!(wrapped.lines.len(), 2);
    assert!((wrapped.lines[0].width - 35.0).abs() < 1e-3);
    assert!((wrapped.lines[1].width - 35.0).abs() < 1e-3);
    assert_eq!(table_text_align(TableAlign::None), TextAlign::Left);
    assert_eq!(table_text_align(TableAlign::Left), TextAlign::Left);
    assert_eq!(table_text_align(TableAlign::Center), TextAlign::Center);
    assert_eq!(table_text_align(TableAlign::Right), TextAlign::Right);
}

#[test]
fn single_line_inline_flow_truncates_code_headers_with_ellipsis() {
    use crate::markdown_render::inline_flow::{
        FlowEllipsis, FlowEntry, PackedFragment, pack_single_line_flow,
    };

    let mono = |_: usize, a: usize, b: usize| (b - a) as f32 * 7.56;
    let ell_w = |ci: Option<usize>| if ci.is_some() { 7.56 } else { 9.0 };

    // 60-x inline-code header in 268dp inner width stays 1 line with in-pill `…`.
    let runs = [run(&"x".repeat(60))];
    let entries = [FlowEntry::Code {
        run_idx: 0,
        code_idx: 0,
        lead_x: 4.0,
        trail_x: 4.0,
        height: 19.0,
    }];
    let p = pack_single_line_flow(&runs, &entries, Some(268.0), 16.0, &mono, &ell_w);
    assert_eq!(p.lines.len(), 1);
    assert!(!p.soft_wrapped);
    assert_eq!(p.total_height, 19.0);
    assert!(p.content_width <= 268.0 + 0.01);
    let [
        PackedFragment::Code {
            range,
            x,
            width,
            is_first,
            is_last,
            ..
        },
    ] = p.lines[0].fragments.as_slice()
    else {
        panic!("expected single code fragment: {:?}", p.lines[0].fragments);
    };
    assert_eq!(*range, 0..33);
    assert_eq!(*x, 0.0);
    assert!(*is_first && *is_last);
    assert!((*width - (4.0 + 33.0 * 7.56 + 7.56 + 4.0)).abs() < 1e-2);
    assert_eq!(
        p.ellipsis,
        Some(FlowEllipsis {
            x: 4.0 + 33.0 * 7.56,
            code_idx: Some(0),
            tail_run: Some((0, 33)),
        })
    );
    assert_eq!(runs[0].text.len(), 60);

    // Short code header emits no ellipsis.
    let short_runs = [run("id")];
    let short = pack_single_line_flow(&short_runs, &entries, Some(268.0), 16.0, &mono, &ell_w);
    assert_eq!(short.lines.len(), 1);
    assert_eq!(short.ellipsis, None);

    // Oversized trailing widget drops cleanly and appends a plain ellipsis.
    let mix_runs = [run("Col ")];
    let mix_entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 300.0,
            advance_w: 300.0,
            height: 20.0,
        },
    ];
    let mix = pack_single_line_flow(
        &mix_runs,
        &mix_entries,
        Some(268.0),
        16.0,
        &|_, a, b| (b - a) as f32 * 6.0,
        &ell_w,
    );
    assert_eq!(mix.lines.len(), 1);
    assert_eq!(mix.lines[0].fragments.len(), 1);
    assert_eq!(
        mix.ellipsis,
        Some(FlowEllipsis {
            x: 24.0,
            code_idx: None,
            tail_run: Some((0, 4)),
        })
    );

    // Multi-byte UTF-8 truncation respects char boundaries; hard newline closes pill.
    let utf_runs = [run(&"é".repeat(50))];
    let utf = pack_single_line_flow(
        &utf_runs,
        &entries,
        Some(100.0),
        16.0,
        &|r, a, b| utf_runs[r].text[a..b].chars().count() as f32 * 7.56,
        &ell_w,
    );
    let Some(FlowEllipsis {
        tail_run: Some((0, cut)),
        ..
    }) = utf.ellipsis
    else {
        panic!("expected utf-8 ellipsis");
    };
    assert!(utf_runs[0].text.is_char_boundary(cut));

    let nl_runs = [run("abc\ndef")];
    let nl = pack_single_line_flow(&nl_runs, &entries, Some(500.0), 16.0, &mono, &ell_w);
    assert_eq!(nl.lines.len(), 1);
    assert!(nl.ellipsis.is_some());
    assert!(matches!(
        nl.lines[0].fragments.as_slice(),
        [PackedFragment::Code { range, is_last: true, .. }] if *range == (0..3)
    ));

    // Tiny width never panics or wraps.
    let tiny = pack_single_line_flow(&runs, &entries, Some(2.0), 16.0, &mono, &ell_w);
    assert_eq!(tiny.lines.len(), 1);
    assert!(tiny.lines[0].fragments.is_empty());
    assert!(tiny.ellipsis.is_some());
}

#[test]
fn rebind_eviction_invalidates_tracked_roots_so_cached_tables_keep_alignment() {
    std::thread::spawn(|| {
        let count_aligned = |blocks: &[Block]| -> usize {
            blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Table { headers, rows } => {
                        Some(usize::from(!table_alignments_for(headers, rows).is_empty()))
                    }
                    _ => None,
                })
                .sum()
        };
        let logs: Vec<String> = (0..205)
            .map(|i| format!("| H{i} |\n| ---: |\n\n").repeat(5))
            .collect();
        for s in &logs {
            let _ = parse_markdown_for_message(s, false);
        }
        let last = parse_markdown_for_message(&logs[204], false);
        assert_eq!(count_aligned(&last), 5);
        for (i, s) in logs[..204].iter().enumerate() {
            assert_eq!(
                count_aligned(&parse_markdown_for_message(s, false)),
                5,
                "message {i} lost alignment on revisit"
            );
        }
        let hit = parse_markdown_for_message(&logs[204], false);
        assert!(Arc::ptr_eq(&last, &hit));
        assert_eq!(count_aligned(&hit), 5);
        assert_eq!(
            count_aligned(&parse_markdown_for_message(&logs[204], false)),
            5
        );
    })
    .join()
    .expect("rebind eviction thread panicked");
}
