use std::sync::Arc;

use gpui::{
    Bounds, Display, GridTemplate, GridTemplateMinSize, IntoElement, Styled, point, px, size,
};
use wings_ui::Theme;

use super::{
    MAX_MATH_INPUT_BYTES, MAX_MATH_NODES, MathNode, MathTextStyle, RenderCtx, atomic_math_spans,
    has_rich_structure, height_tier, parse_latex_math, render_inline_math, render_math_block,
    render_matrix_grid,
};
use crate::math::render_latex_math;
use crate::model::ReplyToAuthor;
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBlockId, SelectionPoint, SpanMetric, TranscriptSelection,
    take_binding, with_message_scope, with_transcript_selection,
};

#[test]
fn parses_fractions_roots_scripts_limits_accents_and_matrices() {
    // Fraction
    let frac = parse_latex_math(r"\frac{a + b}{c - 1}");
    assert!(matches!(
        frac.as_slice(),
        [MathNode::Frac {
            has_bar: true,
            display: None,
            ..
        }]
    ));
    assert!(has_rich_structure(&frac));
    assert_eq!(height_tier(&frac, true), 1);

    // Binomial
    let binom = parse_latex_math(r"\binom{n}{k}");
    assert!(matches!(
        binom.as_slice(),
        [MathNode::Delim { open, close, body }]
            if open == "(" && close == ")"
                && matches!(body.as_slice(), [MathNode::Frac { has_bar: false, .. }])
    ));

    // Nth root and square root
    let root = parse_latex_math(r"\sqrt[3]{x + 1}");
    assert!(matches!(
        root.as_slice(),
        [MathNode::Sqrt { index: Some(_), radicand }] if !radicand.is_empty()
    ));
    let sq = parse_latex_math(r"\sqrt{x}");
    assert!(matches!(
        sq.as_slice(),
        [MathNode::Sqrt { index: None, .. }]
    ));

    // Both sub and sup in either order plus prime
    let both_a = parse_latex_math(r"x_i^{\alpha + 1}");
    let both_b = parse_latex_math(r"x^{\alpha + 1}_i");
    assert_eq!(both_a, both_b);
    assert!(matches!(
        both_a.as_slice(),
        [MathNode::Script {
            sub: Some(_),
            sup: Some(_),
            limits: None,
            ..
        }]
    ));
    let prime = parse_latex_math("f'(x)");
    assert!(matches!(
        prime.first(),
        Some(MathNode::Script { sup: Some(hi), sub: None, .. })
            if matches!(hi.as_slice(), [MathNode::Text { text, .. }] if text == "′")
    ));

    // Limit operator stacks in display mode; integral stays side-scripted unless \limits.
    let sum = parse_latex_math(r"\sum_{i=1}^{n} i");
    assert!(matches!(
        sum.first(),
        Some(MathNode::Script {
            limits: Some(true),
            ..
        })
    ));
    let int_default = parse_latex_math(r"\int_0^\infty e^{-x}");
    assert!(matches!(
        int_default.first(),
        Some(MathNode::Script { limits: None, .. })
    ));
    let int_limits = parse_latex_math(r"\int\limits_0^1 x");
    assert!(matches!(
        int_limits.first(),
        Some(MathNode::Script {
            limits: Some(true),
            ..
        })
    ));

    // Accents, overline, underline, over/underset
    assert!(matches!(
        parse_latex_math(r"\overline{AB}").as_slice(),
        [MathNode::OverUnder {
            over_bar: true,
            under_bar: false,
            ..
        }]
    ));
    assert!(matches!(
        parse_latex_math(r"\underline{x}").as_slice(),
        [MathNode::OverUnder {
            over_bar: false,
            under_bar: true,
            ..
        }]
    ));
    assert!(matches!(
        parse_latex_math(r"\hat{x}").as_slice(),
        [MathNode::OverUnder { over: Some(_), .. }]
    ));
    assert!(matches!(
        parse_latex_math(r"\overset{a}{b}").as_slice(),
        [MathNode::OverUnder { over: Some(_), .. }]
    ));
    assert!(matches!(
        parse_latex_math(r"\underset{a}{b}").as_slice(),
        [MathNode::OverUnder { under: Some(_), .. }]
    ));

    // Delimiters and stretched matrix
    let delim = parse_latex_math(r"\left[\frac{a}{b}\right]");
    assert!(matches!(
        delim.as_slice(),
        [MathNode::Delim { open, close, .. }] if open == "[" && close == "]"
    ));
    let mat = parse_latex_math(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}");
    assert!(matches!(
        mat.as_slice(),
        [MathNode::Matrix { open, close, rows, align_left: false }]
            if open == "(" && close == ")" && rows.len() == 2 && rows[0].len() == 2
    ));
    assert_eq!(height_tier(&mat, true), 2);
    let cases = parse_latex_math(r"\begin{cases} 1 & x > 0 \\ 0 & x \le 0 \end{cases}");
    assert!(matches!(
        cases.as_slice(),
        [MathNode::Matrix { open, close, align_left: true, rows }]
            if open == "{" && close.is_empty() && rows.len() == 2
    ));

    // Upright functions vs italic variables vs blackboard/script
    let sin_x = parse_latex_math(r"\sin x");
    assert!(matches!(
        sin_x.as_slice(),
        [
            MathNode::Text { text: f, style: MathTextStyle::Normal },
            MathNode::Text { text: v, style: MathTextStyle::Italic },
        ] if f == "sin" && v == "x"
    ));
    let bb = parse_latex_math(r"\mathbb{RNZQC} \mathcal{OB}");
    assert!(format!("{bb:?}").contains("ℝℕℤℚℂ"));
    assert!(format!("{bb:?}").contains('ℬ'));
}

#[test]
fn handles_unary_minus_multiline_unclosed_and_size_caps() {
    // Unary minus has no leading Space; binary minus gets Space on both sides.
    let unary = parse_latex_math("-x");
    assert!(matches!(
        unary.as_slice(),
        [MathNode::Text { text, .. }, MathNode::Text { text: v, .. }] if text == "−" && v == "x"
    ));
    let binary = parse_latex_math("a - b");
    assert_eq!(binary.len(), 5);

    // Multi-line equations split on `\\`.
    let lines = parse_latex_math(r"a = 1 \\ b = 2");
    assert!(matches!(lines.as_slice(), [MathNode::Lines(ls)] if ls.len() == 2));

    // Unclosed `\left`, `\begin`, and `{` degrade gracefully without panicking.
    assert!(!parse_latex_math(r"\left( x + 1").is_empty());
    assert!(!parse_latex_math(r"\begin{pmatrix} 1 & 2").is_empty());
    assert!(!parse_latex_math(r"\frac{1}{2").is_empty());

    // Deeply nested and oversized inputs stay bounded and valid UTF-8.
    let deep = "{".repeat(128) + "x" + &"}".repeat(128);
    assert!(!parse_latex_math(&deep).is_empty());
    let wide = "x + ".repeat(MAX_MATH_NODES);
    let parsed_wide = parse_latex_math(&wide);
    assert!(parsed_wide.len() <= MAX_MATH_NODES + 4);
    let huge = "α".repeat(MAX_MATH_INPUT_BYTES);
    let parsed_huge = parse_latex_math(&huge);
    assert_eq!(parsed_huge.len(), 1);
}

#[test]
fn renders_block_and_inline_math_in_both_themes() {
    let samples = [
        "x + 1",
        r"x = \frac{-b \pm \sqrt{b^2 - 4ac}}{2a}",
        r"\sum_{i=1}^{n} x_i^2",
        r"\begin{bmatrix} 1 & 0 \\ 0 & 1 \end{bmatrix}",
        r"\left\| \vec{v} \right\|",
    ];
    for theme in [Theme::dark(), Theme::light()] {
        for (i, expr) in samples.iter().enumerate() {
            let mut blk = render_math_block(&format!("m-{i}"), expr, &theme);
            assert_eq!(blk.style().background, None, "display math is unboxed");
            assert_eq!(
                blk.style().border_widths.top,
                None,
                "display math has no border"
            );
            let mut inl = render_inline_math(expr, &theme);
            assert_eq!(inl.style().background, None, "inline math is unboxed");
            assert_eq!(
                inl.style().border_widths.top,
                None,
                "inline math has no border"
            );
            let _ = (blk.into_any_element(), inl.into_any_element());
        }
    }
}

#[test]
fn budget_exhaustion_falls_back_once_for_huge_matrix_and_keeps_later_lines() {
    // 3,000-cell matrix fits under MAX_MATH_INPUT_BYTES but exceeds MAX_MATH_NODES.
    let matrix = format!(
        r"\begin{{matrix}}{}\end{{matrix}}",
        vec!["a"; 3000].join("&")
    );
    assert!(matrix.len() <= MAX_MATH_INPUT_BYTES);
    let parsed_matrix = parse_latex_math(&matrix);
    assert_eq!(parsed_matrix.len(), 1);
    assert!(matches!(
        parsed_matrix.as_slice(),
        [MathNode::Text {
            style: MathTextStyle::Normal,
            ..
        }]
    ));
    assert!(!has_rich_structure(&parsed_matrix));

    // 3,000 empty matrix cells also stay bounded to one fallback node.
    let empty_matrix = format!(r"\begin{{matrix}}{}\end{{matrix}}", "&".repeat(2999));
    assert_eq!(parse_latex_math(&empty_matrix).len(), 1);

    // 2,048 `x` characters followed by `\\ y` must not drop `y`.
    let multiline = format!(r"{} \\ y", "x".repeat(MAX_MATH_NODES));
    assert!(multiline.len() <= MAX_MATH_INPUT_BYTES);
    let parsed_multiline = parse_latex_math(&multiline);
    assert_eq!(parsed_multiline.len(), 1);
    let [MathNode::Text { text, .. }] = parsed_multiline.as_slice() else {
        panic!("expected single plain fallback node");
    };
    assert!(text.contains('y'), "later line was dropped: {text:?}");
    assert_eq!(text.matches('x').count(), MAX_MATH_NODES);

    // Exact budget boundary parses cleanly; one past falls back once.
    assert_eq!(
        parse_latex_math(&"x".repeat(MAX_MATH_NODES)).len(),
        MAX_MATH_NODES
    );
    assert_eq!(parse_latex_math(&"x".repeat(MAX_MATH_NODES + 1)).len(), 1);
}

#[test]
fn rich_display_math_uses_single_selection_binding_and_copies_as_a_over_b() {
    let theme = Theme::dark();
    let sel = TranscriptSelection::default();
    let (after_frac, after_mat, after_inline) =
        with_transcript_selection(&sel, theme.text_primary(), || {
            with_message_scope(0, "m1", ReplyToAuthor::Assistant, true, true, || {
                let _ = render_math_block("m-frac", r"\frac{a}{b}", &theme);
                let s1 = take_binding().expect("after frac").id.block_seq;
                let _ = render_math_block("m-mat", r"\begin{matrix}1&2\\3&4\end{matrix}", &theme);
                let s2 = take_binding().expect("after mat").id.block_seq;
                let _ = render_inline_math(r"\frac{a}{b}", &theme);
                let s3 = take_binding().expect("after inline").id.block_seq;
                (s1, s2, s3)
            })
        });
    assert_eq!(after_frac, 1);
    assert_eq!(after_mat, 3);
    assert_eq!(after_inline, 4);

    let copy = render_latex_math(r"\frac{a}{b}");
    assert_eq!(copy, "a/b");
    let rect = Bounds::new(point(px(0.0), px(20.0)), size(px(40.0), px(30.0)));
    let spans = atomic_math_spans(&copy, rect, rect);
    assert_eq!(spans.len(), 1);
    assert!(matches!(spans[0].metric, SpanMetric::Atomic));
    assert_eq!(spans[0].text_range, 0..copy.len());

    let reg = TranscriptSelection::default();
    reg.begin_prepaint(Bounds::new(
        point(px(0.0), px(0.0)),
        size(px(200.0), px(200.0)),
    ));
    let mk = |seq: u32, text: &str, y: f32| {
        let b = Bounds::new(point(px(0.0), px(y)), size(px(40.0), px(20.0)));
        SelectableBlock {
            id: SelectionBlockId {
                msg_idx: 0,
                block_seq: seq,
            },
            msg_idx: 0,
            msg_id: Arc::from("m1"),
            author: ReplyToAuthor::Assistant,
            can_reply: true,
            is_reply_content: true,
            kind: BlockKind::Flow,
            text: Arc::from(text),
            bounds: b,
            clip_mask: Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(200.0))),
            hitbox: None,
            spans: atomic_math_spans(text, b, b),
            links: Vec::new(),
        }
    };
    reg.register_block(mk(0, &copy, 20.0), false);
    reg.seal_prepaint();
    {
        let mut inner = reg.0.borrow_mut();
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
                block_seq: 0,
            },
            msg_id: Arc::from("m1"),
            byte: copy.len(),
        });
    }
    assert_eq!(reg.selected_text(&[]), "a/b");
}

#[test]
fn matrix_layout_uses_shared_grid_columns() {
    let theme = Theme::dark();
    let ctx = RenderCtx {
        theme: &theme,
        size: 14.0,
        display: true,
        tight_lh: false,
    };
    let parsed = parse_latex_math(r"\begin{matrix}10000&1\\1&10000\end{matrix}");
    let [MathNode::Matrix { rows, .. }] = parsed.as_slice() else {
        panic!("expected matrix");
    };
    let mut grid = render_matrix_grid(rows, false, false, ctx);
    assert_eq!(grid.style().display, Some(Display::Grid));
    assert_eq!(
        grid.style().grid_cols,
        Some(GridTemplate {
            repeat: 2,
            min_size: GridTemplateMinSize::MinContent,
        })
    );
    assert_eq!(grid.style().gap.width, Some(px(10.0).into()));
    assert_eq!(grid.style().gap.height, Some(px(4.0).into()));

    let ragged = parse_latex_math(r"\begin{matrix}a&b\\c&d&e\end{matrix}");
    let [MathNode::Matrix { rows: rrows, .. }] = ragged.as_slice() else {
        panic!("expected ragged matrix");
    };
    let mut rgrid = render_matrix_grid(rrows, true, false, ctx);
    assert_eq!(
        rgrid.style().grid_cols,
        Some(GridTemplate {
            repeat: 3,
            min_size: GridTemplateMinSize::MinContent,
        })
    );
    assert!(
        render_matrix_grid(&[], false, false, ctx)
            .style()
            .grid_cols
            .is_none()
    );
}

#[test]
fn katex_fonts_greek_case_margins_and_search_copy_stay_aligned() {
    use gpui::{FontStyle, FontWeight, SharedString};

    let theme = Theme::dark();
    let disp = RenderCtx {
        theme: &theme,
        size: 14.0 * super::KATEX_SCALE,
        display: true,
        tight_lh: false,
    };
    let inl = RenderCtx {
        display: false,
        ..disp
    };

    let fam = |text: &str, style: MathTextStyle, ctx: RenderCtx<'_>| {
        let mut d = super::render_leaf_div(text, style, ctx);
        (
            d.style().text.font_family.clone(),
            d.style().text.font_style,
            d.style().text.font_weight,
        )
    };
    assert_eq!(
        fam("=", MathTextStyle::Normal, disp),
        (
            Some(SharedString::from("KaTeX_Main")),
            Some(FontStyle::Normal),
            Some(FontWeight::NORMAL)
        )
    );
    assert_eq!(
        fam("x", MathTextStyle::Italic, disp),
        (
            Some(SharedString::from("KaTeX_Math")),
            Some(FontStyle::Italic),
            Some(FontWeight::NORMAL)
        )
    );
    assert_eq!(
        fam("v", MathTextStyle::Bold, disp),
        (
            Some(SharedString::from("KaTeX_Main")),
            Some(FontStyle::Normal),
            Some(FontWeight::BOLD)
        )
    );
    assert_eq!(
        fam("α", MathTextStyle::BoldItalic, disp),
        (
            Some(SharedString::from("KaTeX_Math")),
            Some(FontStyle::Italic),
            Some(FontWeight::BOLD)
        )
    );
    assert_eq!(
        fam("ℝ", MathTextStyle::Normal, disp),
        (
            Some(SharedString::from("KaTeX_AMS")),
            Some(FontStyle::Normal),
            Some(FontWeight::NORMAL)
        )
    );
    assert_eq!(
        fam("∫", MathTextStyle::LargeOp, disp).0,
        Some(SharedString::from("KaTeX_Size2"))
    );
    assert_eq!(
        fam("∫", MathTextStyle::LargeOp, inl).0,
        Some(SharedString::from("KaTeX_Size1"))
    );
    assert_eq!(
        fam("id", MathTextStyle::Mono, disp).0,
        Some(SharedString::from(wings_ui::theme::FONT_MONO))
    );

    // Lowercase Greek uses italic (KaTeX_Math); uppercase stays upright (KaTeX_Main).
    let greek = parse_latex_math(r"\alpha \omega \Gamma \Omega");
    let styles: Vec<(&str, MathTextStyle)> = greek
        .iter()
        .filter_map(|n| match n {
            MathNode::Text { text, style } => Some((text.as_str(), *style)),
            _ => None,
        })
        .collect();
    assert!(styles.contains(&("α", MathTextStyle::Italic)));
    assert!(styles.contains(&("ω", MathTextStyle::Italic)));
    assert!(styles.contains(&("Γ", MathTextStyle::Normal)));
    assert!(styles.contains(&("Ω", MathTextStyle::Normal)));

    // Display math keeps KaTeX's 1em (14px) top and bottom margins.
    assert_eq!(
        crate::markdown_render::block_vertical_margins(&crate::markdown::Block::MathBlock(
            "E = mc^2".into()
        )),
        (14.0, 14.0)
    );

    // Simple display math still wraps selection binding for copy, and find locates math text.
    let sel = TranscriptSelection::default();
    let msg = crate::model::TranscriptMessage {
        id: "m-math".into(),
        role: crate::model::MessageRole::Assistant,
        content: "Energy $E = mc^2$ and:\n\n$$\nE = mc^2\n$$".into(),
        ..Default::default()
    };
    let searchable = crate::find::message_searchable_text(&msg);
    assert!(searchable.contains("mc^2"), "searchable={searchable:?}");
    assert_eq!(crate::find::search_messages(&[msg], "mc^2").len(), 2);
    let seq_after = with_transcript_selection(&sel, theme.text_primary(), || {
        with_message_scope(0, "m-math", ReplyToAuthor::Assistant, true, true, || {
            let _ = render_math_block("m-math", "E = mc^2", &theme);
            take_binding().expect("after simple math").id.block_seq
        })
    });
    assert_eq!(
        seq_after, 1,
        "simple display math must register a selection block"
    );
}

#[test]
fn scripts_omit_binary_relation_spaces_and_ams_symbols_route_correctly() {
    // 1e: no extra spaces around '=' or '+' inside scripts, while top-level keeps them.
    let sum_ast = parse_latex_math(r"\sum_{i=1}^{n+1} i = k");
    let MathNode::Script {
        sub: Some(sub),
        sup: Some(sup),
        ..
    } = &sum_ast[0]
    else {
        panic!("expected sum script: {sum_ast:?}");
    };
    assert!(
        !sub.iter().any(|n| matches!(n, MathNode::Space(_))),
        "subscript i=1 must not contain auto spaces: {sub:?}"
    );
    assert!(
        !sup.iter().any(|n| matches!(n, MathNode::Space(_))),
        "superscript n+1 must not contain auto spaces: {sup:?}"
    );
    assert!(
        sum_ast.iter().any(|n| matches!(n, MathNode::Space(_))),
        "top-level i = k must keep binary/relation spacing: {sum_ast:?}"
    );
    // Explicit \, inside scripts is still preserved.
    let explicit = parse_latex_math(r"x_{a\,b}");
    let MathNode::Script { sub: Some(sub), .. } = &explicit[0] else {
        panic!("expected script: {explicit:?}");
    };
    assert!(sub.iter().any(|n| matches!(n, MathNode::Space(_))));

    // 1d: symbols outside KaTeX_Main route to KaTeX_AMS / KaTeX_Size1 instead of fallback.
    let theme = Theme::dark();
    let disp = RenderCtx {
        theme: &theme,
        size: 16.94,
        display: true,
        tight_lh: false,
    };
    for sym in ["⊊", "⊋", "∴", "∵", "□"] {
        let mut el = super::render_leaf_div(sym, MathTextStyle::Normal, disp);
        assert_eq!(
            el.style().text.font_family.as_ref().map(|s| s.as_ref()),
            Some("KaTeX_AMS"),
            "{sym} must use KaTeX_AMS"
        );
    }
    let mut norm = super::render_leaf_div("‖", MathTextStyle::Normal, disp);
    assert_eq!(
        norm.style().text.font_family.as_ref().map(|s| s.as_ref()),
        Some("KaTeX_Size1"),
        "‖ must use KaTeX_Size1"
    );

    // 1d: ≠ and ∉ are composed in KaTeX_Main (no fallback font).
    for composed in ["≠", "∉"] {
        let mut el = super::render_leaf_div(composed, MathTextStyle::Normal, disp);
        assert_eq!(
            el.style().text.font_family.as_ref().map(|s| s.as_ref()),
            Some("KaTeX_Main"),
            "{composed} must compose in KaTeX_Main"
        );
    }

    // 1b: ∫/∬/∮ default to side limits; \limits stacks them.
    for src in [r"\int_0^1 x", r"\iint_D f", r"\oint_C g"] {
        let ast = parse_latex_math(src);
        let MathNode::Script { limits, .. } = &ast[0] else {
            panic!("expected script for {src}: {ast:?}");
        };
        assert_eq!(*limits, None, "{src} defaults to side limits");
    }
    let lim = parse_latex_math(r"\int\limits_0^1 x");
    let MathNode::Script { limits, .. } = &lim[0] else {
        panic!("expected script: {lim:?}");
    };
    assert_eq!(*limits, Some(true));

    // Invalid / streaming formulas fall back to muted raw source text.
    assert!(super::metrics::has_invalid_structure(r"\frac{1"));
    assert!(super::metrics::has_invalid_structure(r"\begin{cases} a"));
    assert!(!super::metrics::has_invalid_structure(r"\frac{a+b}{c}"));
    let mut bad = render_math_block("bad", r"\frac{1", &theme);
    assert_eq!(bad.style().text.color, Some(theme.text_muted()));

    // Extra constructs render cleanly in both themes without panicking.
    let light = Theme::light();
    for expr in [
        r"\frac{1}{1+\frac{1}{x}}",
        r"\binom{n}{k}",
        r"\begin{cases} x & x \ge 0 \\ -x & x < 0 \end{cases}",
        r"\begin{aligned} a &= b + c \\ d &= e \end{aligned}",
        r"\hat x + \vec v + \overline{x+y} + \overbrace{a+b}",
        r"\lvert x \rvert + \lVert y \rVert",
    ] {
        let _ = render_math_block("ext", expr, &theme);
        let _ = render_math_block("ext-l", expr, &light);
    }
}

#[test]
fn unknown_command_keeps_backslash_in_copy_and_uses_muted_error_style() {
    assert_eq!(render_latex_math(r"\unknowncmd + 1"), r"\unknowncmd + 1");
    assert_eq!(render_latex_math(r"\sin x + \cos y"), "sin x + cos y");
    assert_eq!(render_latex_math(r"\{a, b\}"), "{a, b}");
    assert_eq!(
        crate::selection_overlay::flatten_inline_plain(&crate::markdown::parse_inlines(
            r"$\unknowncmd + 1$"
        )),
        r"\unknowncmd + 1"
    );
    let ast = parse_latex_math(r"\unknowncmd + 1");
    let first = ast.first().expect("first node");
    assert_eq!(
        first,
        &MathNode::Text {
            text: r"\unknowncmd".into(),
            style: MathTextStyle::Error,
        }
    );
    let theme = Theme::dark();
    let disp = RenderCtx {
        theme: &theme,
        size: 16.94,
        display: true,
        tight_lh: false,
    };
    let mut el = super::render_leaf_div(r"\unknowncmd", MathTextStyle::Error, disp);
    assert_eq!(el.style().text.color, Some(theme.text_muted()));
}
