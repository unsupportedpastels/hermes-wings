//! The status row below the last message.

use gpui::{Div, ParentElement, Styled, div, prelude::FluentBuilder};
use wings_i18n::generated::format_plural;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::cards::{SCAFFOLD_REST_OPACITY, STATUS_SPINNER_PX};
use crate::model::{MessageRole, TranscriptMessage, TranscriptState};
use crate::turn_layout::{BlockKind, message_blocks};
use crate::view::wait_anim::{build_wait_row, scaffold_meta_truncate};

/// Top margin above a tail wait row seated under an assistant/system message
/// (`0.75rem` / `12px`, `519585b` `thread/redesign.css:21, 1572`).
pub(crate) const TAIL_WAIT_MARGIN_AFTER_ASSISTANT_PX: f32 = 12.0;
/// Top margin before the appended tail wait row.
pub(crate) fn tail_wait_row_top_margin(last: Option<&TranscriptMessage>) -> f32 {
    match last.map(|m| m.role) {
        Some(MessageRole::User) => (spacing::PORTAL_CONVERSATION_TURN_GAP
            - spacing::PORTAL_CONVERSATION_PROMPT_CLEARANCE)
            .max(0.0),
        Some(_) => TAIL_WAIT_MARGIN_AFTER_ASSISTANT_PX,
        None => 0.0,
    }
}

/// Left inset of the wait row right under tool rows (`redesign.css:1575-1583`).
pub(crate) const WAIT_ROW_TOOL_INDENT_PX: f32 = 16.0;

/// The wait row appended after the last message, set in under a run of tool rows.
pub(crate) fn build_tail_wait_row(state: &TranscriptState, theme: &Theme) -> Div {
    let last = state.messages.last();
    let under_tools = last.is_some_and(|m| message_blocks(m).last() == Some(&BlockKind::Tool));
    if !state.busy {
        return build_resume_notice(state.wait.resume_count, theme);
    }
    let mt = tail_wait_row_top_margin(last);
    build_wait_row(theme, &state.wait, state.provider_wait.as_deref())
        .when(mt > 0.0, |el| el.mt(px(mt)))
        .when(under_tools, |el| el.pl(px(WAIT_ROW_TOOL_INDENT_PX)))
}

/// Says that an idle chat picks up again once its subagents finish (`status.tsx:334-357`).
fn build_resume_notice(count: usize, theme: &Theme) -> Div {
    let ink = theme.token_color(
        "conversation-scaffold-text",
        colors::CONVERSATION_SCAFFOLD_TEXT,
    );
    let label = format_plural("assistant.thread.resumeWhenBackgroundDone", count);
    div()
        .mt(px(spacing::PORTAL_CONVERSATION_TURN_GAP))
        .flex()
        .items_center()
        .min_w_0()
        .gap(px(6.0))
        .opacity(SCAFFOLD_REST_OPACITY)
        .child(icon(Icon::UpdatesSync, STATUS_SPINNER_PX, ink))
        .child(scaffold_meta_truncate(label.unwrap_or_default(), theme).text_color(ink))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::wait_anim::should_show_tail_wait_row;

    #[test]
    fn an_idle_chat_with_running_subagents_says_it_will_resume() {
        let mut state = TranscriptState {
            messages: vec![TranscriptMessage::default()].into(),
            ..TranscriptState::default()
        };
        assert!(!should_show_tail_wait_row(&state));
        state.wait.resume_count = 2;
        assert!(should_show_tail_wait_row(&state));
        let mut row = build_tail_wait_row(&state, &Theme::dark());
        assert_eq!(row.style().opacity, Some(SCAFFOLD_REST_OPACITY));
        assert_eq!(row.style().margin.top, Some(px(30.0).into()));
        let text = |n| format_plural("assistant.thread.resumeWhenBackgroundDone", n);
        let one = "Will resume when the background task finishes";
        assert_eq!(text(1).as_deref(), Some(one));
        let two = "Will resume when 2 background tasks finish";
        assert_eq!(text(2).as_deref(), Some(two));
    }
}
