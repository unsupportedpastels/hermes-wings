//! Unit tests for transcript markdown and widget layout parity.

use gpui::{AlignItems, FlexWrap, IntoElement, JustifyContent, px};
use wings_ui::Theme;

use super::*;
use crate::widgets::build_clarify_select_hint;

#[test]
fn f1_inline_text_tokens_preserve_whitespace_and_utf8_boundaries() {
    let cases: &[(&str, &[&str])] = &[
        ("", &[]),
        (" ", &[" "]),
        ("   ", &["   "]),
        ("hello", &["hello"]),
        ("Confirmed ", &["Confirmed "]),
        (" hello", &[" ", "hello"]),
        (
            " excludes archived, hidden.",
            &[" ", "excludes ", "archived, ", "hidden."],
        ),
        (
            " to mirror the sidebar predicate before calling ",
            &[
                " ",
                "to ",
                "mirror ",
                "the ",
                "sidebar ",
                "predicate ",
                "before ",
                "calling ",
            ],
        ),
        (":", &[":"]),
        ("  a   b\tc  ", &["  ", "a   ", "b\t", "c  "]),
        ("café 🚀 日本語", &["café ", "🚀 ", "日本語"]),
        ("10\u{00a0}px ok", &["10\u{00a0}px ", "ok"]),
    ];
    for &(input, expected) in cases {
        let got = split_inline_text_tokens(input);
        assert_eq!(got, expected, "input={input:?}");
        assert_eq!(got.concat(), input, "roundtrip input={input:?}");
    }
}

#[test]
fn f1_render_inlines_drops_vertical_gap_and_keeps_single_text_fast_path() {
    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();

    let mut mixed = render_inlines(
        &[
            Inline::Text("Confirmed ".into()),
            Inline::Code("is_visible_session()".into()),
            Inline::Text(" excludes archived rows.".into()),
        ],
        "p",
        &state,
        &theme,
        &handler,
        None,
    );
    assert_eq!(mixed.style().flex_wrap, Some(FlexWrap::Wrap));
    assert_eq!(mixed.style().gap.height, None);
    let _ = mixed.into_any_element();

    let mut plain = render_inlines(
        &[Inline::Text("Single plain paragraph.".into())],
        "plain",
        &state,
        &theme,
        &handler,
        None,
    );
    assert_eq!(plain.style().flex_wrap, None);
    let _ = plain.into_any_element();

    let mut spaced = render_inlines(
        &[
            Inline::Code("a".into()),
            Inline::Text(" ".into()),
            Inline::Link {
                label: "docs".into(),
                url: "https://example.com".into(),
            },
            Inline::Text(String::new()),
            Inline::Text(".".into()),
        ],
        "sp",
        &state,
        &theme,
        &handler,
        None,
    );
    assert_eq!(spaced.style().flex_wrap, Some(FlexWrap::Wrap));
    assert_eq!(spaced.style().gap.height, None);
    let _ = spaced.into_any_element();
}

#[test]
fn f2_block_margins_collapse_and_preserve_trailing_list_bottom_padding() {
    let p = || Block::Paragraph(vec![Inline::Text("p".into())]);
    let ul = || Block::BulletList(vec![ListItem::inline(vec![Inline::Text("item".into())])]);
    let ol = || Block::OrderedList {
        start: 1,
        items: vec![ListItem::inline(vec![Inline::Text("item".into())])],
    };
    let h = |level| Block::Heading {
        level,
        inlines: vec![Inline::Text("h".into())],
    };
    let code = || Block::CodeBlock {
        lang: None,
        code: "let x = 1;".into(),
    };
    let empty_code = || Block::CodeBlock {
        lang: None,
        code: "  \n ".into(),
    };
    let quote = || Block::Blockquote(vec![p()]);
    let math = || Block::MathBlock("x".into());
    let table = || Block::Table {
        headers: vec![vec![Inline::Text("A".into())]],
        rows: vec![],
    };

    assert_eq!(block_vertical_margins(&ul()), (4.0, 4.0));
    assert_eq!(block_vertical_margins(&ol()), (4.0, 4.0));
    for level in 1..=4 {
        assert_eq!(block_vertical_margins(&h(level)), (20.0, 8.0));
    }
    for block in [p(), code(), quote(), Block::Rule, h(5)] {
        assert_eq!(block_vertical_margins(&block), (12.0, 0.0));
    }
    assert_eq!(block_vertical_margins(&math()), (14.0, 14.0));
    assert_eq!(block_vertical_margins(&table()), (8.0, 8.0));

    assert_eq!(collapsed_gap(&p(), &p()), 12.0);
    assert_eq!(collapsed_gap(&p(), &ul()), 4.0);
    assert_eq!(collapsed_gap(&ul(), &p()), 12.0);
    assert_eq!(collapsed_gap(&ul(), &ul()), 4.0);
    assert_eq!(collapsed_gap(&p(), &h(2)), 20.0);
    assert_eq!(collapsed_gap(&h(2), &p()), 12.0);
    assert_eq!(collapsed_gap(&h(2), &ul()), 8.0);
    assert_eq!(collapsed_gap(&ol(), &ol()), 4.0);
    assert_eq!(collapsed_gap(&p(), &code()), 12.0);

    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();

    let mut trailing_ul = render_blocks(&[p(), ul()], "m", &state, &theme, |_, _, _| {});
    assert_eq!(trailing_ul.style().gap.height, None);
    assert_eq!(trailing_ul.style().padding.bottom, Some(px(4.0).into()));
    let _ = trailing_ul.into_any_element();

    let mut trailing_ol = render_blocks(&[ol()], "m", &state, &theme, |_, _, _| {});
    assert_eq!(trailing_ol.style().padding.bottom, Some(px(4.0).into()));
    let _ = trailing_ol.into_any_element();

    let mut suppressed_tail = render_blocks(
        &[p(), ul(), empty_code()],
        "m",
        &state,
        &theme,
        |_, _, _| {},
    );
    assert_eq!(suppressed_tail.style().padding.bottom, Some(px(4.0).into()));
    let _ = suppressed_tail.into_any_element();

    let mut trailing_p = render_blocks(&[ul(), p()], "m", &state, &theme, |_, _, _| {});
    assert_eq!(trailing_p.style().padding.bottom, None);
    let _ = trailing_p.into_any_element();

    let mut trailing_h2 = render_blocks(&[p(), h(2)], "m", &state, &theme, |_, _, _| {});
    assert_eq!(trailing_h2.style().padding.bottom, Some(px(8.0).into()));
    let _ = trailing_h2.into_any_element();

    let mut list = render_list(
        "ul",
        None,
        &[ListItem::inline(vec![Inline::Text("one".into())])],
        &state,
        &theme,
        &handler,
        None,
    );
    assert_eq!(list.style().padding.top, None);
    assert_eq!(list.style().padding.bottom, None);
    let _ = list.into_any_element();

    let mut ctx = BlockRenderCtx {
        message_id: "h",
        code_index: 0,
        state: &state,
        theme: &theme,
        handler: &handler,
        bounds_sink: None,
    };
    let mut heading = render_block(&h(2), "h", &mut ctx);
    assert_eq!(heading.style().padding.top, None);
    let _ = heading.into_any_element();

    let p_blk = p();
    let ul_blk = ul();
    let h2_blk = h(2);
    let mut first_ul = render_sibling_block(&ul_blk, None, "f", &mut ctx);
    assert_eq!(first_ul.style().margin.top, None);
    let _ = first_ul.into_any_element();
    for (prev, curr, expected) in [
        (&p_blk, &p_blk, 12.0),
        (&p_blk, &ul_blk, 4.0),
        (&ul_blk, &p_blk, 12.0),
        (&p_blk, &h2_blk, 20.0),
        (&h2_blk, &ul_blk, 8.0),
    ] {
        let mut child = render_sibling_block(curr, Some(prev), "s", &mut ctx);
        assert_eq!(child.style().margin.top, Some(px(expected).into()));
        let _ = child.into_any_element();
    }
}

#[test]
fn f3_and_f8_clarify_hint_line_height_and_bullet_marker_alignment() {
    for theme in [Theme::dark(), Theme::light()] {
        let mut pill = build_clarify_select_hint("Pick one", &theme);
        assert_eq!(pill.style().text.font_size, Some(px(10.0).into()));
        assert_eq!(pill.style().text.line_height, Some(px(16.0).into()));
        assert_eq!(pill.style().padding.top, Some(px(1.0).into()));
        assert_eq!(pill.style().padding.bottom, Some(px(1.0).into()));
        let _ = pill.into_any_element();

        let mut bullet = build_list_marker(None, 0, &theme);
        assert_eq!(bullet.style().justify_content, Some(JustifyContent::Start));
        assert_eq!(bullet.style().align_items, Some(AlignItems::Center));
        assert_eq!(bullet.style().padding.left, Some(px(5.75).into()));
        assert_eq!(bullet.style().min_size.width, Some(px(18.0).into()));
        assert_eq!(
            bullet.style().size.height,
            Some(px(BODY_LINE_HEIGHT_PX).into())
        );
        let _ = bullet.into_any_element();

        let mut ordered = build_list_marker(Some(1), 0, &theme);
        assert_eq!(ordered.style().justify_content, Some(JustifyContent::End));
        assert_eq!(ordered.style().padding.left, None);
        let _ = ordered.into_any_element();
    }
}

#[test]
fn math_trailing_fence_and_autolink_linear_scan() {
    use crate::markdown::{Block as B, Inline as I, parse_inlines, parse_markdown};

    let b = parse_markdown("$$\nx + α$$\n\nAfter");
    let after = B::Paragraph(vec![I::Text("After".into())]);
    assert_eq!(b, [B::MathBlock("x + α".into()), after]);
    for (src, exp) in [("$$\n\\$$\n$$", "\\$$"), ("$$\n\\\\$$", "\\\\")] {
        assert_eq!(parse_markdown(src), [B::MathBlock(exp.into())]);
    }
    let u = "https://a.co";
    let link = |url: &str| I::Link {
        label: url.into(),
        url: url.into(),
    };
    assert_eq!(parse_inlines(&format!("<{u}>")), [link(u)]);
    let bad = parse_inlines("<https://a<b.co>");
    assert!(!bad.contains(&link("https://a<b.co")));
    let spam = format!("{}>", "<https:// a ".repeat(4_000));
    assert_eq!(parse_inlines(&spam), [I::Text(spam)]);
}

#[test]
fn nested_links_distinct_backticks_escaped_ddollar_and_max_list_index() {
    use std::time::Instant;

    use crate::markdown::{Block as B, Inline as I, parse_inlines, parse_markdown};

    // Nested `[a](` containing ASCII or Unicode whitespace stays linear and matches inner links.
    assert_eq!(
        parse_inlines("[a]([b](https://x.co))"),
        vec![I::Link {
            label: "a".into(),
            url: "[b](https://x.co)".into(),
        }]
    );
    assert_eq!(
        parse_inlines("[a]([b](https://x.co) y)"),
        vec![
            I::Text("[a](".into()),
            I::Link {
                label: "b".into(),
                url: "https://x.co".into(),
            },
            I::Text(" y)".into()),
        ]
    );
    assert_eq!(
        parse_inlines("[a](  https://x.co  )"),
        vec![I::Link {
            label: "a".into(),
            url: "https://x.co".into(),
        }]
    );
    assert_eq!(
        parse_inlines("[a](https://x.co\u{00a0}y)"),
        vec![
            I::Text("[a](".into()),
            I::Link {
                label: "https://x.co\u{00a0}y".into(),
                url: "https://x.co\u{00a0}y".into(),
            },
            I::Text(")".into()),
        ]
    );

    // Distinct unmatched backtick run lengths stay linear across inline, table, and emphasis.
    let ticks_100k: String = (1..=447).map(|k| format!("{} ", "`".repeat(k))).collect();
    let adversarial = [
        format!("{} {}", "[a](".repeat(20_000), ")".repeat(20_000)),
        format!("{}\u{00a0}{}", "[a](".repeat(10_000), ")".repeat(10_000)),
        ticks_100k.clone(),
        format!("| {ticks_100k} |\n| --- |"),
        format!("***__{ticks_100k}__***"),
    ];
    for case in &adversarial {
        let started = Instant::now();
        assert!(!parse_markdown(case).is_empty());
        assert!(
            started.elapsed().as_secs() < 5,
            "slow parse on {}B input: {:?}",
            case.len(),
            started.elapsed()
        );
    }

    // Escaped `\$$` does not close single-line or inline `$$` math blocks; `\\$$` does.
    assert_eq!(
        parse_markdown(r"$$x\$$"),
        vec![B::Paragraph(vec![I::Text("$$x$$".into())])]
    );
    assert_eq!(
        parse_markdown(r"$$x\\$$"),
        vec![B::MathBlock(r"x\\".into())]
    );
    assert_eq!(
        parse_markdown("hi\n$$x\\$$"),
        vec![B::Paragraph(vec![I::Text("hi\n$$x$$".into())])]
    );
    assert_eq!(
        parse_inlines(r"a $$x\$$ b"),
        vec![I::Text("a $$x$$ b".into())]
    );
    assert_eq!(
        parse_inlines(r"a $$x\\$$ b"),
        vec![
            I::Text("a ".into()),
            I::Math(r"x\\".into()),
            I::Text(" b".into()),
        ]
    );

    // Ordered list markers saturate instead of panicking on `usize::MAX + idx`.
    let blocks = [B::OrderedList {
        start: usize::MAX,
        items: vec![
            ListItem::inline(vec![I::Text("a".into())]),
            ListItem::inline(vec![I::Text("b".into())]),
        ],
    }];
    let _ = render_blocks(
        &blocks,
        "max-ol",
        &TranscriptState::default(),
        &Theme::dark(),
        |_, _, _| {},
    )
    .into_any_element();
}

#[test]
fn escaped_leading_backtick_matches_remaining_run_in_inline_emphasis_and_tables() {
    use crate::markdown::{Block as B, Inline as I, parse_inlines, parse_markdown};

    assert_eq!(
        parse_inlines(r"\``a`"),
        vec![I::Text("`".into()), I::Code("a".into())]
    );
    assert_eq!(
        parse_inlines(r"\```a``"),
        vec![I::Text("`".into()), I::Code("a".into())]
    );
    assert_eq!(
        parse_inlines(r"\\\``a`"),
        vec![I::Text(r"\`".into()), I::Code("a".into())]
    );
    assert_eq!(
        parse_inlines(r"\\``a``"),
        vec![I::Text(r"\".into()), I::Code("a".into())]
    );
    assert_eq!(parse_inlines(r"\``a``"), vec![I::Text("``a``".into())]);
    assert_eq!(parse_inlines(r"`a\``"), vec![I::Text("`a``".into())]);
    assert_eq!(
        parse_inlines(r"\``a\`"),
        vec![I::Text("`".into()), I::Code(r"a\".into())]
    );
    assert_eq!(
        parse_inlines(r"*\``a*`"),
        vec![I::Text("*`".into()), I::Code("a*".into())]
    );
    assert_eq!(
        parse_inlines(r"*\``a*`*"),
        vec![I::Italic(vec![I::Text("`".into()), I::Code("a*".into())])]
    );
    assert_eq!(
        parse_markdown("| a | b |\n| - | - |\n| \\``x | y` | z |"),
        vec![B::Table {
            headers: vec![vec![I::Text("a".into())], vec![I::Text("b".into())]],
            rows: vec![vec![
                vec![I::Text("`".into()), I::Code("x | y".into())],
                vec![I::Text("z".into())],
            ]],
        }]
    );
}

#[test]
fn code_body_restricts_scroll_to_axis() {
    use gpui::{AlignItems, Display, FlexDirection, Overflow, Refineable, Style};
    let wide = "x".repeat(200);
    for theme in [Theme::dark(), Theme::light()] {
        for (collapsed, want_y) in [(false, Overflow::Visible), (true, Overflow::Scroll)] {
            let mut body = build_code_body("cb", Some("rust"), &wide, collapsed, &theme);
            let mut style = Style::default();
            style.refine(body.style());
            assert_eq!(
                (style.display, style.flex_direction, style.align_items),
                (
                    Display::Flex,
                    FlexDirection::Row,
                    Some(AlignItems::FlexStart)
                )
            );
            assert!(style.restrict_scroll_to_axis);
            assert_eq!(style.flex_grow, 1.0);
            assert_eq!(style.min_size.width, px(0.0).into());
            assert_eq!(
                (style.overflow.x, style.overflow.y),
                (Overflow::Scroll, want_y)
            );
        }
        let mut lines = build_code_lines(Some("rust"), &wide, &theme);
        let mut inner = Style::default();
        inner.refine(lines.style());
        assert_eq!(inner.display, Display::Block);
        assert_eq!((inner.flex_grow, inner.flex_shrink), (0.0, 0.0));
    }
}

#[test]
fn soft_breaks_and_raw_html_match_desktop_and_stay_safe() {
    use super::inline_flow::{
        FlowEntry, InlinePlan, InlineStyle, InlineTextRun, pack_inline_flow, plan_inlines,
    };
    use crate::markdown::parse_cache::{clear_caches, parse_markdown_cached};
    use crate::markdown::{Block as B, Inline as I, ListItem, parse_inlines, parse_markdown};

    // Single newlines in prose become line breaks (matching `6ecdb1f` `remarkSoftBreaks`).
    assert_eq!(
        parse_markdown("line 1\nline 2  \n\tline 3\r\nline 4"),
        vec![B::Paragraph(vec![I::Text(
            "line 1\nline 2\nline 3\nline 4".into()
        )])]
    );
    assert_eq!(
        parse_markdown("first\n\nsecond"),
        vec![
            B::Paragraph(vec![I::Text("first".into())]),
            B::Paragraph(vec![I::Text("second".into())]),
        ]
    );
    assert_eq!(
        parse_markdown("a\\\nb"),
        vec![B::Paragraph(vec![I::Text("a\nb".into())])]
    );
    assert_eq!(
        parse_markdown("a\\\\\nb"),
        vec![B::Paragraph(vec![I::Text("a\\\nb".into())])]
    );
    assert_eq!(
        parse_markdown("*a\nb*"),
        vec![B::Paragraph(vec![I::Italic(vec![I::Text("a\nb".into())])])]
    );
    assert_eq!(
        parse_markdown("1. one\n   two\n2. three"),
        vec![B::OrderedList {
            start: 1,
            items: vec![
                ListItem::inline(vec![I::Text("one\ntwo".into())]),
                ListItem::inline(vec![I::Text("three".into())]),
            ],
        }]
    );
    // Inline code collapses soft breaks to a single space; inline math does not cross newlines.
    assert_eq!(
        parse_markdown("run `foo\nbar` now"),
        vec![B::Paragraph(vec![
            I::Text("run ".into()),
            I::Code("foo bar".into()),
            I::Text(" now".into()),
        ])]
    );
    assert_eq!(
        parse_markdown("cost $a\nb$ end"),
        vec![B::Paragraph(vec![I::Text("cost $a\nb$ end".into())])]
    );

    // Inline flow turns `\n` into explicit (non-soft-wrapped) visual lines.
    let mut run = InlineTextRun::default();
    run.push("alpha\n", InlineStyle::default());
    let runs = [run];
    let entries = [
        FlowEntry::Text(0),
        FlowEntry::Widget {
            widget_idx: 0,
            width: 20.0,
            advance_w: 20.0,
            height: 20.0,
        },
    ];
    let packed = pack_inline_flow(&runs, &entries, Some(400.0), 22.0, &|_, s, e| {
        ((e - s) as f32) * 6.0
    });
    assert_eq!(packed.lines.len(), 2);
    assert!(!packed.soft_wrapped);
    assert_eq!(
        plan_inlines(&[I::Text("a\nb".into())], "p"),
        InlinePlan::Plain("a\nb".into())
    );

    // Attribute-free `<br>` variants become line breaks; code spans & escapes stay literal.
    for tag in ["<br>", "<BR>", "<br/>", "<br />", "<BR\t/>", "<br   >"] {
        assert_eq!(
            parse_inlines(&format!("a{tag}b")),
            vec![I::Text("a\nb".into())],
            "tag={tag}"
        );
    }
    assert_eq!(
        parse_markdown("| H |\n| - |\n| a<br/>b |"),
        vec![B::Table {
            headers: vec![vec![I::Text("H".into())]],
            rows: vec![vec![vec![I::Text("a\nb".into())]]],
        }]
    );
    assert_eq!(parse_inlines("`<br>`"), vec![I::Code("<br>".into())]);
    assert_eq!(parse_inlines(r"\<br>"), vec![I::Text("<br>".into())]);

    // Closing/attribute-bearing `<br>`, unsafe HTML tags, comments, and unknown prose tags render
    // strictly as literal plain text without autolinking attributes or swallowing the tail.
    let literal_cases = [
        "a</br>b",
        "a<br onclick=\"alert(1)\">b",
        "a<br/ >b",
        "<script>alert(1)</script> tail",
        "<iframe src=\"https://evil.example/x\" onload=\"alert(1)\"></iframe> tail",
        "<img src=\"https://evil.example/a.png\" onerror=\"alert(1)\"> tail",
        "<a href=\"javascript:alert(1)\">click</a> tail",
        "<details><summary>More</summary>Body</details> tail",
        "Calls use <tool_call> and <observation>. Keep tail.",
        "<!-- https://evil.example/comment --> visible",
        "a < b and c > d and 2<3",
    ];
    for case in literal_cases {
        let parsed = parse_inlines(case);
        assert_eq!(parsed, vec![I::Text(case.into())], "case={case}");
    }
    // `<` in math comparison does not swallow subsequent emphasis.
    assert_eq!(
        parse_inlines("a < b **bold** c > d"),
        vec![
            I::Text("a < b ".into()),
            I::Bold(vec![I::Text("bold".into())]),
            I::Text(" c > d".into()),
        ]
    );
    // Unclosed HTML tag/comment spam stays bounded and preserves trailing text.
    let spam_tags = format!("{}end", "<div attr=".repeat(4_000));
    assert_eq!(parse_inlines(&spam_tags), vec![I::Text(spam_tags)]);
    let spam_comments = format!("{}end", "<!-- x ".repeat(4_000));
    assert_eq!(parse_inlines(&spam_comments), vec![I::Text(spam_comments)]);

    // `parse_cache` round-trips soft breaks and raw HTML cleanly.
    clear_caches();
    let sample = "one\ntwo<br/>three\n\n<script>x</script>";
    let cached = parse_markdown_cached(sample);
    assert_eq!(cached.as_ref(), parse_markdown(sample).as_slice());
    clear_caches();
}

#[test]
fn compact_comparisons_retain_emphasis_and_valid_html_tags_stay_literal() {
    use crate::markdown::{Block as B, Inline as I, parse_inlines, parse_markdown};

    assert_eq!(
        parse_inlines("x<y **and** z>0"),
        vec![
            I::Text("x<y ".into()),
            I::Bold(vec![I::Text("and".into())]),
            I::Text(" z>0".into()),
        ]
    );
    assert_eq!(
        parse_inlines("x<y *or* z>0"),
        vec![
            I::Text("x<y ".into()),
            I::Italic(vec![I::Text("or".into())]),
            I::Text(" z>0".into()),
        ]
    );
    assert_eq!(
        parse_inlines("x<y, **z**>0"),
        vec![
            I::Text("x<y, ".into()),
            I::Bold(vec![I::Text("z".into())]),
            I::Text(">0".into()),
        ]
    );
    assert_eq!(
        parse_inlines("a</br **bold**>b"),
        vec![
            I::Text("a</br ".into()),
            I::Bold(vec![I::Text("bold".into())]),
            I::Text(">b".into()),
        ]
    );
    assert_eq!(
        parse_markdown("a<br>é\ntail"),
        vec![B::Paragraph(vec![I::Text("a\né\ntail".into())])]
    );
    for literal in [
        "<a href=\"https://evil.example/x\" title='1 < 2'>go</a>",
        "<a href=https://evil.example/x disabled />",
        "<div data-x:1.2_y = \"v\" >ok</div   >",
    ] {
        assert_eq!(
            parse_inlines(literal),
            vec![I::Text(literal.into())],
            "{literal}"
        );
    }
    let unclosed_quotes = format!("{} **ok**", "<a x=\"".repeat(2_001));
    assert!(matches!(
        parse_inlines(&unclosed_quotes).as_slice(),
        [I::Text(_), I::Bold(_)]
    ));
}
