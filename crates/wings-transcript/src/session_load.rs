//! Empty-session loading placeholder and recovery states matching Desktop's
//! `thread/status.tsx` (`TranscriptPlaceholder`) and `resume-exhausted-overlay.tsx`.

use gpui::{
    AnyElement, Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, relative,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{font_size, line_height_px};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::scale::px;

use crate::model::{ActionHandler, TranscriptAction, TranscriptState, on_click_action};

/// Two prompt-and-answer skeleton turns matching Desktop's `PLACEHOLDER_TURNS`.
const PLACEHOLDER_TURNS: [&[f32]; 2] = [
    &[11.0 / 12.0, 4.0 / 5.0, 2.0 / 5.0],
    &[1.0, 10.0 / 12.0, 11.0 / 12.0, 1.0 / 2.0],
];

/// Renders the bottom-anchored transcript placeholder from frame 1 of a session
/// load (with the slow-wait label after 2 s), or the stranded-session recovery
/// overlay when a session has no painted rows.
pub(super) fn render_empty_session_state(
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<AnyElement> {
    if state.session_load_failed {
        return Some(render_failed_overlay(theme, handler).into_any_element());
    }
    if state.session_loading {
        let bar = theme.skeleton().opacity(0.6);
        let mut box_el = div()
            .flex_1()
            .w_full()
            .min_h_full()
            .flex()
            .flex_col()
            .justify_end()
            .overflow_hidden()
            .pb(px(32.0))
            .gap(px(12.0))
            .debug_selector(|| "transcript-session-loading".to_owned());
        for lines in PLACEHOLDER_TURNS {
            let mut turn = div().flex().flex_col().gap(px(12.0)).pt(px(16.0)).child(
                div()
                    .mb(px(12.0))
                    .h(px(32.0))
                    .w(relative(2.0 / 5.0))
                    .self_end()
                    .rounded(px(8.0))
                    .bg(bar),
            );
            for &width in lines {
                turn = turn.child(
                    div()
                        .h(px(12.0))
                        .w(relative(width))
                        .rounded(px(6.0))
                        .bg(bar),
                );
            }
            box_el = box_el.child(turn);
        }
        if state.session_loading_slow {
            box_el = box_el.child(
                div()
                    .self_center()
                    .pt(px(8.0))
                    .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                    .line_height(px(line_height_px::CONVERSATION_LINE_HEIGHT))
                    .text_color(theme.text_tertiary())
                    .debug_selector(|| "transcript-session-loading-slow".to_owned())
                    .child(SharedString::new_static(
                        strings::ASSISTANT_THREAD_WAITING_SLOW_RESPONSE,
                    )),
            );
        }
        return Some(box_el.into_any_element());
    }
    None
}

fn render_failed_overlay(theme: &Theme, handler: &ActionHandler) -> Div {
    let retry = button(
        ElementId::Name(SharedString::new_static("transcript-session-retry-btn")),
        strings::DESKTOP_RESUME_RETRY,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "transcript-session-retry".to_owned())
    .on_click(on_click_action(handler, TranscriptAction::RetrySessionLoad));

    let new_chat = button(
        ElementId::Name(SharedString::new_static("transcript-session-new-btn")),
        strings::ASSISTANT_THREAD_ERROR_START_NEW_SESSION,
        ButtonVariant::Secondary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "transcript-session-new".to_owned())
    .on_click(on_click_action(handler, TranscriptAction::StartNewSession));

    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .px(px(24.0))
        .debug_selector(|| "transcript-session-failed".to_owned())
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(SharedString::new_static(
                    strings::DESKTOP_RESUME_STRANDED_TITLE,
                )),
        )
        .child(
            div()
                .max_w(px(360.0))
                .text_center()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .line_height(px(line_height_px::CONVERSATION_LINE_HEIGHT))
                .text_color(theme.text_secondary())
                .child(SharedString::new_static(
                    strings::DESKTOP_RESUME_STRANDED_BODY,
                )),
        )
        .child(
            div()
                .mt(px(8.0))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(retry)
                .child(new_chat),
        )
}
