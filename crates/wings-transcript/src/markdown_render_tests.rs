//! Unit tests for [`crate::markdown_render`] blocks, inline code, and fenced code cards.

use gpui::{CursorStyle, IntoElement, Overflow, Visibility};

use super::*;
use crate::markdown::parse_markdown;

#[test]
fn renders_all_markdown_block_and_inline_variants() {
    let md = "\
# Heading 1

## Heading 2

Paragraph with **bold**, *italic*, `code`, $x^2$, [docs](https://example.com), \
[custom PR](https://github.com/acme/widget/pull/7), and [ticket](https://linear.app/acme/issue/ENG-7).

- bullet one
- bullet two

2. ordered two
3. ordered three

> quoted line

```rust
let n = 42;
```

$$
\\frac{1}{2}
$$

| Col A | Col B | Col C |
| :--- | :---: | ---: |
| 1 | 2 | 3 |

---
";
    let blocks = parse_markdown(md);
    let state = TranscriptState::default();
    let bounds = ChipBoundsMap::new();
    for theme in [Theme::dark(), Theme::light()] {
        let _ = render_blocks(&blocks, "md", &state, &theme, |_, _, _| {}).into_any_element();
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        let _ = render_blocks_with_handler(&blocks, "mdb", &state, &theme, &handler, Some(&bounds))
            .into_any_element();
        let mut code = render_code_block("c1", "let n = 42;", &theme, &handler);
        assert_eq!(code.style().border_widths.top, None);
        assert_eq!(
            code.style().background,
            Some(conversation_fill(&theme).into())
        );
        assert_eq!(
            code.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_SURFACE).into())
        );
        let _ = code.into_any_element();
    }

    use wings_ui::ThemeSkin;
    let quote_blocks = parse_markdown("> quoted line");
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
        for base in [Theme::dark(), Theme::light()] {
            let theme = base.with_skin(skin);
            let mut ctx = BlockRenderCtx {
                message_id: "q",
                code_index: 0,
                state: &state,
                theme: &theme,
                handler: &handler,
                bounds_sink: None,
            };
            let mut quote = render_block(&quote_blocks[0], "q", &mut ctx);
            let expected = theme.token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY);
            assert_eq!(quote.style().border_color, Some(expected));
            assert_ne!(expected, theme.color(colors::UI_STROKE_SECONDARY));
            let _ = quote.into_any_element();
        }
    }
}

#[test]
fn code_block_matches_desktop_padding_and_120px_expandable_cap() {
    assert_eq!(CODE_PAD_X_PX, 12.0);
    assert_eq!(CODE_PAD_Y_PX, 10.0);
    assert_eq!(CODE_LINE_HEIGHT_PX, 18.2);
    assert_eq!(CODE_COLLAPSED_MAX_HEIGHT_PX, 120.0);
    assert_eq!(CODE_OVERFLOW_THRESHOLD_PX, 121.0);
    assert_eq!(CODE_FADE_HEIGHT_PX, 28.0);
    assert_eq!(INLINE_CODE_LINE_HEIGHT_PX, 17.0);

    // 5 lines: 5 * 18.2 + 20 = 111px <= 121px (not capped).
    let five = "a\nb\nc\nd\ne";
    assert!((code_block_natural_height(five) - 111.0).abs() < 0.01);
    assert!(!code_block_overflows(five));

    // 6 lines: 6 * 18.2 + 20 = 129.2px > 121px (capped to 120px).
    let six = "a\nb\nc\nd\ne\nf";
    assert!((code_block_natural_height(six) - 129.2).abs() < 0.01);
    assert!(code_block_overflows(six));

    // 7-line rich-transcript Rust block: 7 * 18.2 + 20 = 147.4px -> capped to 120px.
    let seven = "1\n2\n3\n4\n5\n6\n7";
    assert!((code_block_natural_height(seven) - 147.4).abs() < 0.01);
    assert!(code_block_overflows(seven));

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let state = TranscriptState::default();
    for theme in [Theme::dark(), Theme::light()] {
        let mut short = render_code_block("short", five, &theme, &handler);
        assert_eq!(short.style().max_size.height, None);
        assert_eq!(short.style().overflow.y, Some(Overflow::Hidden));
        let _ = short.into_any_element();

        let mut tall = render_code_block("tall", seven, &theme, &handler);
        assert_eq!(
            tall.style().max_size.height,
            Some(px(CODE_COLLAPSED_MAX_HEIGHT_PX).into())
        );
        assert_eq!(tall.style().overflow.y, Some(Overflow::Hidden));
        let _ = tall.into_any_element();

        let mut chip = render_inline_node(
            &Inline::Code("is_visible_session()".into()),
            "ic",
            &state,
            &theme,
            &handler,
            None,
        );
        assert_eq!(
            chip.style().text.line_height,
            Some(px(INLINE_CODE_LINE_HEIGHT_PX).into())
        );
        assert_eq!(chip.style().padding.top, Some(px(1.0).into()));
        let _ = chip.into_any_element();
    }
}

#[test]
fn code_block_toggle_expands_collapses_and_hides_copy_at_rest() {
    let key0 = code_block_key("m1", 0);
    let key1 = code_block_key("m1", 1);
    assert_eq!(key0, "m1:code:0");
    assert_eq!(key1, "m1:code:1");

    let mut state = TranscriptState::default();
    assert!(!state.is_code_block_expanded(&key0));
    assert!(state.apply_action(&TranscriptAction::ToggleCodeBlock(key0.clone())));
    assert!(state.is_code_block_expanded(&key0));
    assert!(!state.is_code_block_expanded(&key1));
    assert!(state.apply_action(&TranscriptAction::ToggleCodeBlock(key0.clone())));
    assert!(!state.is_code_block_expanded(&key0));

    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let tall_code = "1\n2\n3\n4\n5\n6\n7\n8";
    let theme = Theme::dark();

    let mut collapsed =
        render_code_block_with_state("c", &key0, None, tall_code, false, &theme, &handler);
    assert_eq!(
        collapsed.style().max_size.height,
        Some(px(CODE_COLLAPSED_MAX_HEIGHT_PX).into())
    );
    let _ = collapsed.into_any_element();

    let mut expanded =
        render_code_block_with_state("c", &key0, None, tall_code, true, &theme, &handler);
    assert_eq!(expanded.style().max_size.height, None);
    let _ = expanded.into_any_element();

    let mut copy_btn = build_code_copy_button(
        "c",
        SharedString::new_static("c-code-group"),
        tall_code,
        &theme,
        &handler,
    );
    assert_eq!(copy_btn.style().visibility, Some(Visibility::Hidden));
    let _ = copy_btn.into_any_element();

    for is_expanded in [false, true] {
        let mut toggle = build_code_toggle_button("c", &key0, is_expanded, &theme, &handler);
        assert_eq!(toggle.style().mouse_cursor, Some(CursorStyle::PointingHand));
        let _ = toggle.into_any_element();
    }

    let md = "```rs\na\n```\n\n> ```rs\n> b\n> ```";
    let blocks = parse_markdown(md);
    let mut ctx = BlockRenderCtx {
        message_id: "m1",
        code_index: 0,
        state: &state,
        theme: &theme,
        handler: &handler,
        bounds_sink: None,
    };
    let _ = render_blocks_seq(&blocks, "msg-m1", &mut ctx).into_any_element();
    assert_eq!(ctx.code_index, 2);
}

fn flatten_inlines(inlines: &[Inline], out: &mut String) {
    use Inline as I;
    for node in inlines {
        match node {
            I::Text(t)
            | I::Code(t)
            | I::Math(t)
            | I::FootnoteRef(t)
            | I::Mention { text: t, .. } => out.push_str(t),
            I::Bold(xs) | I::Italic(xs) | I::Strikethrough(xs) => flatten_inlines(xs, out),
            I::Link { label, url } | I::Image { alt: label, url } => [label.as_str(), " ", url]
                .iter()
                .for_each(|s| out.push_str(s)),
            I::GitHubPr { url, .. } | I::LinearIssue { url, .. } => out.push_str(url),
        }
    }
}

#[test]
fn streaming_prefixes_never_panic_and_preserve_partial_content() {
    use std::time::Instant;

    let sample = "\
  \n# Streaming café 🚀

Text with **bold**, `code`, *italic*, $x^2$, and [docs](https://example.com).

| Col A | Col B |
| --- | --- |
| 日本語 | 42 |

$$
\\frac{1}{2} + \\alpha
$$

```rust
fn main() {
    println!(\"🚀 café 日本語\");
";
    let state = TranscriptState::default();
    let theme = Theme::dark();
    let mut ends: Vec<usize> = sample.char_indices().map(|(i, _)| i).collect();
    ends.push(sample.len());
    for end in ends {
        let prefix = &sample[..end];
        let blocks = parse_markdown(prefix);
        if prefix.trim().is_empty() {
            assert!(blocks.is_empty(), "expected empty for whitespace prefix");
        } else {
            assert!(!blocks.is_empty(), "dropped blocks for prefix: {prefix:?}");
        }
        let mut rendered = render_blocks(&blocks, "stream", &state, &theme, |_, _, _| {});
        assert_eq!(
            rendered.style().size.width,
            Some(gpui::relative(1.0).into())
        );
        let _ = rendered.into_any_element();
    }

    // Unclosed fenced code block renders as CodeBlock without dropping text.
    let fence = parse_markdown("```rust\nfn main() {");
    assert_eq!(
        fence,
        vec![Block::CodeBlock {
            lang: Some("rust".into()),
            code: "fn main() {".into(),
        }]
    );

    // Unclosed inline code, bold, and link preserve their text.
    for (input, needle) in [
        ("run `cargo test", "cargo test"),
        ("**important", "important"),
        ("[docs](https://example.com", "https://example.com"),
        ("emoji 🚀 & café \\", "🚀"),
    ] {
        let blocks = parse_markdown(input);
        assert_eq!(blocks.len(), 1, "input: {input:?}");
        let mut flat = String::new();
        if let Block::Paragraph(inlines) = &blocks[0] {
            flatten_inlines(inlines, &mut flat);
        }
        assert!(flat.contains(needle), "{input:?} -> {flat:?}");
    }

    // Unclosed table delimiter and row do not panic or drop headers.
    assert!(matches!(
        parse_markdown("| a | b |\n| -").as_slice(),
        [Block::Table { headers, rows }] if headers.len() == 2 && rows.is_empty()
    ));
    assert!(matches!(
        parse_markdown("| a | b |\n| - | - |\n| 1").as_slice(),
        [Block::Table { headers, rows }] if headers.len() == 2 && rows.len() == 1
    ));

    // Unclosed display math and trailing backslash render cleanly; deep nesting is bounded.
    assert_eq!(
        parse_markdown("$$\n\\frac{1}{2"),
        vec![Block::MathBlock("\\frac{1}{2".into())]
    );
    assert_eq!(render_latex_math("\\frac{1}{2"), "1/2");
    assert_eq!(render_latex_math("\\"), "\\");
    let _ = render_latex_math(&"^{".repeat(4_000));

    // 100 KB single-line inputs complete without quadratic stalls.
    let long_cases = [
        "a".repeat(100_000),
        "[".repeat(100_000),
        "[a]((".repeat(20_000),
        "*a ".repeat(34_000),
        "** ".repeat(34_000),
        "_a_b".repeat(25_000),
        "<https://".repeat(12_000),
        format!("https://example.com{}", ")".repeat(100_000)),
    ];
    for case in &long_cases {
        let started = Instant::now();
        let blocks = parse_markdown(case);
        assert!(!blocks.is_empty());
        assert!(
            started.elapsed().as_secs() < 5,
            "slow parse on {}B input: {:?}",
            case.len(),
            started.elapsed()
        );
    }
}

#[test]
fn inline_links_allow_only_http_and_https_schemes() {
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        for safe in [
            "https://example.com",
            "http://example.com/path",
            "HTTPS://EXAMPLE.COM",
        ] {
            let mut link = build_inline_link("ok", "Docs", safe, &theme, &handler);
            assert_eq!(link.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(link.style().text.color, Some(theme.primary()));
            assert!(link.style().text.underline.is_none());
            let _ = link.into_any_element();
        }
        for unsafe_url in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
            "https://",
            "https:///etc/passwd",
        ] {
            let mut link = build_inline_link("bad", "Label", unsafe_url, &theme, &handler);
            assert_eq!(link.style().mouse_cursor, None, "url: {unsafe_url}");
            assert_eq!(
                link.style().text.color,
                Some(theme.text_primary()),
                "url: {unsafe_url}"
            );
            assert!(link.style().text.underline.is_none(), "url: {unsafe_url}");
            let _ = link.into_any_element();
        }
    }
}

#[test]
fn parses_headings_lists_tables_and_rules() {
    let md = "\
# Title

- one
- two

3. third
4. fourth

| Name | Center | Value |
| :--- | :---: | ---: |
| a | b | 1 |

---

> quoted **bold**
";
    let blocks = parse_markdown(md);
    assert_eq!(blocks.len(), 6);
    assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
    assert!(matches!(blocks[1], Block::BulletList(ref items) if items.len() == 2));
    assert!(matches!(
        blocks[2],
        Block::OrderedList {
            start: 3,
            ref items
        } if items.len() == 2
    ));
    assert!(matches!(
        blocks[3],
        Block::Table {
            ref headers,
            ref rows
        } if headers.len() == 3 && rows.len() == 1
    ));
    assert_eq!(blocks[4], Block::Rule);
    assert!(matches!(blocks[5], Block::Blockquote(_)));
}

#[test]
fn skips_code_blocks_and_inline_code_while_parsing_real_links_and_math() {
    let md = "\
```rust
// acme/widget-app#999
let u = \"https://github.com/acme/widget/pull/999\";
```

Inline `https://github.com/acme/widget/pull/888` stays code, and `ENG-101` too.

See https://github.com/acme/widget/pull/252 and [ENG-418](https://linear.app/acme/issue/ENG-418/fix) with $x^2 + 1$ and $5 to $10.
";
    let blocks = parse_markdown(md);
    assert_eq!(blocks.len(), 3);
    match &blocks[0] {
        Block::CodeBlock { lang, code } => {
            assert_eq!(lang.as_deref(), Some("rust"));
            assert!(code.contains("acme/widget-app#999"));
            assert!(code.contains("pull/999"));
        }
        other => panic!("expected CodeBlock, got {other:?}"),
    }

    match &blocks[1] {
        Block::Paragraph(inlines) => {
            assert!(
                !inlines
                    .iter()
                    .any(|n| matches!(n, Inline::GitHubPr { .. } | Inline::LinearIssue { .. }))
            );
            assert!(inlines.iter().any(|n| matches!(
                n,
                Inline::Code(c) if c.contains("pull/888")
            )));
        }
        other => panic!("expected Paragraph, got {other:?}"),
    }

    match &blocks[2] {
        Block::Paragraph(inlines) => {
            assert!(inlines.iter().any(|n| matches!(
                n,
                Inline::GitHubPr {
                    owner,
                    repo,
                    number: 252,
                    ..
                } if owner == "acme" && repo == "widget"
            )));
            assert!(inlines.iter().any(|n| matches!(
                n,
                Inline::LinearIssue {
                    workspace,
                    identifier,
                    ..
                } if workspace == "acme" && identifier == "ENG-418"
            )));
            assert!(
                inlines
                    .iter()
                    .any(|n| matches!(n, Inline::Math(m) if m == "x^2 + 1"))
            );
            assert_eq!(
                inlines
                    .iter()
                    .filter(|n| matches!(n, Inline::Math(_)))
                    .count(),
                1
            );
        }
        other => panic!("expected Paragraph, got {other:?}"),
    }
}

#[test]
fn preserves_snake_case_and_parses_display_math() {
    use crate::markdown::parse_inlines;

    let inlines = parse_inlines("keep snake_case_ident and *italic* and **bold**");
    assert!(
        inlines
            .iter()
            .any(|n| matches!(n, Inline::Text(t) if t.contains("snake_case_ident")))
    );
    assert!(inlines.iter().any(|n| matches!(n, Inline::Italic(_))));
    assert!(inlines.iter().any(|n| matches!(n, Inline::Bold(_))));

    let blocks = parse_markdown("$$\n\\alpha + \\beta\n$$");
    assert_eq!(blocks, vec![Block::MathBlock(r"\alpha + \beta".into())]);
}

#[test]
fn portal_519585b_markdown_styles_match_typography_code_table_and_rule() {
    use gpui::FontWeight;

    assert_eq!(Theme::weight_display(), FontWeight(400.0));
    assert_eq!(Theme::weight_regular(), FontWeight(500.0));
    assert_eq!(Theme::weight_medium(), FontWeight(600.0));

    let state = TranscriptState::default();
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut root = render_blocks(&[], "empty", &state, &theme, |_, _, _| {});
        assert_eq!(root.style().text.font_weight, Some(Theme::weight_regular()));
        let _ = root.into_any_element();

        let mut chip = render_inline_node(
            &Inline::Code("Contents/Helpers/node".into()),
            "ic",
            &state,
            &theme,
            &handler,
            None,
        );
        assert_eq!(chip.style().text.font_weight, Some(Theme::weight_display()));
        assert_eq!(chip.style().text.font_size, Some(px(12.6).into()));
        assert_eq!(
            chip.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CONTROL).into())
        );
        let _ = chip.into_any_element();

        let mut body = build_code_body("cb", Some("rust"), "let x = 1;", false, &theme);
        assert_eq!(body.style().text.font_weight, Some(Theme::weight_display()));
        assert_eq!(body.style().text.font_family, Some(FONT_MONO.into()));
        let _ = body.into_any_element();

        let mut blank_code = render_code_block("blank", "   \n  ", &theme, &handler);
        assert_eq!(blank_code.style().background, None);
        let _ = blank_code.into_any_element();

        let mut copy_btn = code_copy_plate("c", &theme);
        assert_eq!(copy_btn.style().size.height, Some(px(20.0).into()));
        assert_eq!(copy_btn.style().padding.left, Some(px(4.0).into()));
        assert_eq!(
            copy_btn.style().corner_radii.top_left,
            Some(px(radius::RADIUS_MD).into())
        );
        assert_eq!(copy_btn.style().text.color, Some(theme.text_tertiary()));
        let _ = copy_btn.into_any_element();

        use markdown_table as mt;
        let tctx = mt::TableRenderCtx::new(&state, &theme, &handler, None);
        let hdrs = [
            vec![Inline::Text("A".into())],
            vec![Inline::Text("B".into())],
        ];
        let mut table = mt::render_table("t", &hdrs, &[], tctx);
        assert_eq!(
            table.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_SURFACE).into())
        );
        let _ = table.into_any_element();
        let trk = mt::ColTrack {
            min_w: 28.0,
            max_w: 28.0,
            grow: 1.0,
        };
        let val = [Inline::Text("v".into())];
        let mut cell = mt::render_table_cell("td", &val, trk, mt::TableAlign::None, false, tctx);
        assert_eq!(cell.style().border_widths.left, None);
        let _ = cell.into_any_element();

        let mut list = render_list(
            "ul",
            None,
            &[ListItem::inline(vec![Inline::Text("one".into())])],
            &state,
            &theme,
            &handler,
            None,
        );
        assert_eq!(list.style().padding.left, Some(px(0.0).into()));
        assert_eq!(list.style().gap.height, Some(px(2.0).into()));
        assert_eq!(list.style().text.font_weight, Some(Theme::weight_regular()));
        let _ = list.into_any_element();

        let mut ctx = BlockRenderCtx {
            message_id: "r",
            code_index: 0,
            state: &state,
            theme: &theme,
            handler: &handler,
            bounds_sink: None,
        };
        let mut rule = render_block(&Block::Rule, "r", &mut ctx);
        assert_eq!(rule.style().size.height, None);
        assert_eq!(rule.style().border_widths.top, None);
        let _ = rule.into_any_element();
    }
}

#[test]
fn markdown_parser_handles_emphasis_backticks_math_currency_crlf_and_tables() {
    use crate::markdown::parse_inlines;

    // Inline code containing `**` does not prematurely close outer bold.
    assert_eq!(
        parse_inlines("**see `a**b` end**"),
        vec![Inline::Bold(vec![
            Inline::Text("see ".into()),
            Inline::Code("a**b".into()),
            Inline::Text(" end".into()),
        ])]
    );

    // Triple emphasis and trailing italic inside bold keep nesting; adjacent stays separate.
    assert_eq!(
        parse_inlines("***hi***"),
        vec![Inline::Bold(vec![Inline::Italic(vec![Inline::Text(
            "hi".into()
        )])])]
    );
    assert_eq!(
        parse_inlines("**a *b***"),
        vec![Inline::Bold(vec![
            Inline::Text("a ".into()),
            Inline::Italic(vec![Inline::Text("b".into())]),
        ])]
    );
    assert_eq!(
        parse_inlines("**bold***italic*"),
        vec![
            Inline::Bold(vec![Inline::Text("bold".into())]),
            Inline::Italic(vec![Inline::Text("italic".into())]),
        ]
    );

    // Nested backticks, identifier double-underscores, and bare URL stopping at `*`.
    assert_eq!(parse_inlines("`` `x` ``"), vec![Inline::Code("`x`".into())]);
    assert_eq!(
        parse_inlines("foo__init__"),
        vec![Inline::Text("foo__init__".into())]
    );
    assert_eq!(
        parse_inlines("https://example.com*"),
        vec![
            Inline::Link {
                label: "https://example.com".into(),
                url: "https://example.com".into(),
            },
            Inline::Text("*".into()),
        ]
    );

    // Inline `$$...$$`, numeric math, and currency-vs-math collisions.
    assert_eq!(
        parse_inlines("A $$x + 1$$ B"),
        vec![
            Inline::Text("A ".into()),
            Inline::Math("x + 1".into()),
            Inline::Text(" B".into()),
        ]
    );
    assert_eq!(
        parse_inlines("Cost: $100-$x$ and $4\\in A$ and $$50"),
        vec![
            Inline::Text("Cost: $100-".into()),
            Inline::Math("x".into()),
            Inline::Text(" and ".into()),
            Inline::Math("4\\in A".into()),
            Inline::Text(" and $$50".into()),
        ]
    );
    assert_eq!(
        parse_markdown("Line 1\r\n$$100\r\n\r\n- **bold** item\r\n"),
        vec![
            Block::Paragraph(vec![Inline::Text("Line 1\n$$100".into())]),
            Block::BulletList(vec![ListItem::inline(vec![
                Inline::Bold(vec![Inline::Text("bold".into())]),
                Inline::Text(" item".into()),
            ])]),
        ]
    );

    // Table pipes inside inline code and escaped `\|` stay inside their cells.
    assert_eq!(
        parse_markdown("| A | B |\r\n| --- | --- |\r\n| `x | y` | p \\| q |"),
        vec![Block::Table {
            headers: vec![
                vec![Inline::Text("A".into())],
                vec![Inline::Text("B".into())],
            ],
            rows: vec![vec![
                vec![Inline::Code("x | y".into())],
                vec![Inline::Text("p | q".into())],
            ]],
        }]
    );

    // Unclosed `$$` spam stays bounded without dropping text.
    let spam = "$$ ".repeat(20_000);
    assert!(!parse_markdown(&spam).is_empty());
}

#[test]
fn sparse_wide_table_renders_in_linear_time_without_quadratic_padding() {
    use std::time::Instant;

    let cols = 10_000;
    let rows = 10_000;
    let mut md = String::with_capacity(cols + rows * 2 + 16);
    for _ in 0..cols {
        md.push('|');
    }
    md.push_str("\n| -\n");
    for _ in 0..rows {
        md.push_str("|\n");
    }

    let blocks = parse_markdown(&md);
    assert!(matches!(
        blocks.as_slice(),
        [Block::Table { headers, rows: body }] if headers.len() == cols - 1 && body.len() == rows
    ));

    let state = TranscriptState::default();
    let theme = Theme::dark();
    let started = Instant::now();
    let _ = render_blocks(&blocks, "wide", &state, &theme, |_, _, _| {}).into_any_element();
    assert!(
        started.elapsed().as_secs() < 5,
        "sparse wide table took {:?}",
        started.elapsed()
    );

    // Empty headers, empty rows, short rows, and excess body cells all render without panicking.
    let handler: ActionHandler = Rc::new(|_, _, _| {});
    let t = |s: &str| vec![Inline::Text(s.into())];
    let ragged = vec![
        vec![],
        vec![t("1")],
        vec![t("1"), t("2"), t("3"), t("extra")],
    ];
    let tctx = markdown_table::TableRenderCtx::new(&state, &theme, &handler, None);
    for (id, hdrs, body) in [
        ("t-empty", vec![], vec![]),
        ("t-no-hdr", vec![], vec![vec![], vec![t("a")]]),
        ("t-ragged", vec![t("A"), t("B"), t("C")], ragged),
    ] {
        let _ = markdown_table::render_table(id, &hdrs, &body, tctx).into_any_element();
    }
}

#[test]
fn inline_link_tokens_split_medial_hyphens_and_preserve_bytes() {
    for s in ["docs", "-flag", "--flag", "end-", "---", "a-\u{00a0}b"] {
        assert_eq!(split_inline_link_tokens(s), [s]);
    }
    let cases: &[(&str, &[&str])] = &[
        ("", &[]),
        ("sample-design-note", &["sample-", "design-", "note"]),
        ("a--b", &["a--", "b"]),
        ("-a-b", &["-a-", "b"]),
        ("a- b", &["a- ", "b"]),
        ("a - b", &["a ", "- ", "b"]),
        ("read the-docs", &["read ", "the-", "docs"]),
        ("café-🚀-日本語", &["café-", "🚀-", "日本語"]),
    ];
    for &(input, expected) in cases {
        let got = split_inline_link_tokens(input);
        assert_eq!(got, expected, "input={input:?}");
        assert_eq!(got.concat(), input, "roundtrip={input:?}");
    }
    let (h, s): (ActionHandler, _) = (Rc::new(|_, _, _| {}), TranscriptState::default());
    let inlines = [
        ("sample-design-note", "https://ex.test/note"),
        ("bad-link", "javascript:alert(1)"),
        ("PR-7", "https://github.com/acme/widget/pull/7"),
        ("ENG-7", "https://linear.app/acme/issue/ENG-7/fix"),
        ("", "https://example.com"),
    ]
    .map(|(l, u)| Inline::Link {
        label: l.into(),
        url: u.into(),
    });
    let mut row = render_inlines(&inlines, "lk", &s, &Theme::dark(), &h, None);
    assert_eq!(row.style().flex_wrap, Some(gpui::FlexWrap::Wrap));
    let _ = row.into_any_element();
}
