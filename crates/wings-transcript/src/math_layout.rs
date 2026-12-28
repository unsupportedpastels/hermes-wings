//! Native GPUI flex layout renderer for parsed LaTeX [`MathNode`] trees.
//!
//! Renders stacked fractions, radical overbars, super/subscripts, display-mode operator
//! limits, accents/overlines, stretched delimiters, and matrices using theme tokens only
//! (zero external math crate, zero SVG, zero `.absolute()`).

#[path = "math_metrics.rs"]
mod metrics;
#[path = "math_parse.rs"]
pub(super) mod parse;
#[path = "math_select.rs"]
mod select;

use metrics::{
    KATEX_AMS, KATEX_MAIN, KATEX_MATH, KATEX_SIZE1, KATEX_SIZE2, blackboard_ascii,
    has_invalid_structure, height_tier, is_ams_symbol, is_integral_str, katex_size_font,
    sqrt_metrics, sqrt_tier,
};
#[cfg(test)]
use select::atomic_math_spans;
use select::wrap_selectable_math;

#[cfg(test)]
use parse::{MAX_MATH_INPUT_BYTES, MAX_MATH_NODES};
pub use parse::{MathNode, MathSpace, MathTextStyle, parse_latex_math};
use wings_ui::scale::{chat, px};

use gpui::{
    AnyElement, Div, ElementId, FontStyle, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use super::render_latex_math;

const MIN_FONT_SIZE_PX: f32 = 9.0;
/// Matches KaTeX CSS `.katex { font-size: 1.21em; }` (`14px * 1.21 = 16.94px`).
pub(crate) const KATEX_SCALE: f32 = 1.21;
/// Matches KaTeX CSS `.katex { line-height: 1.2; }` (`16.94px * 1.2 = 20.328px`).
const KATEX_LINE_HEIGHT: f32 = 1.2;
/// Compact line-height used inside fractions, scripts, radicals, and over/under constructions.
const KATEX_TIGHT_LINE_HEIGHT: f32 = 1.20;
/// Matches KaTeX CSS `.katex-display { margin: 1em 0; }` (`14px` top and bottom at body size).
pub(crate) const MATH_BLOCK_MARGINS: (f32, f32) = (
    font_size::PORTAL_TYPE_BODY_SIZE,
    font_size::PORTAL_TYPE_BODY_SIZE,
);

#[cfg(test)]
fn has_rich_structure(nodes: &[MathNode]) -> bool {
    nodes.iter().any(|n| match n {
        MathNode::Text { style, .. } => matches!(
            style,
            MathTextStyle::Bold
                | MathTextStyle::BoldItalic
                | MathTextStyle::Mono
                | MathTextStyle::LargeOp
        ),
        MathNode::Space(_) => false,
        MathNode::Row(xs) => has_rich_structure(xs),
        _ => true,
    })
}

#[derive(Clone, Copy)]
struct RenderCtx<'a> {
    theme: &'a Theme,
    size: f32,
    display: bool,
    tight_lh: bool,
}

impl RenderCtx<'_> {
    fn scaled(self, factor: f32, display: bool) -> Self {
        Self {
            size: (self.size * factor).max(MIN_FONT_SIZE_PX),
            display,
            tight_lh: true,
            ..self
        }
    }

    fn tight(self) -> Self {
        Self {
            tight_lh: true,
            ..self
        }
    }
}

fn set_upright(mut el: Div) -> Div {
    el.style().text.font_style = Some(FontStyle::Normal);
    el
}

fn katex_main_glyph(glyph: &'static str, ctx: RenderCtx<'_>) -> Div {
    let lh_mul = if ctx.tight_lh {
        KATEX_TIGHT_LINE_HEIGHT
    } else {
        KATEX_LINE_HEIGHT
    };
    set_upright(div())
        .flex_none()
        .whitespace_nowrap()
        .font_family(KATEX_MAIN)
        .font_weight(FontWeight::NORMAL)
        .text_size(px(ctx.size))
        .line_height(px(ctx.size * lh_mul))
        .child(glyph)
}

fn render_leaf_div_with_margin(
    text: &str,
    style: MathTextStyle,
    ctx: RenderCtx<'_>,
    pad_integral: bool,
) -> Div {
    if style == MathTextStyle::Normal && matches!(text, "≠" | "∉") {
        // Neither U+2260 nor U+2209 exists in any KaTeX font. Compose them in KaTeX_Main
        // using zero-width `rlap` wrappers (no `.absolute()`), mirroring KaTeX's HTML output:
        // `\neq` overlays PUA `\u{E020}` (`\not`, same 0.778em advance as `=`) onto `=`;
        // `\notin` centers `/` (0.500em) over `∈` (0.667em) with +0.083em offset.
        let (overlay, offset_em, base) = if text == "≠" {
            ("\u{E020}", 0.0, "=")
        } else {
            ("/", 0.083, "∈")
        };
        return set_upright(div())
            .flex()
            .flex_none()
            .items_center()
            .font_family(KATEX_MAIN)
            .font_weight(FontWeight::NORMAL)
            .child(
                div()
                    .w(px(0.0))
                    .flex_none()
                    .when(offset_em > 0.0, |d| d.pl(px(ctx.size * offset_em)))
                    .child(katex_main_glyph(overlay, ctx)),
            )
            .child(katex_main_glyph(base, ctx));
    }
    let lh_mul = if ctx.tight_lh {
        KATEX_TIGHT_LINE_HEIGHT
    } else {
        KATEX_LINE_HEIGHT
    };
    let is_int = style == MathTextStyle::LargeOp && is_integral_str(text);
    let (fs, lh) = match style {
        MathTextStyle::LargeOp if is_int => {
            (ctx.size, ctx.size * if ctx.display { 2.22 } else { 1.20 })
        }
        MathTextStyle::LargeOp => (ctx.size, ctx.size * if ctx.display { 1.60 } else { 1.10 }),
        _ => (ctx.size, ctx.size * lh_mul),
    };
    let mut el = div()
        .flex_none()
        .whitespace_nowrap()
        .text_size(px(fs))
        .line_height(px(lh));
    let mut rendered: SharedString = SharedString::from(text.to_owned());
    el = match style {
        MathTextStyle::Normal => {
            if let Some(bb) = blackboard_ascii(text) {
                rendered = SharedString::from(bb);
                set_upright(el)
                    .font_family(KATEX_AMS)
                    .font_weight(FontWeight::NORMAL)
            } else if is_ams_symbol(text) {
                set_upright(el)
                    .font_family(KATEX_AMS)
                    .font_weight(FontWeight::NORMAL)
            } else if text == "‖" {
                set_upright(el)
                    .font_family(KATEX_SIZE1)
                    .font_weight(FontWeight::NORMAL)
            } else {
                if text == "·" {
                    // `KaTeX_Main-Regular` contains U+22C5 (`⋅`), not U+00B7 (`·`).
                    rendered = SharedString::from("⋅");
                }
                set_upright(el)
                    .font_family(KATEX_MAIN)
                    .font_weight(FontWeight::NORMAL)
            }
        }
        MathTextStyle::LargeOp => set_upright(el)
            .font_family(if ctx.display {
                KATEX_SIZE2
            } else {
                KATEX_SIZE1
            })
            .font_weight(FontWeight::NORMAL)
            .when(is_int && pad_integral, |d| {
                // KaTeX integral glyphs overhang their advance width by 0.388em (Size2) / 0.138em (Size1).
                d.mr(px(ctx.size * if ctx.display { 0.42 } else { 0.18 }))
            }),
        MathTextStyle::Italic => el
            .font_family(KATEX_MATH)
            .italic()
            .font_weight(FontWeight::NORMAL),
        MathTextStyle::Bold => set_upright(el)
            .font_family(KATEX_MAIN)
            .font_weight(FontWeight::BOLD),
        MathTextStyle::BoldItalic => el
            .font_family(KATEX_MATH)
            .italic()
            .font_weight(FontWeight::BOLD),
        MathTextStyle::Mono => set_upright(el)
            .font_family(FONT_MONO)
            .font_weight(FontWeight::NORMAL),
        MathTextStyle::Error => set_upright(el)
            .font_family(KATEX_MAIN)
            .font_weight(FontWeight::NORMAL)
            .text_color(ctx.theme.text_muted()),
    };
    el.child(rendered)
}

fn render_leaf_div(text: &str, style: MathTextStyle, ctx: RenderCtx<'_>) -> Div {
    render_leaf_div_with_margin(text, style, ctx, true)
}

fn render_leaf(text: &str, style: MathTextStyle, ctx: RenderCtx<'_>) -> AnyElement {
    render_leaf_div(text, style, ctx).into_any_element()
}

fn render_row(nodes: &[MathNode], ctx: RenderCtx<'_>) -> Div {
    let mut row = div().flex().flex_none().items_center();
    for node in nodes {
        row = row.child(render_node(node, ctx));
    }
    row
}

fn render_delim_edge(glyph: &str, open: bool, tier: u8, ctx: RenderCtx<'_>) -> Option<Div> {
    if glyph.is_empty() {
        return None;
    }
    let ink = ctx.theme.text_primary();
    if tier >= 1 {
        if glyph == "|" {
            return Some(
                div()
                    .flex_none()
                    .w(px(3.0))
                    .self_stretch()
                    .flex()
                    .justify_center()
                    .child(div().w(px(1.0)).h_full().bg(ink)),
            );
        }
        if glyph == "‖" {
            return Some(
                div()
                    .flex_none()
                    .self_stretch()
                    .flex()
                    .gap(px(1.0))
                    .px(px(1.0))
                    .child(div().w(px(1.0)).h_full().bg(ink))
                    .child(div().w(px(1.0)).h_full().bg(ink)),
            );
        }
        if glyph == "[" && open {
            return Some(
                div()
                    .flex_none()
                    .w(px(4.0))
                    .self_stretch()
                    .mr(px(1.0))
                    .border_l_1()
                    .border_t_1()
                    .border_b_1()
                    .border_color(ink),
            );
        }
        if glyph == "]" && !open {
            return Some(
                div()
                    .flex_none()
                    .w(px(4.0))
                    .self_stretch()
                    .ml(px(1.0))
                    .border_r_1()
                    .border_t_1()
                    .border_b_1()
                    .border_color(ink),
            );
        }
    }
    let (family, fs, lh) = if matches!(glyph, "(" | ")" | "{" | "}" | "⟨" | "⟩") {
        let f = katex_size_font(tier);
        let lh_mul = match tier {
            0 => KATEX_LINE_HEIGHT,
            1 => 1.35,
            2 => 1.85,
            3 => 2.4,
            _ => 3.0,
        };
        (f, ctx.size, ctx.size * lh_mul)
    } else {
        let scale = match tier {
            0 => 1.0,
            1 => 1.5,
            _ => 2.1,
        };
        (KATEX_MAIN, ctx.size * scale, ctx.size * scale)
    };
    Some(
        set_upright(div())
            .flex_none()
            .px(px(0.5))
            .font_family(family)
            .font_weight(FontWeight::NORMAL)
            .text_size(px(fs))
            .line_height(px(lh))
            .child(SharedString::from(glyph.to_owned())),
    )
}

fn render_node(node: &MathNode, ctx: RenderCtx<'_>) -> AnyElement {
    let ink = ctx.theme.text_primary();
    match node {
        MathNode::Row(xs) => render_row(xs, ctx).into_any_element(),
        MathNode::Text { text, style } => render_leaf(text, *style, ctx),
        MathNode::Space(sp) => {
            let w = match sp {
                MathSpace::Thin => ctx.size * 0.16,
                MathSpace::Medium => ctx.size * 0.24,
                MathSpace::Thick => ctx.size * 0.34,
                MathSpace::Quad => ctx.size * 0.8,
                MathSpace::Qquad => ctx.size * 1.5,
                MathSpace::NegThin => 0.0,
            };
            div()
                .flex_none()
                .when(w > 0.0, |d| d.w(px(w)))
                .when(matches!(sp, MathSpace::NegThin), |d| {
                    d.ml(px(-ctx.size * 0.1))
                })
                .into_any_element()
        }
        MathNode::Frac {
            num,
            den,
            display,
            has_bar,
        } => {
            let is_disp = display.unwrap_or(ctx.display);
            let sub_ctx = ctx.scaled(if is_disp { 0.88 } else { 0.72 }, false);
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_center()
                .justify_center()
                .mx(px(1.5))
                .child(
                    div()
                        .px(px(2.0))
                        .pb(px(1.5))
                        .child(render_row(num, sub_ctx)),
                )
                .when(*has_bar, |d| d.child(div().w_full().h(px(1.0)).bg(ink)))
                .child(
                    div()
                        .px(px(2.0))
                        .pt(px(1.5))
                        .child(render_row(den, sub_ctx)),
                )
                .into_any_element()
        }
        MathNode::Sqrt { index, radicand } => {
            let tier = sqrt_tier(radicand, height_tier(radicand, ctx.display));
            let m = sqrt_metrics(tier);
            let idx_ctx = ctx.scaled(0.50, false);
            let rad_ctx = ctx.tight();
            div()
                .flex()
                .flex_none()
                .items_start()
                .when_some(index.as_ref(), |d, idx| {
                    d.child(
                        div()
                            .flex_none()
                            .mr(px(ctx.size * m.index_mr_em))
                            .mt(px(ctx.size * m.index_mt_em))
                            .child(render_row(idx, idx_ctx)),
                    )
                })
                .child(
                    set_upright(div())
                        .flex_none()
                        .font_family(m.font)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(px(ctx.size))
                        .line_height(px(ctx.size * m.line_h_em))
                        .mt(px(-ctx.size * m.top_gap_em))
                        .child("√"),
                )
                .child(
                    div()
                        .flex_none()
                        .border_t_1()
                        .border_color(ink)
                        .ml(px(-ctx.size * 0.03))
                        .pt(px(1.5))
                        .px(px(2.0))
                        .child(render_row(radicand, rad_ctx)),
                )
                .into_any_element()
        }
        MathNode::Script {
            base,
            sub,
            sup,
            limits,
        } => {
            let script_ctx = ctx.scaled(0.70, false);
            let is_int = matches!(
                base.as_ref(),
                MathNode::Text { text, style: MathTextStyle::LargeOp } if is_integral_str(text)
            );
            if ctx.display && *limits == Some(true) {
                return div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .mx(px(1.0))
                    .when_some(sup.as_ref(), |d, xs| {
                        d.child(div().mb(px(-2.0)).child(render_row(xs, script_ctx)))
                    })
                    .child(render_node(base, ctx))
                    .when_some(sub.as_ref(), |d, xs| {
                        d.child(div().mt(px(-2.0)).child(render_row(xs, script_ctx)))
                    })
                    .into_any_element();
            }
            if is_int {
                let MathNode::Text { text, style } = base.as_ref() else {
                    unreachable!()
                };
                // KaTeX places integral limits to the right of the slanted glyph:
                // Size2 overhang 0.388em (upper +0.46em, lower +0.06em),
                // Size1 overhang 0.138em (upper +0.24em, lower +0.04em).
                let (hi_ml, lo_ml, col_h, single_pad, tail_mr) = if ctx.display {
                    (0.46, 0.06, 2.15, 1.30, 0.36)
                } else {
                    (0.24, 0.04, 1.30, 0.55, 0.14)
                };
                let row = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(render_leaf_div_with_margin(text, *style, ctx, false));
                return match (sup.as_ref(), sub.as_ref()) {
                    (Some(hi), Some(lo)) => row.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .items_start()
                            .justify_between()
                            .h(px(ctx.size * col_h))
                            .child(
                                div()
                                    .ml(px(ctx.size * hi_ml))
                                    .child(render_row(hi, script_ctx)),
                            )
                            .child(
                                div()
                                    .ml(px(ctx.size * lo_ml))
                                    .child(render_row(lo, script_ctx)),
                            ),
                    ),
                    (Some(hi), None) => row.child(
                        div()
                            .flex_none()
                            .pb(px(ctx.size * single_pad))
                            .ml(px(ctx.size * hi_ml))
                            .child(render_row(hi, script_ctx)),
                    ),
                    (None, Some(lo)) => row
                        .child(
                            div()
                                .flex_none()
                                .pt(px(ctx.size * single_pad))
                                .ml(px(ctx.size * lo_ml))
                                .child(render_row(lo, script_ctx)),
                        )
                        .mr(px(ctx.size * tail_mr)),
                    (None, None) => row.mr(px(ctx.size * tail_mr)),
                }
                .into_any_element();
            }
            let row = div()
                .flex()
                .flex_none()
                .items_center()
                .child(render_node(base, ctx));
            match (sup.as_ref(), sub.as_ref()) {
                (Some(hi), Some(lo)) => row.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .items_start()
                        .justify_between()
                        .ml(px(0.5))
                        .child(render_row(hi, script_ctx))
                        .child(div().mt(px(-2.0)).child(render_row(lo, script_ctx))),
                ),
                (Some(hi), None) => row.child(
                    div()
                        .flex_none()
                        .pb(px(ctx.size * 0.40))
                        .ml(px(0.5))
                        .child(render_row(hi, script_ctx)),
                ),
                (None, Some(lo)) => row.child(
                    div()
                        .flex_none()
                        .pt(px(ctx.size * 0.40))
                        .ml(px(0.5))
                        .child(render_row(lo, script_ctx)),
                ),
                (None, None) => row,
            }
            .into_any_element()
        }
        MathNode::OverUnder {
            base,
            over,
            under,
            over_bar,
            under_bar,
        } => {
            let small = ctx.scaled(0.68, false);
            let is_overbrace = matches!(
                over.as_deref(),
                Some([MathNode::Text { text, .. }]) if text == "⏞"
            );
            let is_underbrace = matches!(
                under.as_deref(),
                Some([MathNode::Text { text, .. }]) if text == "⏟"
            );
            let over_mb = match over.as_deref() {
                Some([MathNode::Text { text, .. }])
                    if matches!(text.as_str(), "ˆ" | "˜" | "˙" | "¨") =>
                {
                    -ctx.size * 0.42
                }
                Some([MathNode::Text { text, .. }]) if text == "→" => -ctx.size * 0.28,
                _ => -1.5,
            };
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_center()
                .when(is_overbrace, |d| {
                    d.child(
                        div()
                            .w_full()
                            .h(px(4.0))
                            .border_t_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(ink)
                            .rounded_t(px(3.0)),
                    )
                })
                .when(!is_overbrace, |d| {
                    d.when_some(over.as_ref(), |d, xs| {
                        d.child(div().mb(px(over_mb)).child(render_row(xs, small)))
                    })
                })
                .child(
                    div()
                        .flex_none()
                        .when(*over_bar, |d| d.border_t_1().border_color(ink).pt(px(0.5)))
                        .when(*under_bar, |d| d.border_b_1().border_color(ink).pb(px(0.5)))
                        .child(render_row(base, ctx.tight())),
                )
                .when(is_underbrace, |d| {
                    d.child(
                        div()
                            .w_full()
                            .h(px(4.0))
                            .border_b_1()
                            .border_l_1()
                            .border_r_1()
                            .border_color(ink)
                            .rounded_b(px(3.0)),
                    )
                })
                .when(!is_underbrace, |d| {
                    d.when_some(under.as_ref(), |d, xs| {
                        d.child(div().mt(px(-1.0)).child(render_row(xs, small)))
                    })
                })
                .into_any_element()
        }
        MathNode::Delim { open, body, close } => {
            let tier = height_tier(body, ctx.display);
            div()
                .flex()
                .flex_none()
                .items_center()
                .when_some(
                    render_delim_edge(open, true, tier, ctx),
                    ParentElement::child,
                )
                .child(render_row(body, ctx))
                .when_some(
                    render_delim_edge(close, false, tier, ctx),
                    ParentElement::child,
                )
                .into_any_element()
        }
        MathNode::Matrix {
            open,
            close,
            rows,
            align_left,
        } => {
            let tier = rows.len().clamp(1, 4) as u8;
            let is_aligned = *align_left && open.is_empty() && close.is_empty();
            let grid = render_matrix_grid(rows, *align_left, is_aligned, ctx);
            div()
                .flex()
                .flex_none()
                .items_center()
                .when_some(
                    render_delim_edge(open, true, tier, ctx),
                    ParentElement::child,
                )
                .child(grid)
                .when_some(
                    render_delim_edge(close, false, tier, ctx),
                    ParentElement::child,
                )
                .into_any_element()
        }
        MathNode::Lines(lines) => {
            let mut col = div()
                .flex()
                .flex_col()
                .flex_none()
                .items_center()
                .gap(px(6.0));
            for line in lines {
                col = col.child(render_row(line, ctx));
            }
            col.into_any_element()
        }
    }
}

fn render_matrix_grid(
    rows: &[Vec<Vec<MathNode>>],
    align_left: bool,
    is_aligned: bool,
    ctx: RenderCtx<'_>,
) -> Div {
    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let cols = u16::try_from(max_cols).unwrap_or(u16::MAX);
    if cols == 0 {
        return div().flex_none().px(px(3.0));
    }
    let gap_x = if is_aligned {
        2.0
    } else if align_left {
        12.0
    } else {
        10.0
    };
    let mut grid = div()
        .grid()
        .grid_cols_min_content(cols)
        .flex_none()
        .items_center()
        .gap_x(px(gap_x))
        .gap_y(px(4.0))
        .px(px(3.0));
    for r in rows {
        for (col_idx, c) in r.iter().take(usize::from(cols)).enumerate() {
            let cell = div()
                .flex()
                .items_center()
                .when(is_aligned && col_idx.is_multiple_of(2), Styled::justify_end)
                .when(
                    (is_aligned && !col_idx.is_multiple_of(2)) || (!is_aligned && align_left),
                    Styled::justify_start,
                )
                .when(!align_left, Styled::justify_center)
                .child(render_row(c, ctx.tight()));
            grid = grid.child(cell);
        }
        for _ in r.len()..usize::from(cols) {
            grid = grid.child(div());
        }
    }
    grid
}

/// Renders a display (`$$...$$`) math block with KaTeX typography and structured fractions,
/// radicals, scripts, and matrices, unboxed (matching Desktop's `.katex-display`) and wrapped in
/// a horizontal scroller for wide equations.
pub(crate) fn render_math_block(id_prefix: &str, expr: &str, theme: &Theme) -> Div {
    let trimmed = expr.trim();
    let invalid = has_invalid_structure(trimmed);
    let copy_text = if invalid {
        trimmed.to_owned()
    } else {
        render_latex_math(trimmed)
    };
    let scroll_id = ElementId::Name(SharedString::from(format!("{id_prefix}-math")));
    let label = SharedString::from(copy_text.clone());
    let inner = if invalid {
        div()
            .flex_none()
            .whitespace_nowrap()
            .text_size(px(chat(font_size::PORTAL_TYPE_BODY_SIZE)))
            .text_color(theme.text_muted())
            .child(SharedString::from(trimmed.to_owned()))
    } else {
        let nodes = parse_latex_math(trimmed);
        let ctx = RenderCtx {
            theme,
            size: chat(font_size::PORTAL_TYPE_BODY_SIZE * KATEX_SCALE),
            display: true,
            tight_lh: false,
        };
        render_row(&nodes, ctx)
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .w_full()
        .min_w_0()
        .font_weight(FontWeight::NORMAL)
        .text_color(if invalid {
            theme.text_muted()
        } else {
            theme.text_primary()
        })
        .child(
            div()
                .id(scroll_id)
                .aria_label(label)
                .flex()
                .items_center()
                .max_w_full()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(wrap_selectable_math(inner, copy_text)),
        )
}

/// Renders an inline (`$...$`) math run with transparent KaTeX typography (no chip fill or border).
pub(crate) fn render_inline_math(expr: &str, theme: &Theme) -> Div {
    let trimmed = expr.trim();
    if has_invalid_structure(trimmed) {
        return div()
            .flex()
            .flex_none()
            .items_center()
            .font_weight(FontWeight::NORMAL)
            .text_size(px(chat(font_size::PORTAL_TYPE_BODY_SIZE)))
            .text_color(theme.text_muted())
            .child(SharedString::from(trimmed.to_owned()));
    }
    let nodes = parse_latex_math(trimmed);
    let ctx = RenderCtx {
        theme,
        size: chat(font_size::PORTAL_TYPE_BODY_SIZE * KATEX_SCALE),
        display: false,
        tight_lh: false,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .font_weight(FontWeight::NORMAL)
        .text_color(theme.text_primary())
        .child(render_row(&nodes, ctx))
}

#[cfg(test)]
#[path = "math_layout_tests.rs"]
mod tests;
