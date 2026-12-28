//! The composer's filled primary button.

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, Stateful, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use super::toolbar_busy;
use crate::connection_notice::{render_disabled_send_button, render_disabled_talk_button};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::names::Named;
use crate::toolbar::build_voice_tooltip;
use crate::view::CONTROL_SIZE_PX;
use crate::voice_ui::VoiceAction;

/// Size of the empty-composer Talk glyph (`iconSize.sm` / `size-3.5` / `14px`,
/// `28e866ada7` `portal-actions.tsx:194`, `lib/icons.ts:154,306`).
pub(super) const TALK_ICON_SIZE_PX: f32 = 14.0;

#[cfg(test)]
pub(crate) fn render_send_button(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    render_primary(state, theme, handler, None)
}

/// Builds the one filled button: Stop, Send, stop-and-send while dictating, or Talk.
pub(super) fn render_primary(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds: Option<&crate::menus::TriggerBounds>,
) -> Stateful<Div> {
    let brand_hover = theme.brand_hover();
    let brand_pressed = theme.brand_pressed();
    let base = div()
        .id("composer-send")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(CONTROL_SIZE_PX))
        .rounded_full();

    // `584faaea58acf` `portal-actions.tsx:129-197`, `portal-composer.css:1250-1278`:
    // Stop and empty-composer Talk share the high-contrast CTA circle; Send uses brand.
    // Stop stays primary for the entire busy turn even when a draft payload is present.
    let has_payload = state.has_payload();
    if toolbar_busy::shows_primary_stop(state) {
        let stop = base
            .debug_selector(|| "portal-composer-stop".to_owned())
            .bg(theme.composer_cta_fill())
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(handler, ComposerAction::Stop));
        let stop = if state.send_disabled {
            // Row 24: offline Stop remains clickable and queues stop-on-reconnect.
            let tip = *theme;
            stop.button_name(strings::COMPOSER_STOP, true, theme)
                .timed_tooltip(TipKind::Hoverable, move |_, cx| {
                    build_voice_tooltip(wings_i18n::stop::WAITS, tip, cx)
                })
        } else {
            stop.named_hoverable(strings::COMPOSER_STOP, true, theme)
        };
        stop.child(icon(
            Icon::StopSolid,
            TALK_ICON_SIZE_PX,
            theme.composer_cta_ink(),
        ))
    } else if state.voice_active && !state.transcribing && !state.send_disabled {
        base.debug_selector(|| "composer-send".to_owned())
            .bg(theme.brand())
            .cursor_pointer()
            .hover(move |s| s.bg(brand_hover))
            .active(move |s| s.bg(brand_pressed))
            .named_hoverable(strings::COMPOSER_STOP_AND_SEND, true, theme)
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(
                handler,
                ComposerAction::Voice(VoiceAction::SendDictation),
            ))
            .child(icon(Icon::Send, 16.0, theme.text_on_brand()))
    } else if !state.send_disabled && has_payload {
        crate::menus::draft_control(
            base.debug_selector(|| "composer-send".to_owned()),
            "composer-send",
            bounds,
        )
        .bg(theme.brand())
        .cursor_pointer()
        .hover(move |s| s.bg(brand_hover))
        .active(move |s| s.bg(brand_pressed))
        .named_hoverable(strings::COMPOSER_SEND, true, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(handler, ComposerAction::Submit))
        .child(icon(Icon::Send, 16.0, theme.text_on_brand()))
    } else if has_payload && state.send_disabled {
        render_disabled_send_button(base.debug_selector(|| "composer-send".to_owned()), theme)
    } else if state.send_disabled {
        render_disabled_talk_button(
            base.debug_selector(|| "composer-send".to_owned()),
            TALK_ICON_SIZE_PX,
            theme,
        )
    } else if state.voice.unavailable {
        let why = strings::NOTIFICATIONS_VOICE_MICROPHONE_UNSUPPORTED;
        render_disabled_talk_button(
            base.debug_selector(|| "composer-send".to_owned()),
            TALK_ICON_SIZE_PX,
            theme,
        )
        .named_hoverable(why, false, theme)
    } else {
        let transcribing = state.transcribing;
        base.debug_selector(|| "composer-send".to_owned())
            .bg(theme.composer_cta_fill())
            .cursor_pointer()
            .when(transcribing, |el| el.opacity(theme.opacity_disabled()))
            .when(!transcribing, |el| {
                el.named_hoverable(strings::COMPOSER_TALK_TO_HERMES, true, theme)
            })
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(
                handler,
                ComposerAction::Voice(VoiceAction::ToggleTalk),
            ))
            // `28e866ada7` `lib/pixel-icons.ts:33`: `AudioLines` maps to `audio-waveform`.
            .child(icon(
                Icon::AudioWaveform,
                TALK_ICON_SIZE_PX,
                theme.composer_cta_ink(),
            ))
    }
}
