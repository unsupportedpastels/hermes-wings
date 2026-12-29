//! State model, option types, and UI actions for the Portal composer.
use std::ops::Range;
use wings_i18n::generated::strings;
use wings_protocol::core::{ReplyTo, effort, status_stack::StatusStack};
#[path = "model_actions.rs"]
mod actions;
#[path = "attachment_chip.rs"]
mod attachment_chip;
#[path = "click_actions.rs"]
mod click_actions;
#[path = "model_picker_usage.rs"]
pub mod model_picker_usage;
#[path = "prompt_history.rs"]
pub mod prompt_history;
#[path = "status_ui.rs"]
mod status_ui;
pub use crate::connection_notice::ConnectionNotice;
pub use crate::status_stack::queue::{QueueUiState, QueuedMessageItem};
pub use crate::status_stack_subagents_model::{SubagentAction, SubagentStackState};
pub use crate::view::completion_popover::{CompletionAnswers, CompletionItem, CompletionKind};
pub use crate::view::edit_banner::EditingMessage;
pub use actions::ComposerAction;
pub use attachment_chip::AttachmentChip;
#[cfg(test)]
pub(crate) use click_actions::record_click_actions;
pub(crate) use click_actions::{ActionHandler, on_click_action};
pub use model_picker_usage::{
    CustomModelEntry, ExpiredProviderRow, MODEL_PICKER_NARROW_WIDTH_PX, ModelPickerDensity,
    ModelPickerExtras, ModelPickerSort, ModelPickerState, ModelRowMeta, ModelRowPrice,
    ModelRowTagTone, PendingPresetWrite, PickerAction, PickerPendingEffects, PoolAccountBar,
    ProviderGroupNotice, ProviderUsageChip, RecentModelEntry, RowEditCaps, RowPresetPatch,
    UsageChipTone, VisiblePickerRow, VisiblePickerRowKind,
};
pub use prompt_history::PromptHistory;
pub use status_ui::{
    ControlConfirm, ControlKind, GitInfo, GitStrip, GitWorktree, StatusAction, StatusMenu,
    StatusMenuKind, StatusUi, shows_countdown,
};

fn flip(flag: &mut bool) -> bool {
    *flag = !*flag;
    true
}

#[cfg(test)]
pub(crate) use crate::menus::model_picker::select_model_action;

/// Opacity of the 2px bottom gradient edge while resting.
pub const COMPOSER_EDGE_OPACITY_IDLE: f32 = 0.4;
/// Opacity of the 2px bottom gradient edge while the composer is focused.
pub const COMPOSER_EDGE_OPACITY_FOCUSED: f32 = 0.8;
/// Opacity of the 2px bottom gradient edge while dragging files over the composer.
pub const COMPOSER_EDGE_OPACITY_DRAGGING: f32 = 1.0;
/// Opacity of `composer-fade` and `status-stack-content` while scrolled above the transcript
/// bottom and unfocused (`28e866ada7` `composer/index.tsx:1803`, `status-stack/index.tsx:465`).
pub const COMPOSER_SCROLLED_UP_OPACITY: f32 = 0.30;
/// Shared GPUI hover group matching `group/composer-dock` (`28e866ada7` `composer/index.tsx:1624`).
pub(crate) const COMPOSER_DOCK_GROUP: &str = "composer-dock";

/// Default resting Portal composer placeholder when no custom agent name is set
/// (`28e866ada7` `i18n/redesign/en.ts:743-744`, `portal-placeholder.tsx:112`,
/// `store/profile.ts:69`).
pub const DEFAULT_PORTAL_PLACEHOLDER: &str = "Ask Hermes anything";

/// Formats the initial resting Portal composer placeholder for `agent`, mapping
/// empty, whitespace-only, and `"default"` (ASCII case-insensitive) names to `"Hermes"`.
pub fn portal_placeholder(agent: &str) -> String {
    let name = agent.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("default") {
        DEFAULT_PORTAL_PLACEHOLDER.to_owned()
    } else {
        format!("Ask {name} anything")
    }
}

/// Active floating menu popover opened from the composer toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ComposerMenu {
    #[default]
    None,
    Effort,
    Model,
    More,
    /// The arrow beside the microphone.
    Voice,
    /// `+` Attach dropdown.
    Attach,
    /// Right-click editing and attach menu.
    Context,
}

/// Boolean capability switch rendered inside the Effort menu's `Options` section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffortOption {
    Thinking(bool),
    Fast(bool),
    Ultrafast(bool),
    Daybreak(bool),
    ExtendedContext(bool),
}

impl EffortOption {
    /// Returns whether the switch is currently enabled.
    pub const fn is_enabled(self) -> bool {
        match self {
            Self::Thinking(on)
            | Self::Fast(on)
            | Self::Ultrafast(on)
            | Self::Daybreak(on)
            | Self::ExtendedContext(on) => on,
        }
    }

    /// Returns a copy of this option with its boolean state inverted.
    pub const fn toggled(self) -> Self {
        match self {
            Self::Thinking(on) => Self::Thinking(!on),
            Self::Fast(on) => Self::Fast(!on),
            Self::Ultrafast(on) => Self::Ultrafast(!on),
            Self::Daybreak(on) => Self::Daybreak(!on),
            Self::ExtendedContext(on) => Self::ExtendedContext(!on),
        }
    }

    /// Returns `true` when `self` and `other` represent the same switch kind.
    pub const fn same_kind(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Thinking(_), Self::Thinking(_))
                | (Self::Fast(_), Self::Fast(_))
                | (Self::Ultrafast(_), Self::Ultrafast(_))
                | (Self::Daybreak(_), Self::Daybreak(_))
                | (Self::ExtendedContext(_), Self::ExtendedContext(_))
        )
    }

    /// Stable lowercase identifier used in debug selectors.
    pub const fn kind_key(self) -> &'static str {
        match self {
            Self::Thinking(_) => "thinking",
            Self::Fast(_) => "fast",
            Self::Ultrafast(_) => "ultrafast",
            Self::Daybreak(_) => "daybreak",
            Self::ExtendedContext(_) => "extended-context",
        }
    }

    /// Display label sourced from `wings-i18n` where defined.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Thinking(_) => strings::SHELL_MODEL_OPTIONS_THINKING,
            Self::Fast(_) => strings::SHELL_MODEL_OPTIONS_FAST,
            Self::Ultrafast(_) => strings::SHELL_MODEL_OPTIONS_ULTRAFAST,
            Self::Daybreak(_) => strings::SHELL_MODEL_OPTIONS_DAYBREAK,
            Self::ExtendedContext(_) => "Extended context",
        }
    }
}

/// Selectable reasoning effort tier matching `wings_protocol::core::effort`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffortLevel {
    Minimal,
    Low,
    Medium,
    High,
    ExtraHigh,
    Max,
    Ultra,
    /// Strictly gated on `capabilities.persistent_reasoning == true` (`28e866ada7`).
    Persistent,
}

impl EffortLevel {
    /// Default selectable reasoning effort tiers in ascending order; excludes
    /// [`Self::Persistent`], which is strictly capability-gated.
    pub const ALL: [Self; 7] = [
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::ExtraHigh,
        Self::Max,
        Self::Ultra,
    ];

    /// Protocol wire token and lowercase selector slug.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::ExtraHigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
            Self::Persistent => effort::PERSISTENT,
        }
    }

    /// Display label sourced from `wings-i18n` (`Persistent` mirrors `28e866ada7` `en.ts:4454`).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Minimal => strings::SHELL_MODEL_OPTIONS_MINIMAL,
            Self::Low => strings::SHELL_MODEL_OPTIONS_LOW,
            Self::Medium => strings::SHELL_MODEL_OPTIONS_MEDIUM,
            Self::High => strings::SHELL_MODEL_OPTIONS_HIGH,
            Self::ExtraHigh => strings::SHELL_MODEL_OPTIONS_XHIGH,
            Self::Max => strings::SHELL_MODEL_OPTIONS_MAX,
            Self::Ultra => strings::SHELL_MODEL_OPTIONS_ULTRA,
            Self::Persistent => strings::SHELL_MODEL_OPTIONS_PERSISTENT,
        }
    }

    /// Compact label used inside the composer effort pill (`519585b`
    /// `reasoning-effort.ts:7-16`, `reasoning-pill.tsx:58`; `Persistent` from `28e866ada7`).
    /// Full strings from [`Self::label`] stay on menu rows and settings.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Minimal => "Min",
            Self::Low => strings::SHELL_MODEL_OPTIONS_LOW,
            Self::Medium => "Med",
            Self::High => strings::SHELL_MODEL_OPTIONS_HIGH,
            Self::ExtraHigh => "XHigh",
            Self::Max => strings::SHELL_MODEL_OPTIONS_MAX,
            Self::Ultra => strings::SHELL_MODEL_OPTIONS_ULTRA,
            Self::Persistent => strings::SHELL_MODEL_OPTIONS_PERSISTENT,
        }
    }

    /// Parses a protocol wire token (case-insensitive) into an [`EffortLevel`].
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "minimal" | "min" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "extra-high" | "extra_high" | "extra high" => Some(Self::ExtraHigh),
            "max" => Some(Self::Max),
            "ultra" => Some(Self::Ultra),
            effort::PERSISTENT => Some(Self::Persistent),
            _ => None,
        }
    }

    /// Extracts selectable effort levels from `wings_protocol::core::effort::Options`.
    pub fn from_protocol_options(options: effort::Options) -> Vec<Self> {
        options.choices().filter_map(Self::from_wire).collect()
    }
}

/// Normalizes a raw effort label to its compact composer-pill text (`519585b`
/// `reasoning-effort.ts:43-52`), passing through clamped labels (such as
/// `"Ultra→Max"`) and `"…"` unchanged.
pub(crate) fn effort_pill_label(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return strings::SETTINGS_MODEL_REASONING_OFF;
    }
    match EffortLevel::from_wire(trimmed) {
        Some(level) => level.short_label(),
        None => trimmed,
    }
}

/// Entry displayed in the model catalog picker menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    pub provider: String,
    pub context_label: String,
    pub is_selected: bool,
    pub badge: Option<String>,
}

/// Snapshot of state required to render the Portal composer and its popovers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerState {
    pub text: String,
    pub placeholder: String,
    pub prompt_suggestion: Option<String>,
    pub history_ghost_disabled: bool,
    pub history_entries: Vec<String>,
    pub focused: bool,
    pub dragging: bool,
    pub busy: bool,
    /// `true` while the chat's own machine cannot accept sends (draft stays editable).
    pub send_disabled: bool,
    /// Optional inline connection status pill rendered above the composer card.
    pub connection_notice: Option<ConnectionNotice>,
    /// What plugins show above the composer of this chat.
    pub plugin_top: Vec<wings_ui::plugin_marks::PluginMark>,
    /// Optional pending quote-reply target rendered above the composer card.
    pub pending_reply: Option<ReplyTo>,
    pub editing_message: Option<EditingMessage>,
    pub attachments: Vec<AttachmentChip>,
    pub model_display: String,
    pub model_id: String,
    pub effort_label: String,
    pub effort_levels: Vec<EffortLevel>,
    pub selected_effort: Option<EffortLevel>,
    pub options: Vec<EffortOption>,
    pub available_models: Vec<ModelOption>,
    /// Optional full unfiltered catalog searched when `model_filter` is non-empty
    /// (`28e866ada7` `model-catalog-menu.tsx:1464-1466`). Empty falls back to `available_models`.
    pub searchable_models: Vec<ModelOption>,
    /// Density, aligned provider slugs, favorites, collapse state, and usage chips.
    pub model_picker: ModelPickerState,
    pub model_filter: String,
    pub model_provider_filter: Option<String>,
    pub model_filter_open: bool,
    pub model_filter_selected: bool,
    pub model_cursor: Option<usize>,
    pub open_menu: ComposerMenu,
    /// Right-click snapshot and active attach dialog.
    pub menu_ui: crate::attach_menu::AttachUiState,
    pub workspace_label: Option<String>,
    pub branch_label: Option<String>,
    pub voice_active: bool,
    pub transcribing: bool,
    pub voice: crate::voice_ui::VoiceUi,
    pub speak_replies: bool,
    pub wake_word_enabled: bool,
    /// True while a wake-word `start` or `stop` request is in flight (`portal-more-menu.tsx:100`).
    pub wake_word_pending: bool,
    pub wake_phrase: String,
    /// Why the wake word is not listening, or what is wrong while it is.
    pub wake_notice: String,
    /// "Approvals off" under the box, in Simple mode only.
    pub approvals_warning: Option<String>,
    pub background_task_count: usize,
    pub status_stack_expanded: bool,
    /// Whether the live todos status-stack section is expanded (default `true`).
    pub todos_expanded: bool,
    /// Whether the outer status drawer (tray + `CodingStatusRow`) is open (default `true`).
    pub status_drawer_open: bool,
    /// Protocol status stack snapshot (`background`, `todos`, `control`, `previews`).
    pub status_stack: StatusStack,
    /// Open sections, menus and git strip of the status stack.
    pub status_ui: StatusUi,
    /// Collapsible subagents section state (live rows, roster seed, inline detail).
    pub subagents: SubagentStackState,
    /// Queued prompts waiting in the active tab's FIFO queue.
    pub queued_messages: Vec<QueuedMessageItem>,
    /// Host-projected queue interaction state for the active tab.
    pub queue_ui: QueueUiState,
    /// Whether the queued-messages section is expanded (defaults `false`, matching Desktop).
    pub queue_expanded: bool,
    pub show_status_grip: bool,
    /// `true` while the enclosing transcript is scrolled above the bottom (`$threadScrolledUpBySession`).
    pub scrolled_up: bool,
    pub completion_items: Vec<CompletionItem>,
    pub completion_selected: usize,
    pub completion_open: bool,
    pub help_hidden: bool,
    pub completion_cursor: usize,
    pub completion_range: Option<Range<usize>>,
    pub pending_completion_caret: Option<usize>,
    pub catalog_sync_fp: Option<u64>,
    pub slash_catalog: Vec<CompletionItem>,
    pub at_catalog: Vec<CompletionItem>,
    /// What the gateway answered, and whether it is still being asked.
    pub completion_answers: CompletionAnswers,
}

impl Default for ComposerState {
    fn default() -> Self {
        Self {
            text: String::new(),
            placeholder: DEFAULT_PORTAL_PLACEHOLDER.to_owned(),
            plugin_top: Vec::new(),
            prompt_suggestion: None,
            history_ghost_disabled: false,
            history_entries: Vec::new(),
            focused: false,
            dragging: false,
            busy: false,
            send_disabled: false,
            connection_notice: None,
            pending_reply: None,
            editing_message: None,
            attachments: Vec::new(),
            model_display: String::new(),
            model_id: String::new(),
            effort_label: String::new(),
            effort_levels: Vec::new(),
            selected_effort: None,
            options: Vec::new(),
            available_models: Vec::new(),
            searchable_models: Vec::new(),
            model_picker: ModelPickerState::default(),
            model_filter: String::new(),
            model_provider_filter: None,
            model_filter_open: false,
            model_filter_selected: false,
            model_cursor: None,
            open_menu: ComposerMenu::None,
            menu_ui: Default::default(),
            workspace_label: None,
            branch_label: None,
            voice_active: false,
            transcribing: false,
            voice: Default::default(),
            speak_replies: false,
            wake_word_enabled: false,
            wake_word_pending: false,
            wake_phrase: String::new(),
            wake_notice: String::new(),
            approvals_warning: None,
            background_task_count: 0,
            status_stack_expanded: false,
            todos_expanded: true,
            status_drawer_open: true,
            status_stack: StatusStack::default(),
            status_ui: StatusUi::default(),
            subagents: SubagentStackState::default(),
            queued_messages: Vec::new(),
            queue_ui: QueueUiState::default(),
            queue_expanded: false,
            show_status_grip: false,
            scrolled_up: false,
            completion_items: Vec::new(),
            completion_selected: 0,
            completion_open: false,
            help_hidden: false,
            completion_cursor: 0,
            completion_range: None,
            pending_completion_caret: None,
            catalog_sync_fp: None,
            slash_catalog: Vec::new(),
            at_catalog: Vec::new(),
            completion_answers: CompletionAnswers::default(),
        }
    }
}

impl ComposerState {
    /// Returns `true` when the Effort popover should show the `Options` section.
    pub fn has_options(&self) -> bool {
        !self.options.is_empty()
    }
    /// Returns `true` when the composer toolbar should display the effort trigger pill.
    pub fn shows_effort_picker(&self) -> bool {
        !self.effort_levels.is_empty() || !self.options.is_empty()
    }
    /// Returns `true` when the composer holds non-whitespace text or staged attachments.
    pub fn has_payload(&self) -> bool {
        !self.text.trim().is_empty() || !self.attachments.is_empty()
    }
    /// Returns `true` when the user can submit the current draft (non-busy, send enabled, non-empty).
    pub fn can_submit(&self) -> bool {
        !self.busy && !self.send_disabled && self.has_payload()
    }
    /// Returns `true` when a live submit/Enter may dispatch (payload, queued-edit save,
    /// or empty-`Enter` queue deliver/drain).
    pub fn can_dispatch_submit(&self) -> bool {
        !self.send_disabled
            && (self.queue_ui.editing_id.is_some()
                || self.has_payload()
                || !self.queued_messages.is_empty())
    }
    /// Returns `true` when submitting is allowed for the active mode (`live` vs fixture).
    pub fn can_submit_for(&self, live: bool) -> bool {
        if live {
            self.can_dispatch_submit()
        } else {
            self.can_submit()
        }
    }
    /// Returns the trimmed prompt suggestion when the composer is idle and empty.
    pub fn active_prompt_suggestion(&self) -> Option<&str> {
        let hidden = self.dragging
            || self.busy
            || self.voice_active
            || self.transcribing
            || !self.text.is_empty()
            || !self.attachments.is_empty();
        (!hidden)
            .then(|| self.prompt_suggestion.as_deref().map(str::trim))
            .flatten()
            .filter(|s| !s.is_empty())
    }
    /// Returns the active suggestion, explicit placeholder, or default placeholder.
    pub fn effective_placeholder(&self) -> &str {
        self.active_prompt_suggestion()
            .or_else(|| (!self.placeholder.is_empty()).then_some(self.placeholder.as_str()))
            .unwrap_or(DEFAULT_PORTAL_PLACEHOLDER)
    }
    /// Resolves the currently active [`EffortLevel`], preferring `selected_effort`
    /// and falling back to matching `effort_label` against `effort_levels`.
    pub fn active_effort(&self) -> Option<EffortLevel> {
        self.selected_effort.or_else(|| {
            let parsed = EffortLevel::from_wire(&self.effort_label)?;
            self.effort_levels.contains(&parsed).then_some(parsed)
        })
    }
    /// Returns the opacity (`0.4` idle, `0.8` focused, `1.0` dragging) for the 2px bottom edge.
    pub const fn edge_opacity(&self) -> f32 {
        if self.dragging {
            COMPOSER_EDGE_OPACITY_DRAGGING
        } else if self.focused {
            COMPOSER_EDGE_OPACITY_FOCUSED
        } else {
            COMPOSER_EDGE_OPACITY_IDLE
        }
    }
    /// Returns `true` when scrolled-up dimming applies (`scrolled_up && !focused`).
    /// Hovering `composer-dock` restores `1.0` via GPUI `group_hover`
    /// (`28e866ada7` `composer/index.tsx:1802-1804`, `status-stack/index.tsx:464-466`).
    pub const fn is_scrolled_up_dimmed(&self) -> bool {
        self.scrolled_up && !self.focused
    }
    pub(crate) fn model_pool_is_searchable(&self) -> bool {
        (!self.model_filter.trim().is_empty() || self.model_picker.p2.edit_mode)
            && !self.searchable_models.is_empty()
    }
    pub(crate) fn model_pool(&self) -> &[ModelOption] {
        if self.model_pool_is_searchable() {
            &self.searchable_models
        } else {
            &self.available_models
        }
    }
    /// Resolves the canonical provider slug for `model` (falling back to `model.provider`).
    pub fn slug_for_model<'a>(&'a self, model: &'a ModelOption) -> &'a str {
        model_picker_usage::resolve_model_slug(self, model)
    }
    #[cfg(test)]
    pub(crate) fn select_model_action_for(&self, model: &ModelOption) -> ComposerAction {
        let slug = self.slug_for_model(model);
        crate::menus::model_picker::model_picker_p2::resolve_row_select_action(self, slug, model)
    }
    pub(crate) fn indexed_filtered_models(&self) -> (Vec<(usize, &ModelOption)>, bool) {
        model_picker_usage::indexed_filtered(self)
    }
    /// Returns the active model pool filtered by `model_provider_filter` and `model_filter`.
    pub fn filtered_models(&self) -> Vec<&ModelOption> {
        self.indexed_filtered_models()
            .0
            .into_iter()
            .map(|(_, m)| m)
            .collect()
    }
    /// Returns filtered models in canonical visible picker order.
    pub(crate) fn ordered_filtered_models(&self) -> Vec<&ModelOption> {
        model_picker_usage::ordered_filtered(self)
    }
    /// Returns `true` when any row in `available_models` or `searchable_models` is
    /// explicitly marked selected (used to avoid bare-ID fallback on shared model IDs).
    pub fn has_explicit_model_selection(&self) -> bool {
        self.available_models
            .iter()
            .chain(&self.searchable_models)
            .any(|m| m.is_selected)
    }
    pub(crate) fn is_model_selected_with(
        &self,
        model: &ModelOption,
        has_explicit_selection: bool,
    ) -> bool {
        model.is_selected
            || (!has_explicit_selection && !self.model_id.is_empty() && model.id == self.model_id)
    }
    #[cfg(test)]
    pub(crate) fn is_model_selected(&self, model: &ModelOption) -> bool {
        self.is_model_selected_with(model, self.has_explicit_model_selection())
    }
    #[cfg(test)]
    pub(crate) fn active_model_index_in(&self, ordered: &[&ModelOption]) -> Option<usize> {
        crate::menus::model_picker::model_picker_p2::active_model_index_with_hint(self, ordered)
    }
    /// Returns the resolved primary action for the currently highlighted picker row.
    pub fn active_model_action(&self) -> Option<ComposerAction> {
        crate::menus::model_picker::model_picker_p2::active_plan_action(self)
    }
    /// Returns the primary (and optional follow-up) action matching a click on the
    /// highlighted picker row (edit toggle, reauth, custom entry, or model selection).
    pub fn active_picker_actions(&self) -> Option<(ComposerAction, Option<ComposerAction>)> {
        crate::menus::model_picker::model_picker_p2::active_plan_actions(self)
    }
    /// Returns the `Escape` action for an open Phase 2 model-picker sub-overlay, if any.
    pub fn escape_sub_overlay_action(&self) -> Option<ComposerAction> {
        crate::menus::model_picker::model_picker_p2::escape_sub_overlay_action(self)
    }

    /// Applies a pure UI state transition for `action`, returning `true` if mutated.
    ///
    /// Host-owned side effects (`Submit`, `Stop`, `AttachFile`) dismiss any open menu
    /// and leave submission, cancellation, and file picking to the caller.
    pub fn apply_action(&mut self, action: ComposerAction) -> bool {
        use ComposerAction as CA;
        match action {
            CA::Submit | CA::Stop | CA::AttachFile => {
                self.dismiss_menu() | self.dismiss_completions()
            }
            CA::Attach(act) => crate::attach_menu::apply_attach_action(self, act),
            CA::DropFiles(_) => {
                self.dismiss_menu()
                    | self.dismiss_completions()
                    | std::mem::take(&mut self.dragging)
            }
            CA::ToggleMenu(menu) => {
                let next = if menu == self.open_menu {
                    ComposerMenu::None
                } else {
                    menu
                };
                if next == self.open_menu {
                    return false;
                }
                self.open_menu = next;
                self.reset_model_menu_transient();
                let _ = self.dismiss_completions();
                true
            }
            CA::DismissMenu => self.dismiss_menu(),
            CA::ToggleOption(updated) => {
                let Some(slot) = self.options.iter_mut().find(|o| o.same_kind(updated)) else {
                    return false;
                };
                std::mem::replace(slot, updated) != updated
            }
            CA::SelectEffort(level) => {
                if !self.effort_levels.is_empty() && !self.effort_levels.contains(&level) {
                    return false;
                }
                let next_label = level.label().to_owned();
                let changed = self.selected_effort != Some(level)
                    || self.effort_label != next_label
                    || self.open_menu != ComposerMenu::None;
                (self.selected_effort, self.effort_label) = (Some(level), next_label);
                self.open_menu = ComposerMenu::None;
                self.reset_model_menu_transient();
                changed
            }
            CA::SelectModel(id) => self.select_model(None, id),
            CA::SelectModelFrom { provider, id } => {
                let prov = provider.trim();
                self.select_model((!prov.is_empty()).then_some(prov), id)
            }
            act @ (CA::SetModelFilter(_)
            | CA::ToggleModelFilter
            | CA::SetModelProviderFilter(_)
            | CA::ClearModelFilters
            | CA::SelectAllModelFilter) => {
                crate::menus::model_picker::apply_model_filter_action(self, act)
            }
            CA::MoveModelCursor(delta) => {
                crate::menus::model_picker::model_picker_p2::apply_move_cursor(self, delta)
            }
            CA::SelectActiveModel => match self.active_picker_actions() {
                Some((first, second)) => {
                    let changed = self.apply_action(first);
                    second.map_or(changed, |s| changed | self.apply_action(s))
                }
                None => false,
            },
            CA::ToggleModelFavorite { provider, id } => {
                self.model_picker.toggle_favorite(&provider, &id)
            }
            CA::ToggleProviderCollapse(slug) => self.model_picker.toggle_collapsed(&slug),
            CA::Picker(act) => {
                crate::menus::model_picker::model_picker_p2::apply_picker_action(self, act)
            }
            CA::RemoveAttachment(id) => {
                let before = self.attachments.len();
                self.attachments.retain(|chip| chip.id != id);
                let removed = self.attachments.len() != before;
                let forget = || crate::attachments::clear_attachment_preview(&id);
                removed.then(forget).is_some()
            }
            CA::ToggleVoice => {
                if self.transcribing {
                    (self.transcribing, self.voice_active) = (false, false);
                } else {
                    self.voice_active = !self.voice_active;
                }
                true
            }
            CA::ToggleSpeakReplies => flip(&mut self.speak_replies),
            CA::ToggleWakeWord => !self.wake_word_pending && flip(&mut self.wake_word_enabled),
            CA::OpenVoiceSettings | CA::OpenModelSettings | CA::OpenApprovalSettings => {
                self.dismiss_menu()
            }
            CA::ToggleStatusStack => flip(&mut self.status_stack_expanded),
            CA::ToggleTodos => flip(&mut self.todos_expanded),
            CA::ToggleQueueSection => flip(&mut self.queue_expanded),
            CA::RemoveQueuedMessage(id) => {
                crate::status_stack::queue::remove_item(&mut self.queued_messages, &id)
            }
            CA::ToggleStatusDrawer => flip(&mut self.status_drawer_open),
            CA::Subagent(act) => self.subagents.apply_action(act),
            CA::Status(act) => status_ui::apply(self, act),
            CA::CancelReply => self.pending_reply.take().is_some(),
            CA::CancelEdit => crate::view::edit_banner::cancel_edit(self),
            CA::RefreshModels
            | CA::PreviewAttachment(_)
            | CA::Voice(_)
            | CA::AcceptPromptSuggestion
            | CA::DismissPromptSuggestion
            | CA::JumpToReply(_)
            | CA::RetryConnection
            | CA::QueueDraft
            | CA::SteerDraft
            | CA::EditQueuedMessage(_)
            | CA::SaveQueuedEdit
            | CA::CancelQueuedEdit
            | CA::ToggleQueuedExpand(_)
            | CA::ResumeQueue
            | CA::SendWithoutPlugins(_, _)
            | CA::SendQueuedNow(_)
            | CA::SteerQueuedMessage(_)
            | CA::DeliverNextQueued
            | CA::DrainNextQueued => false,
            CA::Focus => !std::mem::replace(&mut self.focused, true),
            act @ (CA::MoveCompletion(_)
            | CA::AcceptCompletion(_)
            | CA::DescendCompletion(_)
            | CA::DismissCompletion) => {
                crate::view::completion_popover::apply_completion_action(self, act)
            }
        }
    }

    fn select_model(&mut self, provider: Option<&str>, id: String) -> bool {
        crate::menus::model_picker::select_model(self, provider, id)
    }

    /// Returns the trimmed optional provider and id of the currently highlighted
    /// model picker row without mutating composer state.
    pub fn active_model_selection(&self) -> Option<(Option<String>, String)> {
        match self.active_model_action()? {
            ComposerAction::SelectModel(id) => Some((None, id)),
            ComposerAction::SelectModelFrom { provider, id } => Some((Some(provider), id)),
            _ => None,
        }
    }

    pub(crate) fn reset_model_menu_transient(&mut self) {
        self.model_cursor = None;
        self.model_filter_open = false;
        self.model_filter_selected = false;
        self.model_picker.p2.reset_transient();
    }

    fn dismiss_menu(&mut self) -> bool {
        if self.open_menu == ComposerMenu::None {
            return false;
        }
        self.open_menu = ComposerMenu::None;
        self.model_filter.clear();
        self.reset_model_menu_transient();
        true
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
