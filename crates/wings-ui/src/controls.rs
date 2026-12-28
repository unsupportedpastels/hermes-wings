//! Shared Portal interactive and structural controls: buttons, icon buttons,
//! badges, keycaps, section headers, status dots, switches, cards, and dividers.

use crate::scale::px;
use gpui::{
    AnyElement, Div, ElementId, Hsla, InteractiveElement, ParentElement, Rgba, SharedString,
    Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};

use crate::icon::{dot, icon};
use crate::theme::Theme;

/// Width of the compact Portal toggle switch track (28px).
pub const SWITCH_WIDTH: f32 = 28.0;
/// Height of the compact Portal toggle switch track (16px).
pub const SWITCH_HEIGHT: f32 = 16.0;
/// Diameter of the compact Portal toggle switch thumb (12px).
pub const SWITCH_THUMB: f32 = 12.0;

/// Visual emphasis variant for [`button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonVariant {
    #[default]
    Secondary,
    Primary,
    Ghost,
    Danger,
    DangerSolid,
}

/// Height and typography scale for [`button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonSize {
    Sm,
    #[default]
    Md,
    Lg,
}

/// Semantic color palette for [`badge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BadgeTone {
    #[default]
    Neutral,
    Brand,
    Success,
    Warning,
    Waiting,
    Danger,
    PrOpen,
    PrMerged,
    PrClosed,
    PrDraft,
}

/// Geometry and casing style for [`badge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BadgeStyle {
    #[default]
    Pill,
    Outline,
    FormatTag,
}

fn mix_srgb(base: Rgba, weight: f32, target: Rgba) -> Hsla {
    let inv = 1.0 - weight;
    Rgba {
        r: (base.r * weight + target.r * inv).clamp(0.0, 1.0),
        g: (base.g * weight + target.g * inv).clamp(0.0, 1.0),
        b: (base.b * weight + target.b * inv).clamp(0.0, 1.0),
        a: (base.a * weight + target.a * inv).clamp(0.0, 1.0),
    }
    .into()
}

fn button_palette(variant: ButtonVariant, theme: &Theme) -> (Hsla, Hsla, Hsla, Hsla, Option<Hsla>) {
    match variant {
        ButtonVariant::Secondary => (
            theme.control(),
            theme.control_hover(),
            theme.control_pressed(),
            theme.text_primary(),
            Some(theme.border_control()),
        ),
        ButtonVariant::Primary => (
            theme.brand(),
            theme.brand_hover(),
            theme.brand_pressed(),
            theme.text_on_brand(),
            None,
        ),
        ButtonVariant::Ghost => (
            theme.transparent(),
            theme.control_hover(),
            theme.control_pressed(),
            theme.text_primary(),
            None,
        ),
        ButtonVariant::Danger => (
            theme.danger_surface(),
            theme.danger_hover(),
            theme.danger_pressed(),
            theme.text_danger(),
            Some(theme.border_danger()),
        ),
        ButtonVariant::DangerSolid => {
            // `519585b` `portal-controls.css:97-103`: opaque sRGB mixes toward white (hover)
            // and black (active) so white-on-danger labels remain AA-readable on both modes.
            let solid = theme.danger_solid();
            let solid_rgba: Rgba = solid.into();
            let hover = mix_srgb(solid_rgba, 0.88, theme.rgba(colors::PORTAL_RAW_PURE_WHITE));
            let active = mix_srgb(solid_rgba, 0.82, theme.rgba(colors::PORTAL_RAW_BLACK));
            (solid, hover, active, theme.text_on_danger(), None)
        }
    }
}

/// Builds a styled Portal button container. Attach `.on_click(...)` at the call site.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    size: ButtonSize,
    theme: &Theme,
) -> Stateful<Div> {
    let (bg, hover_bg, active_bg, fg, border) = button_palette(variant, theme);

    let (min_h, pad_x, text_px, line_px) = match size {
        ButtonSize::Sm => (
            spacing::PORTAL_TARGET_MIN,
            10.0,
            font_size::PORTAL_TYPE_CAPTION_SIZE,
            line_height_px::PORTAL_BREADCRUMB_LINE,
        ),
        ButtonSize::Md => (
            spacing::PORTAL_ROW_CHROME,
            12.0,
            font_size::PORTAL_TYPE_COMPACT_SIZE,
            line_height_px::PORTAL_BREADCRUMB_LINE,
        ),
        ButtonSize::Lg => (
            36.0,
            16.0,
            font_size::PORTAL_TYPE_UI_SIZE,
            line_height_px::PORTAL_SIDEBAR_ROW_LINE,
        ),
    };
    // `portal-controls.css:44,112` uses a zero-layout 1px inset rim; GPUI `.border_1()`
    // consumes 1px inside `border-box`, so subtract 1px inline on bordered variants.
    let inner_pad_x = if border.is_some() { pad_x - 1.0 } else { pad_x };

    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .min_h(px(min_h))
        .px(px(inner_pad_x))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(bg)
        .text_color(fg)
        .text_size(px(text_px))
        .line_height(px(line_px))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .cursor_pointer()
        .when_some(border, |el, color| el.border_1().border_color(color))
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .child(label.into())
}

/// Builds a square icon-only ghost button. Attach `.on_click(...)` at the call site.
pub fn icon_button(
    id: impl Into<ElementId>,
    kind: Icon,
    icon_size_px: f32,
    button_size_px: f32,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.control_hover();
    let active_bg = theme.control_pressed();
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(button_size_px))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.transparent())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .child(icon(kind, icon_size_px, theme.text_secondary()))
}

fn badge_colors(tone: BadgeTone, theme: &Theme) -> (Hsla, Hsla) {
    match tone {
        BadgeTone::Neutral => (theme.badge_neutral_fill(), theme.badge_neutral_ink()),
        BadgeTone::Brand => (theme.chip_brand_fill(), theme.chip_brand_ink()),
        BadgeTone::Success => (theme.badge_ok_fill(), theme.badge_ok_ink()),
        BadgeTone::Warning => (theme.badge_warn_fill(), theme.badge_warn_ink()),
        BadgeTone::Waiting => (theme.badge_waiting_fill(), theme.badge_waiting_ink()),
        BadgeTone::Danger => (theme.badge_error_fill(), theme.badge_error_ink()),
        BadgeTone::PrOpen => (theme.badge_online_fill(), theme.pr_open()),
        BadgeTone::PrMerged => (theme.badge_neutral_fill(), theme.pr_merged()),
        BadgeTone::PrClosed => (theme.danger_surface(), theme.pr_closed()),
        BadgeTone::PrDraft => (theme.badge_neutral_fill(), theme.pr_draft()),
    }
}

/// Builds a pill, outline, or uppercase format-tag badge (e.g. `JSON`, `PNG`, `MD`, `LINK`).
pub fn badge(
    label: impl Into<SharedString>,
    tone: BadgeTone,
    style: BadgeStyle,
    theme: &Theme,
) -> Div {
    let raw = label.into();
    let (fill, ink) = badge_colors(tone, theme);
    let text = match style {
        BadgeStyle::FormatTag => SharedString::from(raw.as_ref().to_ascii_uppercase()),
        BadgeStyle::Pill | BadgeStyle::Outline => raw,
    };

    let (corner_radius, pad_x, pad_y, text_px, bg, border) = match style {
        BadgeStyle::Pill => (
            radius::PORTAL_RADIUS_ROUND,
            6.0,
            2.0,
            font_size::PORTAL_TYPE_CHIP_SIZE,
            fill,
            None,
        ),
        BadgeStyle::Outline => (
            radius::PORTAL_RADIUS_CHIP,
            6.0,
            1.0,
            font_size::PORTAL_TYPE_CHIP_SIZE,
            theme.transparent(),
            Some(theme.border_hairline()),
        ),
        BadgeStyle::FormatTag => (
            radius::PORTAL_RADIUS_CHIP,
            4.0,
            1.0,
            font_size::PORTAL_TYPE_KEYCAP_SIZE,
            fill,
            Some(theme.border_hairline()),
        ),
    };

    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .px(px(pad_x))
        .py(px(pad_y))
        .rounded(px(corner_radius))
        .bg(bg)
        .text_color(ink)
        .text_size(px(text_px))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .when_some(border, |el, color| el.border_1().border_color(color))
        .child(text)
}

/// Builds a compact keyboard shortcut keycap chip (for example `Cmd`, `Alt`, `N`).
pub fn keycap(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .min_w(px(18.0))
        .h(px(18.0))
        .px(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.keycap_fill())
        .border_1()
        .border_color(theme.border_keycap())
        .text_color(theme.text_secondary())
        .font_family(crate::faces::signal())
        .text_size(px(font_size::PORTAL_TYPE_KEYCAP_SIZE))
        .line_height(px(14.0))
        .font_weight(Theme::weight_display())
        .whitespace_nowrap()
        .child(label.into())
}

/// Builds a horizontal cluster of [`keycap`] labels separated by a tight gap.
pub fn kbd_row<I, S>(keys: I, theme: &Theme) -> Div
where
    I: IntoIterator<Item = S>,
    S: Into<SharedString>,
{
    let mut row = div().flex_none().flex().items_center().gap(px(4.0));
    for key in keys {
        row = row.child(keycap(key, theme));
    }
    row
}

/// Builds a Portal section header with optional count, disclosure chevron, and
/// trailing action element.
pub fn section_header(
    title: impl Into<SharedString>,
    count: Option<usize>,
    expanded: Option<bool>,
    trailing: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let chevron = expanded.map(|is_open| {
        if is_open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        }
    });

    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_h(px(spacing::PORTAL_TARGET_MIN))
        .when_some(chevron, |el, kind| {
            el.child(icon(kind, 12.0, theme.text_tertiary()))
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(title.into()),
        )
        .when_some(count, |el, value| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                    .font_weight(Theme::weight_regular())
                    .text_color(theme.text_tertiary())
                    .child(SharedString::from(value.to_string())),
            )
        })
        .when_some(trailing, |el, action| {
            el.child(div().flex_none().ml_auto().child(action))
        })
}

/// Builds a solid circular status indicator dot.
pub fn status_dot(size_px: f32, color: Hsla) -> Div {
    dot(size_px, color)
}

/// Builds the compact Portal toggle switch (28x16px track, 12px thumb).
///
/// Assigns a scoped element ID so `.hover()` persists GPUI hover state; callers rendering
/// multiple switches inside the same parent should wrap each in a distinct `.id(...)` scope.
pub fn switch(on: bool, theme: &Theme) -> Div {
    let inset = (SWITCH_HEIGHT - SWITCH_THUMB) / 2.0;
    let hover_track = theme.switch_track_hover();
    let mut el = div()
        .flex_none()
        .flex()
        .items_center()
        .when(on, |el| el.justify_end())
        .w(px(SWITCH_WIDTH))
        .h(px(SWITCH_HEIGHT))
        .p(px(inset))
        .rounded_full()
        .bg(theme.switch_track(on))
        .when(!on, |el| el.hover(move |s| s.bg(hover_track)))
        .child(
            div()
                .flex_none()
                .size(px(SWITCH_THUMB))
                .rounded_full()
                .bg(theme.switch_thumb(on)),
        );
    // Preserve `pub fn switch(...) -> Div` while enabling GPUI `0.3.0` hover state tracking.
    el.interactivity().element_id =
        Some(ElementId::Name(SharedString::new_static("portal-switch")));
    el
}

/// Builds a standard Portal card container with 4px radius and hairline border.
pub fn card(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.card())
        .border_1()
        .border_color(theme.border_hairline())
        .p(px(spacing::PORTAL_CARD_PAD_BLOCK))
}

/// Builds an opaque inline Portal card container with 4px radius and hairline border.
pub fn card_inline(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.card_inline())
        .border_1()
        .border_color(theme.border_hairline())
        .p(px(spacing::PORTAL_CARD_PAD_BLOCK))
}

/// Builds a 1px horizontal hairline divider.
pub fn divider(theme: &Theme) -> Div {
    div()
        .flex_none()
        .w_full()
        .h(px(1.0))
        .bg(theme.border_divider())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{IntoElement, JustifyContent};

    #[test]
    fn switch_matches_portal_geometry_and_alignment() {
        let theme = Theme::dark();

        let mut off = switch(false, &theme);
        assert_eq!(off.style().size.width, Some(px(28.0).into()));
        assert_eq!(off.style().size.height, Some(px(16.0).into()));
        assert_eq!(
            off.style().background,
            Some(theme.switch_track(false).into())
        );
        assert_eq!(off.style().justify_content, None);
        assert!(off.interactivity().element_id.is_some());

        let mut on = switch(true, &theme);
        assert_eq!(on.style().size.width, Some(px(28.0).into()));
        assert_eq!(on.style().size.height, Some(px(16.0).into()));
        assert_eq!(on.style().background, Some(theme.switch_track(true).into()));
        assert_eq!(on.style().justify_content, Some(JustifyContent::End));
        assert!(on.interactivity().element_id.is_some());
        assert_ne!(theme.switch_track(false), theme.switch_track(true));
    }

    #[test]
    fn buttons_and_badges_apply_tokens() {
        let theme = Theme::dark();

        let mut primary = button("ok", "Save", ButtonVariant::Primary, ButtonSize::Md, &theme);
        assert_eq!(primary.style().background, Some(theme.brand().into()));
        assert_eq!(primary.style().text.color, Some(theme.text_on_brand()));
        assert_eq!(
            primary.style().min_size.height,
            Some(px(spacing::PORTAL_ROW_CHROME).into())
        );

        let mut ghost = button("g", "Cancel", ButtonVariant::Ghost, ButtonSize::Sm, &theme);
        assert_eq!(ghost.style().border_widths.top, None);

        let mut secondary = button(
            "s",
            "Edit",
            ButtonVariant::Secondary,
            ButtonSize::Lg,
            &theme,
        );
        assert_eq!(secondary.style().border_widths.top, Some(px(1.0).into()));

        let mut icon_btn = icon_button("ib", Icon::Settings, 16.0, 28.0, &theme);
        assert_eq!(icon_btn.style().size.width, Some(px(28.0).into()));

        for tone in [
            BadgeTone::Neutral,
            BadgeTone::Brand,
            BadgeTone::Success,
            BadgeTone::Warning,
            BadgeTone::Waiting,
            BadgeTone::Danger,
            BadgeTone::PrOpen,
            BadgeTone::PrMerged,
            BadgeTone::PrClosed,
            BadgeTone::PrDraft,
        ] {
            let mut pill = badge("open", tone, BadgeStyle::Pill, &theme);
            assert_eq!(
                pill.style().corner_radii.top_left,
                Some(px(radius::PORTAL_RADIUS_ROUND).into())
            );
        }

        let mut tag = badge("json", BadgeTone::Neutral, BadgeStyle::FormatTag, &theme);
        assert_eq!(
            tag.style().text.font_size,
            Some(px(font_size::PORTAL_TYPE_KEYCAP_SIZE).into())
        );

        let mut outline = badge("link", BadgeTone::Neutral, BadgeStyle::Outline, &theme);
        assert_eq!(outline.style().border_widths.top, Some(px(1.0).into()));
    }

    #[test]
    fn structural_controls_wire_cleanly() {
        let theme = Theme::light();
        let mut kc = keycap("Cmd", &theme);
        assert_eq!(kc.style().background, Some(theme.keycap_fill().into()));
        let _row = kbd_row(["Cmd", "N"], &theme).into_any_element();
        let _hdr = section_header(
            "Items",
            Some(3),
            Some(true),
            Some(icon_button("add", Icon::Plus, 14.0, 24.0, &theme).into_any_element()),
            &theme,
        )
        .into_any_element();
        let _hdr_plain = section_header("Pinned", None, None, None, &theme).into_any_element();
        let _dot = status_dot(6.0, theme.status_info()).into_any_element();
        let mut c = card(&theme);
        assert_eq!(c.style().border_widths.top, Some(px(1.0).into()));
        let _ci = card_inline(&theme).into_any_element();
        let mut d = divider(&theme);
        assert_eq!(d.style().size.height, Some(px(1.0).into()));
    }

    #[test]
    fn controls_follow_custom_skin_tokens_without_portal_tint() {
        let portal = Theme::dark();
        for custom in [Theme::noir_dark(), Theme::mono_dark()] {
            // Neutral, PR-merged, and PR-draft badges pick up the skin's neutral fill/ink.
            let mut neutral = badge("Idle", BadgeTone::Neutral, BadgeStyle::Pill, &custom);
            assert_eq!(
                neutral.style().background,
                Some(custom.badge_neutral_fill().into())
            );
            assert_eq!(neutral.style().text.color, Some(custom.badge_neutral_ink()));
            assert_ne!(
                neutral.style().background,
                Some(portal.badge_neutral_fill().into())
            );

            for tone in [BadgeTone::PrMerged, BadgeTone::PrDraft] {
                let mut pr = badge("PR", tone, BadgeStyle::Pill, &custom);
                assert_eq!(
                    pr.style().background,
                    Some(custom.badge_neutral_fill().into())
                );
            }

            let mut tag = badge("json", BadgeTone::Neutral, BadgeStyle::FormatTag, &custom);
            assert_eq!(
                tag.style().background,
                Some(custom.badge_neutral_fill().into())
            );
            assert_eq!(tag.style().border_color, Some(custom.border_hairline()));

            // Switch track and secondary button follow skin-overridden tokens.
            let mut off = switch(false, &custom);
            assert_eq!(
                off.style().background,
                Some(custom.switch_track(false).into())
            );
            assert_ne!(
                off.style().background,
                Some(portal.switch_track(false).into())
            );

            let mut secondary = button(
                "sec",
                "Edit",
                ButtonVariant::Secondary,
                ButtonSize::Md,
                &custom,
            );
            assert_eq!(secondary.style().background, Some(custom.control().into()));
            assert_eq!(secondary.style().text.color, Some(custom.text_primary()));
            assert_eq!(
                secondary.style().border_color,
                Some(custom.border_control())
            );
            assert_ne!(secondary.style().text.color, Some(portal.text_primary()));
        }
    }

    #[test]
    fn danger_solid_hover_and_active_match_portal_controls_css() {
        let to_bytes = |c: Hsla| {
            let rgba: Rgba = c.into();
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            [b(rgba.r), b(rgba.g), b(rgba.b), b(rgba.a)]
        };
        for theme in [Theme::dark(), Theme::light()] {
            let (bg, hover, active, fg, border) =
                button_palette(ButtonVariant::DangerSolid, &theme);
            assert_eq!(bg, theme.danger_solid());
            assert_eq!(fg, theme.text_on_danger());
            assert_eq!(border, None);
            assert_eq!(to_bytes(hover), [0xad, 0x44, 0x3b, 0xff]);
            assert_eq!(to_bytes(active), [0x85, 0x22, 0x1a, 0xff]);
            assert_eq!(hover.a, bg.a);
            assert_eq!(active.a, bg.a);
        }
    }

    #[test]
    fn button_and_keycap_typography_and_padding_match_portal_spec() {
        let theme = Theme::dark();
        let mut sm = button("sm", "Ok", ButtonVariant::Primary, ButtonSize::Sm, &theme);
        assert_eq!(sm.style().padding.left, Some(px(10.0).into()));
        assert_eq!(sm.style().text.font_weight, Some(Theme::weight_medium()));

        let mut md = button("md", "Ok", ButtonVariant::Primary, ButtonSize::Md, &theme);
        assert_eq!(md.style().padding.left, Some(px(12.0).into()));

        let mut lg = button("lg", "Ok", ButtonVariant::Primary, ButtonSize::Lg, &theme);
        assert_eq!(lg.style().padding.left, Some(px(16.0).into()));

        let mut bordered = button(
            "b",
            "Edit",
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            &theme,
        );
        assert_eq!(bordered.style().padding.left, Some(px(9.0).into()));

        let mut kc = keycap("K", &theme);
        assert_eq!(kc.style().text.font_weight, Some(Theme::weight_display()));
        assert_eq!(kc.style().text.color, Some(theme.text_secondary()));
        assert_eq!(
            kc.style().text.font_family,
            Some(crate::theme::FONT_MONO.into())
        );

        let mut row = kbd_row(["Cmd", "K"], &theme);
        assert_eq!(row.style().gap.width, Some(px(4.0).into()));

        let mut c = card(&theme);
        assert_eq!(c.style().min_size.width, Some(px(0.0).into()));
        let mut ci = card_inline(&theme);
        assert_eq!(ci.style().min_size.width, Some(px(0.0).into()));
        let src = include_str!("controls.rs");
        let start = src.find("pub fn section_header(").unwrap();
        let end = start + src[start..].find("\n}\n").unwrap();
        assert!(src[start..end].contains("div().flex_none().ml_auto().child(action)"));
    }
}
