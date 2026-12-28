//! Portal tooltip surface (`portal-floating.css:430-435`, `portal-typography.css:13-18`).

use crate::scale::px;
use gpui::{
    AnyView, App, AppContext, Context, Div, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, div,
};
use wings_tokens::generated::{font_size, radius};

use crate::theme::Theme;

#[path = "tooltip_delay.rs"]
mod delay;
pub use delay::{
    TIP_DELAY_DEFAULT, TIP_DELAY_HOVERABLE, TIP_DELAY_INSTANT, TIP_SKIP_DELAY, TipKind,
    TooltipTimingExt, effective_delay, is_warm, track_tooltip, track_tooltip_for,
};

/// Tooltip line height (`12px * 1.45 = 17.4px`, `portal-floating.css:434`).
const LINE_HEIGHT_PX: f32 = 17.4;

struct Tooltip {
    label: SharedString,
    theme: Theme,
}

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        tooltip_surface(self.label.clone(), &self.theme)
    }
}

/// Builds the tooltip box.
pub fn tooltip_surface(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(crate::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .debug_selector(|| "portal-tooltip".to_owned())
        .child(label.into())
}

/// Builds the view GPUI's `.tooltip(...)` expects.
pub fn tooltip_view(label: impl Into<SharedString>, theme: Theme, cx: &mut App) -> AnyView {
    let label = label.into();
    cx.new(|_| Tooltip { label, theme }).into()
}
