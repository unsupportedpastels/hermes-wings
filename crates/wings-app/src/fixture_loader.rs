//! Golden-state JSON fixture loader projecting into pure-data view states.

use std::{collections::HashMap, io::Read, path::Path};

use serde_json::Value;
use wings_composer::model::portal_placeholder;
use wings_composer::model::{ComposerState, EffortLevel, EffortOption, ModelOption};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_overview::model::{
    AgentOverviewModel, ItemFilter, NeedsYouItem, OverviewState, RoutineRowModel,
};
use wings_protocol::chat_items::{ChatItemsSummary, DisplayStatus, ScreenTone, portal_tone};
use wings_protocol::link_previews::{GitHubPrPreview, LinearIssuePreview};
use wings_protocol::sidebar_model::{
    GroupBranchesOptions, PortalProject, SessionDotState, SessionOrdering, SidebarFilterOptions,
    SidebarSession, active_portal_projects, build_pinned_entries, filter_sidebar_sessions,
    group_portal_branches, sort_portal_sessions,
};
use wings_shell::model::{CommandItem, ShellState, StatusBarModel, TabItem};
use wings_sidebar::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, HostConnectionState, ProjectRowModel,
    SidebarAction, SidebarState,
};
use wings_transcript::model::{HoverAnchor, LinkHoverState, TranscriptMessage, TranscriptState};
use wings_ui::ThemeMode;

use crate::APP_VERSION;
use crate::fixture_parse::{
    apply_idle_workspace, base_commands, build_session_records, cmd, format_relative_time,
    friendly_model_name, hover_time, parse_background_task_counts, parse_default_cwd,
    parse_display_statuses, parse_linear_previews, parse_live_dots, parse_models_full,
    parse_pr_previews, parse_routines, row_from_session, short_path_tail, starter_prompts,
};
pub use crate::live_project_rows::build_roster_snapshot;
use crate::live_project_rows::{overview_status_label, sync_sidebar_agent_maps};
pub use crate::state_presets::{STATE_PRESET_IDS, apply_state_preset, preset_viewport};
use crate::state_presets::{needs_you_for_session, parse_fixture_needs_you};
use crate::upstream::bridge_ops::themes::open_regular_readonly;
#[path = "fixture_settle.rs"]
mod fixture_settle;
/// Maximum fixture JSON size read by [`LoadedWorkspace::load_from_path`] (64 MiB).
pub(crate) const MAX_FIXTURE_BYTES: u64 = 64 * 1024 * 1024;
/// Tab ID for the single uncloseable idle draft pane (`28e866ada7` `controller.tsx:556,610`).
pub(crate) const IDLE_TAB_ID: &str = "workspace";

/// Pre-computed per-agent sidebar and overview projection.
#[derive(Clone, Debug)]
pub struct LoadedAgent {
    pub card: AgentCardModel,
    pub overview: AgentOverviewModel,
    pub default_model: Option<String>,
    pub projects: Vec<ProjectRowModel>,
    pub pinned: Vec<ChatRowModel>,
    pub clusters: Vec<BranchClusterModel>,
    pub routines: Vec<RoutineRowModel>,
}

/// Cached per-session transcript messages, metadata, and extracted Overview items.
#[derive(Clone, Debug, Default)]
pub struct SessionRecord {
    pub id: String,
    pub profile: String,
    pub title: String,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub model: Option<String>,
    pub started_at: Option<i64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub messages: Vec<TranscriptMessage>,
    pub items: ChatItemsSummary,
}

/// Capability metadata for one model entry from the catalog.
#[derive(Clone, Debug, Default)]
pub struct ModelSpec {
    pub effort_levels: Vec<EffortLevel>,
    pub options: Vec<EffortOption>,
    pub context_window: Option<u64>,
}

/// Complete hydrated workspace snapshot backing [`crate::workspace::WingsWorkspace`].
#[derive(Clone, Debug)]
pub struct LoadedWorkspace {
    pub host_label: String,
    pub connection_id: String,
    pub backend_version: Option<String>,
    pub reference_epoch_s: i64,
    pub agents: Vec<LoadedAgent>,
    pub sessions: HashMap<String, SessionRecord>,
    pub pr_previews: HashMap<String, GitHubPrPreview>,
    pub linear_previews: HashMap<String, LinearIssuePreview>,
    pub default_model_id: String,
    pub available_models: Vec<ModelOption>,
    pub searchable_models: Vec<ModelOption>,
    pub model_specs: HashMap<String, ModelSpec>,
    pub active_profile: String,
    pub active_session_id: Option<String>,
    pub sidebar: SidebarState,
    pub transcript: TranscriptState,
    pub composer: ComposerState,
    pub overview: OverviewState,
    pub is_online: bool,
    /// When `true`, scroll the transcript viewport to bottom on initial layout.
    pub scroll_to_bottom: bool,
    /// Optional initial vertical scroll offset (px from top) for state presets.
    pub scroll_top: Option<f32>,
    needs_you_by_session: HashMap<String, Vec<NeedsYouItem>>,
    pub(crate) session_dots: HashMap<String, SessionDotState>,
    default_cwd: Option<String>,
    background_task_counts: HashMap<String, usize>,
    next_local_chat: u64,
    pub(crate) pending_show_all_profiles_collapse: bool,
}
impl LoadedWorkspace {
    /// Reads and parses a golden-state fixture JSON file from disk.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let err = |e: &str| format!("failed to read fixture {}: {e}", path.display());
        let (file, len) = open_regular_readonly(path).map_err(|e| err(&e.to_string()))?;
        let mut buf = Vec::new();
        let mut lim = file.take(MAX_FIXTURE_BYTES + 1);
        let ok = len <= MAX_FIXTURE_BYTES && {
            lim.read_to_end(&mut buf).map_err(|e| err(&e.to_string()))?;
            buf.len() as u64 <= MAX_FIXTURE_BYTES
        };
        if !ok {
            return Err(err(&format!("exceeds {MAX_FIXTURE_BYTES} bytes")));
        }
        let raw = String::from_utf8(buf).map_err(|e| err(&e.to_string()))?;
        let value: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse fixture {}: {e}", path.display()))?;
        Self::from_value(&value)
    }
    /// Parses a golden-state fixture [`Value`] into a hydrated [`LoadedWorkspace`].
    pub fn from_value(root: &Value) -> Result<Self, String> {
        let ref_epoch_s = root["meta"]["reference_epoch_s"]
            .as_i64()
            .unwrap_or(1_797_552_000);
        let (now_ms, host) = (ref_epoch_s.saturating_mul(1000), &root["meta"]["host"]);
        let h_str = |k: &str| host[k].as_str();
        let hl = h_str("label").or_else(|| h_str("hostname"));
        let host_label = hl.unwrap_or("localhost").to_owned();
        let connection_id = host["connection_id"].as_str().unwrap_or("local").to_owned();
        let bv = h_str("display_version").or_else(|| h_str("version"));
        let backend_version = bv.map(Into::into);
        let miss = || "fixture missing 'sessions' array".to_owned();
        let raw_sessions = root["sessions"].as_array().ok_or_else(miss)?;
        let all_sessions: Vec<SidebarSession> = serde_json::from_value(root["sessions"].clone())
            .map_err(|err| format!("invalid fixture sessions: {err}"))?;
        let projects: Vec<PortalProject> = root
            .get("projects")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|err| format!("invalid fixture projects: {err}"))?
            .unwrap_or_default();

        let (dots, display_statuses) = (parse_live_dots(root), parse_display_statuses(root));
        let routines_by_profile = parse_routines(root);
        let pr_previews = parse_pr_previews(root, ref_epoch_s);
        let linear_previews = parse_linear_previews(root, ref_epoch_s);
        let mut searchable_models = Vec::new();
        let (default_model_id, available_models, model_specs) =
            parse_models_full(root, &mut searchable_models);
        let mut sessions = build_session_records(root, raw_sessions, ref_epoch_s);
        crate::state_presets::prune_non_repo_branches(raw_sessions, &mut sessions);
        let no_agents = || "fixture missing 'agents' array".to_owned();
        let raw_agents = root["agents"].as_array().ok_or_else(no_agents)?;
        let ctx = AgentProjectionCtx {
            connection_id: &connection_id,
            all_sessions: &all_sessions,
            projects: &projects,
            dots: &dots,
            now_ms,
            ref_epoch_s,
        };
        let mut agents = Vec::with_capacity(raw_agents.len());
        let mut default_profile: Option<String> = None;

        for raw_agent in raw_agents {
            let profile = raw_agent["name"].as_str().unwrap_or("default").to_owned();
            if raw_agent["is_default"].as_bool() == Some(true) && default_profile.is_none() {
                default_profile = Some(profile.clone());
            }
            let display_name = raw_agent["display_name"]
                .as_str()
                .or_else(|| raw_agent["bot_title"].as_str())
                .unwrap_or(&profile);
            let default_model = raw_agent["model"].as_str().map(str::to_owned);
            let has_display_meta = raw_agent["ui_meta"]["has_display"].as_bool() == Some(true);
            let routines = routines_by_profile.get(&profile).cloned();
            let routines = routines.unwrap_or_default();
            agents.push(build_loaded_agent(
                &ctx,
                AgentDescriptor {
                    profile: &profile,
                    display_name,
                    default_model,
                    display_status: display_statuses.get(&profile),
                    has_display_meta,
                    routines,
                },
            ));
        }

        let first = agents.first().map(|a| a.card.profile.as_str());
        let active_profile = default_profile.unwrap_or_else(|| first.unwrap_or("default").into());

        let mut ws = Self {
            default_cwd: parse_default_cwd(root, raw_sessions, &active_profile),
            background_task_counts: parse_background_task_counts(root),
            host_label: host_label.clone(),
            connection_id,
            backend_version,
            reference_epoch_s: ref_epoch_s,
            agents,
            sessions,
            pr_previews,
            linear_previews,
            default_model_id,
            available_models,
            searchable_models,
            model_specs,
            active_profile: active_profile.clone(),
            active_session_id: None,
            sidebar: SidebarState {
                host_label: Some(host_label),
                ..SidebarState::default()
            },
            transcript: TranscriptState::default(),
            composer: ComposerState::default(),
            overview: OverviewState::default(),
            is_online: true,
            scroll_to_bottom: false,
            scroll_top: None,
            needs_you_by_session: parse_fixture_needs_you(root),
            session_dots: dots,
            next_local_chat: 1,
            pending_show_all_profiles_collapse: false,
        };
        ws.transcript.pr_previews = ws.pr_previews.clone();
        ws.transcript.linear_previews = ws.linear_previews.clone();
        ws.transcript.starter_prompts = starter_prompts();
        ws.configure_composer_model(&ws.default_model_id.clone());
        ws.select_agent(&active_profile, None);
        ws.select_session(None, None);
        if ws.composer.model_id == ws.default_model_id {
            let cp = &mut ws.composer;
            cp.available_models.clone_from(&ws.available_models);
            cp.searchable_models.clone_from(&ws.searchable_models);
        }
        Ok(ws)
    }
    /// Creates an empty workspace for disconnected or live-gateway startup.
    pub fn empty(host_label: Option<String>) -> Self {
        let host = host_label.unwrap_or_else(|| "No gateway".to_owned());
        let card = AgentCardModel {
            profile: "default".to_owned(),
            display_name: "Hermes".to_owned(),
            selected: true,
            ..AgentCardModel::default()
        };
        let overview = AgentOverviewModel {
            profile: "default".to_owned(),
            display_name: "Hermes".to_owned(),
            status_label: strings::SHELL_GATEWAY_MENU_OFFLINE.to_owned(),
            ..AgentOverviewModel::default()
        };
        let agent = LoadedAgent {
            card: card.clone(),
            overview: overview.clone(),
            default_model: None,
            projects: Vec::new(),
            pinned: Vec::new(),
            clusters: Vec::new(),
            routines: Vec::new(),
        };
        Self {
            host_label: host.clone(),
            connection_id: "local".to_owned(),
            backend_version: None,
            reference_epoch_s: 0,
            agents: vec![agent],
            sessions: HashMap::new(),
            pr_previews: HashMap::new(),
            linear_previews: HashMap::new(),
            default_model_id: String::new(),
            available_models: Vec::new(),
            searchable_models: Vec::new(),
            model_specs: HashMap::new(),
            active_profile: "default".to_owned(),
            active_session_id: None,
            sidebar: SidebarState {
                host_label: Some(host),
                host_status: HostConnectionState::Disconnected,
                agents: vec![card],
                selected_agent: Some("default".to_owned()),
                ..SidebarState::default()
            },
            transcript: TranscriptState {
                agent_name: "Hermes".to_owned(),
                starter_prompts: starter_prompts(),
                ..TranscriptState::default()
            },
            composer: ComposerState::default(),
            overview: OverviewState {
                agent: overview,
                active_connection_id: Some("local".to_owned()),
                ..OverviewState::default()
            },
            default_cwd: None,
            is_online: false,
            scroll_to_bottom: false,
            scroll_top: None,
            needs_you_by_session: HashMap::new(),
            session_dots: HashMap::new(),
            background_task_counts: HashMap::new(),
            next_local_chat: 1,
            pending_show_all_profiles_collapse: false,
        }
    }

    /// Looks up a pre-computed agent record by profile slug.
    pub fn agent(&self, profile: &str) -> Option<&LoadedAgent> {
        self.agents.iter().find(|a| a.card.profile == profile)
    }

    /// Builds an initial [`ShellState`] populated with status metadata and commands.
    pub fn initial_shell_state(&self, _theme_mode: ThemeMode) -> ShellState {
        ShellState {
            rail_collapsed: false,
            sidebar_open: true,
            overview_open: false,
            status_bar_open: true,
            show_tab_bar: true,
            status_bar: self.build_status_bar(None),
            commands: self.default_commands(),
            ..ShellState::default()
        }
    }

    /// Builds the default command palette entries for this workspace.
    pub fn default_commands(&self) -> Vec<CommandItem> {
        let mut items = base_commands();
        for agent in &self.agents {
            items.push(cmd(
                &format!("agent:{}", agent.card.profile),
                &format!("Switch to {}", agent.card.display_name),
                strings::PROFILES_TITLE,
                Icon::Bot,
                &[],
            ));
        }
        items
    }
    /// Switches the active agent profile and refreshes sidebar and overview panels.
    pub fn select_agent(&mut self, profile: &str, shell: Option<&mut ShellState>) -> bool {
        let Some(agent) = self.agent(profile).cloned() else {
            return false;
        };
        self.active_profile = profile.to_owned();
        let sb = &mut self.sidebar;
        sb.selected_agent = Some(profile.to_owned());
        sb.agents = self
            .agents
            .iter()
            .map(|a| {
                let mut card = a.card.clone();
                card.selected = card.profile == profile;
                card
            })
            .collect();
        (sb.projects, sb.pinned, sb.clusters) = (agent.projects, agent.pinned, agent.clusters);
        sync_sidebar_agent_maps(sb, &self.agents, profile);
        sb.chat_list.reset();
        (sb.context_menu, sb.search_open, sb.search_focused) = (None, false, false);
        sb.search_query.clear();

        (self.overview.agent, self.overview.avatar_override) = (agent.overview, None);
        self.overview.active_connection_id = Some(self.connection_id.clone());
        self.overview.needs_you = self.active_needs_you();
        self.sync_overview_status();
        self.overview.routines = agent.routines;
        self.overview.item_filter = ItemFilter::All;

        self.transcript.agent_name = agent.card.display_name.clone();
        self.composer.placeholder = portal_placeholder(&agent.card.display_name);
        if let Some(model_id) = agent.default_model.as_deref() {
            self.configure_composer_model(model_id);
        }

        if let Some(shell) = shell {
            shell.status_bar = self.build_status_bar(self.active_session_id.as_deref());
        }
        true
    }
    /// Activates `session_id` (or clears to the empty welcome stage when `None`).
    pub fn select_session(&mut self, session_id: Option<&str>, shell: Option<&mut ShellState>) {
        self.transcript.active_hover = LinkHoverState::None;
        self.transcript.hover_anchor = HoverAnchor::InPlace;
        self.transcript.error_banner = None;
        self.overview.item_filter = ItemFilter::All;
        (self.composer.show_status_grip, self.composer.scrolled_up) = (false, false);
        self.scroll_top = None;

        let Some(rec) = session_id.and_then(|id| self.sessions.get(id).cloned()) else {
            self.active_session_id = None;
            self.sidebar.apply(SidebarAction::SelectSession("".into()));
            self.transcript.session_title.clear();
            self.transcript.messages.clear();
            (self.overview.items, self.composer.background_task_count) = (Default::default(), 0);
            self.overview.needs_you = self.active_needs_you();
            self.sync_overview_status();
            apply_idle_workspace(&mut self.composer, self.default_cwd.as_deref());
            if let Some(sh) = shell {
                if sh.tabs.is_empty() {
                    // `28e866ada7` `controller.tsx:595`, `session-draft-title.tsx:33`
                    let mut tab =
                        TabItem::new(IDLE_TAB_ID, strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER);
                    tab.closeable = false;
                    sh.open_tab(tab);
                }
                sh.active_context_label = self.composer.workspace_label.clone();
                sh.status_bar = self.build_status_bar(None);
            }
            return;
        };
        let id = rec.id.clone();
        self.active_session_id = Some(id.clone());
        if rec.profile != self.active_profile {
            self.select_agent(&rec.profile, None);
        }
        self.sidebar.apply(SidebarAction::SelectSession(id.clone()));
        hover_time::activate_transcript(self, rec.title.clone(), rec.messages);
        (self.overview.items, self.overview.needs_you) = (rec.items, self.active_needs_you());
        self.composer.workspace_label = rec.cwd.as_deref().map(short_path_tail);
        self.composer.branch_label = rec.git_branch;
        self.composer.background_task_count =
            self.background_task_counts.get(&id).copied().unwrap_or(0);
        self.composer.show_status_grip =
            self.composer.branch_label.is_some() || self.composer.background_task_count > 0;
        self.sync_overview_status();
        if let Some(model_id) = rec.model.as_deref() {
            self.configure_composer_model(model_id);
        }
        if let Some(sh) = shell {
            sh.tabs.retain(|t| t.id != IDLE_TAB_ID);
            // Per-session `session_dots` only (`portal-live-mark.tsx:100-115`).
            let dot = self.session_dots.get(&id).copied();
            let st = dot.filter(|d| d.has_live_turn()).unwrap_or_default();
            let mut tab = TabItem::new(rec.id, rec.title);
            (tab.agent_label, tab.status) = (Some(self.overview.agent.display_name.clone()), st);
            tab.has_session = true;
            sh.open_tab(tab);
            sh.tabs
                .iter_mut()
                .filter(|t| t.id == id)
                .for_each(|t| (t.status, t.has_session) = (st, true));
            sh.active_context_label = self.composer.workspace_label.clone();
            sh.status_bar = self.build_status_bar(Some(&id));
        }
    }
    pub(crate) fn sync_overview_status(&mut self) {
        let sid = self.active_session_id.as_deref();
        let p = self.active_profile.as_str();
        let same = sid.is_none_or(|id| self.sessions.get(id).is_none_or(|r| r.profile == p));
        let hit = sid.and_then(|id| self.session_dots.get(id).copied());
        let dot = same.then_some(hit).flatten().unwrap_or_default();
        let bg = same && self.composer.background_task_count > 0;
        let needs = !self.overview.needs_you.is_empty();
        let lbl = overview_status_label(self.is_online, needs, dot, bg);
        lbl.clone_into(&mut self.overview.agent.status_label);
        self.overview.agent.is_busy = self.is_online && (dot.shows_running_arc() || bg);
    }
    fn active_needs_you(&self) -> Vec<NeedsYouItem> {
        let p = self.active_profile.as_str();
        let ok = |id: &&str| self.sessions.get(*id).is_some_and(|r| r.profile == p);
        let sid = self.active_session_id.as_deref().filter(ok);
        needs_you_for_session(&self.needs_you_by_session, sid)
    }
    /// Creates a fresh empty local chat session under the active agent.
    pub fn create_new_chat(&mut self, shell: Option<&mut ShellState>) -> String {
        let id = format!("local-chat-{}", self.next_local_chat);
        self.next_local_chat += 1;
        let record = SessionRecord {
            id: id.clone(),
            profile: self.active_profile.clone(),
            title: "New chat".to_owned(),
            model: (!self.composer.model_id.is_empty()).then(|| self.composer.model_id.clone()),
            ..SessionRecord::default()
        };
        self.sessions.insert(id.clone(), record);
        let row = ChatRowModel {
            id: id.clone(),
            title: "New chat".to_owned(),
            relative_time: "now".to_owned(),
            selected: true,
            ..ChatRowModel::default()
        };
        let profile = self.active_profile.clone();
        self.insert_local_cluster(&profile, row);
        self.select_session(Some(&id), shell);
        id
    }
    fn insert_local_cluster(&mut self, profile: &str, row: ChatRowModel) {
        let cluster = BranchClusterModel::leaf(row);
        if let Some(a) = self.agents.iter_mut().find(|a| a.card.profile == profile) {
            a.clusters.insert(0, cluster.clone());
        }
        if profile == self.active_profile {
            self.sidebar.clusters.insert(0, cluster);
        }
    }
    /// Creates a new local branch chat cloning `source_session_id` (or active transcript).
    pub fn branch_session(
        &mut self,
        source_session_id: Option<&str>,
        through_message_id: Option<&str>,
        shell: Option<&mut ShellState>,
    ) -> String {
        let source_rec = source_session_id.and_then(|sid| self.sessions.get(sid).cloned());
        let use_transcript = match (through_message_id, source_session_id) {
            (Some(target), _) => self.transcript.messages.iter().any(|m| m.id == target),
            (None, Some(sid)) => {
                self.active_session_id.as_deref() == Some(sid)
                    && source_rec.as_ref().is_none_or(|r| r.messages.is_empty())
                    && !self.transcript.messages.is_empty()
            }
            (None, None) => true,
        };
        let src = source_rec.as_ref();
        let raw_messages = if use_transcript {
            self.transcript.messages.to_vec()
        } else {
            src.map_or_else(Vec::new, |r| r.messages.clone())
        };
        let messages = match through_message_id {
            Some(t) => raw_messages
                .iter()
                .position(|m| m.id == t)
                .map_or(vec![], |i| raw_messages[..=i].to_vec()),
            None => raw_messages,
        };
        let st = src
            .map(|r| r.title.as_str())
            .filter(|t| !t.trim().is_empty());
        let base_title = st.unwrap_or(self.transcript.session_title.as_str());
        let title = if base_title.trim().is_empty() || base_title == "New chat" {
            "New chat".to_owned()
        } else {
            format!("{base_title} (branch)")
        };
        let id = format!("local-chat-{}", self.next_local_chat);
        let cp_model = &self.composer.model_id;
        self.next_local_chat += 1;
        let profile = src.map_or_else(|| self.active_profile.clone(), |r| r.profile.clone());
        let fb = (!cp_model.is_empty()).then(|| cp_model.clone());
        let model = src.and_then(|r| r.model.clone()).or(fb);
        let record = SessionRecord {
            id: id.clone(),
            profile: profile.clone(),
            title: title.clone(),
            cwd: src.and_then(|r| r.cwd.clone()),
            git_branch: src.and_then(|r| r.git_branch.clone()),
            model,
            messages,
            ..SessionRecord::default()
        };
        self.sessions.insert(id.clone(), record);
        let row = ChatRowModel {
            id: id.clone(),
            title,
            relative_time: "now".to_owned(),
            selected: true,
            is_branch_child: true,
            ..ChatRowModel::default()
        };
        self.insert_local_cluster(&profile, row);
        self.select_session(Some(&id), shell);
        id
    }
    /// Configures composer model display, effort levels, and toggle options.
    pub fn configure_composer_model(&mut self, model_id: &str) {
        let cp = &mut self.composer;
        cp.available_models.clone_from(&self.available_models);
        cp.searchable_models.clone_from(&self.searchable_models);
        let it = cp.available_models.iter_mut();
        for opt in it.chain(&mut cp.searchable_models) {
            opt.is_selected = opt.id == model_id;
        }
        self.composer.model_id = model_id.to_owned();
        let found = self.available_models.iter().find(|m| m.id == model_id);
        self.composer.model_display = if model_id.is_empty() {
            String::new()
        } else {
            found.map_or_else(|| friendly_model_name(model_id), |m| m.display_name.clone())
        };
        if let Some(spec) = self.model_specs.get(model_id) {
            self.composer.effort_levels = spec.effort_levels.clone();
            self.composer.options = spec.options.clone();
            let lvls = &spec.effort_levels;
            let med = lvls.iter().copied().find(|l| *l == EffortLevel::Medium);
            let chosen = med.or_else(|| lvls.first().copied());
            self.composer.selected_effort = chosen;
            self.composer.effort_label = chosen.map_or_else(String::new, |l| l.label().to_owned());
        } else {
            (self.composer.effort_levels, self.composer.options) = (Vec::new(), Vec::new());
            (self.composer.selected_effort, self.composer.effort_label) = (None, String::new());
        }
    }
    /// Builds the bottom status bar view model for `session_id`.
    pub fn build_status_bar(&self, session_id: Option<&str>) -> StatusBarModel {
        let record = session_id.and_then(|id| self.sessions.get(id));
        let context_used = record.and_then(|r| match (r.input_tokens, r.output_tokens) {
            (Some(i), Some(o)) => Some(i.saturating_add(o)),
            (Some(i), None) => Some(i),
            _ => None,
        });
        let mid = record
            .and_then(|r| r.model.as_deref())
            .unwrap_or(&self.default_model_id);
        let context_max = self.model_specs.get(mid).and_then(|s| s.context_window);
        let fallback_ver = || Some(APP_VERSION.to_owned());
        StatusBarModel {
            host: Some(self.host_label.clone()),
            context_used,
            context_max,
            branch: record.and_then(|r| r.git_branch.clone()),
            cwd: match session_id {
                None => self.default_cwd.clone(),
                Some(_) => record.and_then(|r| r.cwd.clone()),
            },
            mode_label: Some(strings::SHELL_APPROVAL_MODE_MANUAL.to_owned()),
            client_version: self.backend_version.clone().or_else(fallback_ver),
            backend_version: self.backend_version.clone(),
            ..StatusBarModel::default()
        }
    }
    /// Returns compact key=value counts for `--check-startup --fixture`.
    pub fn summary_tokens(&self) -> String {
        let (h, a) = (self.agent("primary-agent"), self.agent("bot-agent"));
        let hermes_chats = h.map_or(0, |x| x.card.active_chat_count);
        let hermes_projects = h.map_or(0, |x| x.card.project_count);
        let pinned = h.map_or(0, |x| x.pinned.len());
        let atlas_chats = a.map_or(0, |x| x.card.active_chat_count);
        format!(
            "agents={} hermes_chats={hermes_chats} hermes_projects={hermes_projects} atlas_chats={atlas_chats} pinned={pinned}",
            self.agents.len()
        )
    }
}

/// Extra command palette entries for live (non-fixture) mode; keeps fixture parity untouched.
pub fn live_extra_palette_commands(connected: bool) -> Vec<CommandItem> {
    const C: &str = strings::SHELL_GATEWAY_MENU_CONNECTION_LABEL;
    const A: &str = strings::COMMAND_CENTER_APPEARANCE;
    use Icon::{Connections, Pencil, Plug, Power, Sparkle as S};
    let rows = [
        ("cmd:connect", "Connect to server…", C, Plug),
        ("cmd:disconnect", "Disconnect", C, Power),
        ("cmd:connections", "Connection settings", C, Connections),
        ("cmd:rename-server", "Set server display name…", C, Pencil),
        ("cmd:toggle-theme", "Toggle light / dark mode", A, S),
        ("cmd:skin-portal", "Skin: Portal", A, S),
        ("cmd:skin-noir", "Skin: Noir", A, S),
        ("cmd:skin-mono", "Skin: Mono", A, S),
    ];
    rows.into_iter()
        .filter(|(id, ..)| connected || *id != "cmd:disconnect")
        .map(|(id, label, cat, icon)| cmd(id, label, cat, icon, &[]))
        .collect()
}

struct AgentProjectionCtx<'a> {
    connection_id: &'a str,
    all_sessions: &'a [SidebarSession],
    projects: &'a [PortalProject],
    dots: &'a HashMap<String, SessionDotState>,
    now_ms: i64,
    ref_epoch_s: i64,
}

struct AgentDescriptor<'a> {
    profile: &'a str,
    display_name: &'a str,
    default_model: Option<String>,
    display_status: Option<&'a DisplayStatus>,
    has_display_meta: bool,
    routines: Vec<RoutineRowModel>,
}

fn build_loaded_agent(ctx: &AgentProjectionCtx<'_>, desc: AgentDescriptor<'_>) -> LoadedAgent {
    let visible = filter_sidebar_sessions(
        ctx.all_sessions,
        &SidebarFilterOptions {
            profile: Some(desc.profile.to_owned()),
            ..SidebarFilterOptions::default()
        },
    );
    let active_projects = active_portal_projects(ctx.projects, &visible, Some(desc.profile), None);
    let project_rows: Vec<ProjectRowModel> = active_projects
        .iter()
        .map(|summary| {
            let mut rows: Vec<SidebarSession> = visible
                .iter()
                .filter(|s| {
                    !s.pinned && s.project_id.as_deref() == Some(summary.project.id.as_str())
                })
                .cloned()
                .collect();
            sort_portal_sessions(&mut rows, SessionOrdering::Updated, ctx.dots);
            let models = rows
                .iter()
                .map(|s| row_from_session(s, ctx.dots, ctx.ref_epoch_s))
                .collect();
            ProjectRowModel::from_summary(summary, false, models)
        })
        .collect();

    let guards = HashMap::new();
    let pinned_entries = build_pinned_entries(&visible, ctx.dots, &guards, ctx.now_ms);
    let pinned: Vec<ChatRowModel> = pinned_entries
        .iter()
        .map(|entry| {
            let rel = format_relative_time(entry.session.recency(), ctx.ref_epoch_s);
            let mut row = ChatRowModel::from_pinned(entry, rel, false);
            let raw = entry.session.profile.as_deref().unwrap_or("").trim();
            // simplified-session-list.tsx:534-535 & store/profile.ts:74-76
            if !entry.dot_state.has_live_turn() && !raw.is_empty() {
                let d = raw.eq_ignore_ascii_case("default");
                row.agent_label = Some(if d { "Hermes" } else { raw }.into());
            }
            row
        })
        .collect();

    let mut ungrouped: Vec<SidebarSession> = visible
        .iter()
        .filter(|s| !s.pinned && s.project_id.is_none())
        .cloned()
        .collect();
    sort_portal_sessions(&mut ungrouped, SessionOrdering::Updated, ctx.dots);
    let grouped = group_portal_branches(&ungrouped, None, &GroupBranchesOptions::default());
    let clusters: Vec<BranchClusterModel> = grouped
        .iter()
        .map(|cluster| {
            BranchClusterModel::from_protocol(cluster, ctx.dots, None, false, |s| {
                format_relative_time(s.recency(), ctx.ref_epoch_s)
            })
        })
        .collect();

    let dot_state = visible
        .iter()
        .filter_map(|s| ctx.dots.get(&s.id).copied())
        .filter(|d| d.has_live_turn())
        .min_by_key(|d| d.live_state_rank().unwrap_or(u8::MAX))
        .unwrap_or(SessionDotState::Idle);

    let st = desc.display_status;
    let screen_tone = st.map(|s| portal_tone(Some(s), None, None, false));
    let is_bot = desc.has_display_meta
        || desc.display_status.is_some_and(|st| st.supported)
        || matches!(screen_tone, Some(ScreenTone::Off | ScreenTone::Live));
    let status_label = overview_status_label(true, false, dot_state, false);

    let card = AgentCardModel {
        profile: desc.profile.to_owned(),
        display_name: desc.display_name.to_owned(),
        project_count: project_rows.len(),
        active_chat_count: visible.len(),
        selected: false,
        dot_state,
        is_bot,
    };
    let overview = AgentOverviewModel {
        profile: desc.profile.to_owned(),
        display_name: desc.display_name.to_owned(),
        status_label: status_label.to_owned(),
        is_busy: dot_state.shows_running_arc(),
        bot_mode_loaded: is_bot,
        screen_tone,
        screen_status_label: screen_tone.map_or_else(String::new, |t| t.caption().to_owned()),
        screen_running: screen_tone.is_some_and(ScreenTone::is_running),
        owner_connection_id: Some(ctx.connection_id.to_owned()),
    };
    LoadedAgent {
        card,
        overview,
        default_model: desc.default_model,
        projects: project_rows,
        pinned,
        clusters,
        routines: desc.routines,
    }
}
#[cfg(test)]
#[path = "fixture_loader_tests.rs"]
mod tests;
