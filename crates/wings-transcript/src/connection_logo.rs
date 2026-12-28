//! The mark in front of an app or server.

use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    Div, FontWeight, Hsla, InteractiveElement, ObjectFit, ParentElement, SharedString, Styled,
    StyledImage, div, img, rgb, svg,
};
use wings_icons::brand_for;
use wings_tokens::generated::colors;
use wings_ui::Theme;

use super::ConnectionUi;

/// The app's mark (`connector-logo.tsx`): the glyph we ship, the vendor's logo once it is
/// here, or the first letter.
pub(super) fn render(name: &str, title: &str, size: f32, ui: &ConnectionUi, theme: &Theme) -> Div {
    let chip = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(size / 4.0));
    if let Some(brand) = brand_for(name) {
        let color: Hsla = rgb(brand.color).into();
        let ink = if brand.monochrome {
            theme.text_primary()
        } else {
            color
        };
        let glyph = svg().path(brand.path).size(px(size * 0.58)).text_color(ink);
        let chip = chip.debug_selector(|| "connection-brand".to_owned());
        return chip.bg(color.opacity(0.16)).child(glyph);
    }
    let chip = chip.bg(theme.token_color("ui-bg-tertiary", colors::UI_BG_TERTIARY));
    if let Some(logo) = ui.logos.get(name) {
        let logo = img(Arc::clone(logo)).size_full().rounded(px(size / 4.0));
        let chip = chip.debug_selector(|| "connection-logo".to_owned());
        return chip.child(logo.object_fit(ObjectFit::Contain));
    }
    let letter: String = title.chars().take(1).flat_map(char::to_uppercase).collect();
    chip.text_size(px(size * 0.46))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_tertiary())
        .child(SharedString::from(letter))
}
