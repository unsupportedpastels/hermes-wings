//! Interactive events emitted by the Portal composer and its popovers.

use std::path::PathBuf;

use crate::attach_menu::AttachAction;

use super::{ComposerMenu, EffortLevel, EffortOption, PickerAction, StatusAction, SubagentAction};

/// Interactive events emitted by the Portal composer and its popovers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerAction {
    Submit,
    Stop,
    ToggleMenu(ComposerMenu),
    DismissMenu,
    /// Desired new state of the toggled option switch.
    ToggleOption(EffortOption),
    SelectEffort(EffortLevel),
    SelectModel(String),
    SelectModelFrom {
        provider: String,
        id: String,
    },
    SetModelFilter(String),
    ToggleModelFilter,
    SetModelProviderFilter(Option<String>),
    ClearModelFilters,
    SelectAllModelFilter,
    MoveModelCursor(isize),
    SelectActiveModel,
    ToggleModelFavorite {
        provider: String,
        id: String,
    },
    ToggleProviderCollapse(String),
    RefreshModels,
    OpenModelSettings,
    /// Model-picker Phase 2 UI state and preset/custom/visibility actions.
    Picker(PickerAction),
    RemoveAttachment(String),
    /// Shows an attachment before it is sent.
    PreviewAttachment(String),
    AttachFile,
    /// Attach menu, attach dialog, and right-click context menu actions.
    Attach(AttachAction),
    /// Host-owned paths dropped onto the composer card via OS drag-and-drop.
    DropFiles(Vec<PathBuf>),
    ToggleVoice,
    /// Conversation and dictation controls beside the dictation switch.
    Voice(crate::voice_ui::VoiceAction),
    ToggleSpeakReplies,
    ToggleWakeWord,
    OpenVoiceSettings,
    OpenApprovalSettings,
    ToggleStatusStack,
    /// Toggles the live todos section disclosure inside the status stack.
    ToggleTodos,
    /// Toggles the queued-messages section disclosure inside the status stack.
    ToggleQueueSection,
    QueueDraft,
    SteerDraft,
    RemoveQueuedMessage(String),
    SendWithoutPlugins(u64, String),
    EditQueuedMessage(String),
    SaveQueuedEdit,
    CancelQueuedEdit,
    ToggleQueuedExpand(String),
    ResumeQueue,
    SteerQueuedMessage(String),
    SendQueuedNow(String),
    DeliverNextQueued,
    DrainNextQueued,
    ToggleStatusDrawer,
    /// Subagent section disclosure, row selection, and inline control actions.
    Subagent(SubagentAction),
    /// Goal, loop, heartbeat, output and git strip actions of the status stack.
    Status(StatusAction),
    AcceptPromptSuggestion,
    DismissPromptSuggestion,
    /// Dismisses the pending quote-reply target above the composer.
    CancelReply,
    CancelEdit,
    /// Scrolls the enclosing transcript to the quoted reply target's message identifier.
    JumpToReply(String),
    /// Re-dial the active chat's machine or retry its failed resume.
    RetryConnection,
    Focus,
    MoveCompletion(isize),
    AcceptCompletion(usize),
    /// Tab on a folder: look inside it instead of attaching it.
    DescendCompletion(usize),
    DismissCompletion,
}

/// Reserved `'\0'`-prefixed payload markers carried on [`ComposerAction::ToggleQueuedExpand`].
///
/// Ordinary queue row IDs starting with `'\0'` are escaped with `"\0row:"` and
/// detached-hold actions use `"\0detached-hold:"` (`wings_protocol::core::detached_hold_state`),
/// so these prefixes never collide with queue row IDs or hold controls while leaving
/// `ComposerState::apply_action`'s exhaustive match untouched.
impl ComposerAction {
    /// Payload prefix for stopping a running background process (`process.kill`).
    pub const STATUS_STOP_BG: &str = "\0status-stack:stop-bg:";
    /// Payload prefix for showing a background process's output.
    pub const STATUS_OPEN_BG: &str = "\0status-stack:open-bg:";
    /// Payload prefix for locally dismissing a finished/failed background process row.
    pub const STATUS_DISMISS_BG: &str = "\0status-stack:dismiss-bg:";
    /// Payload prefix for locally dismissing a preview artifact row.
    pub const STATUS_DISMISS_PREVIEW: &str = "\0status-stack:dismiss-preview:";
    /// Payload prefix for running a `session.control` action (e.g. `"goal.pause"`).
    pub const STATUS_SESSION_CONTROL: &str = "\0status-stack:control:";
    /// Payload prefix for opening a teammate's chat from the teammate-waits strip.
    pub const TEAMMATE_WAIT_OPEN: &str = "\0teammate-wait:open:";
    /// Payload prefix for locally dismissing a failed teammate delivery row.
    pub const TEAMMATE_WAIT_DISMISS: &str = "\0teammate-wait:dismiss:";

    const ENCODED_PREFIXES: [&str; 7] = [
        Self::STATUS_STOP_BG,
        Self::STATUS_OPEN_BG,
        Self::STATUS_DISMISS_BG,
        Self::STATUS_DISMISS_PREVIEW,
        Self::STATUS_SESSION_CONTROL,
        Self::TEAMMATE_WAIT_OPEN,
        Self::TEAMMATE_WAIT_DISMISS,
    ];

    fn encode_payload(prefix: &str, value: &str) -> Self {
        Self::ToggleQueuedExpand(format!("{prefix}{value}"))
    }

    /// Encodes a Stop click for a running background process row.
    pub fn stop_background_process(process_id: &str) -> Self {
        Self::encode_payload(Self::STATUS_STOP_BG, process_id)
    }

    /// Encodes a click on a background process row, which shows its output.
    pub fn open_background_process(process_id: &str) -> Self {
        Self::encode_payload(Self::STATUS_OPEN_BG, process_id)
    }

    /// Encodes a Dismiss click for a finished or failed background process row.
    pub fn dismiss_background_process(process_id: &str) -> Self {
        Self::encode_payload(Self::STATUS_DISMISS_BG, process_id)
    }

    /// Encodes a Dismiss click for a preview artifact row.
    pub fn dismiss_preview_artifact(preview_id: &str) -> Self {
        Self::encode_payload(Self::STATUS_DISMISS_PREVIEW, preview_id)
    }

    /// Encodes a `session.control` action click (e.g. `"goal.pause"` / `"loop.resume"`).
    pub fn run_session_control(action: &str) -> Self {
        Self::encode_payload(Self::STATUS_SESSION_CONTROL, action)
    }

    /// Encodes an Open click targeting `profile` in the teammate-waits strip.
    pub fn open_teammate_wait(profile: &str) -> Self {
        Self::encode_payload(Self::TEAMMATE_WAIT_OPEN, profile)
    }

    /// Encodes a Dismiss click for a failed `delivery_id` in the teammate-waits strip.
    pub fn dismiss_teammate_wait(delivery_id: &str) -> Self {
        Self::encode_payload(Self::TEAMMATE_WAIT_DISMISS, delivery_id)
    }

    /// Returns the non-empty payload suffix when `self` carries `prefix`.
    pub fn decode_encoded_payload(&self, prefix: &str) -> Option<&str> {
        let Self::ToggleQueuedExpand(raw) = self else {
            return None;
        };
        raw.strip_prefix(prefix).filter(|value| !value.is_empty())
    }

    /// Returns `true` when `self` carries any reserved status-stack control or teammate-wait tag.
    pub fn is_status_stack_or_wait_action(&self) -> bool {
        let Self::ToggleQueuedExpand(raw) = self else {
            return false;
        };
        Self::ENCODED_PREFIXES
            .iter()
            .any(|prefix| raw.starts_with(prefix))
    }

    /// Renders the "Waiting on teammates" card for `rows` (or `None` when no visible rows remain).
    ///
    /// `resolve_target` maps each visible delivery to `(display_label, can_open)`.
    pub fn render_teammate_waits_strip<F>(
        rows: &[wings_protocol::core::teammate_waits::TeammateDelivery],
        dismissed: &std::collections::HashSet<String>,
        stale: bool,
        now_secs: f64,
        resolve_target: &dyn Fn(
            &wings_protocol::core::teammate_waits::TeammateDelivery,
        ) -> (String, bool),
        theme: &wings_ui::Theme,
        on_action: F,
    ) -> Option<gpui::Div>
    where
        F: Fn(ComposerAction, &mut gpui::Window, &mut gpui::App) + 'static,
    {
        let handler: super::ActionHandler = std::rc::Rc::new(on_action);
        crate::status_stack::teammate_waits::render_strip(
            rows,
            dismissed,
            stale,
            now_secs,
            resolve_target,
            theme,
            &handler,
        )
    }
}
