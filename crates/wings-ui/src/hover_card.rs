//! Portal hover-card shell for GitHub PR and Linear issue previews.
//!
//! Hover cards render as opaque 10px-rounded elevated surfaces with a 1px
//! floating border, elevation shadow, and a 3-section hairline-divided layout
//! (header, body, footer), matching `519585b` `github-pr-link.css` and
//! `linear-issue-link.css`. All deferred wrappers use [`crate::z_order::POPOVER`]
//! and call `.occlude()`.

use crate::scale::px;
use gpui::{
    Anchor, Bounds, Deferred, Div, InteractiveElement, IntoElement, ParentElement, Pixels, Point,
    Styled, anchored, div, relative,
};
use wings_tokens::generated::{font_size, radius};

use crate::menu::{
    MENU_VIEWPORT_MARGIN, sanitize_bounds, sanitize_point, wrap_viewport_margin_clamp,
};
use crate::theme::Theme;
use crate::z_order;

/// Default width of a Portal preview hover card (320px / 20rem).
pub const HOVER_CARD_WIDTH: f32 = 320.0;
/// Maximum width of a Portal preview hover card (384px).
pub const HOVER_CARD_MAX_WIDTH: f32 = 384.0;
/// Horizontal padding inside each hover-card section (14px / 0.875rem).
pub const HOVER_CARD_PAD_X: f32 = 14.0;
/// Vertical padding inside header/body and footer bottom (10px / 0.625rem).
pub const HOVER_CARD_PAD_Y: f32 = 10.0;
/// Pointer hover delay before opening a hover card (240ms).
pub const HOVER_CARD_OPEN_DELAY_MS: u64 = 240;
/// Grace period before dismissing when moving the pointer from chip to card (160ms).
pub const HOVER_CARD_HIDE_GRACE_MS: u64 = 160;

/// Minimum height of the hover-card header band (`2.75rem` / `44px`).
const HOVER_CARD_HEADER_MIN_HEIGHT: f32 = 44.0;

/// Builds a 3-section hairline-divided Portal hover card (header, body, footer).
pub fn hover_card_shell(
    header: impl IntoElement,
    body: impl IntoElement,
    footer: impl IntoElement,
    theme: &Theme,
) -> Div {
    let divider = theme.border_divider();

    div()
        .flex()
        .flex_col()
        .w(px(HOVER_CARD_WIDTH))
        .max_w(px(HOVER_CARD_MAX_WIDTH))
        .rounded(px(radius::PORTAL_SIDEBAR_POPOVER_RADIUS))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .overflow_hidden()
        .font_family(crate::faces::body())
        // `28e866ada7` `portal-typography.css:2-18`: `createPortal(..., document.body)` omits
        // `.hermes-floating-surface`, so unweighted hover-card text inherits browser 400.
        .font_weight(Theme::weight_display())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(relative(1.45))
        .text_color(theme.text_primary())
        .occlude()
        .child(
            div()
                .flex_none()
                .min_w_0()
                .flex()
                .items_center()
                .min_h(px(HOVER_CARD_HEADER_MIN_HEIGHT))
                .px(px(HOVER_CARD_PAD_X))
                .py(px(HOVER_CARD_PAD_Y))
                .border_b_1()
                .border_color(divider)
                .child(header),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .px(px(HOVER_CARD_PAD_X))
                .py(px(HOVER_CARD_PAD_Y))
                .border_b_1()
                .border_color(divider)
                .child(body),
        )
        .child(
            div()
                .flex_none()
                .min_w_0()
                .px(px(HOVER_CARD_PAD_X))
                .pt(px(8.0))
                .pb(px(HOVER_CARD_PAD_Y))
                .child(footer),
        )
}

/// Wraps a hover card at an explicit window `position` in a deferred
/// [`z_order::POPOVER`] layer with strict 8px viewport clamping and occlusion.
pub fn deferred_hover_card(
    anchor_corner: Anchor,
    position: Point<Pixels>,
    content: impl IntoElement,
) -> Deferred {
    let clamped =
        wrap_viewport_margin_clamp(px(MENU_VIEWPORT_MARGIN), div().occlude().child(content));
    z_order::deferred_layer(
        anchored()
            .anchor(anchor_corner)
            .position(sanitize_point(position))
            .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
            .child(clamped),
        z_order::POPOVER,
    )
}

/// Wraps a hover card attached to an inline chip's `target` bounds in a deferred
/// [`z_order::POPOVER`] layer with automatic flip/clamp and pointer occlusion.
pub fn deferred_attached_hover_card(
    target: Bounds<Pixels>,
    target_corner: Anchor,
    card_corner: Anchor,
    content: impl IntoElement,
) -> Deferred {
    let clamped =
        wrap_viewport_margin_clamp(px(MENU_VIEWPORT_MARGIN), div().occlude().child(content));
    z_order::deferred_layer(
        anchored()
            .attach(sanitize_bounds(target), target_corner)
            .anchor(card_corner)
            .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
            .child(clamped),
        z_order::POPOVER,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn hover_card_uses_elevated_tokens_and_deferred_popover_layer() {
        let theme = Theme::dark();
        let mut card = hover_card_shell("owner/repo #42", "Fix layout", "+12 -3", &theme);
        assert_eq!(card.style().size.width, Some(px(HOVER_CARD_WIDTH).into()));
        assert_eq!(
            card.style().corner_radii.top_left,
            Some(px(radius::PORTAL_SIDEBAR_POPOVER_RADIUS).into())
        );
        assert_eq!(card.style().background, Some(theme.elevated().into()));
        assert_eq!(card.style().border_widths.top, Some(px(1.0).into()));
        assert_eq!(card.style().border_color, Some(theme.border_floating()));
        assert_eq!(
            card.style().text.font_family.as_deref(),
            Some(crate::theme::FONT_BODY)
        );
        assert_eq!(Theme::weight_display(), gpui::FontWeight::NORMAL);
        assert_eq!(card.style().text.font_weight, Some(Theme::weight_display()));
        assert_eq!(
            card.style().text.font_size,
            Some(px(font_size::PORTAL_TYPE_META_SIZE).into())
        );
        assert_eq!(card.style().text.line_height, Some(relative(1.45)));
        assert_eq!(card.style().box_shadow.as_ref().map(Vec::len), Some(1));
        assert_eq!(HOVER_CARD_PAD_X, 14.0);
        assert_eq!(HOVER_CARD_PAD_Y, 10.0);

        let light = Theme::light();
        let mut light_card = hover_card_shell("TEAM-1", "Title", "Open", &light);
        assert_eq!(
            light_card.style().text.font_family.as_deref(),
            Some(crate::theme::FONT_BODY)
        );
        assert_eq!(
            light_card.style().text.font_weight,
            Some(Theme::weight_display())
        );
        assert_eq!(
            light_card.style().box_shadow.as_ref().map(Vec::len),
            Some(2)
        );
        assert_ne!(light_card.style().background, card.style().background);

        let _d1 = deferred_hover_card(Anchor::TopLeft, point(px(40.0), px(60.0)), card)
            .into_any_element();
        let _d2 = deferred_attached_hover_card(
            Bounds::new(point(px(20.0), px(20.0)), size(px(64.0), px(18.0))),
            Anchor::BottomLeft,
            Anchor::TopLeft,
            light_card,
        )
        .into_any_element();
    }

    #[test]
    fn deferred_attached_hover_card_sanitizes_target_bounds() {
        let theme = Theme::dark();
        let _ = deferred_hover_card(
            Anchor::TopLeft,
            point(px(f32::NAN), px(f32::INFINITY)),
            hover_card_shell("h", "b", "f", &theme),
        )
        .into_any_element();
        let _ = deferred_attached_hover_card(
            Bounds::new(
                point(px(f32::NAN), px(f32::NEG_INFINITY)),
                size(px(-12.0), px(f32::INFINITY)),
            ),
            Anchor::BottomLeft,
            Anchor::TopLeft,
            hover_card_shell("h", "b", "f", &theme),
        )
        .into_any_element();

        let src = include_str!("hover_card.rs");
        let start = src
            .find("pub fn deferred_attached_hover_card(")
            .expect("deferred_attached_hover_card definition");
        let body = &src[start..start + src[start..].find("\n}\n").expect("closing brace")];
        assert!(body.contains(".attach(sanitize_bounds(target), target_corner)"));
        assert!(body.contains("wrap_viewport_margin_clamp("));
        assert!(body.contains("z_order::POPOVER"));
    }

    #[test]
    fn hover_card_shell_sets_min_w_0_on_header_body_and_footer() {
        let src = include_str!("hover_card.rs");
        let start = src.find("pub fn hover_card_shell(").unwrap();
        let end = start + src[start..].find("\n}\n").unwrap();
        let body = &src[start..end];
        assert_eq!(body.matches(".min_w_0()").count(), 3);
    }
}
