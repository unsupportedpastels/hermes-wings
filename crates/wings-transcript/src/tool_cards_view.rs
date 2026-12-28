//! Interactive protocol-backed tool cards (`theme.pick`, `setup_beat`, and
//! `connection.request` from `wings_protocol::core::tool_cards`).

use std::rc::Rc;
use wings_ui::scale::{chat_px, px};

use gpui::{
    App, Div, ElementId, Hsla, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::PortalAccent as ProtoAccent;
use wings_protocol::core::tool_cards::{ALL_SWATCH_IDS, THEME_SWATCHES};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::controls::{BadgeStyle, BadgeTone, ButtonSize, ButtonVariant, badge, button, card};
use wings_ui::icon::icon;
use wings_ui::theme::PortalAccent as UiAccent;
use wings_ui::{Theme, ThemeSkin};

use crate::connection_card::ConnectionUi;
use crate::model::{
    ActionHandler, InteractiveToolCard, SetupBeatOption, TranscriptAction, on_click_action,
};

const TOOL_CARD_MAX_WIDTH_PX: f32 = 640.0;

fn map_accent(accent: ProtoAccent) -> UiAccent {
    match accent {
        ProtoAccent::Blue => UiAccent::Blue,
        ProtoAccent::Violet => UiAccent::Violet,
        ProtoAccent::Pink => UiAccent::Pink,
        ProtoAccent::Red => UiAccent::Red,
        ProtoAccent::Orange => UiAccent::Orange,
        ProtoAccent::Yellow => UiAccent::Yellow,
        ProtoAccent::Green => UiAccent::Green,
        ProtoAccent::Cyan => UiAccent::Cyan,
        ProtoAccent::Custom(rgb) => UiAccent::Custom(rgb),
    }
}

fn swatch_color(id: &str, theme: &Theme) -> Hsla {
    if let Some((_, _, accent)) = THEME_SWATCHES.iter().find(|(k, _, _)| *k == id) {
        theme
            .with_skin(ThemeSkin::Portal)
            .with_accent(map_accent(*accent))
            .brand()
    } else if id == "mono" {
        theme.with_skin(ThemeSkin::Mono).text_primary()
    } else {
        theme.text_secondary()
    }
}

/// The card's question or section label (`CARD_LABEL_CLASS`, `setup-beat/card-type.ts:5-6`).
fn card_label(title: SharedString, theme: &Theme) -> Div {
    div()
        .min_w_0()
        .text_size(chat_px(font_size::CONVERSATION_TOOL_FONT_SIZE))
        .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_tertiary())
        .child(title)
}

/// The name of one choice (`CARD_OPTION_CLASS`, `setup-beat/card-type.ts:9`).
fn option_name(title: SharedString, theme: &Theme) -> Div {
    div()
        .text_size(chat_px(font_size::CONVERSATION_CAPTION_FONT_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_primary())
        .child(title)
}

fn card_header(glyph: Icon, title: SharedString, tag: Option<&str>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .w_full()
        .min_w_0()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .min_w_0()
                .flex_shrink(1.0)
                .gap(px(6.0))
                .child(icon(glyph, 15.0, theme.text_secondary()).flex_shrink_0())
                .child(card_label(title, theme)),
        )
        .when_some(tag.filter(|s| !s.is_empty()), |row, label| {
            row.child(badge(
                label.to_owned(),
                BadgeTone::Neutral,
                BadgeStyle::FormatTag,
                theme,
            ))
        })
}

fn card_shell(selector: &'static str, theme: &Theme) -> Div {
    card(theme)
        .w_full()
        .min_w_0()
        .max_w(px(TOOL_CARD_MAX_WIDTH_PX))
        .overflow_hidden()
        .gap(px(10.0))
        .p(px(12.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.card_inline())
        .border_color(theme.border_hairline())
        .debug_selector(move || selector.to_owned())
}

fn build_accent_swatches(
    prefix: &str,
    theme: &Theme,
    handler: &ActionHandler,
    make_action: impl Fn(&str) -> TranscriptAction,
) -> Div {
    let hover_bg = theme.control_hover();
    let mut row = div().flex().flex_wrap().items_center().gap(px(6.0));
    for (id, label) in ALL_SWATCH_IDS {
        let el_id = ElementId::Name(SharedString::from(format!("{prefix}-swatch-{id}")));
        row = row.child(
            div()
                .id(el_id)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(theme.control())
                .border_1()
                .border_color(theme.border_control())
                .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_primary())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(on_click_action(handler, make_action(id)))
                .child(
                    div()
                        .flex_none()
                        .size(px(10.0))
                        .rounded_full()
                        .bg(swatch_color(id, theme)),
                )
                .child(SharedString::new_static(label)),
        );
    }
    row
}

fn build_layout_choices(
    prefix: &str,
    theme: &Theme,
    handler: &ActionHandler,
    make_action: impl Fn(&str) -> TranscriptAction,
) -> Div {
    let choices = [
        (
            "sidebar-left",
            strings::ASSISTANT_THEME_PICKER_BASIC,
            strings::ASSISTANT_THEME_PICKER_BASIC_DETAIL,
        ),
        (
            "terminal-deck",
            strings::ASSISTANT_THEME_PICKER_ELITE,
            strings::ASSISTANT_THEME_PICKER_ELITE_DETAIL,
        ),
    ];
    let hover_bg = theme.control_hover();
    let mut row = div().flex().flex_wrap().w_full().min_w_0().gap(px(8.0));
    for (id, title, detail) in choices {
        let el_id = ElementId::Name(SharedString::from(format!("{prefix}-layout-{id}")));
        row = row.child(
            div()
                .id(el_id)
                .flex_1()
                .min_w(px(180.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(10.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(theme.control())
                .border_1()
                .border_color(theme.border_control())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(on_click_action(handler, make_action(id)))
                .child(option_name(title.into(), theme))
                .child(
                    div()
                        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                        .line_height(chat_px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
                        .text_color(theme.text_tertiary())
                        .child(detail),
                ),
        );
    }
    row
}

fn render_theme_pick(picker: &str, theme: &Theme, handler: &ActionHandler) -> Div {
    let is_layout = picker == "layout";
    let (glyph, title) = if is_layout {
        (Icon::Layout, strings::ASSISTANT_THEME_PICKER_LAYOUT)
    } else {
        (Icon::Sparkle, strings::ASSISTANT_THEME_PICKER_ACCENT)
    };
    let body = if is_layout {
        build_layout_choices("theme-pick", theme, handler, |id| {
            TranscriptAction::AnswerThemePick(id.to_owned())
        })
    } else {
        build_accent_swatches("theme-pick", theme, handler, |id| {
            TranscriptAction::AnswerThemePick(id.to_owned())
        })
    };
    let cancel = button(
        "theme-pick-cancel",
        strings::COMMON_CANCEL,
        ButtonVariant::Ghost,
        ButtonSize::Sm,
        theme,
    )
    .on_click(on_click_action(
        handler,
        TranscriptAction::AnswerThemePick(String::new()),
    ));
    card_shell("transcript-theme-pick-card", theme)
        .child(card_header(
            glyph,
            SharedString::new_static(title),
            None,
            theme,
        ))
        .child(body)
        .child(div().flex().justify_end().w_full().child(cancel))
}

fn beat_meta(beat: &str) -> (Icon, Option<&'static str>) {
    match beat {
        "name" => (Icon::CircleQuestion, Some(strings::FIRST_RUN_BEATS_NAME)),
        "theme" => (Icon::Sparkle, Some(strings::FIRST_RUN_BEATS_THEME)),
        "layout" => (Icon::Layout, Some(strings::FIRST_RUN_BEATS_LAYOUT)),
        "plugins" => (Icon::Blocks, Some(strings::FIRST_RUN_BEATS_PLUGINS)),
        "connectors" => (Icon::Plug, Some(strings::FIRST_RUN_BEATS_CONNECTORS)),
        "tour" => (Icon::CircleQuestion, Some(strings::FIRST_RUN_BEATS_TOUR)),
        "build" => (Icon::CircleQuestion, Some(strings::FIRST_RUN_BEATS_BUILD)),
        _ => (Icon::CircleQuestion, None),
    }
}

fn render_setup_beat(
    beat: &str,
    question: &str,
    options: &[SetupBeatOption],
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let (glyph, tag) = beat_meta(beat);
    let q = question.trim();
    let title = if q.is_empty() {
        SharedString::new_static(tag.unwrap_or(strings::FIRST_RUN_GUIDE_TITLE))
    } else {
        SharedString::from(q.to_owned())
    };
    let body = if !options.is_empty() {
        let mut row = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, opt) in options.iter().enumerate() {
            let label = if opt.label.trim().is_empty() {
                opt.id.clone()
            } else {
                opt.label.clone()
            };
            let el_id = ElementId::Name(SharedString::from(format!("setup-beat-opt-{idx}")));
            row = row.child(
                button(
                    el_id,
                    label,
                    ButtonVariant::Secondary,
                    ButtonSize::Sm,
                    theme,
                )
                .flex_shrink_0()
                .on_click(on_click_action(
                    handler,
                    TranscriptAction::AnswerSetupBeat(opt.id.clone()),
                )),
            );
        }
        Some(row)
    } else if beat == "theme" {
        Some(build_accent_swatches("setup-beat", theme, handler, |id| {
            TranscriptAction::AnswerSetupBeat(id.to_owned())
        }))
    } else if beat == "layout" {
        Some(build_layout_choices("setup-beat", theme, handler, |id| {
            TranscriptAction::AnswerSetupBeat(id.to_owned())
        }))
    } else {
        None
    };
    let skip = button(
        "setup-beat-skip",
        strings::COMMON_SKIP,
        ButtonVariant::Ghost,
        ButtonSize::Sm,
        theme,
    )
    .on_click(on_click_action(
        handler,
        TranscriptAction::AnswerSetupBeat(String::new()),
    ));
    card_shell("transcript-setup-beat-card", theme)
        .child(card_header(glyph, title, tag, theme))
        .when_some(body, ParentElement::child)
        .child(div().flex().justify_end().w_full().child(skip))
}

/// Renders a standalone protocol-backed interactive tool card.
pub fn render_interactive_tool_card(
    card_model: &InteractiveToolCard,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_interactive_tool_card_with_handler(card_model, &ConnectionUi::default(), theme, &handler)
}

pub(crate) fn render_interactive_tool_card_with_handler(
    card_model: &InteractiveToolCard,
    ui: &ConnectionUi,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    match card_model {
        InteractiveToolCard::ThemePick { picker } => render_theme_pick(picker, theme, handler),
        InteractiveToolCard::SetupBeat {
            beat,
            question,
            options,
        } => render_setup_beat(beat, question, options, theme, handler),
        InteractiveToolCard::Connection(card) => {
            crate::connection_card::render(card, ui, theme, handler)
        }
    }
}

pub(crate) fn render_active_tool_card_slot(
    card_model: &InteractiveToolCard,
    ui: &ConnectionUi,
    max_width: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    div()
        .flex_none()
        .w_full()
        .min_w_0()
        .max_w(px(max_width))
        .mx_auto()
        .px(px(spacing::PORTAL_COMPOSER_INSET))
        .py(px(8.0))
        .child(render_interactive_tool_card_with_handler(
            card_model, ui, theme, handler,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_text_uses_the_conversations_small_sizes() {
        for theme in [Theme::dark(), Theme::light()] {
            let mut label = card_label("Pick a color".into(), &theme);
            let text = &label.style().text;
            assert_eq!(text.font_size, Some(px(12.0).into()));
            assert_eq!(text.line_height, Some(px(16.0).into()));
            assert_eq!(text.color, Some(theme.text_tertiary()));
            let mut name = option_name("Wide".into(), &theme);
            assert_eq!(name.style().text.font_size, Some(px(12.0).into()));
        }
    }
}
