//! Deterministic unit tests for transcript text selection, hit-testing, and menus.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Bounds, ClickEvent, IntoElement, LineLayout, Modifiers, MouseButton, MouseClickEvent,
    MouseDownEvent, MouseUpEvent, Pixels, ShapedGlyph, ShapedRun, Styled, WrapBoundary,
    WrappedLineLayout, point, px, size,
};
use wings_ui::Theme;

use super::*;
use crate::link_cards::link_action_for;
use crate::markdown::Inline;
use crate::markdown_render::inline_flow::render_planned_inlines;
use crate::markdown_render::render_user_text;
use crate::model::{ActionHandler, ErrorCardItem, MessageRole, TranscriptAction, TranscriptState};
use crate::selection_overlay::{SHOW_SELECTION_PILL, resolve_context_menu_at};
use crate::selection_text::{align_wrapped_line_ranges, extract_wrapped_spans};

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn make_mono_line(text: &str, glyph_w: f32) -> Arc<LineLayout> {
    let mut glyphs = Vec::new();
    let mut x = 0.0f32;
    for (idx, _ch) in text.char_indices() {
        glyphs.push(ShapedGlyph {
            id: gpui::GlyphId(idx as u32),
            position: point(px(x), px(0.0)),
            index: idx,
            is_emoji: false,
        });
        x += glyph_w;
    }
    Arc::new(LineLayout {
        font_size: px(14.0),
        width: px(x),
        ascent: px(10.0),
        descent: px(3.0),
        runs: vec![ShapedRun {
            font_id: gpui::FontId(0),
            glyphs: glyphs.into_iter().collect(),
        }],
        len: text.len(),
    })
}

fn make_block(
    id: (usize, u32),
    msg_id: &str,
    author: ReplyToAuthor,
    flags: (bool, bool),
    kind: BlockKind,
    text: &str,
    bounds: Bounds<Pixels>,
) -> SelectableBlock {
    let (msg_idx, block_seq) = id;
    let (can_reply, is_reply_content) = flags;
    SelectableBlock {
        id: SelectionBlockId { msg_idx, block_seq },
        msg_idx,
        msg_id: Arc::from(msg_id),
        author,
        can_reply,
        is_reply_content,
        kind,
        text: Arc::from(text),
        bounds,
        clip_mask: rect(0.0, 0.0, 2000.0, 2000.0),
        hitbox: None,
        spans: vec![VisualSpan {
            origin: bounds.origin,
            line_height: bounds.size.height,
            width: bounds.size.width,
            text_range: 0..text.len(),
            metric: SpanMetric::Atomic,
        }],
        links: Vec::new(),
    }
}

fn pt(msg_idx: usize, block_seq: u32, msg_id: &str, byte: usize) -> SelectionPoint {
    SelectionPoint {
        id: SelectionBlockId { msg_idx, block_seq },
        msg_id: Arc::from(msg_id),
        byte,
    }
}

fn msg(id: &str, role: MessageRole, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        id: id.into(),
        role,
        content: content.into(),
        ..Default::default()
    }
}

#[test]
fn word_bounds_handles_ascii_punct_whitespace_and_utf8() {
    assert_eq!(word_bounds("", 0), 0..0);
    assert_eq!(word_bounds("hello_1 world", 0), 0..7);
    assert_eq!(word_bounds("hello_1 world", 4), 0..7);
    // Space immediately after a word backs up to the preceding word.
    assert_eq!(word_bounds("hello_1 world", 7), 0..7);
    assert_eq!(word_bounds("hello_1 world", 8), 8..13);
    assert_eq!(word_bounds("hello_1 world", 99), 8..13);
    // Punctuation runs and whitespace runs.
    assert_eq!(word_bounds("foo::bar", 3), 3..5);
    assert_eq!(word_bounds("foo::bar", 4), 3..5);
    assert_eq!(word_bounds("   ", 1), 0..3);
    assert_eq!(word_bounds("a  b", 2), 1..3);
    // Multi-byte UTF-8 and mid-character clamping.
    let s = "café 中文字 😀";
    assert_eq!(&s[word_bounds(s, 4)], "café"); // mid-'é'
    let cjk_pos = s.find('中').unwrap();
    assert_eq!(&s[word_bounds(s, cjk_pos + 1)], "中文字");
    let emoji_pos = s.find('😀').unwrap();
    assert_eq!(&s[word_bounds(s, emoji_pos + 2)], "😀");
}

#[test]
fn align_wrapped_line_ranges_preserves_spaces_newlines_crlf_blanks_and_utf8() {
    let soft = "hello world";
    assert_eq!(
        align_wrapped_line_ranges(soft, &["hello", "world"]),
        vec![0..5, 6..11]
    );
    let trailing = "hello   \nworld";
    assert_eq!(
        align_wrapped_line_ranges(trailing, &["hello", "world"]),
        vec![0..5, 9..14]
    );
    let crlf = "alpha\r\nbeta";
    assert_eq!(
        align_wrapped_line_ranges(crlf, &["alpha", "beta"]),
        vec![0..5, 7..11]
    );
    let blanks = "a\n\nb";
    let r = align_wrapped_line_ranges(blanks, &["a", "", "b"]);
    assert_eq!(&blanks[r[0].clone()], "a");
    assert!(r[1].is_empty());
    assert_eq!(&blanks[r[2].clone()], "b");
    let utf8 = "café 日本語\n😀 ok";
    let ur = align_wrapped_line_ranges(utf8, &["café", "日本語", "😀 ok"]);
    assert_eq!(&utf8[ur[0].clone()], "café");
    assert_eq!(&utf8[ur[1].clone()], "日本語");
    assert_eq!(&utf8[ur[2].clone()], "😀 ok");
}

#[test]
fn wrapped_slicing_trailing_midpoint_below_last_line_and_non_finite() {
    let text = "abcd";
    let unwrapped = make_mono_line(text, 10.0);
    // Regression guard against GPUI `LineLayout::closest_index_for_x` skipping trailing midpoint.
    assert_eq!(
        closest_index_in_line(&unwrapped, text, 0..4, px(0.0), 32.0),
        3
    );
    assert_eq!(
        closest_index_in_line(&unwrapped, text, 0..4, px(0.0), 36.0),
        4
    );
    assert_eq!(
        closest_index_in_line(&unwrapped, text, 0..4, px(0.0), 0.0),
        0
    );
    assert_eq!(
        closest_index_in_line(&unwrapped, text, 0..4, px(0.0), -5.0),
        0
    );
    assert_eq!(
        closest_index_in_line(&unwrapped, text, 0..4, px(0.0), f32::NAN),
        0
    );

    // Slice "abcd" across two visual rows at glyph_ix = 2 ("ab" | "cd").
    let wrapped = Arc::new(WrappedLineLayout {
        unwrapped_layout: Arc::clone(&unwrapped),
        wrap_boundaries: [WrapBoundary {
            run_ix: 0,
            glyph_ix: 2,
        }]
        .into_iter()
        .collect(),
        wrap_width: Some(px(20.0)),
    });
    let spans = extract_wrapped_spans(&[wrapped], text, point(px(10.0), px(20.0)), px(18.0));
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].text_range, 0..2);
    assert_eq!(spans[1].text_range, 2..4);
    assert_eq!(spans[1].origin, point(px(10.0), px(38.0)));

    let mut blk = make_block(
        (0, 0),
        "m1",
        ReplyToAuthor::Assistant,
        (true, true),
        BlockKind::Flow,
        text,
        rect(10.0, 20.0, 20.0, 36.0),
    );
    blk.spans = spans;
    let mut inner = SelectionInner::default();
    inner.blocks.push(blk);

    // Above first line -> 0; below last wrapped line -> len (not Err(0)!).
    assert_eq!(
        hit_test_nearest(&inner, point(px(15.0), px(0.0)))
            .unwrap()
            .byte,
        0
    );
    assert_eq!(
        hit_test_nearest(&inner, point(px(15.0), px(120.0)))
            .unwrap()
            .byte,
        4
    );
    // Left half of final char 'd' on row 1 (x = 10 + 10..20, left half = 10 + 12 = 22) -> 3.
    assert_eq!(
        hit_test_nearest(&inner, point(px(22.0), px(45.0)))
            .unwrap()
            .byte,
        3
    );
    // Right half of final char 'd' -> 4.
    assert_eq!(
        hit_test_nearest(&inner, point(px(28.0), px(45.0)))
            .unwrap()
            .byte,
        4
    );
    // Non-finite points safely ignored.
    assert!(hit_test_nearest(&inner, point(px(f32::NAN), px(30.0))).is_none());
    assert!(hit_test_nearest(&inner, point(px(15.0), px(f32::INFINITY))).is_none());
}

#[test]
fn extract_selected_text_covers_blocks_code_tables_messages_reverse_and_staleness() {
    let sel = TranscriptSelection::default();
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks = vec![
            make_block(
                (0, 0),
                "m0",
                ReplyToAuthor::User,
                (true, true),
                BlockKind::Flow,
                "hello world",
                rect(0.0, 0.0, 100.0, 20.0),
            ),
            make_block(
                (1, 0),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::Flow,
                "intro",
                rect(0.0, 30.0, 100.0, 20.0),
            ),
            make_block(
                (1, 1),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::CodeLine,
                "    let x = 1;",
                rect(0.0, 50.0, 100.0, 18.0),
            ),
            make_block(
                (1, 2),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::CodeLine,
                "    x + 1",
                rect(0.0, 68.0, 100.0, 18.0),
            ),
            make_block(
                (1, 3),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::TableCell { row: 0, col: 0 },
                "K",
                rect(0.0, 90.0, 50.0, 20.0),
            ),
            make_block(
                (1, 4),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::TableCell { row: 0, col: 1 },
                "V",
                rect(50.0, 90.0, 50.0, 20.0),
            ),
            make_block(
                (1, 5),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::TableCell { row: 1, col: 0 },
                "a",
                rect(0.0, 110.0, 50.0, 20.0),
            ),
            make_block(
                (1, 6),
                "m1",
                ReplyToAuthor::Assistant,
                (true, true),
                BlockKind::TableCell { row: 1, col: 1 },
                "1",
                rect(50.0, 110.0, 50.0, 20.0),
            ),
        ];
        inner.anchor = Some(pt(0, 0, "m0", 6));
        inner.head = Some(pt(0, 0, "m0", 11));
    }
    assert_eq!(sel.selected_text(&[]), "world");
    // Reversed drag produces identical text.
    {
        let mut inner = sel.0.borrow_mut();
        inner.anchor = Some(pt(0, 0, "m0", 11));
        inner.head = Some(pt(0, 0, "m0", 6));
    }
    assert_eq!(sel.selected_text(&[]), "world");
    // Code lines preserve leading indentation and join with '\n'.
    {
        let mut inner = sel.0.borrow_mut();
        inner.anchor = Some(pt(1, 1, "m1", 0));
        inner.head = Some(pt(1, 2, "m1", 9));
    }
    assert_eq!(sel.selected_text(&[]), "    let x = 1;\n    x + 1");
    // Table cells join with '\t' inside a row and '\n' across rows.
    {
        let mut inner = sel.0.borrow_mut();
        inner.anchor = Some(pt(1, 3, "m1", 0));
        inner.head = Some(pt(1, 6, "m1", 1));
    }
    assert_eq!(sel.selected_text(&[]), "K\tV\na\t1");
    // Cross-message joins with '\n\n'.
    {
        let mut inner = sel.0.borrow_mut();
        inner.anchor = Some(pt(0, 0, "m0", 0));
        inner.head = Some(pt(1, 0, "m1", 5));
    }
    assert_eq!(sel.selected_text(&[]), "hello world\n\nintro");
    // Stale msg_id after index shift returns empty / None.
    {
        let mut inner = sel.0.borrow_mut();
        inner.blocks[0].msg_id = Arc::from("m0-shifted");
        assert!(
            inner
                .block_range(
                    SelectionBlockId {
                        msg_idx: 0,
                        block_seq: 0
                    },
                    "m0-shifted",
                    "hello world"
                )
                .is_none()
        );
    }
    assert_eq!(sel.selected_text(&[]), "");
    // select_all skips system & error messages.
    let mut err = msg("e1", MessageRole::Assistant, "boom");
    err.error_card = Some(ErrorCardItem::default());
    let messages = vec![
        msg("s1", MessageRole::System, "sys"),
        msg("m0", MessageRole::User, "hi"),
        err,
        msg("m1", MessageRole::Assistant, "there"),
    ];
    assert!(sel.select_all(&messages));
    assert_eq!(sel.selected_text(&messages), "hi\n\nthere");
    assert!(sel.clear());
    assert!(!sel.has_selection());
}

#[test]
fn resolve_context_menu_handles_single_msg_cross_msg_and_ineligible_blocks() {
    const { assert!(!SHOW_SELECTION_PILL) };
    let mut inner = SelectionInner::default();
    let long = "word ".repeat(80);
    inner.blocks = vec![
        make_block(
            (0, 0),
            "m0",
            ReplyToAuthor::Assistant,
            (true, true),
            BlockKind::Flow,
            &long,
            rect(0.0, 0.0, 300.0, 40.0),
        ),
        make_block(
            (1, 0),
            "m1",
            ReplyToAuthor::User,
            (true, true),
            BlockKind::Flow,
            "second",
            rect(0.0, 50.0, 100.0, 20.0),
        ),
        make_block(
            (2, 0),
            "m2",
            ReplyToAuthor::Assistant,
            (false, true),
            BlockKind::Flow,
            "streaming",
            rect(0.0, 80.0, 100.0, 20.0),
        ),
        make_block(
            (3, 0),
            "m3",
            ReplyToAuthor::Assistant,
            (true, false),
            BlockKind::Flow,
            "tool drawer",
            rect(0.0, 110.0, 100.0, 20.0),
        ),
    ];
    // Single-message selection truncates excerpt to 240 chars with ellipsis.
    inner.anchor = Some(pt(0, 0, "m0", 0));
    inner.head = Some(pt(0, 0, "m0", long.len()));
    let menu = resolve_context_menu_at(&inner, point(px(10.0), px(10.0)), Some(0)).unwrap();
    let reply = menu.reply.unwrap();
    assert_eq!(reply.message_id.as_deref(), Some("m0"));
    assert_eq!(reply.excerpt.chars().count(), 240);
    assert!(reply.excerpt.ends_with('…'));
    assert!(!menu.selection_text.is_empty());

    // Cross-message selection falls back to clicked message's own reply content.
    inner.anchor = Some(pt(0, 0, "m0", 0));
    inner.head = Some(pt(1, 0, "m1", 6));
    let cross = resolve_context_menu_at(&inner, point(px(10.0), px(60.0)), Some(1)).unwrap();
    assert_eq!(cross.reply.unwrap().excerpt, "second");

    // Ineligible blocks omit reply (and return None when no selection exists).
    inner.clear_semantic();
    assert!(resolve_context_menu_at(&inner, point(px(10.0), px(85.0)), Some(2)).is_none());
    assert!(resolve_context_menu_at(&inner, point(px(10.0), px(115.0)), Some(3)).is_none());
    // With selection active, ineligible block still offers Copy.
    inner.anchor = Some(pt(2, 0, "m2", 0));
    inner.head = Some(pt(2, 0, "m2", 6));
    let copy_only = resolve_context_menu_at(&inner, point(px(10.0), px(85.0)), Some(2)).unwrap();
    assert!(copy_only.reply.is_none());
    assert_eq!(copy_only.selection_text, "stream");
}

#[test]
fn link_click_action_partial_eq_and_resting_styles() {
    let make_click = |modifiers: Modifiers| {
        ClickEvent::Mouse(MouseClickEvent {
            down: MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(0.0), px(0.0)),
                modifiers,
                click_count: 1,
                first_mouse: false,
            },
            up: MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(0.0), px(0.0)),
                modifiers,
                click_count: 1,
            },
        })
    };
    let u = "https://example.com/a";
    assert_eq!(
        link_action_for(u.into(), &make_click(Modifiers::default()), true),
        TranscriptAction::OpenUrl(u.into())
    );
    assert_eq!(
        link_action_for(
            u.into(),
            &make_click(Modifiers {
                platform: true,
                ..Default::default()
            }),
            true
        ),
        TranscriptAction::OpenUrlExternal(u.into())
    );
    assert_eq!(
        link_action_for(
            u.into(),
            &make_click(Modifiers {
                control: true,
                ..Default::default()
            }),
            false
        ),
        TranscriptAction::OpenUrlExternal(u.into())
    );

    // PartialEq ignores ephemeral frame blocks.
    let a = TranscriptSelection::default();
    let b = TranscriptSelection::default();
    b.0.borrow_mut().blocks.push(make_block(
        (0, 0),
        "m0",
        ReplyToAuthor::User,
        (true, true),
        BlockKind::Flow,
        "x",
        rect(0.0, 0.0, 10.0, 10.0),
    ));
    assert_eq!(a, b);
    assert_eq!(TranscriptState::default(), TranscriptState::default());

    // Resting parent Div::style() matches with and without active selection scope.
    let th = Theme::dark();
    let st = TranscriptState::default();
    let h: ActionHandler = Rc::new(|_, _, _| {});
    let inlines = vec![Inline::Text("plain ".into()), Inline::Code("x".into())];
    let mut outside = render_planned_inlines(&inlines, "p", &st, &th, &h, None);
    let mut inside = with_transcript_selection(&a, th.text_primary(), || {
        with_message_scope(0, "m0", ReplyToAuthor::Assistant, true, true, || {
            render_planned_inlines(&inlines, "p", &st, &th, &h, None)
        })
    });
    assert_eq!(outside.style().flex_wrap, inside.style().flex_wrap);
    assert_eq!(outside.style().align_items, inside.style().align_items);
    let mut u_out = render_user_text("hello world", &th, &h);
    let mut u_in = with_transcript_selection(&a, th.text_primary(), || {
        with_message_scope(0, "m0", ReplyToAuthor::User, true, true, || {
            render_user_text("hello world", &th, &h)
        })
    });
    assert_eq!(u_out.style().flex_direction, u_in.style().flex_direction);
    let _ = (
        outside.into_any_element(),
        inside.into_any_element(),
        u_out.into_any_element(),
        u_in.into_any_element(),
    );
}

fn flow(id: (usize, u32), m: &str, text: &str, y: f32) -> SelectableBlock {
    make_block(
        id,
        m,
        ReplyToAuthor::Assistant,
        (true, true),
        BlockKind::Flow,
        text,
        rect(0.0, y, 160.0, 20.0),
    )
}

#[test]
fn quotation_marks_added_on_screen_are_not_copied() {
    use ext::{DragGranularity, begin_granular_select};
    let shown = crate::markdown::parse_markdown_for_message("> Say “hi”.", true);
    let [crate::markdown::Block::Blockquote(inner)] = shown.as_ref() else {
        panic!("quote");
    };
    let crate::markdown::Block::Paragraph(inlines) = &inner[0] else {
        panic!("paragraph");
    };
    let text = crate::selection_overlay::flatten_inline_plain(inlines);
    assert!(text.contains("“\u{2060}Say"), "the mark is drawn: {text:?}");
    let mut inner = SelectionInner {
        blocks: vec![flow((0, 0), "m0", &text, 0.0)],
        ..Default::default()
    };
    let at = point(px(70.0), px(10.0));
    begin_granular_select(&mut inner, at, pt(0, 0, "m0", 9), DragGranularity::Block);
    assert_eq!(extract_selected_text(&inner, &[]), "Say “hi”.");
    inner.update_cached_text();
    assert_eq!(inner.cached_text, "Say “hi”.");
}

#[test]
fn granular_word_and_block_drag_retains_anchor_unit_both_directions() {
    use ext::{DragGranularity, apply_drag_point, begin_granular_select};
    let mut inner = SelectionInner {
        blocks: vec![
            flow((0, 0), "m0", "alpha beta gamma", 0.0),
            flow((0, 1), "m0", "delta epsilon", 24.0),
            flow((0, 2), "m0", "", 48.0),
        ],
        ..Default::default()
    };
    let p0 = point(px(70.0), px(10.0));
    begin_granular_select(&mut inner, p0, pt(0, 0, "m0", 8), DragGranularity::Word);
    assert_eq!(extract_selected_text(&inner, &[]), "beta");
    assert!(apply_drag_point(&mut inner, pt(0, 0, "m0", 12)));
    assert_eq!(extract_selected_text(&inner, &[]), "beta gamma");
    assert!(apply_drag_point(&mut inner, pt(0, 0, "m0", 2)));
    assert_eq!(extract_selected_text(&inner, &[]), "alpha beta");
    assert!(apply_drag_point(&mut inner, pt(0, 0, "m0", 7)));
    assert_eq!(extract_selected_text(&inner, &[]), "beta");
    assert!(apply_drag_point(&mut inner, pt(0, 1, "m0", 2)));
    assert_eq!(extract_selected_text(&inner, &[]), "beta gamma\ndelta");
    begin_granular_select(&mut inner, p0, pt(0, 1, "m0", 3), DragGranularity::Block);
    assert_eq!(extract_selected_text(&inner, &[]), "delta epsilon");
    assert!(apply_drag_point(&mut inner, pt(0, 0, "m0", 1)));
    assert_eq!(
        extract_selected_text(&inner, &[]),
        "alpha beta gamma\ndelta epsilon"
    );
    begin_granular_select(&mut inner, p0, pt(0, 2, "m0", 0), DragGranularity::Block);
    assert_eq!(extract_selected_text(&inner, &[]), "");
}

#[test]
fn edge_scroll_delta_and_reply_highlight_pulse_lifecycle() {
    use crate::reply_header::REPLY_HIGHLIGHT_MS;
    use ext::{
        EDGE_SCROLL_MAX_STEP_PX, EDGE_SCROLL_MIN_STEP_PX, REPLY_HIGHLIGHT_HOLD_MS,
        edge_scroll_delta,
    };
    use std::time::{Duration, Instant};
    let vp = rect(0.0, 100.0, 400.0, 200.0); // top 100, bottom 300, zone 28
    assert_eq!(edge_scroll_delta(150.0, vp), 0.0);
    assert_eq!(edge_scroll_delta(128.0, vp), 0.0);
    assert_eq!(edge_scroll_delta(272.0, vp), 0.0);
    assert!(edge_scroll_delta(120.0, vp) < -EDGE_SCROLL_MIN_STEP_PX);
    assert_eq!(edge_scroll_delta(100.0, vp), -EDGE_SCROLL_MAX_STEP_PX);
    assert_eq!(edge_scroll_delta(50.0, vp), -EDGE_SCROLL_MAX_STEP_PX);
    assert!(edge_scroll_delta(280.0, vp) > EDGE_SCROLL_MIN_STEP_PX);
    assert_eq!(edge_scroll_delta(300.0, vp), EDGE_SCROLL_MAX_STEP_PX);
    assert_eq!(edge_scroll_delta(380.0, vp), EDGE_SCROLL_MAX_STEP_PX);
    // Tiny viewport (< 56px) splits cleanly at midpoint; non-finite / zero-height return 0.
    let tiny = rect(0.0, 0.0, 100.0, 20.0);
    assert_eq!(edge_scroll_delta(10.0, tiny), 0.0);
    assert!(edge_scroll_delta(5.0, tiny) < 0.0);
    assert!(edge_scroll_delta(15.0, tiny) > 0.0);
    assert_eq!(edge_scroll_delta(f32::NAN, vp), 0.0);
    assert_eq!(edge_scroll_delta(10.0, rect(0.0, 0.0, 100.0, 0.0)), 0.0);

    let sel = TranscriptSelection::default();
    let other = TranscriptSelection::default();
    let t0 = Instant::now();
    assert!(!sel.pulse_reply_target(""));
    assert_eq!(sel.reply_highlight_intensity(t0), 0.0);
    assert!(sel.pulse_reply_target_at("m-5", t0));
    assert_ne!(sel, other);
    assert_eq!(sel.reply_highlight_target().as_deref(), Some("m-5"));
    assert_eq!(sel.reply_highlight_intensity(t0), 1.0);
    assert_eq!(
        sel.reply_highlight_intensity(t0 + Duration::from_millis(REPLY_HIGHLIGHT_HOLD_MS)),
        1.0
    );
    let mid = sel.reply_highlight_intensity(t0 + Duration::from_millis(900));
    assert!(mid > 0.0 && mid < 1.0, "mid={mid}");
    assert_eq!(
        sel.reply_highlight_intensity(t0 + Duration::from_millis(REPLY_HIGHLIGHT_MS)),
        0.0
    );
    assert!(sel.clear());
    assert!(sel.reply_highlight_target().is_none());
    assert!(!sel.clear_reply_highlight());
}

#[test]
fn link_context_menu_validates_http_and_menu_copy_preserves_indentation() {
    use crate::selection_overlay::extract_mounted_text;
    let mut inner = SelectionInner::default();
    let mut b0 = make_block(
        (0, 0),
        "m0",
        ReplyToAuthor::Assistant,
        (true, true),
        BlockKind::CodeLine,
        "    let x = 1;",
        rect(0.0, 0.0, 200.0, 18.0),
    );
    b0.links.push(LinkHit {
        bounds: rect(10.0, 0.0, 40.0, 18.0),
        url: Arc::from("https://example.com/a"),
    });
    let mut b1 = make_block(
        (0, 1),
        "m0",
        ReplyToAuthor::Assistant,
        (true, true),
        BlockKind::CodeLine,
        "    x + 1",
        rect(0.0, 18.0, 200.0, 18.0),
    );
    b1.links.push(LinkHit {
        bounds: rect(10.0, 18.0, 40.0, 18.0),
        url: Arc::from("javascript:alert(1)"),
    });
    let mut b2 = make_block(
        (1, 0),
        "m1",
        ReplyToAuthor::Assistant,
        (false, false),
        BlockKind::Flow,
        "see link",
        rect(0.0, 40.0, 100.0, 18.0),
    );
    b2.links.push(LinkHit {
        bounds: rect(0.0, 40.0, 100.0, 18.0),
        url: Arc::from("http://example.org/b"),
    });
    inner.blocks = vec![b0, b1, b2];
    inner.anchor = Some(pt(0, 0, "m0", 0));
    inner.head = Some(pt(0, 1, "m0", 9));
    // Regression: right-click Copy preserves exact leading indentation; Reply trims.
    let menu = resolve_context_menu_at(&inner, point(px(20.0), px(8.0)), Some(0)).unwrap();
    assert_eq!(menu.selection_text, "    let x = 1;\n    x + 1");
    assert_eq!(menu.selection_text, extract_mounted_text(&inner));
    assert_eq!(menu.reply.unwrap().excerpt, "let x = 1; x + 1");
    assert_eq!(menu.link_url.as_deref(), Some("https://example.com/a"));
    // Non-HTTP(S) link is rejected.
    let bad = resolve_context_menu_at(&inner, point(px(20.0), px(24.0)), Some(1)).unwrap();
    assert!(bad.link_url.is_none());
    // Valid link opens menu even on ineligible block with no selection.
    inner.clear_semantic();
    let link_only = resolve_context_menu_at(&inner, point(px(20.0), px(48.0)), Some(2)).unwrap();
    assert!(link_only.reply.is_none() && link_only.selection_text.is_empty());
    assert_eq!(link_only.link_url.as_deref(), Some("http://example.org/b"));
    // Whitespace-only selection suppresses Copy while allowing Reply on eligible block.
    inner.anchor = Some(pt(0, 0, "m0", 0));
    inner.head = Some(pt(0, 0, "m0", 4));
    let ws = resolve_context_menu_at(&inner, point(px(5.0), px(8.0)), Some(0)).unwrap();
    assert!(ws.selection_text.is_empty());
}

#[test]
fn scrolled_off_partial_selection_preserves_exact_fragments_and_reasoning_seq() {
    use crate::selection_overlay::extract_mounted_text;
    let msgs: Vec<_> = (0..40)
        .map(|i| {
            let body = match i {
                10 => "prefix A",
                11 => "B suffix",
                12 => "C tail",
                _ => "filler",
            };
            msg(&i.to_string(), MessageRole::Assistant, body)
        })
        .collect();
    // Regression: unmounting head or tail endpoint keeps exact "A\n\nB" for key & menu.
    for use_update in [true, false] {
        for drop_first in [true, false] {
            let mut inner = SelectionInner {
                anchor: Some(pt(10, 0, "10", 7)),
                head: Some(pt(11, 0, "11", 1)),
                blocks: vec![
                    flow((10, 0), "10", "prefix A", 0.0),
                    flow((11, 0), "11", "B suffix", 24.0),
                ],
                ..Default::default()
            };
            if use_update {
                inner.update_cached_text();
            } else {
                inner.cached_text = extract_mounted_text(&inner);
            }
            assert_eq!(inner.cached_text, "A\n\nB");
            inner.blocks.remove(usize::from(!drop_first));
            assert_eq!(extract_selected_text(&inner, &msgs), "A\n\nB");
            assert_eq!(extract_mounted_text(&inner), "A\n\nB");
        }
    }
    // Pinned endpoint preserves partial anchor slice when head shifts after anchor unmounts.
    let mut inner = SelectionInner {
        anchor: Some(pt(10, 0, "10", 7)),
        head: Some(pt(11, 0, "11", 1)),
        blocks: vec![flow((10, 0), "10", "prefix A", 0.0)],
        ..Default::default()
    };
    ext::snapshot_endpoint_blocks(&mut inner);
    inner.blocks = vec![flow((12, 0), "12", "C tail", 48.0)];
    inner.head = Some(pt(12, 0, "12", 1));
    assert_eq!(extract_selected_text(&inner, &msgs), "A\n\nB suffix\n\nC");
    // Sequential reasoning + prose scopes on same msg_idx get collision-free block_seq values.
    let sel = TranscriptSelection::default();
    let (r0, p0) = with_transcript_selection(&sel, Theme::dark().text_primary(), || {
        let r = with_message_scope(1, "a1", ReplyToAuthor::Assistant, false, false, || {
            take_binding().unwrap()
        });
        let p = with_message_scope(1, "a1", ReplyToAuthor::Assistant, true, true, || {
            take_binding().unwrap()
        });
        (r, p)
    });
    assert_eq!((r0.id.block_seq, r0.is_reply_content), (0, false));
    assert_eq!((p0.id.block_seq, p0.is_reply_content), (1, true));
    sel.select_all(&[msg("a1", MessageRole::Assistant, "answer")]);
    assert!(r0.range_for("thought").is_none());
    assert_eq!(p0.range_for("answer"), Some(0..6));
}
