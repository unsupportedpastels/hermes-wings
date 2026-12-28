//! A `delegate_task` call as the list of tasks it handed out.
//!
//! Mirrors `tool/delegate.tsx` and `tool/work-task.tsx`: one quiet line per task with its goal,
//! its status in words and, when the child reported any, its own activity folded underneath.

use std::rc::Rc;
use wings_ui::scale::{chat_px, px};

use gpui::{
    App, Div, ElementId, Hsla, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::{function_signature, strings};
use wings_i18n::text;
use wings_icons::generated::Icon;
use wings_protocol::core::subagents::{DelegateProgress, DelegateRowStatus};
use wings_protocol::tool_title::format_duration_seconds;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};

use crate::cards::{SCAFFOLD_REST_OPACITY, WAIT_LABEL_LINE_HEIGHT_PX, build_tool_count_label};
use crate::model::{ActionHandler, ToolCallItem, TranscriptAction, on_click_action};
use crate::view::wait_anim::{scaffold_caret, scaffold_meta_truncate};
use crate::wait_status::format_elapsed;

const TASK_ROW_GROUP: SharedString = SharedString::new_static("delegate-task-row");
/// Size of the "open in new window" button beside a task (`size-5`).
const OPEN_BUTTON_PX: f32 = 20.0;

/// Presentation status of a delegated task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DelegateCardStatus {
    /// Waiting to start.
    Queued,
    /// Working now.
    Running,
    /// Finished.
    #[default]
    Done,
    /// Ended with an error.
    Failed,
    /// Stopped before it finished.
    Interrupted,
    /// Sent to the background; nothing here is watching it.
    Dispatched,
}

impl DelegateCardStatus {
    /// Returns `true` while the child runs. One that waits has not started, so nothing counts up.
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Running)
    }

    /// The status in words (`work-task.tsx:21-60`).
    pub const fn status_label(self) -> &'static str {
        match self {
            Self::Queued => strings::AGENTS_QUEUED,
            Self::Running => strings::ASSISTANT_THREAD_WORK_CHECKING,
            Self::Failed | Self::Interrupted => strings::ASSISTANT_THREAD_WORK_FAILED,
            Self::Done => strings::ASSISTANT_THREAD_WORK_COMPLETE,
            Self::Dispatched => strings::ASSISTANT_THREAD_WORK_DISPATCHED,
        }
    }

    fn ink(self, theme: &Theme) -> Hsla {
        match self {
            Self::Done => theme.status_success(),
            Self::Failed | Self::Interrupted => {
                theme.token_color("portal-text-danger", colors::PORTAL_TEXT_DANGER)
            }
            Self::Queued | Self::Running | Self::Dispatched => theme.text_tertiary(),
        }
    }
}

impl From<DelegateRowStatus> for DelegateCardStatus {
    fn from(status: DelegateRowStatus) -> Self {
        match status {
            DelegateRowStatus::Queued => Self::Queued,
            DelegateRowStatus::Running => Self::Running,
            DelegateRowStatus::Completed => Self::Done,
            DelegateRowStatus::Failed => Self::Failed,
            DelegateRowStatus::Interrupted => Self::Interrupted,
            DelegateRowStatus::Dispatched => Self::Dispatched,
        }
    }
}

impl From<DelegateCardStatus> for DelegateRowStatus {
    fn from(status: DelegateCardStatus) -> Self {
        match status {
            DelegateCardStatus::Queued => Self::Queued,
            DelegateCardStatus::Running => Self::Running,
            DelegateCardStatus::Done => Self::Completed,
            DelegateCardStatus::Failed => Self::Failed,
            DelegateCardStatus::Interrupted => Self::Interrupted,
            DelegateCardStatus::Dispatched => Self::Dispatched,
        }
    }
}

/// One delegated task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DelegateCardRow {
    /// Stable row identifier.
    pub id: String,
    /// The task as it was handed out.
    pub goal: String,
    /// Model the child ran on, when reported.
    pub model: Option<String>,
    /// The child's own session, when it reported one.
    pub session_id: Option<String>,
    /// Current status.
    pub status: DelegateCardStatus,
    /// Seconds since a live child started.
    pub elapsed_secs: Option<u64>,
    /// Measured length of a finished child.
    pub duration_ms: Option<u64>,
    /// Relayed activity, oldest first.
    pub activity: Vec<String>,
    /// No child was ever made for it; `activity` holds the reason.
    pub refused: bool,
}

/// Opens the child's session, when it reported one. A refused task has no child to open.
pub fn delegate_open_action(row: &DelegateCardRow) -> Option<TranscriptAction> {
    row.session_id
        .as_deref()
        .filter(|_| !row.refused)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|sid| TranscriptAction::OpenSession(sid.to_owned()))
}

/// Gap between the tasks of one list (`thread/redesign.css:1758-1760`).
const TASK_GAP_PX: f32 = 8.0;

/// The child's non-blank activity lines, oldest first.
pub(crate) fn activity_lines(row: &DelegateCardRow) -> Vec<&str> {
    let lines = row.activity.iter().map(|s| s.trim());
    lines.filter(|s| !s.is_empty()).collect()
}

fn duration_text(row: &DelegateCardRow) -> Option<String> {
    let ms = row.duration_ms.filter(|&ms| ms > 0)?;
    Some(format_duration_seconds(ms as f64 / 1_000.0)).filter(|s| !s.is_empty())
}

/// The quiet words after a task's goal: its status, then its length when no activity holds it.
pub(crate) fn task_meta(row: &DelegateCardRow) -> (&'static str, Option<String>) {
    let length = duration_text(row).filter(|_| activity_lines(row).is_empty());
    (row.status.status_label(), length)
}

fn element_id(kind: &str, tool_id: &str, row_id: &str) -> ElementId {
    ElementId::Name(SharedString::from(format!(
        "delegate-{kind}-{tool_id}-{row_id}"
    )))
}

fn build_open_button(
    tool_id: &str,
    row: &DelegateCardRow,
    theme: &Theme,
    handler: &ActionHandler,
) -> Option<RevealBar> {
    let open = delegate_open_action(row)?;
    let label = function_signature("assistant.thread.work.openTask")?
        .split_once("=>")?
        .1
        .trim()
        .replace("{goal}", &row.goal);
    let rest = theme.token_color(
        "conversation-scaffold-meta",
        colors::CONVERSATION_SCAFFOLD_META,
    );
    let face = div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(OPEN_BUTTON_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .debug_selector(|| "transcript-delegate-open".to_owned())
        .child(icon(Icon::ExternalLink, 12.0, rest));
    let id = element_id("open", tool_id, &row.id);
    let act = on_click_action(handler, open);
    let button = RevealButton::new(id.clone(), label, face, act);
    let bar = RevealBar::new((id, "bar"), TASK_ROW_GROUP, div().flex_none(), theme);
    Some(bar.button(button).inset_ring().always_shown())
}

pub(crate) fn build_task_row(
    tool: &ToolCallItem,
    row: &DelegateCardRow,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let lines = activity_lines(row);
    let open = tool.open_tasks.contains(&row.id) && !lines.is_empty();
    let (status, length) = task_meta(row);
    let meta = |text: &str| build_tool_count_label(text, theme);
    let header = div()
        .id(element_id("task", &tool.id, &row.id))
        .group(TASK_ROW_GROUP)
        .flex()
        .items_center()
        .gap(px(6.0))
        .min_w_0()
        .min_h(px(WAIT_LABEL_LINE_HEIGHT_PX))
        .child(scaffold_label(row.goal.clone(), theme))
        .child(meta("\u{b7}"))
        .child(meta(status).text_color(row.status.ink(theme)))
        .when_some(length, |el, len| el.child(meta(&format!("\u{b7} {len}"))))
        .when(!lines.is_empty(), |el| {
            el.cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
                .on_click(on_click_action(
                    handler,
                    TranscriptAction::ToggleTask(tool.id.clone(), row.id.clone()),
                ))
                .child(scaffold_caret(TASK_ROW_GROUP, open, 0.0, theme))
        })
        .when_some(
            row.elapsed_secs.filter(|_| row.status.is_live()),
            |el, s| el.child(meta(&format_elapsed(s))),
        );
    let mut out = div()
        .flex()
        .flex_col()
        .min_w_0()
        .debug_selector(|| "transcript-delegate-task".to_owned())
        .child(
            div()
                .id(element_id("line", &tool.id, &row.id))
                .flex()
                .items_center()
                .min_w_0()
                .gap(px(4.0))
                .opacity(SCAFFOLD_REST_OPACITY)
                .hover(|s| s.opacity(1.0))
                .child(header)
                .when_some(build_open_button(&tool.id, row, theme, handler), |el, b| {
                    el.child(b)
                }),
        );
    if open {
        let last = lines.len() - 1;
        for (idx, line) in lines.into_iter().enumerate() {
            let text = match duration_text(row).filter(|_| idx == last) {
                Some(len) => format!("{line} \u{b7} {len}"),
                None => line.to_owned(),
            };
            out = out.child(
                div()
                    .mt(px(2.0))
                    .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                    .line_height(chat_px(WAIT_LABEL_LINE_HEIGHT_PX))
                    .text_color(theme.token_color(
                        "conversation-scaffold-meta",
                        colors::CONVERSATION_SCAFFOLD_META,
                    ))
                    .child(SharedString::from(text)),
            );
        }
    }
    out
}

fn scaffold_label(text: String, theme: &Theme) -> Div {
    scaffold_meta_truncate(text, theme).text_color(theme.token_color(
        "conversation-scaffold-text",
        colors::CONVERSATION_SCAFFOLD_TEXT,
    ))
}

/// Where a call's tasks stand, in one line: `3 of 9 done · 2 running · 4 waiting`. A call with
/// one task has nothing to sum up (`tool/delegate.tsx` `DelegateProgressLine`).
pub(crate) fn progress_text(rows: &[DelegateCardRow]) -> Option<String> {
    let all = DelegateProgress::of(rows.iter().map(|r| r.status.into()));
    if all.total < 2 {
        return None;
    }
    let (done, total) = (all.done.to_string(), all.total.to_string());
    let done = [("done", done.as_str()), ("total", total.as_str())];
    let rest = [
        ("assistant.tool.delegateRunning", all.running),
        ("assistant.tool.delegateWaiting", all.waiting),
        ("assistant.tool.delegateCancelled", all.cancelled),
    ];
    let rest = rest.into_iter().filter(|(_, n)| *n > 0);
    let rest = rest.map(|(key, n)| text(key, &[("count", &n.to_string())]));
    let parts = std::iter::once(text("assistant.tool.delegateDone", &done)).chain(rest);
    Some(parts.collect::<Vec<_>>().join(" \u{b7} "))
}

/// Renders the task list of a `delegate_task` call.
pub fn render_delegate_cards(
    tool: &ToolCallItem,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_delegate_card_group(tool, theme, &handler)
}

pub(crate) fn render_delegate_card_group(
    tool: &ToolCallItem,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let mut list = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(TASK_GAP_PX))
        .debug_selector(|| "transcript-delegate-card-group".to_owned())
        .when_some(progress_text(&tool.delegate_rows), |el, line| {
            let line = build_tool_count_label(&line, theme).px(px(4.0));
            el.child(line.debug_selector(|| "transcript-delegate-progress".to_owned()))
        });
    for row in &tool.delegate_rows {
        list = list.child(build_task_row(tool, row, theme, handler));
    }
    list
}

#[cfg(test)]
#[path = "delegate_card_tests.rs"]
mod tests;
