//! Transcript timestamps for the `display.timestamps` setting (`timeline-timestamp.tsx`).
//!
//! The host fills [`TranscriptMessage::clock`] and `ToolCallItem::clock` only while the setting is
//! on, so everything here draws nothing when it is off.
use gpui::{
    Div, FontFeatures, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div,
};
use wings_tokens::generated::colors::CONVERSATION_SCAFFOLD_META;
use wings_ui::Theme;
use wings_ui::scale::px;

/// Stamp text size (`text-[0.625rem]`).
const STAMP_TEXT_PX: f32 = 10.0;
/// Stamp line height (`leading-4`).
const STAMP_LINE_PX: f32 = 16.0;

fn stamp(clock: &str, theme: &Theme) -> Div {
    let digits = FontFeatures(std::sync::Arc::new(vec![("tnum".to_owned(), 1)]));
    div()
        .flex_none()
        .whitespace_nowrap()
        .font_family(wings_ui::faces::body())
        .font_features(digits)
        .text_size(px(STAMP_TEXT_PX))
        .line_height(px(STAMP_LINE_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.token_color("conversation-scaffold-meta", CONVERSATION_SCAFFOLD_META))
        .debug_selector(|| "timeline-timestamp".to_owned())
        .child(SharedString::from(clock.to_owned()))
}

fn stack() -> Div {
    div().flex().flex_col().w_full().min_w_0()
}

/// Puts the stamp on its own line above prose.
pub(crate) fn above(clock: Option<&str>, theme: &Theme, body: Div) -> Div {
    match clock {
        Some(clock) => stack().child(stamp(clock, theme).mb(px(2.0))).child(body),
        None => body,
    }
}

/// Puts the stamp under a user bubble, at its trailing edge, or centered under a notice.
pub(crate) fn below(clock: Option<&str>, trailing: bool, theme: &Theme, body: Div) -> Div {
    let Some(clock) = clock else { return body };
    let stamp = stamp(clock, theme);
    let stamp = if trailing {
        stamp.self_end().pr(px(6.0))
    } else {
        stamp.self_center()
    };
    stack().child(body).child(stamp)
}

/// Puts the stamp at the end of a tool or thought row, level with its first line.
pub(crate) fn trailing(clock: Option<&str>, theme: &Theme, row: impl IntoElement) -> Div {
    let Some(clock) = clock else {
        return stack().child(row);
    };
    div()
        .flex()
        .items_start()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .child(div().flex_1().min_w_0().child(row))
        .child(stamp(clock, theme).mt(px(4.0)))
}
