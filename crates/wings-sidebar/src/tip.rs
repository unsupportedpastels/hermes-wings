//! Text tooltip for sidebar rows and buttons.

use gpui::{
    AnyView, App, AppContext, Context, Div, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, div,
};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::scale::px;

const MAX_WIDTH_PX: f32 = 360.0;

struct Tip {
    label: SharedString,
    theme: Theme,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        tip_surface(self.label.clone(), &self.theme)
    }
}

pub(crate) fn tip_surface(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .debug_selector(|| "sidebar-tip".to_owned())
        .max_w(px(MAX_WIDTH_PX))
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .child(label.into())
}

thread_local! {
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Says, before the rows are built, whether a menu lies over them. A click drops a tooltip that
/// shows, but not one that is about to, and that would then cover the menu.
pub(crate) fn set_quiet(quiet: bool) {
    QUIET.set(quiet);
}

/// Whether the row being built goes without its tooltip.
pub(crate) fn is_quiet() -> bool {
    QUIET.get()
}

/// Returns the closure GPUI's `.tooltip(...)` expects.
pub(crate) fn tip(
    label: impl Into<SharedString>,
    theme: &Theme,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let (label, theme) = (label.into(), *theme);
    move |_, cx| {
        let label = label.clone();
        cx.new(|_| Tip { label, theme }).into()
    }
}

/// Fills the `{placeholder}`s of a parameterized string from the catalog.
pub(crate) fn text_with(key: &str, values: &[(&str, &str)]) -> SharedString {
    let body = wings_i18n::generated::function_signature(key)
        .and_then(|s| s.split_once("=>"))
        .map_or("", |(_, body)| body.trim_start());
    let mut out = body.to_owned();
    for (name, value) in values {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out.into()
}
