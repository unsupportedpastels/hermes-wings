//! A scheduled job's report: a quiet title, the report as Markdown, then its files.
//!
//! It reads like a reply because the job wrote it, though the row keeps the role it was stored with.
use crate::growing::Blocks;
use crate::markdown::{parse_markdown_for_message, render_blocks_for_message, with_syntax_cache};
use crate::message_actions::{render_user_hover_actions_for_message, user_message_group_name};
use crate::model::{ActionHandler, MessageRole, TranscriptMessage, TranscriptState};
use crate::view::attachment_thumb::render_attachments_strip_with_images;
use gpui::{
    Div, InteractiveElement, ParentElement, SharedString, Styled, div, prelude::FluentBuilder,
};
use wings_protocol::core::history::scheduled_report::{ScheduledReport, delivery, manual_run};
use wings_tokens::generated::{font_size, line_height_px};
use wings_ui::Theme;
use wings_ui::scale::px;

/// The report a user-role row delivers, or `None` for something a person wrote.
pub(crate) fn delivered(msg: &TranscriptMessage) -> Option<ScheduledReport<'_>> {
    (msg.role == MessageRole::User && !msg.streaming)
        .then(|| delivery(&msg.content, !msg.attachments.is_empty()))?
}

/// The report of a finished manual run, or `None` for any other background result.
pub(crate) fn finished_run(msg: &TranscriptMessage) -> Option<ScheduledReport<'_>> {
    (msg.notice_kind.as_deref() == Some("async_delegation_complete"))
        .then(|| manual_run(msg.notice_detail.as_deref()?))?
}

/// The title line. A delivered report names its origin, a manual run is named by its job.
fn heading(report: &ScheduledReport<'_>) -> String {
    match report.diagnostics {
        Some(_) => report.title.to_owned(),
        None => format!("Cron delivery: {}", report.title),
    }
}

pub(crate) fn render_report(
    prefix: &str,
    report: &ScheduledReport<'_>,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let title = div()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::CONVERSATION_CAPTION_LINE_HEIGHT))
        .text_color(theme.text_secondary())
        .child(SharedString::from(heading(report)));
    let scope = if msg.id.is_empty() { prefix } else { &msg.id };
    let blocks: Blocks = parse_markdown_for_message(report.body, false).into();
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(6.0))
        .debug_selector(|| "transcript-scheduled-report".to_owned())
        .child(title)
        .when_some(report.delivery_failure(), |col, line| {
            col.child(
                div()
                    .min_w_0()
                    .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.status_danger())
                    .child(SharedString::from(line.to_owned())),
            )
        })
        .when(!blocks.is_empty(), |col| {
            col.child(with_syntax_cache(true, || {
                render_blocks_for_message(&blocks, prefix, scope, state, theme, handler, None)
            }))
        })
        .when(!msg.attachments.is_empty(), |col| {
            col.child(render_attachments_strip_with_images(
                prefix,
                &msg.attachments,
                &state.attachment_images,
                theme,
                handler,
            ))
        })
}

/// Draws a delivered report in place of a user bubble, keeping that row's Copy and Edit.
pub(crate) fn render_delivery(
    prefix: &str,
    report: &ScheduledReport<'_>,
    msg: &TranscriptMessage,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let actions =
        render_user_hover_actions_for_message(prefix, &msg.id, &msg.content, theme, handler);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .group(user_message_group_name(prefix))
        .child(render_report(prefix, report, msg, state, theme, handler))
        .child(actions.justify_start())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: MessageRole, content: &str) -> TranscriptMessage {
        TranscriptMessage {
            id: "r1".into(),
            role,
            content: content.into(),
            ..Default::default()
        }
    }

    #[test]
    fn only_real_reports_leave_their_usual_row() {
        let sent = message(MessageRole::User, "[Cron delivery: Weather]\n**Sunny**");
        assert_eq!(
            heading(&delivered(&sent).unwrap()),
            "Cron delivery: Weather"
        );
        assert!(delivered(&message(MessageRole::User, "**Sunny**")).is_none());
        assert!(delivered(&message(MessageRole::Assistant, &sent.content)).is_none());

        let run =
            "Cron job 'Brief' (j1) finished its manual run.\nResult: ok\n--- JOB OUTPUT ---\n# Hi";
        let mut note = message(MessageRole::System, "background agent work finished");
        note.notice_detail = Some(run.into());
        assert!(finished_run(&note).is_none());
        note.notice_kind = Some("async_delegation_complete".into());
        assert_eq!(heading(&finished_run(&note).unwrap()), "Brief");
    }
}
