//! View models, protocol adapters, status classification, and actions for the Portal sidebar.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{App, ClickEvent, ElementId, Pixels, Point, SharedString, Window};
use wings_i18n::generated::strings;
pub use wings_protocol::sidebar_model::{
    AGENT_CHAT_CAP, MAX_BRANCH_INDENT_DEPTH, SessionDotState, VISIBLE_BRANCHES_COLLAPSED,
};
use wings_protocol::sidebar_model::{
    PinnedEntry, PortalBranchCluster, SidebarSession, branch_depth_attr,
};

/// Shared callback wrapper used by interactive sidebar view builders.
pub type SidebarActionHandler = Rc<dyn Fn(SidebarAction, &mut Window, &mut App)>;

/// Wraps a closure into a cloneable [`SidebarActionHandler`].
pub fn action_handler(
    handler: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> SidebarActionHandler {
    Rc::new(handler)
}

/// Builds a GPUI click handler that dispatches `action` to `handler`.
pub(crate) fn on_click_action(
    handler: &SidebarActionHandler,
    action: SidebarAction,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |_, window, cx| handler(action.clone(), window, cx)
}

/// Collapsible section identifiers inside the Portal sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SidebarSection {
    Agents,
    Projects,
    Pinned,
    Chats,
}

impl SidebarSection {
    /// Stable lowercase identifier for element IDs and debug selectors.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Projects => "projects",
            Self::Pinned => "pinned",
            Self::Chats => "chats",
        }
    }
}

/// Visual glyph family rendered for a sidebar agent card or session row status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusIndicatorKind {
    None,
    Spinner,
    NeedsInputDot,
    UnreadDot,
    BackgroundGlyph,
    DraftDot,
}

impl StatusIndicatorKind {
    /// Returns `true` when this indicator renders a spinning running arc.
    pub const fn is_running_arc(self) -> bool {
        matches!(self, Self::Spinner)
    }

    /// Stable suffix used in `debug_selector` labels.
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Spinner => "spinner",
            Self::NeedsInputDot => "needs-input",
            Self::UnreadDot => "unread",
            Self::BackgroundGlyph => "background",
            Self::DraftDot => "draft",
        }
    }
}

/// Maps a [`SessionDotState`] and background-job flag to its rendered indicator family.
///
/// Mirrors `portal-status-glyph.tsx:25-60`: `working`/`stalled` use the arc spinner,
/// `delegating`/`background` use the dashed orbit ring, and `NeedsInput` never produces a
/// running arc.
pub const fn classify_status_indicator(
    dot_state: SessionDotState,
    is_background_job: bool,
) -> StatusIndicatorKind {
    if is_background_job
        || matches!(
            dot_state,
            SessionDotState::Background | SessionDotState::Delegating
        )
    {
        return StatusIndicatorKind::BackgroundGlyph;
    }
    match dot_state {
        SessionDotState::NeedsInput => StatusIndicatorKind::NeedsInputDot,
        SessionDotState::Working | SessionDotState::Stalled => {
            if dot_state.shows_running_arc() {
                StatusIndicatorKind::Spinner
            } else {
                StatusIndicatorKind::None
            }
        }
        SessionDotState::Background | SessionDotState::Delegating => {
            StatusIndicatorKind::BackgroundGlyph
        }
        SessionDotState::Unread => StatusIndicatorKind::UnreadDot,
        SessionDotState::Draft => StatusIndicatorKind::DraftDot,
        SessionDotState::Idle => StatusIndicatorKind::None,
    }
}

/// Stacked Portal agent card rendered at the top of the sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCardModel {
    pub profile: String,
    pub display_name: String,
    pub project_count: usize,
    pub active_chat_count: usize,
    pub selected: bool,
    pub dot_state: SessionDotState,
    pub is_bot: bool,
}

impl AgentCardModel {
    /// Formats the compact count subtitle (e.g. `"5 projects · 138 chats"` or `"2 chats"`).
    pub fn subtitle(&self) -> String {
        self.subtitle_with_more(false)
    }

    /// Formats the subtitle with a `+` floor suffix when `more` is set (`"100+ chats"`).
    pub fn subtitle_with_more(&self, more: bool) -> String {
        let chats = match (self.active_chat_count, more) {
            (0, false) => wings_i18n::generated::strings::SIMPLIFIED_AGENTS_NO_CHATS.to_owned(),
            (1, false) => "1 chat".to_owned(),
            (c, more) => format!("{c}{} chats", if more { "+" } else { "" }),
        };
        match self.project_count {
            0 => chats,
            1 => format!("1 project · {chats}"),
            p => format!("{p} projects · {chats}"),
        }
    }

    /// Returns the indicator family shown for this agent card.
    pub const fn status_indicator(&self) -> StatusIndicatorKind {
        classify_status_indicator(self.dot_state, false)
    }

    /// Returns `true` when this card should display a running arc (never for `NeedsInput`).
    pub const fn shows_running_arc(&self) -> bool {
        self.dot_state.shows_running_arc()
    }
}

/// Builds a collision-free [`ElementId`] from a fixed `prefix`, arbitrary `id`, and occurrence index.
pub(crate) fn item_id(prefix: &'static str, id: &str, occ: usize) -> ElementId {
    ElementId::named_usize(SharedString::from(format!("{prefix}:{id}")), occ)
}

/// Builds an injective [`ElementId`] from a fixed `prefix`, two dynamic segments, and occurrence index.
pub(crate) fn scoped_id(prefix: &'static str, scope: &str, id: &str, occ: usize) -> ElementId {
    ElementId::named_usize(
        SharedString::from(format!("{prefix}:{}:{scope}:{id}", scope.len())),
        occ,
    )
}

/// Tracks per-key occurrence counts so duplicate entity IDs still receive distinct [`ElementId`]s.
#[derive(Default)]
pub(crate) struct IdCounter<'a>(HashMap<&'a str, usize>);

impl<'a> IdCounter<'a> {
    pub(crate) fn next(&mut self, key: &'a str) -> usize {
        let count = self.0.entry(key).or_insert(0);
        let occ = *count;
        *count += 1;
        occ
    }

    pub(crate) fn next_id(&mut self, prefix: &'static str, key: &'a str) -> ElementId {
        item_id(prefix, key, self.next(key))
    }
}

/// Matches `haystack` against `query` folded the way model search folds.
#[cfg(test)]
pub(crate) fn search_text_matches_parity(haystack: &str, query: &str) -> bool {
    PreparedQuery::new(query).matches(haystack)
}

/// Single session row rendered inside Pinned, Projects, or branch clusters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatRowModel {
    pub id: String,
    pub title: String,
    pub relative_time: String,
    pub dot_state: SessionDotState,
    pub unread: bool,
    pub pinned: bool,
    pub archived: bool,
    pub is_branch_child: bool,
    pub parent_session_id: Option<String>,
    pub is_background_job: bool,
    pub selected: bool,
    pub agent_label: Option<String>,
    pub status_label: Option<String>,
    pub source: String,
    pub created_at_bits: u64,
    pub updated_at_bits: u64,
    pub tokens: u64,
    pub cost_usd_bits: u64,
    /// Durable lineage root session identifier preserved across compression rotations.
    pub lineage_root_id: Option<String>,
    /// All known stored session identifiers recorded for this conversation's lineage.
    pub lineage_ids: Vec<String>,
    /// Owning connection identifier used to scope selection highlights per machine.
    pub connection_id: Option<String>,
    /// Owning agent profile slug used to scope selection highlights per profile.
    pub profile: Option<String>,
    /// Set for project chats that work in different places.
    pub branch_tag: Option<BranchTag>,
    /// An archived chat outside the Archived view, where a search found it.
    pub archived_tag: bool,
    /// Shared only by projected search rows, never by the backing chat list.
    pub search_scope: Option<std::sync::Arc<crate::chat_list::SearchScope>>,
    /// Shared only by projected rows whose ID or alias collides across owners.
    pub row_actions: Option<std::sync::Arc<RowActionPolicy>>,
    /// First-message or latest preview carried from loaded session rows for local search.
    pub preview: Option<String>,
    /// Working directory carried from loaded session rows for local search.
    pub cwd: Option<String>,
    /// Git branch carried from loaded session rows for local search.
    pub git_branch: Option<String>,
}

impl ChatRowModel {
    /// Builds a row model from a protocol [`SidebarSession`].
    pub fn from_session(
        session: &SidebarSession,
        dot_state: SessionDotState,
        relative_time: impl Into<String>,
        is_branch_child: bool,
        selected: bool,
    ) -> Self {
        let is_background_job = matches!(dot_state, SessionDotState::Background);
        let unread = matches!(dot_state, SessionDotState::Unread) || session.unread;
        Self {
            id: session.id.clone(),
            title: session.title.clone().unwrap_or_default(),
            relative_time: relative_time.into(),
            dot_state,
            unread,
            pinned: session.pinned,
            archived: session.archived,
            is_branch_child,
            parent_session_id: session.parent_session_id.clone(),
            is_background_job,
            selected,
            agent_label: None,
            status_label: None,
            source: session.source.clone(),
            created_at_bits: crate::filter::encode_sort_f64(session.started_at),
            updated_at_bits: crate::filter::encode_sort_f64(session.recency()),
            tokens: 0,
            cost_usd_bits: 0,
            lineage_root_id: session.lineage_root_id.clone(),
            lineage_ids: session.lineage_ids.clone(),
            connection_id: session.connection_id.clone(),
            profile: session.profile.clone(),
            branch_tag: None,
            archived_tag: session.archived,
            search_scope: None,
            row_actions: None,
            preview: session.preview.clone(),
            cwd: session.cwd.clone(),
            git_branch: session.git_branch.clone(),
        }
    }

    /// Returns the creation timestamp forwarded from `SessionExtras::created_at` or `SidebarSession::started_at`.
    pub const fn created_at(&self) -> f64 {
        crate::filter::decode_sort_f64(self.created_at_bits)
    }

    /// Returns the last-active timestamp forwarded from `Session::active_at` or `SidebarSession::recency`.
    pub const fn updated_at(&self) -> f64 {
        crate::filter::decode_sort_f64(self.updated_at_bits)
    }

    /// Returns the reported USD spend forwarded from `SessionExtras::cost_usd`.
    pub const fn cost_usd(&self) -> f64 {
        crate::filter::decode_sort_f64(self.cost_usd_bits)
    }

    /// Builds a pinned row model from a protocol [`PinnedEntry`], preserving branch state.
    pub fn from_pinned(
        entry: &PinnedEntry,
        relative_time: impl Into<String>,
        selected: bool,
    ) -> Self {
        let mut row = Self::from_session(
            &entry.session,
            entry.dot_state,
            relative_time,
            entry.is_branch_child,
            selected,
        );
        row.pinned = true;
        row.unread = entry.unread;
        row.parent_session_id = entry.parent_session_id.clone();
        if row.source.trim().is_empty() && !entry.source.trim().is_empty() {
            row.source = entry.source.clone();
        }
        row
    }

    /// Returns the trimmed title, falling back to the localized untitled placeholder.
    pub fn display_title(&self) -> &str {
        let trimmed = self.title.trim();
        if trimmed.is_empty() {
            strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER
        } else {
            trimmed
        }
    }

    /// Resolves the active dot state while honoring unread/background flags on idle rows.
    pub const fn effective_dot_state(&self) -> SessionDotState {
        match self.dot_state {
            SessionDotState::Idle if self.is_background_job => SessionDotState::Background,
            SessionDotState::Idle if self.unread => SessionDotState::Unread,
            other => other,
        }
    }

    /// Returns the rendered status indicator family for this row.
    pub const fn status_indicator(&self) -> StatusIndicatorKind {
        classify_status_indicator(self.effective_dot_state(), self.is_background_job)
    }

    /// Returns the optional secondary status/subtitle label (e.g. `"Working"`).
    pub fn effective_status_label(&self) -> Option<&str> {
        if let Some(custom) = self.status_label.as_deref().map(str::trim)
            && !custom.is_empty()
        {
            return Some(custom);
        }
        if self.is_background_job {
            return Some(strings::SIDEBAR_ROW_STATUS_WORKING);
        }
        match self.effective_dot_state() {
            SessionDotState::Working | SessionDotState::Delegating | SessionDotState::Stalled => {
                Some(strings::SIDEBAR_ROW_STATUS_WORKING)
            }
            SessionDotState::Background => Some(strings::SIDEBAR_ROW_STATUS_WORKING),
            SessionDotState::NeedsInput => Some(strings::SIDEBAR_ROW_STATUS_NEEDS_INPUT),
            SessionDotState::Draft | SessionDotState::Idle | SessionDotState::Unread => None,
        }
    }

    /// Combines optional agent label and effective status label into a single meta caption.
    pub fn secondary_caption(&self) -> Option<String> {
        let agent = trimmed_opt(self.agent_label.as_deref());
        let status = self.effective_status_label();
        match (agent, status) {
            (Some(a), Some(s)) => Some(format!("{a} · {s}")),
            (Some(a), None) => Some(a.to_owned()),
            (None, Some(s)) => Some(s.to_owned()),
            (None, None) => None,
        }
    }

    /// Returns `true` when this row matches a pre-folded search query.
    pub(crate) fn matches_prepared(&self, query: &PreparedQuery) -> bool {
        crate::query::row_matches_prepared(self, query, "default")
    }

    /// Returns `true` when `id` matches this row's live ID, lineage root, or alias.
    pub fn matches_stored_id(&self, id: &str) -> bool {
        let id = id.trim();
        !id.is_empty()
            && (self.id == id
                || trimmed_opt(self.lineage_root_id.as_deref()) == Some(id)
                || self.lineage_ids.iter().any(|a| a.trim() == id))
    }

    pub(crate) fn owner_scope(&self) -> (Option<&str>, Option<&str>) {
        (
            trimmed_opt(self.profile.as_deref()),
            trimmed_opt(self.connection_id.as_deref()),
        )
    }

    pub(crate) fn matches_owner(&self, owner: &SelectionOwner) -> bool {
        self.owner_scope() == (owner.0.as_deref(), owner.1.as_deref())
    }

    /// Returns `true` when this row matches a search query (trimmed, Unicode case-folded, and
    /// separator-folded).
    pub fn matches_query(&self, needle_lower: &str) -> bool {
        self.matches_prepared(&PreparedQuery::new(needle_lower))
    }

    pub(crate) fn set_selected(&mut self, is_selected: bool) -> bool {
        let mut changed = self.selected != is_selected;
        self.selected = is_selected;
        if is_selected {
            if self.unread {
                self.unread = false;
                changed = true;
            }
            if matches!(self.dot_state, SessionDotState::Unread) {
                self.dot_state = SessionDotState::Idle;
                changed = true;
            }
        }
        changed
    }
}

pub use crate::project_model::{ProjectAction, ProjectOwner, ProjectRowModel, ProjectTarget};
pub use crate::row_tags::BranchTag;
pub(crate) use crate::rows::parse_project_color;

/// Parent chat paired with its nested branch children.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchClusterModel {
    pub parent: ChatRowModel,
    pub children: Vec<ChatRowModel>,
    pub expanded: bool,
    pub nesting: HashMap<String, usize>,
}

impl BranchClusterModel {
    /// Builds a standalone cluster with no branch children.
    pub fn leaf(parent: ChatRowModel) -> Self {
        Self {
            parent,
            children: Vec::new(),
            expanded: false,
            nesting: HashMap::new(),
        }
    }

    /// Builds a cluster from a protocol [`PortalBranchCluster`].
    pub fn from_protocol<F>(
        cluster: &PortalBranchCluster,
        dots: &HashMap<String, SessionDotState>,
        selected_id: Option<&str>,
        expanded: bool,
        mut format_time: F,
    ) -> Self
    where
        F: FnMut(&SidebarSession) -> String,
    {
        let dot_for = |s: &SidebarSession| dots.get(&s.id).copied().unwrap_or_default();
        let parent = ChatRowModel::from_session(
            &cluster.parent,
            dot_for(&cluster.parent),
            format_time(&cluster.parent),
            false,
            selected_id == Some(cluster.parent.id.as_str()),
        );
        let children = cluster
            .branches
            .iter()
            .map(|b| {
                let mut row = ChatRowModel::from_session(
                    b,
                    dot_for(b),
                    format_time(b),
                    true,
                    selected_id == Some(b.id.as_str()),
                );
                // The resolved parent accounts for branched_from and lineage aliases.
                if let Some(link) = cluster.nesting.get(&b.id)
                    && link.depth > 1
                    && row.parent_session_id.as_ref() != Some(&link.parent_id)
                {
                    row.parent_session_id = Some(link.parent_id.clone());
                }
                row
            })
            .collect();
        let nesting = cluster
            .nesting
            .iter()
            .map(|(id, info)| (id.clone(), info.depth))
            .collect();
        Self {
            parent,
            children,
            expanded,
            nesting,
        }
    }

    /// Returns the clamped nesting depth (`1..=MAX_BRANCH_INDENT_DEPTH`) for `child_id`.
    pub fn depth_of(&self, child_id: &str) -> usize {
        let raw = self.nesting.get(child_id).copied().unwrap_or(1).max(1);
        branch_depth_attr(raw).unwrap_or(1)
    }

    /// Returns `true` when the parent or any child has a live turn or is selected.
    pub fn has_live_or_selected(&self) -> bool {
        let active = |row: &ChatRowModel| {
            row.selected || row.effective_dot_state().has_live_turn() || row.is_background_job
        };
        active(&self.parent) || self.children.iter().any(active)
    }

    /// Returns the visible children (honoring `VISIBLE_BRANCHES_COLLAPSED` and preserving
    /// the path to each selected child when collapsed) along with the hidden child count.
    pub fn visible_children(
        &self,
        selected_id: Option<&str>,
    ) -> (Vec<(&ChatRowModel, usize)>, usize) {
        if self.expanded || self.children.len() <= VISIBLE_BRANCHES_COLLAPSED {
            let all = self
                .children
                .iter()
                .map(|c| (c, self.depth_of(&c.id)))
                .collect();
            return (all, 0);
        }
        let (first, folded) = self.children.split_at(VISIBLE_BRANCHES_COLLAPSED);
        // Index only for a nested selection, and only within the current filtered cluster.
        // Sorting may have moved a parent away from its child.
        let positions = std::cell::LazyCell::new(|| {
            folded
                .iter()
                .enumerate()
                .map(|(i, row)| (row.id.as_str(), i))
                .collect::<HashMap<_, _>>()
        });
        let mut extra = std::collections::BTreeSet::new();
        for (i, child) in folded.iter().enumerate() {
            if child.selected || selected_id.is_some_and(|id| child.matches_stored_id(id)) {
                let mut at = i;
                while extra.insert(at) && self.depth_of(&folded[at].id) > 1 {
                    let Some(parent) = folded[at].parent_session_id.as_deref() else {
                        break;
                    };
                    let Some(&index) = positions.get(parent) else {
                        break;
                    };
                    at = index;
                }
            }
        }
        let shown: Vec<_> = first
            .iter()
            .chain(extra.into_iter().map(|i| &folded[i]))
            .map(|c| (c, self.depth_of(&c.id)))
            .collect();
        let hidden = self.children.len().saturating_sub(shown.len());
        (shown, hidden)
    }
}

pub use crate::chat_list::ChatListAction;
pub use crate::context_menu::context_menu_collisions::{RowActionPolicy, RowActionState};
pub use crate::context_menu::context_menu_extra::SessionMenuOwner;
pub use crate::context_menu::gateway_menu::{
    ProfileMenuAction, ProfileMenuKind, SidebarGatewayMenu,
};
pub use crate::filter::{
    SidebarFilterState, SidebarOrdering, SidebarStatusBucket, decode_sort_f64, encode_sort_f64,
};
pub(crate) use crate::query::PreparedQuery;
pub use crate::state::session_colors::{ContextSubmenu, SessionColor};
pub use crate::state::{
    AgentAvatarSpec, BotChatFocus, FLEET_AGENT_KEY_PREFIX, FleetAgentRow, FleetMachineGroup,
    HostConnectionState, SidebarContextMenu, SidebarState, decode_fleet_agent_target,
    encode_fleet_agent_target, is_cloud_machine_row,
};
pub use crate::style::{SidebarStyle, SidebarStyleMetrics};
pub use crate::subagent_popover::{ActiveSubagentHover, SubagentHoverEvent, SubagentHoverSource};

/// Interactive events emitted by the Portal sidebar views.
#[derive(Clone, Debug, PartialEq)]
pub enum SidebarAction {
    /// Opens the guide for a damaged chat database.
    OpenRecoveryGuide,
    SelectAgent(String),
    /// Opens an agent's own chat beside the current tab (Cmd/Ctrl+click).
    SelectAgentInNewTab(String),
    /// Toggles whether an agent card's inline project/chat body is collapsed.
    ToggleAgent(String),
    /// Reorders `from_profile` onto `to_profile`'s slot within `machine_key`.
    ReorderAgent {
        /// Owning machine key (normalized via `machine_order_key`).
        machine_key: String,
        /// Profile slug of the dragged agent card.
        from_profile: String,
        /// Profile slug of the drop target agent card.
        to_profile: String,
    },
    NewAgent,
    NewChat,
    NewChatForAgent(String),
    /// Like `NewChatForAgent`, but always in a tab of its own (a modified click).
    NewChatTabForAgent(String),
    /// Opens the group chat creation dialog from the `Agents` header stand-in button.
    NewGroupChat,
    ToggleSearch,
    SetSearch(String),
    FocusSearch,
    BlurSearch,
    ToggleSection(SidebarSection),
    ToggleGateway,
    /// Opens the deferred context menu for a gateway/machine header row.
    OpenGatewayMenu {
        connection_id: Option<String>,
        anchor: Point<Pixels>,
    },
    /// Requests renaming a server/gateway display name (`None` = primary gateway).
    RenameGateway {
        connection_id: Option<String>,
    },
    /// Opens the deferred context menu for an agent card (`key` = profile or fleet key).
    OpenAgentMenu(String, Point<Pixels>),
    /// Opens that same menu hanging from the card's three-dot button (anchor = bottom right).
    OpenAgentActions(String, Point<Pixels>),
    /// Hides or unhides an agent card (`key` = profile or fleet key).
    SetAgentHidden(String, bool),
    /// Opens whether the agent `key` may use this computer.
    AgentComputer(String),
    /// Invokes a profile/machine menu action (Edit SOUL.md, Remote override).
    ProfileMenu(ProfileMenuAction),
    ToggleProject(String),
    /// Opens the deferred project context menu for `project_id`.
    OpenProjectMenu(String),
    /// Creates, edits, moves or opens one project of one agent.
    Project(ProjectAction),
    /// Acts on another machine, its agents or their chats.
    Fleet(crate::fleet_state::FleetAction),
    /// Arranges the sidebar's lists.
    Layout(crate::sidebar_layout::LayoutAction),
    SelectSession(String),
    OpenSessionInNewTab(String),
    OpenSessionInNewWindow(String),
    OpenSessionInTerminal(String),
    TogglePin(String),
    UnpinOwnedSession {
        session_id: String,
        owner: SessionMenuOwner,
        generation: u64,
    },
    SetPinned {
        session_id: String,
        pinned: bool,
    },
    ToggleUnread(String),
    CopySessionId(String),
    RenameSession(String),
    DeleteSession(String),
    ArchiveSession(String),
    UnarchiveSession(String),
    BranchSession(String),
    ExportSession(String),
    ExportSessionOwned(String, SessionMenuOwner),
    ReloadSession(String),
    ReloadSessionOwned(String, SessionMenuOwner),
    ToggleTabBar,
    SetSessionColor {
        session_id: String,
        color: Option<SessionColor>,
    },
    SetContextSubmenu(Option<ContextSubmenu>),
    MoveSessionToProject {
        session_id: String,
        project_id: Option<String>,
    },
    SetMoveToProjectSubmenu(bool),
    OpenContextMenu {
        session_id: String,
        pinned: bool,
        anchor: Point<Pixels>,
    },
    OpenOwnedContextMenu(String, bool, Point<Pixels>, SessionMenuOwner),
    OpenUnpinContextMenu {
        session_id: String,
        owner: SessionMenuOwner,
        generation: u64,
        anchor: Point<Pixels>,
    },
    DismissContextMenu,
    /// Reports scoped pointer hover entry/exit on a `Working`/`Delegating` row or its popover.
    HoverSubagentRow(SubagentHoverEvent),
    /// The pointer is on the row of a chat at rest, or (`None`) has left it.
    PointAtChat(Option<String>),
    /// The pointer came to an agent's card or chats (`true`), or left them.
    PointAtAgent(String, bool),
    /// Immediately closes any open or pending sidebar subagent popover.
    DismissSubagentHover,
    ToggleBranchCluster(String),
    /// Expands, folds or pages a chat list, or moves through search results.
    ChatList(ChatListAction),
    ToggleFilterMenu,
    DismissFilterMenu,
    SetSidebarOrdering(SidebarOrdering),
    ToggleStatusFilter(SidebarStatusBucket),
    ToggleShowArchived,
    ToggleHideMessaging,
    ResetSidebarFilters,
}

impl SidebarAction {
    /// Returns `true` when this action controls `PortalFilterMenu` state or filter/sort options.
    pub const fn is_filter_action(&self) -> bool {
        matches!(
            self,
            Self::ToggleFilterMenu
                | Self::DismissFilterMenu
                | Self::SetSidebarOrdering(_)
                | Self::ToggleStatusFilter(_)
                | Self::ToggleShowArchived
                | Self::ToggleHideMessaging
                | Self::ResetSidebarFilters
        )
    }
}

pub(crate) type SelectionOwner = (Option<String>, Option<String>);
fn trimmed_opt(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}
fn for_each_row<'a>(s: &'a SidebarState, f: impl FnMut(&'a ChatRowModel)) {
    crate::subagent_popover::visit_sidebar_rows(s, f);
}

pub(crate) fn resolve_selection_owner(s: &SidebarState, sid: &str) -> Option<SelectionOwner> {
    let target = trimmed_opt(Some(sid))?;
    let differs = |a: Option<&str>, b: Option<&str>| a.is_some_and(|x| b.is_some_and(|y| x != y));
    let miss = |a: Option<&str>, b: Option<&str>| a.is_some_and(|x| b != Some(x));
    let (a_conn, a_prof) = match trimmed_opt(s.selected_agent.as_deref()) {
        Some(raw) => decode_fleet_agent_target(raw).map_or((None, Some(raw)), |(c, p)| {
            (trimmed_opt(Some(c)), trimmed_opt(Some(p)))
        }),
        None => (None, None),
    };
    let mut sel = a_conn.map(|c| (None, Some(c)));
    for_each_row(s, |r| {
        if sel.is_none() && r.selected && !differs(a_prof, r.owner_scope().0) {
            sel = Some(r.owner_scope());
        }
    });
    let (c_prof, c_conn) = sel.unwrap_or((None, None));
    let mut best = None;
    for_each_row(s, |r| {
        let (rp, rc) = r.owner_scope();
        let exact = r.id == target;
        let fleet = rc.is_some_and(|c| s.fleet_groups.iter().any(|g| g.connection_id.trim() == c));
        if !r.matches_stored_id(target)
            || differs(a_prof, rp)
            || miss(a_conn, rc)
            || (a_conn.is_none() && fleet)
            || (!exact && (differs(c_conn, rc) || differs(c_prof, rp)))
        {
            return;
        }
        let rank = (miss(c_conn, rc), !exact, miss(a_prof, rp), miss(c_prof, rp));
        if best.is_none_or(|(br, _, _)| rank < br) {
            best = Some((rank, rp, rc));
        }
    });
    best.map(|(_, p, c)| (p.map(str::to_owned), c.map(str::to_owned)))
}

#[path = "session_drag.rs"]
pub mod session_drag;

#[cfg(test)]
#[path = "regression_tests.rs"]
mod regression_tests;
