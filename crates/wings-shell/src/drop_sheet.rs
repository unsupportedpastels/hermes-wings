//! The active edge preview for a new split. The owner resolves the drop target;
//! a strip caret or a center link replaces this sheet, never stacks with it.

use gpui::{Div, InteractiveElement, ParentElement, Styled, div, relative};
use wings_tokens::generated::{colors, radius};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::split_layout::Edge;

/// Fills an overlay slot without intercepting pointer events. The three outside
/// edges are inset 6px and the inside edge stops exactly at the midpoint.
pub fn render_drop_sheet(edge: Edge, theme: &Theme) -> Div {
    let accent = theme.token_color("ui-accent", colors::UI_ACCENT);
    let card = theme.token_color("dt-card", colors::DT_CARD);
    // CSS color-mix uses premultiplied sRGB. GPUI's blend keeps the base alpha.
    let alpha = accent.a * 0.18 + card.a * 0.55 * 0.82;
    let mut wash = accent;
    if alpha > 0.0 {
        wash.a *= 0.18 / alpha;
        wash = card.blend(wash);
    }
    wash.a = alpha;
    let sheet = div()
        .debug_selector(move || format!("split-drop-{edge:?}"))
        .size_full()
        .rounded(px(radius::RADIUS_2XL))
        .border(px(2.0))
        .border_dashed()
        .border_color(accent.opacity(0.75))
        .bg(wash);
    let half = div().flex_none().p(px(6.0)).child(sheet);
    let zone = div().size_full().flex();
    match edge {
        Edge::Left => zone.child(half.w(relative(0.5)).h_full().pr_0()),
        Edge::Right => zone
            .justify_end()
            .child(half.w(relative(0.5)).h_full().pl_0()),
        Edge::Top => zone.flex_col().child(half.h(relative(0.5)).w_full().pb_0()),
        Edge::Bottom => zone
            .flex_col()
            .justify_end()
            .child(half.h(relative(0.5)).w_full().pt_0()),
    }
}
