//! One tool call as the transcript draws it.

use gpui::{Context, Div, InteractiveElement, IntoElement, Render, SharedString, Styled, Window};
use wings_protocol::core::SearchHit as ToolSearchHit;
use wings_protocol::core::history::OutputState;
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::cards::build_tool_count_label;
use crate::delegate_card::DelegateCardRow;

/// Max width of the inline running-tool progress label (`max-w-64`, Desktop `fallback.tsx:411`).
const TOOL_PROGRESS_MAX_WIDTH_PX: f32 = 256.0;

/// Execution status of a collapsible tool-call row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToolCallStatus {
    Running,
    #[default]
    Done,
    /// Needs a look but is not a plain failure.
    Warning,
    Error,
}
/// A single collapsible tool-call entry attached to an assistant message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCallItem {
    pub id: String,
    /// Protocol tool-call identifier used to join live delegated subagent rows.
    pub tool_call_id: String,
    pub name: String,
    pub icon_key: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
    pub count_label: Option<String>,
    pub duration_label: Option<String>,
    /// Extra word beside the title, such as an app call that may have run.
    pub outcome_label: Option<String>,
    /// How the `Worked` line names this call when it is the turn's only one.
    pub run_label: Option<String>,
    /// The reader closed this row.
    pub dismissed: bool,
    /// The `Worked` line above this call is open. Used when its message heads more than one.
    pub work_open: bool,
    /// Delegated tasks whose activity is open, by row id.
    pub open_tasks: Vec<String>,
    /// How much of the output is on hand.
    pub output: OutputState,
    /// The whole output was loaded on request, so the drawer paints far more of it.
    pub full_output: bool,
    /// Measured length of a call still running, in whole seconds.
    pub running_secs: Option<u64>,
    /// Formatted live `tool.progress` label (`42% · refining mesh`, Desktop `fallback.tsx:402-418`).
    pub progress: Option<String>,
    pub status: ToolCallStatus,
    pub expanded: bool,
    pub summary_lines: Vec<String>,
    /// When the call ran, as the `display.timestamps` setting shows it.
    pub clock: Option<String>,
    /// Inline delegated subagent rows when rendering a `delegate_task` card group.
    pub delegate_rows: Vec<DelegateCardRow>,
    /// Deterministic key into `TranscriptState::attachment_images` when the tool exposes an image.
    pub image_attachment_id: Option<String>,
    /// True while `image_attachment_id` has an active in-flight fetch (suppresses empty notice).
    pub image_loading: bool,
    /// The picture this call makes, which is drawn instead of a row.
    pub picture: Option<crate::picture::Picture>,
    /// Shell or terminal command executed by this tool call, when available.
    pub command: Option<String>,
    /// Process exit status reported by the tool result, when available.
    pub exit_code: Option<i64>,
    /// Captured standard output (may contain ANSI escape sequences).
    pub stdout: Option<String>,
    /// Captured standard error (may contain ANSI escape sequences).
    pub stderr: Option<String>,
    /// Unified diff produced by file-editing tools.
    pub inline_diff: Option<String>,
    /// Structured search results returned by search tools.
    pub search_hits: Vec<ToolSearchHit>,
    /// Settled `(question, answer)` pairs recorded for a `clarify` tool call.
    pub clarify_qa: Vec<(String, String)>,
    /// True when the tool completed with a non-fatal warning (for example non-zero exit code).
    pub is_warning: bool,
    /// True when the tool executed on the user's local device rather than the remote host.
    pub local_device: bool,
    /// Raw serialized tool arguments JSON retained for fallback payload inspection.
    pub args_json: Option<String>,
    /// Raw serialized tool result JSON retained for fallback payload inspection.
    pub result_json: Option<String>,
}
/// Renders a running tool row's formatted live progress label (`SCAFFOLD_META_CLASS max-w-64 truncate`).
pub(crate) fn render_progress_label(id: &str, text: &str, theme: &Theme) -> Div {
    let sel = format!("transcript-tool-progress-{id}");
    let mut el = build_tool_count_label(&wings_ui::one_line(text.to_owned()), theme)
        .min_w_0()
        .max_w(px(TOOL_PROGRESS_MAX_WIDTH_PX))
        .truncate()
        .debug_selector(move || sel.clone());
    el.style().flex_shrink = Some(1.0);
    el
}

/// Independent GPUI view for a single running tool call's live progress label.
///
/// Updating this entity via [`Self::set`] avoids `sync_from_client_inner`, transcript
/// re-projection, `messages.revision()` bumps, and sidebar/status-bar rebuilds. On stock
/// GPUI `0.3.0`, notifying a nested view inside a `.cached()` `Pane` still schedules one
/// redraw of the chat pane (visible windowed rows only) per 250 ms coalesced `stream_gate` wake.
#[derive(Clone, Debug)]
pub struct ToolProgressLabel {
    id: SharedString,
    text: SharedString,
    theme: Theme,
    renders: usize,
}

impl ToolProgressLabel {
    pub fn new(id: impl Into<SharedString>, text: impl Into<SharedString>, theme: Theme) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            theme,
            renders: 0,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Number of times this label view has rendered (for regression assertions).
    pub fn render_count(&self) -> usize {
        self.renders
    }

    /// Updates only the theme and notifies GPUI when it changed (keeps in-place text intact).
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) -> bool {
        if self.theme == theme {
            return false;
        }
        self.theme = theme;
        cx.notify();
        true
    }

    /// Updates text/theme and notifies GPUI only when a visible field actually changed.
    pub fn set(
        &mut self,
        text: impl Into<SharedString>,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> bool {
        let next = text.into();
        if self.text == next && self.theme == theme {
            return false;
        }
        self.text = next;
        self.theme = theme;
        cx.notify();
        true
    }
}

impl Render for ToolProgressLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders = self.renders.saturating_add(1);
        render_progress_label(&self.id, &self.text, &self.theme)
    }
}

/// Returns the deterministic [`TranscriptState::attachment_images`](crate::model::TranscriptState::attachment_images) key for a tool row's image.
pub fn tool_image_attachment_id(row_key: u64) -> String {
    format!("row-{row_key}-tool-image")
}
