//! State model, item payloads, and UI actions for the Portal chat transcript.
pub use crate::approval_state::{
    AlwaysConfirm, AlwaysFocus, ApprovalCardModel, ApprovalChoice, ApprovalMenu, ApprovalUi,
    ApprovalUiAction, DENY_REASON_MAX,
};
pub(crate) use crate::clarify_slot::{
    ClarifyEntries, decode_clarify_pick, decode_clarify_state, encode_clarify_pick,
    encode_clarify_state,
};
use crate::connection_card::{ConnectionCard, ConnectionUi, ConnectionVerb};
pub use crate::delegate_card::{DelegateCardRow, DelegateCardStatus};
pub use crate::error_card_model::{ErrorCardItem, ErrorCardUi, ErrorCommand};
use crate::find::FindState;
use crate::messages::Messages;
use crate::scrollbar::ScrollbarState;
use crate::selection::TranscriptSelection;
use crate::timeline::TimelineState;
use crate::timeline_data::MessageTops;
pub use crate::tool_item::{
    ToolCallItem, ToolCallStatus, ToolProgressLabel, tool_image_attachment_id,
};
pub use crate::wait_status::{WaitPhaseKind, WaitRowModel};
use gpui::{App, Bounds, ClickEvent, Pixels, Point, Window};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
pub use wings_protocol::core::{
    ApprovalKind, ClarifyQuestionItem, ReplyTo, ReplyToAuthor, SearchHit as ToolSearchHit,
};
use wings_protocol::link_previews::{
    GitHubPrPreview, LinearIssuePreview, parse_github_pr_url, parse_linear_issue_url,
};
const MAX_EXPANDED_CODE_BLOCKS: usize = 1024;
const MAX_EXPANDED_NOTICES: usize = 1024;
pub(crate) const MAX_EXPANDED_ERRORS: usize = 1024;
pub(crate) const MAX_CLARIFY_SELECTIONS: usize = 1024;
fn smallest_keys<'a>(keys: impl Iterator<Item = &'a String>, count: usize) -> Vec<String> {
    let mut all: Vec<&'a String> = keys.collect();
    if count == 0 || all.is_empty() {
        return Vec::new();
    }
    let n = count.min(all.len());
    all.select_nth_unstable(n - 1);
    all[..n].iter().map(|k| (*k).clone()).collect()
}
fn toggle_bounded_id(
    set: &mut HashSet<String>,
    messages: &[TranscriptMessage],
    message_id: &str,
    max: usize,
) -> bool {
    if !set.remove(message_id) {
        if set.len() >= max {
            if !messages.is_empty() {
                let active: HashSet<&str> = messages.iter().map(|m| m.id.as_str()).collect();
                set.retain(|k| active.contains(k.as_str()));
            }
            let drop_n = set.len().saturating_sub(max - 1);
            for stale in smallest_keys(set.iter(), drop_n) {
                set.remove(&stale);
            }
        }
        set.insert(message_id.to_owned());
    }
    true
}
/// Shared callback wrapper used internally by transcript view builders.
pub(crate) type ActionHandler = Rc<dyn Fn(TranscriptAction, &mut Window, &mut App)>;
/// Builds a GPUI click handler that stops propagation and dispatches `action` to `handler`.
pub(crate) fn on_click_action(
    handler: &ActionHandler,
    action: TranscriptAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |_, window, cx| {
        cx.stop_propagation();
        handler(action.clone(), window, cx);
    }
}
/// Stops a left-button press from bubbling into transcript margin drag-selection.
pub(crate) fn stop_selection_press(_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}
/// Speaker role of a single transcript message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageRole {
    User,
    #[default]
    Assistant,
    System,
}
/// Inline structured clarify-question card attached to an assistant message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClarifyCardModel {
    pub id: String,
    pub prompt: String,
    pub questions: Vec<ClarifyQuestionItem>,
}
/// One selectable option displayed inside [`InteractiveToolCard::SetupBeat`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SetupBeatOption {
    pub id: String,
    pub label: String,
}
/// Active protocol-backed interactive tool card projected from `Chat::cards`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum InteractiveToolCard {
    /// Pending `theme.pick` request (`picker` is `"accent"` or `"layout"`).
    ThemePick { picker: String },
    /// Pending `setup_beat` request with prompt question and selectable options.
    SetupBeat {
        beat: String,
        question: String,
        options: Vec<SetupBeatOption>,
    },
    /// Open connection operation whose tool row is not on screen.
    Connection(Box<ConnectionCard>),
}
/// File or image attachment chip rendered alongside a transcript message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageAttachment {
    pub id: String,
    pub label: String,
    pub badge: Option<String>,
    pub is_image: bool,
}
/// Supported raster image formats for inline transcript attachment thumbnails.
///
/// Strictly excludes SVG and other non-raster formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttachmentImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}
impl AttachmentImageFormat {
    /// Parses a raster image MIME type (ignoring surrounding whitespace, ASCII case,
    /// and optional parameters such as `;base64`).
    pub fn from_mime(mime: &str) -> Option<Self> {
        let e = mime.split(';').next()?.trim();
        let pairs = [
            ("image/png", Self::Png),
            ("image/jpeg", Self::Jpeg),
            ("image/jpg", Self::Jpeg),
            ("image/webp", Self::Webp),
            ("image/gif", Self::Gif),
        ];
        pairs
            .into_iter()
            .find(|(k, _)| e.eq_ignore_ascii_case(k))
            .map(|(_, v)| v)
    }
}
/// Cached decoded raster image bytes rendered inline for a [`MessageAttachment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentImage {
    pub format: AttachmentImageFormat,
    pub bytes: Arc<[u8]>,
}
/// A single rendered entry in the conversation transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptMessage {
    pub id: String,
    pub role: MessageRole,
    pub content: String,
    pub timestamp: Option<String>,
    /// When this happened, as the `display.timestamps` setting shows it; `None` while it is off.
    pub clock: Option<String>,
    /// Tool activity is hidden, so the calls left here never fold into a `Worked` summary.
    pub keep_unfolded: bool,
    pub created_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub streaming: bool,
    pub model_label: Option<String>,
    pub reasoning_summary: Option<String>,
    pub reasoning_expanded: bool,
    /// Length of the thought, when this client saw it happen.
    pub reasoning_ms: Option<u64>,
    /// The `Worked` line of the work that begins in this message is open.
    pub work_open: bool,
    /// The message belongs to a turn that is still running.
    pub turn_live: bool,
    /// Key of the hidden prompt's first output, or zero for an ordinary reply. Repeated on
    /// the whole stretch so hiding its first thought or tool cannot erase the boundary.
    pub work_stretch: u64,
    pub tool_calls: Vec<ToolCallItem>,
    pub approval: Option<ApprovalCardModel>,
    pub clarify: Option<ClarifyCardModel>,
    pub attachments: Vec<MessageAttachment>,
    pub branch_label: Option<String>,
    /// What the host knows about the turn around this message.
    pub facts: crate::turn_facts::TurnFacts,
    /// Jobs its turn saved without asking.
    pub saved_jobs: Vec<crate::saved_job::SavedJobItem>,
    /// The chat left its parent here.
    pub fork: Option<crate::fork_mark::ForkMark>,
    pub reply_to: Option<crate::reply_header::ReplyTargetPreview>,
    /// Optional folded report/detail attached to a system machine notice (e.g. `BackgroundResult`).
    pub notice_detail: Option<String>,
    /// Optional machine-notice presentation kind (for example `process_complete`).
    pub notice_kind: Option<String>,
    /// True for an undeclared (older-gateway) plain user row matching the legacy process-notice shape.
    pub legacy_process_notice: bool,
    /// Structured inline turn error payload (rendered via `error_card`, never flattened markdown).
    pub error_card: Option<ErrorCardItem>,
    pub reactions: wings_protocol::core::reactions::MessageReactions,
    /// Files the settled turn edited, on the chat's last message.
    pub changed_files: Vec<crate::chat_cards::ChangedFile>,
    /// Self-improvement reviews this system row stands for.
    pub review_notes: Vec<crate::chat_cards::ReviewNote>,
    /// Connect and Install cards, each in place of the tool row that opened it.
    pub connections: Vec<ConnectionCard>,
}
/// Optional anchor placement hint for the active deferred link hover card.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum HoverAnchor {
    /// Anchor relative to the layout origin where the hover card is mounted.
    #[default]
    InPlace,
    /// Anchor at explicit window-space coordinates.
    Point(Point<Pixels>),
    /// Attach to an inline chip's window-space bounds with automatic flip/clamp.
    Bounds(Bounds<Pixels>),
}
/// Currently active link-preview hover card across the transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LinkHoverState {
    #[default]
    None,
    GitHubPr(String, Option<GitHubPrPreview>),
    LinearIssue(String, Option<LinearIssuePreview>),
}
/// Transcript reading-column width (`6ecdb1f` `portal-reading-width.ts`, `space.css:125,263-269`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReadingWidth {
    #[default]
    Comfortable,
    Wide,
    Full,
}
impl ReadingWidth {
    /// Parses `hermes.desktop.portalReadingWidth.v1` (unknown values default to `Comfortable`).
    pub fn from_pref_str(raw: &str) -> Self {
        match raw.trim() {
            s if s.eq_ignore_ascii_case("wide") => Self::Wide,
            s if s.eq_ignore_ascii_case("full") => Self::Full,
            _ => Self::Comfortable,
        }
    }
    /// Maximum reading-column width in logical pixels (`None` for full stage width).
    pub const fn max_width_px(&self) -> Option<f32> {
        match self {
            Self::Comfortable => Some(crate::view::TRANSCRIPT_MAX_WIDTH),
            Self::Wide => Some(1200.0),
            Self::Full => None,
        }
    }
}
/// Complete view state consumed by `render_transcript`.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptState {
    pub session_title: String,
    pub agent_name: String,
    pub messages: Messages,
    pub pr_previews: HashMap<String, GitHubPrPreview>,
    pub linear_previews: HashMap<String, LinearIssuePreview>,
    pub pr_loading: HashSet<String>,
    pub linear_loading: HashSet<String>,
    pub active_hover: LinkHoverState,
    pub hover_anchor: HoverAnchor,
    pub starter_prompts: Vec<String>,
    pub busy: bool,
    /// Messages before the first of `messages` exist and are not loaded.
    pub has_older: bool,
    pub provider_wait: Option<String>,
    /// Wait-row phase, model display name, named-wait overrides, and elapsed seconds.
    pub wait: WaitRowModel,
    pub error_banner: Option<String>,
    pub expanded_code_blocks: HashSet<String>,
    /// Message IDs of system machine notices whose expandable detail panel is currently open.
    pub expanded_notices: HashSet<String>,
    /// Message IDs of inline error cards whose raw technical details block is currently open.
    pub expanded_errors: HashSet<String>,
    /// What the error cards are waiting for.
    pub error_ui: ErrorCardUi,
    /// Generated pages, graphics and long code of this chat.
    pub artifacts: crate::artifact::ArtifactIndex,
    /// The host has a Review panel, so changed-file cards may open it.
    pub can_review: bool,
    pub connection_ui: ConnectionUi,
    /// Active protocol-backed interactive tool card (`theme.pick`, `setup_beat`, `connection.request`).
    pub active_tool_card: Option<InteractiveToolCard>,
    pub clarify_selections: HashMap<String, String>,
    pub attachment_images: HashMap<String, AttachmentImage>,
    pub clarify_drafts: HashMap<(String, String), String>,
    /// True while an existing session's initial snapshot or history is loading.
    pub session_loading: bool,
    /// True when the active tab owns an existing session rather than a fresh draft.
    pub has_session: bool,
    /// What a plugin shows while the chat has no messages.
    pub plugin_empty: Option<wings_ui::plugin_marks::PluginMark>,
    /// True once `session_loading` exceeds the quiet delay and a spinner may show.
    pub show_session_spinner: bool,
    /// True once `session_loading` exceeds the 2 s slow-wait threshold.
    pub session_loading_slow: bool,
    /// True when the active empty session's resume or initial history tail failed.
    pub session_load_failed: bool,
    /// True when the right-edge thread timeline tick-mark ruler is hidden by preference.
    pub hide_timeline: bool,
    /// Leaves an empty chat empty (Settings, Appearance, Welcome screen).
    pub hide_welcome: bool,
    /// Preferred reading-column width (`comfortable` `960px`, `wide` `1200px`, `full` uncapped).
    pub reading_width: ReadingWidth,
    /// When `true` (default), streamed reasoning stays collapsed until explicitly opened.
    pub reasoning_collapsed_by_default: bool,
    /// Per-message manual expand/collapse overrides for reasoning rows.
    pub reasoning_overrides: HashMap<String, bool>,
    /// Persisted overlay vertical scrollbar state for self-scrolled transcript views.
    pub scrollbar: ScrollbarState,
    /// Persisted right-edge thread timeline state for self-scrolled transcript views.
    pub timeline: TimelineState,
    /// Persisted text selection and right-click context menu state across transcript frames.
    pub selection: TranscriptSelection,
    /// Persisted find-in-page overlay state for the active transcript.
    pub find: FindState,
    /// Shared viewport-relative message top offsets populated during prepaint via
    /// `with_message_tops` or `reply_header::with_transcript_message_tops`.
    pub message_tops: MessageTops,
    /// Scope key owning the current [`Self::message_tops`] snapshot, cleared on session change.
    pub message_tops_scope: Rc<RefCell<Option<String>>>,
    /// What is open on the pending approval card.
    pub approval_ui: ApprovalUi,
    pub prompt_ui: crate::turn_facts::PromptUi,
    /// Per-call label entities for live `tool.progress` updates without rebuilding the chat pane.
    pub tool_progress_slots: HashMap<String, gpui::Entity<ToolProgressLabel>>,
}
impl Default for TranscriptState {
    fn default() -> Self {
        Self {
            plugin_empty: None,
            prompt_ui: Default::default(),
            tool_progress_slots: HashMap::new(),
            session_title: String::new(),
            agent_name: String::new(),
            messages: Messages::default(),
            pr_previews: HashMap::new(),
            linear_previews: HashMap::new(),
            pr_loading: HashSet::new(),
            linear_loading: HashSet::new(),
            active_hover: LinkHoverState::None,
            hover_anchor: HoverAnchor::InPlace,
            starter_prompts: Vec::new(),
            busy: false,
            has_older: false,
            provider_wait: None,
            wait: WaitRowModel::default(),
            error_banner: None,
            expanded_code_blocks: HashSet::new(),
            expanded_notices: HashSet::new(),
            expanded_errors: HashSet::new(),
            error_ui: ErrorCardUi::default(),
            artifacts: Default::default(),
            can_review: false,
            connection_ui: Default::default(),
            active_tool_card: None,
            clarify_selections: HashMap::new(),
            attachment_images: HashMap::new(),
            clarify_drafts: HashMap::new(),
            session_loading: false,
            has_session: false,
            show_session_spinner: false,
            session_loading_slow: false,
            session_load_failed: false,
            hide_timeline: false,
            hide_welcome: false,
            reading_width: ReadingWidth::Comfortable,
            reasoning_collapsed_by_default: true,
            reasoning_overrides: HashMap::new(),
            scrollbar: ScrollbarState::default(),
            timeline: TimelineState::default(),
            selection: TranscriptSelection::default(),
            find: FindState::default(),
            message_tops: MessageTops::default(),
            message_tops_scope: Rc::default(),
            approval_ui: ApprovalUi::default(),
        }
    }
}
/// User actions emitted by interactive transcript elements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptAction {
    CopyCode(String),
    /// Copies the currently selected transcript text silently (without a toast).
    CopySelection(String),
    /// Moves keyboard focus back to the transcript root and blurs editable composer fields.
    FocusTranscript,
    ToggleCodeBlock(String),
    /// Toggles the expanded detail panel of the system notice identified by message ID.
    ToggleNotice(String),
    ToggleTool(String),
    ToggleReasoning(String),
    /// Opens or folds the work of the reply that starts at message ID.
    ToggleWork(String),
    /// Closes the settled tool row with this ID.
    DismissTool(String),
    /// Opens or folds one delegated task's activity (tool ID, task ID).
    ToggleTask(String, String),
    /// Copies the output of the tool row with this ID, loading it whole first.
    CopyToolOutput(String),
    /// Loads the whole output of the tool row with this ID.
    ShowFullOutput(String),
    Approve(String),
    ApproveSession(String),
    Deny(String),
    /// Opens or closes a part of the approval card without answering it.
    ApprovalUi(ApprovalUiAction),
    SelectClarify(String, String),
    AnswerClarify(String, String),
    FocusClarifyInput(String, String),
    OpenUrl(String),
    /// Opens an HTTP(S) URL explicitly in the in-app browser pane, bypassing `always_external_links`.
    OpenUrlInApp(String),
    /// Opens a URL explicitly in the system browser, bypassing the in-app browser pane.
    OpenUrlExternal(String),
    /// Resolves a remote loopback URL if reachable (e.g. via SSH forward) and copies it.
    CopyResolvedUrl(String),
    HoverPr(String),
    HoverLinear(String),
    ClearHover,
    PickStarter(String),
    OpenAttachment(String),
    /// Opens the image menu for an image URL and its alt text at a window position.
    OpenImageMenu(String, String, Point<Pixels>),
    /// Saves an image, given its URL and alt text.
    SaveImage(String, String),
    /// Plays a video or sound where it stands in its message.
    PlayMedia(Box<crate::media_player::MediaItem>),
    /// Opens a video or sound that would not play in another program.
    OpenMedia(Box<crate::media_player::MediaItem>),
    /// Saves a video or sound.
    SaveMedia(Box<crate::media_player::MediaItem>),
    ScrollToBottom,
    BranchFrom(String),
    JumpToReply(String),
    /// Installs a message as the active composer's pending quote-reply target.
    ReplyTo(ReplyTo),
    /// Opens a child subagent session by session identifier.
    OpenSession(String),
    /// Scrolls the transcript to the user message identified by message ID.
    JumpToMessage(String),
    /// Toggles the expanded raw details block of the inline error card for message ID.
    ToggleErrorDetails(String),
    /// Opens an artifact at the version whose source is `content`.
    OpenArtifact {
        slug: String,
        content: Arc<str>,
    },
    /// Opens the Review panel, at one file's diff when a path is given.
    OpenReview(Option<String>),
    /// Carries out a control of the error card on message `id`.
    ErrorCard {
        id: String,
        command: ErrorCommand,
    },
    /// Retries the failed turn associated with the error message ID.
    RetryErrorTurn(String),
    /// Regenerates the settled assistant turn identified by message ID.
    RegenerateMessage(String),
    /// Begins editing the user message identified by message ID.
    EditMessage(String),
    /// Sends the prompt edited in its bubble.
    SendEdit,
    /// Closes that editor and drops the change.
    CancelEdit,
    /// Picks files for the prompt being edited.
    AttachToEdit,
    /// Takes an added picture out of the edited prompt.
    RemoveEditImage(usize),
    /// A click on a prompt's bubble, which opens it whole unless it ended a text selection.
    OpenPrompt(String),
    /// Stops the running turn from its prompt.
    StopTurn,
    /// Asks to cut the conversation back to this prompt and run it again.
    RestorePrompt(String),
    /// Copies the whole response the message belongs to.
    CopyResponse(String),
    /// Reads a reply aloud, or the whole response it belongs to; stops it when it is being read.
    ReadAloud {
        id: String,
        full: bool,
    },
    /// A double-click on a reply.
    Heart(String),
    /// The jobs under this reply came on screen.
    JobsShown(String),
    /// Removes a job that was saved without asking.
    UndoJob(String),
    /// Pins prompts to the top while their replies scroll, or lets them scroll away.
    TogglePromptPin,
    /// Answers the active `theme.pick` card (empty string cancels).
    AnswerThemePick(String),
    /// Answers the active `setup_beat` card (empty string skips).
    AnswerSetupBeat(String),
    /// Carries out a control of the connection card of operation `op_id`.
    Connection {
        op_id: String,
        verb: ConnectionVerb,
    },
    /// Toggles `emoji` reaction on `message_id`.
    React {
        message_id: String,
        emoji: String,
    },
    /// Retries loading the active session's failed resume or initial history read.
    RetrySessionLoad,
    /// Opens a fresh chat from the empty-session failure state.
    StartNewSession,
}
impl TranscriptState {
    /// Returns the active trimmed provider wait string from `self.wait` or `self.provider_wait`.
    pub(crate) fn effective_provider_wait(&self) -> Option<&str> {
        self.wait
            .effective_provider_wait(self.provider_wait.as_deref())
    }
    /// Looks up a cached GitHub PR preview by exact URL/key or canonical `owner/repo#n` key.
    pub fn lookup_pr_preview(&self, key_or_url: &str) -> Option<&GitHubPrPreview> {
        if let Some(hit) = self.pr_previews.get(key_or_url) {
            return Some(hit);
        }
        let parsed = parse_github_pr_url(key_or_url)?;
        self.pr_previews.get(&parsed.key())
    }
    /// Looks up a cached Linear issue preview by exact URL/key or canonical `workspace/ID` key.
    pub fn lookup_linear_preview(&self, key_or_url: &str) -> Option<&LinearIssuePreview> {
        if let Some(hit) = self.linear_previews.get(key_or_url) {
            return Some(hit);
        }
        let parsed = parse_linear_issue_url(key_or_url)?;
        self.linear_previews.get(&parsed.key())
    }
    /// Returns `true` when the given GitHub PR reference is currently being fetched.
    pub fn is_pr_loading(&self, key_or_url: &str) -> bool {
        if self.pr_loading.contains(key_or_url) {
            return true;
        }
        parse_github_pr_url(key_or_url).is_some_and(|p| self.pr_loading.contains(&p.key()))
    }
    /// Returns `true` when the given Linear issue reference is currently being fetched.
    pub fn is_linear_loading(&self, key_or_url: &str) -> bool {
        if self.linear_loading.contains(key_or_url) {
            return true;
        }
        parse_linear_issue_url(key_or_url).is_some_and(|p| self.linear_loading.contains(&p.key()))
    }
    /// Toggles the expanded state of the fenced code block identified by `key`.
    /// Returns `true` because the membership always flips.
    pub fn toggle_code_block(&mut self, key: &str) -> bool {
        if !self.expanded_code_blocks.remove(key) {
            if self.expanded_code_blocks.len() >= MAX_EXPANDED_CODE_BLOCKS {
                if !self.messages.is_empty() {
                    let active: HashSet<&str> =
                        self.messages.iter().map(|m| m.id.as_str()).collect();
                    self.expanded_code_blocks.retain(|k| {
                        k.rsplit_once(":code:")
                            .is_some_and(|(id, _)| active.contains(id))
                    });
                }
                let drop_n = self
                    .expanded_code_blocks
                    .len()
                    .saturating_sub(MAX_EXPANDED_CODE_BLOCKS - 1);
                for stale in smallest_keys(self.expanded_code_blocks.iter(), drop_n) {
                    self.expanded_code_blocks.remove(&stale);
                }
            }
            self.expanded_code_blocks.insert(key.to_owned());
        }
        true
    }
    /// Returns `true` when the fenced code block identified by `key` is expanded.
    pub fn is_code_block_expanded(&self, key: &str) -> bool {
        self.expanded_code_blocks.contains(key)
    }
    /// Toggles the expanded detail panel of the system notice identified by `message_id`.
    /// Returns `true` because the membership always flips.
    pub fn toggle_notice(&mut self, message_id: &str) -> bool {
        let (set, msgs) = (&mut self.expanded_notices, &self.messages);
        toggle_bounded_id(set, msgs, message_id, MAX_EXPANDED_NOTICES)
    }
    /// Returns `true` when the system notice identified by `message_id` is expanded.
    pub fn is_notice_expanded(&self, message_id: &str) -> bool {
        self.expanded_notices.contains(message_id)
    }
    /// Toggles the expanded raw details block of the inline error card for `message_id`.
    /// Returns `true` because the membership always flips.
    pub fn toggle_error_details(&mut self, message_id: &str) -> bool {
        let (set, msgs) = (&mut self.expanded_errors, &self.messages);
        toggle_bounded_id(set, msgs, message_id, MAX_EXPANDED_ERRORS)
    }
    /// Returns `true` when the inline error card identified by `message_id` is expanded.
    pub fn is_error_expanded(&self, message_id: &str) -> bool {
        self.expanded_errors.contains(message_id)
    }
    /// Returns `true` when the inline error card at `idx` (with optional `message_id`) is expanded.
    pub(crate) fn is_error_expanded_at(&self, idx: usize, message_id: &str) -> bool {
        !self.expanded_errors.is_empty()
            && if message_id.is_empty() {
                self.expanded_errors.contains(&format!("msg-{idx}-"))
            } else {
                self.expanded_errors.contains(message_id)
            }
    }
    fn evict_clarify_if_full(&mut self) {
        if self.clarify_selections.len() < MAX_CLARIFY_SELECTIONS {
            return;
        }
        if !self.messages.is_empty() {
            let active: HashSet<&str> = self
                .messages
                .iter()
                .filter_map(|m| m.clarify.as_ref().map(|c| c.id.as_str()))
                .collect();
            self.clarify_selections
                .retain(|k, _| active.contains(k.as_str()));
        }
        let drop_n = self
            .clarify_selections
            .len()
            .saturating_sub(MAX_CLARIFY_SELECTIONS - 1);
        for stale in smallest_keys(self.clarify_selections.keys(), drop_n) {
            self.clarify_selections.remove(&stale);
        }
    }
    fn single_clarify_question(&self, clarify_id: &str) -> Option<&ClarifyQuestionItem> {
        self.messages
            .iter()
            .filter_map(|m| m.clarify.as_ref())
            .find(|c| c.id == clarify_id)
            .and_then(|c| (c.questions.len() == 1).then(|| &c.questions[0]))
    }
    fn update_clarify_entries(&mut self, id: &str, qid: &str, choice: &str, multi: bool) -> bool {
        let mut entries = match self.clarify_selections.get(id) {
            Some(raw) => decode_clarify_state(raw).unwrap_or_else(|| {
                self.single_clarify_question(id)
                    .map(|q| vec![(q.qid.clone(), vec![raw.clone()])])
                    .unwrap_or_default()
            }),
            None => Vec::new(),
        };
        if let Some(pos) = entries.iter().position(|(k, _)| k == qid) {
            let list = &mut entries[pos].1;
            if multi {
                if let Some(i) = list.iter().position(|c| c == choice) {
                    list.remove(i);
                    if list.is_empty() {
                        entries.remove(pos);
                    }
                } else {
                    list.push(choice.to_owned());
                }
            } else if list.len() == 1 && list[0] == choice {
                return false;
            } else {
                *list = vec![choice.to_owned()];
            }
        } else {
            entries.push((qid.to_owned(), vec![choice.to_owned()]));
        }
        if entries.is_empty() {
            return self.clarify_selections.remove(id).is_some();
        }
        let encoded = encode_clarify_state(&entries);
        if let Some(existing) = self.clarify_selections.get_mut(id) {
            *existing = encoded;
        } else {
            self.evict_clarify_if_full();
            self.clarify_selections.insert(id.to_owned(), encoded);
        }
        true
    }
    /// Records the pending selected choice for `clarify_id` (or updates/toggles a structured
    /// per-`qid` entry for `multi_select` and multi-question cards).
    /// Returns `true` if the stored selection changed.
    pub fn select_clarify(&mut self, clarify_id: &str, choice: impl Into<String>) -> bool {
        let choice = choice.into();
        if let Some((multi, qid, item)) = decode_clarify_pick(&choice) {
            return self.update_clarify_entries(clarify_id, qid, item, multi);
        }
        let multi_qid = self
            .single_clarify_question(clarify_id)
            .filter(|q| q.multi_select)
            .map(|q| q.qid.clone());
        if let Some(qid) = multi_qid {
            return self.update_clarify_entries(clarify_id, &qid, &choice, true);
        }
        if let Some(existing) = self.clarify_selections.get_mut(clarify_id) {
            if *existing == choice {
                return false;
            }
            *existing = choice;
            return true;
        }
        self.evict_clarify_if_full();
        self.clarify_selections
            .insert(clarify_id.to_owned(), choice);
        true
    }
    /// Toggles the expanded flag of the tool call matching `tool_id`.
    /// Returns `true` if a matching tool call was found.
    pub fn toggle_tool(&mut self, tool_id: &str) -> bool {
        for message in &mut self.messages {
            if let Some(tool) = message.tool_calls.iter_mut().find(|t| t.id == tool_id) {
                tool.expanded = !tool.expanded;
                return true;
            }
        }
        false
    }
    /// Toggles the expanded reasoning flag of the message matching `message_id`.
    /// Returns `true` if a matching message was found.
    pub fn toggle_reasoning(&mut self, message_id: &str) -> bool {
        crate::cards::reasoning_card::toggle_reasoning(self, message_id)
    }
    /// Returns whether `msg`'s reasoning row is effectively expanded (honoring manual overrides).
    pub fn is_reasoning_expanded(&self, msg: &TranscriptMessage, live: bool) -> bool {
        crate::cards::reasoning_card::is_reasoning_expanded(self, msg, live)
    }
    /// Activates the GitHub PR hover card for `key_or_url`, attaching any cached preview.
    pub fn hover_pr(&mut self, key_or_url: impl Into<String>) {
        let key = key_or_url.into();
        let preview = self.lookup_pr_preview(&key).cloned();
        self.active_hover = LinkHoverState::GitHubPr(key, preview);
    }
    /// Activates the Linear issue hover card for `key_or_url`, attaching any cached preview.
    pub fn hover_linear(&mut self, key_or_url: impl Into<String>) {
        let key = key_or_url.into();
        let preview = self.lookup_linear_preview(&key).cloned();
        self.active_hover = LinkHoverState::LinearIssue(key, preview);
    }
    /// Dismisses any active link-preview hover card.
    pub fn clear_hover(&mut self) {
        self.active_hover = LinkHoverState::None;
    }
    /// Applies local UI-only transitions for `action` (tool/reasoning toggle and hover state).
    /// Returns `true` if the state changed.
    pub fn apply_action(&mut self, action: &TranscriptAction) -> bool {
        match action {
            TranscriptAction::ToggleCodeBlock(key) => self.toggle_code_block(key),
            TranscriptAction::ToggleNotice(id) => self.toggle_notice(id),
            TranscriptAction::ToggleErrorDetails(id) => self.toggle_error_details(id),
            TranscriptAction::ToggleTool(id) => self.toggle_tool(id),
            TranscriptAction::ToggleReasoning(id) => self.toggle_reasoning(id),
            TranscriptAction::ToggleWork(_)
            | TranscriptAction::ToggleTask(..)
            | TranscriptAction::DismissTool(_) => {
                crate::row_state::apply(&mut self.messages, action)
            }
            TranscriptAction::SelectClarify(id, choice) => self.select_clarify(id, choice.clone()),
            TranscriptAction::AnswerClarify(id, _) => {
                let had_draft = self.clarify_drafts.keys().any(|(c, _)| c == id);
                self.clarify_drafts.retain(|(c, _), _| c != id);
                self.clarify_selections.remove(id).is_some() || had_draft
            }
            TranscriptAction::HoverPr(key) | TranscriptAction::HoverLinear(key) => {
                let next = match action {
                    TranscriptAction::HoverPr(_) => {
                        LinkHoverState::GitHubPr(key.clone(), self.lookup_pr_preview(key).cloned())
                    }
                    _ => LinkHoverState::LinearIssue(
                        key.clone(),
                        self.lookup_linear_preview(key).cloned(),
                    ),
                };
                let changed = self.active_hover != next;
                self.active_hover = next;
                changed
            }
            TranscriptAction::ClearHover if self.active_hover != LinkHoverState::None => {
                self.active_hover = LinkHoverState::None;
                true
            }
            _ => false,
        }
    }
}
#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
