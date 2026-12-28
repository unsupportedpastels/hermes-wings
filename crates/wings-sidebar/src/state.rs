//! Pure-data sidebar state, search filtering, fold-cap retention, and action reducer.

use std::collections::{HashMap, HashSet};

use gpui::{Pixels, Point};

use crate::context_menu::{
    context_menu_collisions as collisions, context_submenu as sub, gateway_menu, project_menu,
};
use crate::filter::SidebarFilterState;
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, PreparedQuery, ProjectRowModel,
    SessionDotState, SidebarAction, SidebarSection, SidebarStyle, session_drag,
};
pub use sub::project_choices;
use wings_protocol::core::elsewhere::{Attention, Signal};

#[path = "cloud_machine.rs"]
mod cloud_machine;
#[path = "render_flags.rs"]
pub(crate) mod render_flags;
#[path = "session_colors.rs"]
pub mod session_colors;
pub use cloud_machine::is_cloud_machine_row;

/// Connection state rendered on the sidebar machine/gateway header row.
///
/// Mirrors `SimplifiedGatewayHeader` (`simplified-gateway-header.tsx:21-27`) and
/// `useMachineStatusText` (`new-agent-offers.ts:20-30`). Defaults to [`Self::Connected`]
/// so existing fixtures that omit the field remain unchanged until callers wire live status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HostConnectionState {
    #[default]
    Connected,
    Connecting,
    Disconnected,
}

/// Optional server-supplied or profile-configured avatar appearance for a sidebar agent card.
///
/// Mirrors `519585b` `portal-agent-avatar.ts` and `portal-profile-color.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentAvatarSpec {
    /// Generated icon name resolved via `wings_icons::generated::Icon::from_name`.
    pub icon_name: Option<String>,
    /// Portal orb mask ID (`"blue"`, `"violet"`, `"pink"`, `"red"`, `"orange"`, `"yellow"`, `"green"`, `"cyan"`).
    pub mask_id: Option<String>,
    /// Emoji or short glyph string rendered centered inside the circular avatar tile.
    pub emoji: Option<String>,
    /// Profile color (mask ID, `#rgb`/`#rrggbb`, or `hsl(...)`) snapped to the nearest `--portal-orb-mask-*` token.
    pub color_key: Option<String>,
    /// Custom avatar image URL (`https://`, `http://`, or raster `data:image/...;base64,`).
    pub image_url: Option<String>,
}

/// Active deferred context menu opened for a session row.
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarContextMenu {
    pub session_id: String,
    pub pinned: bool,
    pub archived: bool,
    pub anchor: Point<Pixels>,
}

pub use wings_protocol::remote_owner::{
    KEY_PREFIX as FLEET_AGENT_KEY_PREFIX, decode as decode_fleet_agent_target,
    encode as encode_fleet_agent_target,
};

/// Whether the agent's own canonical Bot Chat is focused on screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BotChatFocus {
    /// Fixture mode / tests without live tab projection: fall back to `AgentCardModel::is_bot`.
    #[default]
    Unset,
    /// Live mode: `Some(key)` strictly when `key`'s canonical Bot Chat tab is active and no group
    /// chat room covers it.
    Live(Option<String>),
}

/// Secondary-machine agent row rendered beneath its [`FleetMachineGroup`] header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FleetAgentRow {
    pub connection_id: String,
    pub profile: String,
    pub target_profile: String,
    pub display_name: String,
    pub handle: String,
    pub subtitle: String,
    pub avatar: Option<AgentAvatarSpec>,
}

impl FleetAgentRow {
    pub(crate) fn matches_prepared(&self, group_label: &str, query: &PreparedQuery) -> bool {
        if query.is_empty() {
            return true;
        }
        query.matches(&self.display_name)
            || query.matches(&self.handle)
            || query.matches(&self.profile)
            || query.matches(group_label)
    }

    /// Returns `true` when this row (or its owning machine label) matches a search query
    /// (trimmed, Unicode case-folded, and separator-folded).
    pub fn matches_query(&self, group_label: &str, needle_lower: &str) -> bool {
        self.matches_prepared(group_label, &PreparedQuery::new(needle_lower))
    }
}

/// Secondary-machine group of remote agents rendered after the primary machine card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FleetMachineGroup {
    pub connection_id: String,
    pub label: String,
    pub status: HostConnectionState,
    pub deferred: bool,
    pub agents: Vec<FleetAgentRow>,
}

/// Full pure-data state rendered by the Portal sidebar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidebarState {
    /// Agents whose chat database is damaged.
    pub damaged: Vec<String>,
    /// Active connection ID scoping custom agent ordering (`None` maps to `"local"`).
    pub connection_id: Option<String>,
    /// Per-machine custom agent profile order keyed by `machine_order_key`.
    pub agent_order_by_machine: HashMap<String, Vec<String>>,
    /// Agent profile slugs manually collapsed via their disclosure caret.
    pub collapsed_agents: HashSet<String>,
    /// Set when [`SidebarAction::ReorderAgent`] mutates [`Self::agent_order_by_machine`].
    pub agent_order_dirty: bool,
    /// Tracks whether persisted [`Self::agent_order_by_machine`] has been hydrated.
    pub agent_order_hydrated: bool,
    pub host_label: Option<String>,
    pub host_status: HostConnectionState,
    pub agents: Vec<AgentCardModel>,
    /// Profiles with `AgentChatCount.more` set (`"100+"` floor); kept beside `AgentCardModel` for literal compat.
    pub agent_chat_count_more: HashSet<String>,
    /// Optional per-agent avatar overrides keyed by profile slug (empty leaves default robot tiles unchanged).
    pub agent_avatars: HashMap<String, AgentAvatarSpec>,
    pub hidden_agents: Vec<String>,
    pub menu_agent_elsewhere: bool,
    /// What agents want the user to know, by card key; quiet ones are absent.
    pub agent_attention: HashMap<String, Attention>,
    /// The chat behind it, where one is known.
    pub attention_chats: HashMap<String, Signal>,
    /// Every chat that waits, with its agent, longest first.
    pub waiting_chats: Vec<(String, Signal)>,
    pub waiting_rooms: Vec<crate::waiting::WaitingRoom>,
    /// The moment the waiting times are shown for, in Unix seconds.
    pub waiting_now: i64,
    /// Other machines that tell now what their agents want; of the rest nothing is known.
    pub heard_machines: HashSet<String>,
    /// Card key whose new chat is still waiting on its machine.
    pub creating_agent_chat: Option<String>,
    /// Card key whose canonical Bot Chat lookup/open is in flight.
    pub opening_agent_chat: Option<String>,
    /// Canonical Bot Chat focus for live mode (solid cobalt highlight only on the Bot Chat itself).
    pub bot_chat_focus: BotChatFocus,
    pub selected_agent: Option<String>,
    /// Optional secondary-machine agent groups rendered after the primary machine (empty by default).
    pub fleet_groups: Vec<FleetMachineGroup>,
    pub fleet: crate::fleet_state::FleetView,
    /// Optional set of `connection_id`s hosted on Hermes Cloud (matching [`is_cloud_machine_row`]).
    pub cloud_connections: HashSet<String>,
    pub search_open: bool,
    pub search_query: String,
    pub search_focused: bool,
    pub projects: Vec<ProjectRowModel>,
    pub pinned: Vec<ChatRowModel>,
    pub clusters: Vec<BranchClusterModel>,
    /// Optional per-agent projects keyed by profile slug for inline expanded agent blocks.
    pub agent_projects: HashMap<String, Vec<ProjectRowModel>>,
    /// Optional per-agent unpinned chat clusters keyed by profile slug for inline expanded agent blocks.
    pub agent_clusters: HashMap<String, Vec<BranchClusterModel>>,
    /// How far each chat list is opened, older pages, and server search results.
    pub chat_list: crate::chat_list::ChatListState,
    pub gateway_collapsed: bool,
    pub collapsed_sections: HashSet<SidebarSection>,
    pub context_menu: Option<SidebarContextMenu>,
    /// Whether the chat of [`Self::context_menu`] is already open in a tab.
    pub menu_chat_open: bool,
    /// Active submenu open beside [`Self::context_menu`] (kept beside it for literal compat).
    pub active_submenu: Option<session_colors::ContextSubmenu>,
    pub can_open_in_terminal: bool,
    /// Active project ID whose deferred project context menu is open.
    pub project_menu: Option<String>,
    /// Active project id per agent.
    pub active_projects: HashMap<String, String>,
    pub layout: crate::sidebar_layout::SidebarLayout,
    pub gateway_menu: Option<gateway_menu::SidebarGatewayMenu>,
    /// Per-session color overrides keyed by durable lineage ID (`hermes.desktop.sessionColors`).
    pub session_colors: HashMap<String, session_colors::SessionColor>,
    pub busy_label: Option<String>,
    pub filter: SidebarFilterState,
    /// Shows the `Agents`-header `ChatPlus` stand-in when Bot Mode is loaded with no rooms.
    pub show_new_group_chat: bool,
    /// Suppresses the `New group chat` tooltip while a root modal occludes the sidebar.
    pub suppress_new_group_chat_tooltip: bool,
    /// Visual density style (`cards` / `slim` / `rows`, `hermes.desktop.portalSidebarStyle.v1`).
    pub sidebar_style: SidebarStyle,
    pub bots: crate::agents::agent_sections::AgentBots,
    /// Collision aliases, in-flight pin keys, generation, and open-menu ownership.
    pub row_actions: collisions::RowActionState,
}

impl SidebarState {
    /// Returns `true` when `profile` is not listed in [`Self::hidden_agents`].
    pub fn is_agent_visible(&self, profile: &str) -> bool {
        !self.hidden_agents.iter().any(|hidden| hidden == profile)
    }

    /// Returns agents that remain visible after filtering out [`Self::hidden_agents`].
    pub fn visible_agents(&self) -> Vec<&AgentCardModel> {
        if self.hidden_agents.is_empty() {
            return self.agents.iter().collect();
        }
        let hidden: HashSet<&str> = self.hidden_agents.iter().map(String::as_str).collect();
        self.agents
            .iter()
            .filter(|agent| !hidden.contains(agent.profile.as_str()))
            .collect()
    }

    /// Total number of secondary-machine agents across [`Self::fleet_groups`].
    pub fn fleet_agent_count(&self) -> usize {
        self.fleet_groups
            .iter()
            .map(|group| group.agents.len())
            .sum()
    }

    /// Returns non-empty [`Self::fleet_groups`] filtered by the active search query.
    pub fn visible_fleet_groups(&self) -> Vec<(&FleetMachineGroup, Vec<&FleetAgentRow>)> {
        if self.fleet_groups.is_empty() {
            return Vec::new();
        }
        let query = PreparedQuery::new(&self.search_query);
        self.fleet_groups
            .iter()
            .filter_map(|group| {
                let agents: Vec<&FleetAgentRow> = group
                    .agents
                    .iter()
                    .filter(|row| row.matches_prepared(&group.label, &query))
                    .collect();
                (!agents.is_empty() || query.is_empty()).then_some((group, agents))
            })
            .collect()
    }

    /// Returns `true` when the 40px action slot renders the search input instead of `New chat`.
    pub fn is_search_visible(&self) -> bool {
        self.search_open || self.search_focused || !self.search_query.is_empty()
    }

    /// Returns `true` when a non-whitespace search filter is active.
    pub fn is_searching(&self) -> bool {
        !self.search_query.trim().is_empty()
    }

    /// Returns `true` when `connection_id` is marked as a Hermes Cloud machine.
    pub fn is_cloud_connection(&self, connection_id: &str) -> bool {
        let trimmed = connection_id.trim();
        !trimmed.is_empty() && self.cloud_connections.contains(trimmed)
    }

    /// Returns the trimmed, Unicode-lowercased search query.
    pub fn normalized_query(&self) -> String {
        self.search_query.trim().to_lowercase()
    }

    /// Returns `true` when `section` is currently collapsed (auto-expanded while searching).
    pub fn is_section_collapsed(&self, section: SidebarSection) -> bool {
        !self.is_searching() && self.collapsed_sections.contains(&section)
    }

    /// Returns `true` when the gateway host card is collapsed (auto-expanded while searching).
    pub fn is_gateway_collapsed(&self) -> bool {
        !self.is_searching() && self.gateway_collapsed
    }

    /// Returns `true` when `profile`'s inline agent body is collapsed (auto-expanded while searching).
    pub fn is_agent_collapsed(&self, profile: &str) -> bool {
        !self.is_searching() && self.collapsed_agents.contains(profile)
    }

    /// Returns the currently selected session identifier across sidebar lists.
    pub fn selected_session_id(&self) -> Option<&str> {
        fn proj(l: &[ProjectRowModel]) -> Option<&ChatRowModel> {
            render_flags::projects_rows(l).find(|r| r.selected)
        }
        fn clus(l: &[BranchClusterModel]) -> Option<&ChatRowModel> {
            l.iter()
                .flat_map(|c| [&c.parent].into_iter().chain(&c.children))
                .find(|r| r.selected)
        }
        fn first_in<T>(
            m: &HashMap<String, Vec<T>>,
            f: fn(&[T]) -> Option<&ChatRowModel>,
        ) -> Option<&ChatRowModel> {
            m.iter()
                .filter_map(|(k, v)| f(v).map(|r| (k.as_str(), r)))
                .min_by_key(|(k, _)| *k)
                .map(|(_, r)| r)
        }
        self.pinned
            .iter()
            .find(|r| r.selected)
            .or_else(|| proj(&self.projects))
            .or_else(|| clus(&self.clusters))
            .or_else(|| first_in(&self.agent_projects, proj))
            .or_else(|| first_in(&self.agent_clusters, clus))
            .map(|r| r.id.as_str())
    }

    /// Returns `true` when any regular chat row is selected across pinned, project, cluster, or
    /// per-agent sidebar lists.
    pub(crate) fn has_selected_session(&self) -> bool {
        self.selected_session_id().is_some()
    }

    pub(crate) fn projects_slice_for(&self, profile: &str, selected: bool) -> &[ProjectRowModel] {
        if let Some(list) = self.agent_projects.get(profile) {
            list
        } else if selected || self.selected_agent.as_deref() == Some(profile) {
            &self.projects
        } else {
            &[]
        }
    }

    /// Filters projects by the active search query (expanding folders whose children match).
    pub fn visible_projects(&self) -> Vec<ProjectRowModel> {
        self.filter_projects(
            &self.projects,
            self.selected_agent.as_deref().unwrap_or("default"),
        )
    }

    /// Filters projects owned by `profile`, falling back to [`Self::projects`] for the selected agent.
    pub fn visible_projects_for(&self, profile: &str, selected: bool) -> Vec<ProjectRowModel> {
        self.filter_projects(self.projects_slice_for(profile, selected), profile)
    }

    #[cfg(test)]
    pub(crate) fn visible_projects_for_render(
        &self,
        profile: &str,
        selected: bool,
    ) -> std::borrow::Cow<'_, [ProjectRowModel]> {
        let flags = render_flags::SidebarRenderFlags::for_render(self);
        self.visible_projects_for_render_with(profile, selected, flags)
    }

    fn filter_projects(&self, source: &[ProjectRowModel], profile: &str) -> Vec<ProjectRowModel> {
        let eligible = self.filter.hide_messaging && self.has_any_messaging_source();
        let archived =
            !self.is_searching() && !self.filter.is_customized(eligible) && self.has_any_archived();
        self.filter_projects_with(source, profile, eligible, archived)
    }

    /// Filters and sorts pinned rows by the active search query and filter state.
    pub fn visible_pinned(&self) -> Vec<ChatRowModel> {
        self.visible_pinned_with(render_flags::SidebarRenderFlags::for_render(self))
    }

    /// Returns `true` when any loaded row reports non-zero USD spend.
    pub fn has_any_cost(&self) -> bool {
        self.any_session_row(|r| r.cost_usd() > 0.0)
    }

    /// Returns `true` when any loaded row originates from a messaging channel.
    pub fn has_any_messaging_source(&self) -> bool {
        self.any_session_row(|r| wings_protocol::sidebar_model::is_messaging_source(&r.source))
    }

    pub(crate) fn has_any_archived(&self) -> bool {
        self.any_session_row(|r| r.archived)
    }

    #[cfg(test)]
    pub(crate) fn needs_row_transform(&self) -> bool {
        self.is_searching()
            || self.filter.is_customized(false)
            || (self.filter.hide_messaging && self.has_any_messaging_source())
            || self.has_any_archived()
            || (!self.pinned.is_empty() && self.has_any_ambiguous())
    }

    fn any_session_row(&self, mut pred: impl FnMut(&ChatRowModel) -> bool) -> bool {
        self.pinned.iter().any(&mut pred)
            || render_flags::projects_rows(&self.projects).any(&mut pred)
            || self
                .agent_projects
                .values()
                .any(|list| render_flags::projects_rows(list).any(&mut pred))
            || self
                .clusters
                .iter()
                .chain(self.agent_clusters.values().flat_map(|v| v.iter()))
                .flat_map(|c| std::iter::once(&c.parent).chain(c.children.iter()))
                .chain(&self.chat_list.search.rows)
                .any(pred)
    }

    /// Returns `true` when `session_id` is currently marked unread in any sidebar list.
    pub fn is_session_unread(&self, session_id: &str) -> bool {
        self.any_session_row(|r| {
            r.id == session_id && (r.unread || matches!(r.dot_state, SessionDotState::Unread))
        })
    }

    pub(crate) fn is_session_archived(&self, session_id: &str) -> bool {
        self.any_session_row(|r| r.id == session_id && r.archived)
    }

    pub(crate) fn clusters_slice_for(
        &self,
        profile: &str,
        selected: bool,
    ) -> &[BranchClusterModel] {
        if let Some(list) = self.agent_clusters.get(profile) {
            list
        } else if selected || self.selected_agent.as_deref() == Some(profile) {
            &self.clusters
        } else {
            &[]
        }
    }

    /// Filters and folds recent branch clusters, returning `(visible, hidden_count)`.
    ///
    /// Keeps the first [`Self::chat_limit`] clusters plus any cluster containing a live-turn
    /// or selected row above the fold.
    pub fn visible_clusters(&self) -> (Vec<BranchClusterModel>, usize) {
        self.filter_clusters(
            &self.clusters,
            self.selected_agent.as_deref().unwrap_or(""),
            true,
        )
    }

    /// Filters and folds clusters owned by `profile`, falling back to [`Self::clusters`] when selected.
    pub fn visible_clusters_for(
        &self,
        profile: &str,
        selected: bool,
    ) -> (Vec<BranchClusterModel>, usize) {
        self.filter_clusters(
            self.clusters_slice_for(profile, selected),
            profile,
            selected,
        )
    }

    #[cfg(test)]
    pub(crate) fn visible_clusters_for_render(
        &self,
        profile: &str,
        selected: bool,
    ) -> (std::borrow::Cow<'_, [BranchClusterModel]>, usize) {
        let flags = render_flags::SidebarRenderFlags::for_render(self);
        self.visible_clusters_for_render_with(profile, selected, flags)
    }

    /// Applies a deterministic local [`SidebarAction`] transition, returning `true` on change.
    pub fn apply(&mut self, action: SidebarAction) -> bool {
        match action {
            SidebarAction::ToggleAgent(profile) => {
                crate::agents::agent_order::apply_toggle_agent(self, &profile)
            }
            SidebarAction::ReorderAgent {
                machine_key,
                from_profile,
                to_profile,
            } => {
                let dismissed = self.dismiss_menus();
                crate::agents::agent_order::apply_reorder_agent(
                    self,
                    &machine_key,
                    &from_profile,
                    &to_profile,
                ) | dismissed
            }
            SidebarAction::SelectAgent(profile) | SidebarAction::NewChatForAgent(profile) => {
                let mut changed = self.selected_agent.as_deref() != Some(profile.as_str());
                self.selected_agent = Some(profile.clone());
                for agent in &mut self.agents {
                    let want = agent.profile == profile;
                    if agent.selected != want {
                        agent.selected = want;
                        changed = true;
                    }
                }
                changed | self.dismiss_menus()
            }
            SidebarAction::OpenAgentActions(k, at) => gateway_menu::open_actions(self, &k, at),
            SidebarAction::NewAgent
            | SidebarAction::SelectAgentInNewTab(_)
            | SidebarAction::NewChat
            | SidebarAction::NewGroupChat
            | SidebarAction::OpenSessionInNewTab(_)
            | SidebarAction::OpenSessionInNewWindow(_)
            | SidebarAction::OpenSessionInTerminal(_)
            | SidebarAction::CopySessionId(_)
            | SidebarAction::RenameSession(_)
            | SidebarAction::ArchiveSession(_)
            | SidebarAction::UnarchiveSession(_)
            | SidebarAction::BranchSession(_)
            | SidebarAction::ExportSession(_)
            | SidebarAction::MoveSessionToProject { .. }
            | SidebarAction::Project(_)
            | SidebarAction::RenameGateway { .. } => self.dismiss_menus(),
            SidebarAction::OpenProjectMenu(id) => project_menu::open(self, &id),
            SidebarAction::Fleet(action) => crate::fleet_state::apply(self, action),
            SidebarAction::Layout(action) => crate::sidebar_layout::apply(self, action),
            SidebarAction::OpenGatewayMenu {
                connection_id,
                anchor,
            } => gateway_menu::open(self, connection_id, anchor),
            SidebarAction::SetMoveToProjectSubmenu(open) => sub::set_move_submenu_open(self, open),
            SidebarAction::SetContextSubmenu(s) => sub::set_context_submenu(self, s),
            SidebarAction::SetSessionColor { session_id, color } => {
                if collisions::block_bare_mutation(self, &session_id) {
                    return self.dismiss_menus();
                }
                session_colors::apply_set_session_color(self, &session_id, color)
            }
            SidebarAction::DismissContextMenu => self.dismiss_context_menu(),
            SidebarAction::ToggleUnread(session_id) => {
                if collisions::block_bare_mutation(self, &session_id) {
                    return self.dismiss_menus();
                }
                let dismissed = self.dismiss_menus();
                let next = !self.is_session_unread(&session_id);
                let mut changed = false;
                let mut update = |row: &mut ChatRowModel| {
                    let was_unread = row.unread || matches!(row.dot_state, SessionDotState::Unread);
                    if row.id == session_id && was_unread != next {
                        row.unread = next;
                        if matches!(
                            row.dot_state,
                            SessionDotState::Idle | SessionDotState::Unread
                        ) {
                            row.dot_state = if next {
                                SessionDotState::Unread
                            } else {
                                SessionDotState::Idle
                            };
                        }
                        changed = true;
                    }
                };
                for row in &mut self.pinned {
                    update(row);
                }
                self.visit_unpinned_rows_mut(update);
                changed | dismissed
            }
            SidebarAction::ToggleSearch => {
                self.dismiss_menus();
                if self.is_search_visible() {
                    self.search_open = false;
                    self.search_focused = false;
                    self.set_search(String::new());
                } else {
                    self.search_open = true;
                    self.search_focused = true;
                }
                true
            }
            SidebarAction::SetSearch(query) => self.set_search(query) | self.close_filter_menu(),
            SidebarAction::FocusSearch => {
                let dismissed = self.dismiss_menus();
                let changed = !self.search_open || !self.search_focused;
                (self.search_open, self.search_focused) = (true, true);
                changed | dismissed
            }
            SidebarAction::BlurSearch => std::mem::replace(&mut self.search_focused, false),
            SidebarAction::ToggleSection(section) => {
                if !self.collapsed_sections.insert(section) {
                    self.collapsed_sections.remove(&section);
                }
                self.close_filter_menu();
                true
            }
            SidebarAction::ToggleGateway => {
                self.gateway_collapsed = !self.gateway_collapsed;
                self.dismiss_menus();
                true
            }
            SidebarAction::ToggleProject(project_id) => {
                let mut toggled = false;
                for project in self
                    .projects
                    .iter_mut()
                    .chain(self.agent_projects.values_mut().flat_map(|v| v.iter_mut()))
                {
                    if project.id == project_id {
                        project.expanded = !project.expanded;
                        toggled = true;
                    }
                }
                toggled | self.close_filter_menu()
            }
            SidebarAction::SelectSession(session_id) => {
                self.sync_selected_session(&session_id) | self.dismiss_menus()
            }
            SidebarAction::TogglePin(id) => {
                if collisions::block_bare_mutation(self, &id) {
                    self.dismiss_menus()
                } else {
                    self.dismiss_menus() | self.toggle_pin(&id)
                }
            }
            SidebarAction::UnpinOwnedSession {
                session_id,
                owner,
                generation,
            } => collisions::apply_unpin_owned(self, &session_id, &owner, generation),
            SidebarAction::SetPinned { session_id, pinned } => {
                if collisions::is_id_ambiguous(self, &session_id) {
                    false
                } else {
                    session_drag::apply_set_pinned(self, &session_id, pinned)
                }
            }
            SidebarAction::DeleteSession(id) => {
                if collisions::block_bare_mutation(self, &id) {
                    self.dismiss_menus()
                } else {
                    self.delete_session(&id) | self.dismiss_menus()
                }
            }
            SidebarAction::OpenContextMenu {
                session_id,
                pinned,
                anchor,
            } => collisions::open_checked_context_menu(self, session_id, pinned, anchor),
            SidebarAction::OpenUnpinContextMenu {
                session_id,
                owner,
                generation,
                anchor,
            } => collisions::open_unpin_context_menu(self, session_id, owner, generation, anchor),
            SidebarAction::ToggleBranchCluster(parent_id) => {
                let mut toggled = false;
                let project_clusters = self
                    .projects
                    .iter_mut()
                    .chain(self.agent_projects.values_mut().flatten())
                    .flat_map(|p| &mut p.clusters);
                for cluster in self
                    .clusters
                    .iter_mut()
                    .chain(self.agent_clusters.values_mut().flatten())
                    .chain(project_clusters)
                {
                    if cluster.parent.id == parent_id {
                        cluster.expanded = !cluster.expanded;
                        toggled = true;
                    }
                }
                toggled | self.close_filter_menu()
            }
            SidebarAction::ChatList(action) => self.apply_chat_list(action),
            other if other.is_filter_action() => {
                let open =
                    matches!(other, SidebarAction::ToggleFilterMenu) && !self.filter.menu_open;
                self.filter.apply(other) | (open && self.dismiss_context_menu())
            }
            _ => false,
        }
    }

    /// Visits every row in pinned, project, and cluster lists for metadata hydration.
    pub fn visit_all_rows_mut(&mut self, mut visit: impl FnMut(&mut ChatRowModel)) {
        self.pinned.iter_mut().for_each(&mut visit);
        self.visit_unpinned_rows_mut(visit);
    }

    fn visit_unpinned_rows_mut(&mut self, mut visit: impl FnMut(&mut ChatRowModel)) {
        for project in self
            .projects
            .iter_mut()
            .chain(self.agent_projects.values_mut().flatten())
        {
            if project.clusters.is_empty() {
                project.sessions.iter_mut().for_each(&mut visit);
            } else {
                render_flags::visit_clusters_mut(&mut project.clusters, &mut visit);
            }
        }
        render_flags::visit_clusters_mut(&mut self.clusters, &mut visit);
        for clusters in self.agent_clusters.values_mut() {
            render_flags::visit_clusters_mut(clusters, &mut visit);
        }
        self.chat_list.search.rows.iter_mut().for_each(visit);
    }

    /// Synchronizes the highlighted sidebar row for `session_id` without dismissing open menus.
    pub fn sync_selected_session(&mut self, session_id: &str) -> bool {
        let owner = crate::model::resolve_selection_owner(self, session_id);
        let mut changed = false;
        self.visit_all_rows_mut(|row| {
            let want = row.matches_stored_id(session_id)
                && owner.as_ref().is_some_and(|o| row.matches_owner(o));
            changed |= row.set_selected(want);
        });
        changed
    }

    /// Closes an open agent menu whose target agent is no longer present in the sidebar roster.
    pub fn prune_missing_agent_menu(&mut self, prune_fleet: bool) -> bool {
        gateway_menu::prune_missing_agent(self, prune_fleet)
    }

    /// Closes the filter popover when open, returning `true` on change.
    pub fn close_filter_menu(&mut self) -> bool {
        std::mem::replace(&mut self.filter.menu_open, false)
    }

    pub(crate) fn dismiss_menus(&mut self) -> bool {
        self.dismiss_context_menu() | self.close_filter_menu()
    }

    /// Whether a menu lies over the rows.
    pub(crate) fn has_open_menu(&self) -> bool {
        self.context_menu.is_some() || self.gateway_menu.is_some() || self.project_menu.is_some()
    }

    /// Closes the session/project context menu and any open submenu, returning `true` on change.
    pub fn dismiss_context_menu(&mut self) -> bool {
        let a = self.context_menu.take().is_some() | self.active_submenu.take().is_some();
        let m = self.row_actions.menu_target.take().is_some();
        self.fleet.menu_chat = None;
        a | m | self.project_menu.take().is_some() | self.gateway_menu.take().is_some()
    }
}

#[path = "state_ops.rs"]
mod ops;

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lineage_tests.rs"]
mod lineage_tests;
