//! The menu of the arrow beside the microphone (`portal-voice-options-menu.tsx`).

use gpui::{
    Anchor, Deferred, Div, InteractiveElement, MouseButton, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_i18n::templates;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::menu::{menu_row_base, menu_surface};
use wings_ui::scale::px;

use crate::attach_menu::dismiss_beside_trigger;
use crate::menu_nav::{self, VOICE_MENU_ID};
use crate::menus::{MenuAnchor, model_picker, wrap_deferred_popover};
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::more_menu::{MORE_MENU_GAP_PX, MORE_MENU_MIN_WIDTH, build_more_separator, wake_phrase};

pub(crate) fn render(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    handler: &ActionHandler,
) -> Deferred {
    let menu = surface(state, anchor, theme, handler);
    let gap = point(px(0.0), px(-MORE_MENU_GAP_PX));
    wrap_deferred_popover(anchor, Anchor::BottomRight, Anchor::TopRight, gap, menu)
}

/// "hey josé" as "Hey José".
fn title_case(phrase: &str) -> String {
    let mut out = String::with_capacity(phrase.len());
    let mut starts = true;
    for c in phrase.chars() {
        if starts {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        starts = c.is_whitespace();
    }
    out
}

/// The 30×18 switch in front of a row (`.portal-composer-switch`).
fn switch(on: bool, theme: &Theme) -> Div {
    let ink = theme.token_color("portal-raw-ink-50", colors::PORTAL_RAW_INK_50);
    let (edge, knob) = if on {
        (theme.brand(), theme.text_on_brand())
    } else {
        (ink, ink)
    };
    div()
        .flex_none()
        .w(px(30.0))
        .h(px(18.0))
        .border(px(1.5))
        .border_color(edge)
        .rounded(px(9.0))
        .when(on, |el| el.bg(theme.brand()))
        .flex()
        .items_center()
        .pl(px(if on { 15.0 } else { 3.0 }))
        .child(div().size(px(9.0)).rounded(px(4.5)).bg(knob))
}

fn row(
    id: &'static str,
    on: bool,
    text: Div,
    action: ComposerAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover = theme.floating_hover();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .min_h(px(36.0))
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
        .role(gpui::accesskit::Role::Switch)
        .aria_toggled(on.into())
        .on_click(on_click_action(handler, action))
        .child(switch(on, theme))
        .child(text.min_w_0().flex_1())
}

fn surface(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let problem = !state.wake_notice.is_empty();
    let hint: SharedString = if problem {
        state.wake_notice.clone().into()
    } else {
        templates::wake_word_hint(&title_case(wake_phrase(state))).into()
    };
    let ink = if problem {
        theme.status_error_ink()
    } else {
        theme.text_tertiary()
    };
    let hint = div()
        .debug_selector(|| "composer-voice-hint".to_owned())
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .line_height(px(font_size::PORTAL_TYPE_MICRO_SIZE * 1.35))
        .text_color(ink)
        .child(hint);
    let wake = div().child(s::COMPOSER_WAKE_WORD_LABEL).child(hint);
    let hover = theme.floating_hover();
    let settings = menu_nav::row(
        VOICE_MENU_ID,
        s::COMPOSER_VOICE_SETTINGS,
        ComposerAction::OpenVoiceSettings,
        theme,
        handler,
        menu_row_base(theme)
            .id("composer-voice-settings")
            .debug_selector(|| "composer-voice-settings".to_owned())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
            .on_click(on_click_action(handler, ComposerAction::OpenVoiceSettings))
            .role(gpui::accesskit::Role::MenuItem)
            .aria_label(s::COMPOSER_VOICE_SETTINGS)
            .child(s::COMPOSER_VOICE_SETTINGS)
            .child(div().ml_auto().text_color(theme.text_tertiary()).child("›")),
    );
    let surface = menu_surface(theme)
        .w(px(VOICE_MENU_WIDTH))
        .debug_selector(|| VOICE_MENU_ID.to_owned())
        .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
        .on_mouse_down_out(dismiss_beside_trigger(handler, anchor))
        .child(menu_nav::row(
            VOICE_MENU_ID,
            s::COMPOSER_WAKE_WORD_LABEL,
            ComposerAction::ToggleWakeWord,
            theme,
            handler,
            row(
                "composer-voice-wake",
                state.wake_word_enabled,
                wake,
                ComposerAction::ToggleWakeWord,
                theme,
                handler,
            ),
        ))
        .child(menu_nav::row(
            VOICE_MENU_ID,
            s::COMPOSER_SPEAK_REPLIES,
            ComposerAction::ToggleSpeakReplies,
            theme,
            handler,
            row(
                "composer-voice-speak",
                state.speak_replies,
                div().child(s::COMPOSER_SPEAK_REPLIES),
                ComposerAction::ToggleSpeakReplies,
                theme,
                handler,
            ),
        ))
        .child(build_more_separator(theme))
        // Wings has no live voice yet, so a call is always this kind.
        .child(
            div()
                .debug_selector(|| "composer-voice-call-kind".to_owned())
                .px(px(8.0))
                .py(px(6.0))
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .line_height(px(font_size::PORTAL_TYPE_META_SIZE * 1.35))
                .child(s::REDESIGN_VOICE_KINDS_MENU_CHAT),
        )
        .child(settings);
    menu_nav::wrap_surface(VOICE_MENU_ID, surface)
}

/// `min-w-56`, and as wide as the call line needs; a long reason wraps instead of widening it.
const VOICE_MENU_WIDTH: f32 = MORE_MENU_MIN_WIDTH + 16.0;

#[cfg(test)]
mod tests {
    use super::title_case;

    #[test]
    fn the_phrase_reads_like_a_name() {
        assert_eq!(title_case("hey josé élan"), "Hey José Élan");
    }
}
