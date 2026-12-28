//! Deferred modal scrim and toast notification primitives.

use crate::scale::px;
use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, SharedString, Styled, Window, anchored, div,
    prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};

use crate::icon::icon;
use crate::menu::{sanitize_point, wrap_viewport_margin_clamp};
use crate::theme::Theme;
use crate::z_order;

/// Maximum width of a Portal toast notification card (360px).
pub const TOAST_MAX_WIDTH: f32 = 360.0;
const TOAST_VIEWPORT_MARGIN: f32 = 16.0;

/// Semantic tone for [`toast_card`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToastTone {
    #[default]
    Neutral,
    Success,
    Warning,
    Danger,
}

/// Renders a full-viewport occluding modal scrim on [`z_order::MODAL_BACKDROP`].
pub fn deferred_scrim(theme: &Theme) -> Deferred {
    z_order::deferred_layer(
        div().absolute().inset_0().bg(theme.scrim()).occlude(),
        z_order::MODAL_BACKDROP,
    )
}

/// Renders a full-viewport occluding modal scrim on [`z_order::MODAL_BACKDROP`]
/// that invokes `on_dismiss` on primary mouse-down.
pub fn deferred_scrim_with_dismiss(
    theme: &Theme,
    on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Deferred {
    z_order::deferred_layer(
        div()
            .absolute()
            .inset_0()
            .bg(theme.scrim())
            .occlude()
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                on_dismiss(event, window, cx);
            }),
        z_order::MODAL_BACKDROP,
    )
}

fn toast_card_title(title: SharedString, theme: &Theme) -> Div {
    // `notifications.tsx:308`: toasts sit outside the transcript, on `text-xs` (12px / 16px).
    div()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .child(title)
}

fn toast_card_body(body: SharedString, theme: &Theme) -> Div {
    // `28e866ada7` `portal-typography.css:2-18` & `notifications.tsx:138-148,172,196-205,223`:
    // `createPortal(..., document.body)` omits `.hermes-floating-surface`, so `AlertDescription`
    // (`alert.tsx:48-60`) inherits browser-default 400 while `AlertTitle` stays explicit 600.
    div()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_display())
        .text_color(theme.text_secondary())
        .child(body)
}

/// Builds a floating Portal toast notification card with an optional message body.
pub fn toast_card(
    title: impl Into<SharedString>,
    message: Option<SharedString>,
    tone: ToastTone,
    theme: &Theme,
) -> Div {
    let (glyph, glyph_color) = match tone {
        ToastTone::Neutral => (Icon::Info, theme.status_info()),
        ToastTone::Success => (Icon::Check, theme.status_success()),
        ToastTone::Warning => (Icon::Warning, theme.status_warning()),
        ToastTone::Danger => (Icon::Error, theme.status_danger()),
    };

    div()
        .flex()
        .items_start()
        .gap(px(10.0))
        .max_w(px(TOAST_MAX_WIDTH))
        .px(px(12.0))
        .py(px(10.0))
        .font_family(crate::faces::body())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .occlude()
        .child(div().flex_none().pt(px(1.0)).child(icon(
            glyph,
            spacing::PORTAL_ICON_SIZE,
            glyph_color,
        )))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .min_w_0()
                .child(toast_card_title(title.into(), theme))
                .when_some(message, |el, body| el.child(toast_card_body(body, theme))),
        )
}

/// Wraps a toast element on [`z_order::TOAST`] with pointer occlusion.
pub fn deferred_toast(content: impl IntoElement) -> Deferred {
    z_order::deferred_layer(div().occlude().child(content), z_order::TOAST)
}

/// Wraps a toast element anchored to window coordinates on [`z_order::TOAST`]
/// with viewport clamping and pointer occlusion.
pub fn deferred_toast_at(
    anchor_corner: Anchor,
    position: Point<Pixels>,
    content: impl IntoElement,
) -> Deferred {
    let margin = px(TOAST_VIEWPORT_MARGIN);
    let clamped = wrap_viewport_margin_clamp(margin, div().occlude().child(content));
    z_order::deferred_layer(
        anchored()
            .anchor(anchor_corner)
            .position(sanitize_point(position))
            .snap_to_window_with_margin(margin)
            .child(clamped),
        z_order::TOAST,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontWeight, point};

    #[test]
    fn toast_card_title_stays_medium_and_body_uses_display_400() {
        assert_eq!(Theme::weight_display(), FontWeight::NORMAL);
        for theme in [Theme::dark(), Theme::light()] {
            let mut card = toast_card(
                "Copied",
                Some(SharedString::from("Details")),
                ToastTone::Success,
                &theme,
            );
            assert_eq!(card.style().text.font_weight, None);
            let mut title = toast_card_title(SharedString::from("Copied"), &theme);
            assert_eq!(title.style().text.font_weight, Some(Theme::weight_medium()));
            assert_eq!(title.style().text.font_size, Some(px(12.0).into()));
            assert_eq!(title.style().text.line_height, Some(px(16.0).into()));
            let mut body = toast_card_body(SharedString::from("Details"), &theme);
            assert_eq!(body.style().text.font_weight, Some(Theme::weight_display()));
            let _ = (
                card.into_any_element(),
                title.into_any_element(),
                body.into_any_element(),
            );
        }
    }

    #[test]
    fn scrim_and_toast_primitives_wire_cleanly() {
        let dark = Theme::dark();
        let _scrim = deferred_scrim(&dark).into_any_element();
        let _scrim_cb = deferred_scrim_with_dismiss(&dark, |_, _, _| {}).into_any_element();

        for tone in [
            ToastTone::Neutral,
            ToastTone::Success,
            ToastTone::Warning,
            ToastTone::Danger,
        ] {
            let mut card = toast_card(
                "Saved",
                Some(SharedString::from("Changes applied")),
                tone,
                &dark,
            );
            assert_eq!(card.style().background, Some(dark.floating().into()));
            assert_eq!(
                card.style().text.font_family.as_deref(),
                Some(crate::theme::FONT_BODY)
            );
            assert_eq!(
                card.style().corner_radii.top_left,
                Some(px(radius::PORTAL_RADIUS_FLOATING).into())
            );
            assert_eq!(card.style().border_widths.top, Some(px(1.0).into()));
        }

        let _t1 = deferred_toast(toast_card("Copied", None, ToastTone::Neutral, &dark))
            .into_any_element();
        let _t2 = deferred_toast_at(
            Anchor::BottomRight,
            point(px(1200.0), px(800.0)),
            toast_card("Done", None, ToastTone::Success, &Theme::light()),
        )
        .into_any_element();
        let _t_bad = deferred_toast_at(
            Anchor::BottomRight,
            point(px(f32::NAN), px(f32::INFINITY)),
            toast_card("Done", None, ToastTone::Neutral, &dark),
        )
        .into_any_element();
    }

    #[test]
    fn dismissible_scrim_stops_propagation_and_toast_at_clamps_sanitized_point() {
        let src = include_str!("focus.rs");
        let scrim_start = src
            .find("pub fn deferred_scrim_with_dismiss(")
            .expect("deferred_scrim_with_dismiss definition");
        let scrim_body = &src[scrim_start
            ..scrim_start
                + src[scrim_start..]
                    .find("\n}\n")
                    .expect("scrim closing brace")];
        let stop_pos = scrim_body
            .find("cx.stop_propagation();")
            .expect("scrim must stop propagation");
        let call_pos = scrim_body
            .find("on_dismiss(event, window, cx);")
            .expect("scrim must invoke on_dismiss");
        assert!(stop_pos < call_pos);

        let toast_start = src
            .find("pub fn deferred_toast_at(")
            .expect("deferred_toast_at definition");
        let toast_body = &src[toast_start
            ..toast_start
                + src[toast_start..]
                    .find("\n}\n")
                    .expect("toast closing brace")];
        assert!(toast_body.contains(".position(sanitize_point(position))"));
        assert!(toast_body.contains("wrap_viewport_margin_clamp("));
        assert!(toast_body.contains("z_order::TOAST"));
    }
}
