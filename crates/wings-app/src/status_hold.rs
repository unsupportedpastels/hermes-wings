//! Scoped transient hold for live status-bar readouts.
//!
//! Keeps the last confirmed readout of the **same** `(machine, agent, chat)`
//! across brief gaps (failed hardware poll, same-machine reconnect, in-flight
//! resume, or the moment between turn start and the first `session.usage`),
//! while clearing immediately on `Phase::Setup`, machine/agent/chat switches,
//! explicit model changes, chat resets, or `Unsupported` hardware responses.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use wings_protocol::core::{Client, Phase};
use wings_shell::model::{CacheMiss, ShellState, StatusBarModel};

use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::live_project::cache::reconnect::ReconnectState;
use crate::workspace::WingsWorkspace;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MachineKey {
    pub(crate) connection_id: String,
    pub(crate) url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentKey {
    pub(crate) machine: MachineKey,
    pub(crate) profile: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChatKey {
    pub(crate) agent: AgentKey,
    pub(crate) session_id: String,
    pub(crate) view_id: u64,
}

impl ChatKey {
    fn same_chat(&self, next: &Self) -> bool {
        self.agent == next.agent
            && self.view_id == next.view_id
            && (self.session_id == next.session_id || self.session_id.is_empty())
    }
}

#[derive(Default)]
struct MachineHold {
    backend_version: Option<String>,
    backend_update_available: bool,
    backend_update_hint: Option<String>,
}

#[derive(Default)]
struct AgentHold {
    mode_label: Option<String>,
    approvals_off: bool,
    plan_usage: Option<String>,
}

#[derive(Clone, Default)]
struct ContextHold {
    used: Option<u64>,
    max: Option<u64>,
    pct: Option<f32>,
    estimated: bool,
    bar: Option<String>,
    compressions: Option<u64>,
}

#[derive(Default)]
struct ChatHold {
    model_key: Option<(String, String)>,
    prev_total: Option<u64>,
    cwd: Option<String>,
    project_name: Option<String>,
    cwd_is_home: bool,
    has_cwd: bool,
    context: Option<ContextHold>,
    cache_hit_pct: Option<f32>,
    prompt_cache: Option<(bool, Option<String>, Option<Arc<CacheMiss>>)>,
    tokens_per_sec: Option<f32>,
    running_timer: Option<String>,
    session_timer: Option<String>,
    session_started: Option<Instant>,
    session_interrupted: bool,
}

impl ChatHold {
    fn clear_usage(&mut self) {
        self.context = None;
        self.cache_hit_pct = None;
        self.prompt_cache = None;
        self.tokens_per_sec = None;
        self.prev_total = None;
    }
}

/// Snapshot of protocol and UI state used to decide whether a missing field is transient.
pub(crate) struct HoldInput {
    pub(crate) phase: Phase,
    pub(crate) machine: MachineKey,
    pub(crate) profile: String,
    pub(crate) has_tab: bool,
    pub(crate) view_id: u64,
    pub(crate) view_binding: u64,
    pub(crate) session_id: String,
    pub(crate) runtime_id: String,
    pub(crate) live_views: Option<Vec<u64>>,
    pub(crate) owner_online: bool,
    pub(crate) opening: bool,
    pub(crate) retry: bool,
    pub(crate) busy: bool,
    pub(crate) continuing: bool,
    pub(crate) metrics_loading: bool,
    pub(crate) metrics_total: Option<u64>,
    pub(crate) model_key: (String, String),
    pub(crate) row_cwd: Option<Option<String>>,
    pub(crate) status_bar_open: bool,
    pub(crate) now: Instant,
}

/// Per-window memory holding transient status-bar values strictly within their scope.
#[derive(Default)]
pub(crate) struct StatusHold {
    machine_key: Option<MachineKey>,
    agent_key: Option<AgentKey>,
    chat_key: Option<ChatKey>,
    machine: MachineHold,
    agent: AgentHold,
    chat: ChatHold,
    /// Per-window first-seen instant for each `(view_id, binding, runtime_id)`.
    session_starts: HashMap<(u64, u64, String), Instant>,
    scope: u64,
}

impl StatusHold {
    fn clear_all(&mut self) {
        let had = self.machine_key.is_some()
            || self.agent_key.is_some()
            || self.chat_key.is_some()
            || self.chat.running_timer.is_some();
        self.machine_key = None;
        self.agent_key = None;
        self.chat_key = None;
        self.machine = MachineHold::default();
        self.agent = AgentHold::default();
        self.chat = ChatHold::default();
        self.session_starts.clear();
        if had {
            self.scope = self.scope.wrapping_add(1);
        }
    }

    /// Reconciles freshly projected `bar` against held same-scope values, updating `bar` in place
    /// and returning the updated scope epoch for width high-water tracking.
    pub(crate) fn reconcile(&mut self, input: &HoldInput, bar: &mut StatusBarModel) -> u64 {
        if input.phase == Phase::Setup {
            self.clear_all();
            return self.scope;
        }

        if self.machine_key.as_ref() != Some(&input.machine) {
            self.machine_key = Some(input.machine.clone());
            self.agent_key = None;
            self.chat_key = None;
            self.machine = MachineHold::default();
            self.agent = AgentHold::default();
            self.chat = ChatHold::default();
            self.scope = self.scope.wrapping_add(1);
        }
        let transient_machine = input.phase != Phase::Online;
        if bar.backend_version.is_some() {
            self.machine.backend_version = bar.backend_version.clone();
        } else if transient_machine || input.opening {
            bar.backend_version = self.machine.backend_version.clone();
        }
        if !transient_machine && input.owner_online {
            self.machine.backend_update_available = bar.backend_update_available;
            self.machine.backend_update_hint = bar.backend_update_hint.clone();
        } else if self.machine.backend_version.is_some() {
            bar.backend_update_available = self.machine.backend_update_available;
            bar.backend_update_hint = self.machine.backend_update_hint.clone();
        }
        // `system_resources` holding (across transient poll errors and reconnects, keyed by
        // gateway Owner + identity digest) is owned by `system_resources_poll` (ba63308d).

        let agent_key = AgentKey {
            machine: input.machine.clone(),
            profile: input.profile.clone(),
        };
        if self.agent_key.as_ref() != Some(&agent_key) {
            self.agent_key = Some(agent_key.clone());
            self.chat_key = None;
            self.agent = AgentHold::default();
            self.chat = ChatHold::default();
            self.scope = self.scope.wrapping_add(1);
        }
        let transient_agent = transient_machine || !input.owner_online;
        if !bar.approvals_per_agent {
            if input.owner_online && bar.mode_label.is_some() && !bar.approvals_unread {
                self.agent.mode_label = bar.mode_label.clone();
                self.agent.approvals_off = bar.approvals_off;
            } else if (transient_agent || bar.approvals_unread)
                && let Some(ref held) = self.agent.mode_label
            {
                bar.mode_label = Some(held.clone());
                bar.approvals_off = self.agent.approvals_off;
                bar.approvals_unread = true;
            }
        }
        if bar.plan_usage.is_some() {
            self.agent.plan_usage = bar.plan_usage.clone();
        } else if transient_agent || input.opening || input.busy {
            bar.plan_usage = self.agent.plan_usage.clone();
        } else {
            self.agent.plan_usage = None;
        }

        if !input.has_tab {
            self.session_starts.clear();
            if self.chat_key.take().is_some() {
                self.chat = ChatHold::default();
                self.scope = self.scope.wrapping_add(1);
            }
            return self.scope;
        }

        let chat_key = ChatKey {
            agent: agent_key,
            session_id: input.session_id.clone(),
            view_id: input.view_id,
        };
        let same = self
            .chat_key
            .as_ref()
            .is_some_and(|prev| prev.same_chat(&chat_key));
        if !same {
            self.chat_key = Some(chat_key);
            self.chat = ChatHold::default();
            self.scope = self.scope.wrapping_add(1);
            if bar.cwd.is_none()
                && bar.project_name.is_none()
                && input.opening
                && let Some(ref row) = input.row_cwd
            {
                match row {
                    Some(path) => {
                        bar.cwd = Some(path.clone());
                        bar.cwd_is_home = false;
                    }
                    None => {
                        bar.cwd_is_home = true;
                    }
                }
            }
        } else if self
            .chat_key
            .as_ref()
            .is_some_and(|prev| prev.session_id.is_empty() && !chat_key.session_id.is_empty())
        {
            self.chat_key = Some(chat_key);
        }

        if !input.model_key.1.is_empty() {
            if self
                .chat
                .model_key
                .as_ref()
                .is_some_and(|prev| prev != &input.model_key)
            {
                self.chat.clear_usage();
            }
            self.chat.model_key = Some(input.model_key.clone());
        }

        let transient_chat = transient_agent || input.opening || input.retry;
        let reset = !transient_chat
            && !input.busy
            && self.chat.prev_total.is_some()
            && input.metrics_total.is_none()
            && bar.context_used.is_none()
            && bar.cache_hit_pct.is_none()
            && bar.tokens_per_sec.is_none()
            && bar.prompt_cache_label.is_none()
            && bar.cache_miss.is_none();
        if reset {
            self.chat.clear_usage();
        }
        if input.metrics_total.is_some()
            || (!transient_chat && !input.busy && !input.metrics_loading)
        {
            self.chat.prev_total = input.metrics_total;
        }

        if bar.cwd.is_some() || bar.project_name.is_some() {
            self.chat.cwd = bar.cwd.clone();
            self.chat.project_name = bar.project_name.clone();
            self.chat.cwd_is_home = false;
            self.chat.has_cwd = true;
        } else if bar.cwd_is_home && !transient_chat {
            self.chat.cwd = None;
            self.chat.project_name = None;
            self.chat.cwd_is_home = true;
            self.chat.has_cwd = true;
        } else if transient_chat && self.chat.has_cwd {
            bar.cwd = self.chat.cwd.clone();
            bar.project_name = self.chat.project_name.clone();
            bar.cwd_is_home = self.chat.cwd_is_home;
        }

        let has_context = bar.context_used.is_some() || bar.context_bar.is_some();
        if has_context {
            self.chat.context = Some(ContextHold {
                used: bar.context_used,
                max: bar.context_max,
                pct: bar.context_pct,
                estimated: bar.context_estimated,
                bar: bar.context_bar.clone(),
                compressions: bar.compressions,
            });
        } else if (transient_chat || input.busy || input.metrics_loading)
            && let Some(ref ctx) = self.chat.context
        {
            bar.context_used = ctx.used;
            bar.context_max = ctx.max;
            bar.context_pct = ctx.pct;
            bar.context_estimated = ctx.estimated;
            bar.context_bar = ctx.bar.clone();
            bar.compressions = ctx.compressions.or(bar.compressions);
        }

        if bar.cache_hit_pct.is_some() {
            self.chat.cache_hit_pct = bar.cache_hit_pct;
        } else if transient_chat || input.busy {
            bar.cache_hit_pct = self.chat.cache_hit_pct;
        }

        if bar.prompt_cache_label.is_some() || bar.cache_miss.is_some() {
            let (label, miss) = (bar.prompt_cache_label.clone(), bar.cache_miss.clone());
            self.chat.prompt_cache = Some((bar.cache_live, label, miss));
        } else if (transient_chat || input.busy || input.metrics_loading)
            && let Some((live, ref label, ref miss)) = self.chat.prompt_cache
        {
            bar.cache_live = live;
            bar.prompt_cache_label = label.clone();
            bar.cache_miss = miss.clone();
        }

        if bar.tokens_per_sec.is_some() {
            self.chat.tokens_per_sec = bar.tokens_per_sec;
        } else if transient_chat || input.busy {
            bar.tokens_per_sec = self.chat.tokens_per_sec;
        }

        if bar.running_timer.is_some() {
            self.chat.running_timer = bar.running_timer.clone();
        } else if transient_chat || input.busy || input.continuing {
            bar.running_timer = self.chat.running_timer.clone();
        } else if self.chat.running_timer.take().is_some() {
            self.scope = self.scope.wrapping_add(1);
        }

        if let Some(ref views) = input.live_views
            && !self.session_starts.is_empty()
        {
            self.session_starts
                .retain(|(v, _, _), _| *v == input.view_id || views.contains(v));
        }
        if bar.session_timer.is_some() && !input.runtime_id.is_empty() {
            let key = (input.view_id, input.view_binding, input.runtime_id.clone());
            let is_new = !self.session_starts.contains_key(&key);
            let started = *self.session_starts.entry(key).or_insert(input.now);
            if is_new {
                self.chat.session_started = Some(started);
                self.chat.session_interrupted = false;
            }
            bar.session_timer = Some(format_elapsed(
                input.now.saturating_duration_since(started).as_secs(),
            ));
        }

        if let Some(ref raw) = bar.session_timer {
            if self.chat.session_interrupted
                && let Some(started) = self.chat.session_started
            {
                let held_secs = input.now.saturating_duration_since(started).as_secs();
                if parse_elapsed(raw).is_some_and(|live| live < held_secs) {
                    bar.session_timer = Some(format_elapsed(held_secs));
                }
            } else if self.chat.session_started.is_none() {
                let secs = parse_elapsed(raw).unwrap_or(0);
                self.chat.session_started = input
                    .now
                    .checked_sub(Duration::from_secs(secs))
                    .or(Some(input.now));
            }
            self.chat.session_timer = bar.session_timer.clone();
        } else if transient_chat {
            if self.chat.session_timer.is_some() {
                self.chat.session_interrupted = true;
            }
            bar.session_timer = self.chat.session_timer.clone();
        } else if !input.status_bar_open {
            self.chat.session_timer = None;
            self.chat.session_started = None;
            self.chat.session_interrupted = false;
        }

        self.scope
    }
}

fn parse_elapsed(raw: &str) -> Option<u64> {
    let mut parts = raw.trim().split(':');
    let a: u64 = parts.next()?.parse().ok()?;
    let b: u64 = parts.next()?.parse().ok()?;
    match (parts.next(), parts.next()) {
        (None, _) => Some(a * 60 + b),
        (Some(c), None) => Some(a * 3600 + b * 60 + c.parse::<u64>().ok()?),
        _ => None,
    }
}

fn format_elapsed(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn cached_row_cwd(live: &LiveState, profile: &str, session_id: &str) -> Option<Option<String>> {
    if session_id.is_empty() {
        return None;
    }
    for ((prof, _), rows) in &live.cached_project_sessions {
        if prof == profile
            && let Some(row) = rows.iter().find(|r| r.id == session_id)
        {
            return Some(
                row.cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
    }
    None
}

/// Builds a [`HoldInput`] from split workspace fields so callers can mutate `live` right after.
pub(crate) fn input_for(
    workspace: &LoadedWorkspace,
    gateway_url: Option<&str>,
    live: &LiveState,
    shell: &ShellState,
    client: &Client,
) -> HoldInput {
    let (connection_id, url) =
        ReconnectState::target_key(&workspace.connection_id, gateway_url.unwrap_or(""));
    let tab = client.tabs.get(client.selected);
    let (
        has_tab,
        view_id,
        session_id,
        profile,
        owner_online,
        opening,
        retry,
        busy,
        continuing,
        model_key,
    ) = match tab {
        Some(t) => {
            let sid = if t.chat.stored.trim().is_empty() {
                t.chat.id.trim().to_owned()
            } else {
                t.chat.stored.trim().to_owned()
            };
            let prof = if t.profile.trim().is_empty() {
                client.profile().to_owned()
            } else {
                t.profile.clone()
            };
            (
                true,
                t.view_id,
                sid,
                prof,
                client.phase_for(t) == Phase::Online,
                client.opening_tab(t.view_id),
                t.retry,
                t.chat.busy,
                t.chat.continuing_for().is_some() || t.chat.queued > 0,
                (t.chat.model.provider.clone(), t.chat.model.model.clone()),
            )
        }
        None => (
            false,
            0,
            String::new(),
            client.profile().to_owned(),
            client.phase == Phase::Online,
            false,
            false,
            false,
            false,
            (String::new(), String::new()),
        ),
    };
    let metrics = tab
        .map(|t| client.status_metrics_for(t.view_id))
        .unwrap_or_default();
    let row_cwd = if opening {
        cached_row_cwd(live, &profile, &session_id)
    } else {
        None
    };
    let (view_binding, runtime_id) = tab.map_or_else(
        || (0, String::new()),
        |t| (t.binding, t.chat.id.trim().to_owned()),
    );
    let live_views = Some(
        client
            .tabs
            .iter()
            .map(|t| t.view_id)
            .filter(|v| !live.tabs_elsewhere.contains(v))
            .collect(),
    );
    HoldInput {
        phase: client.phase,
        machine: MachineKey { connection_id, url },
        profile,
        has_tab,
        view_id,
        view_binding,
        session_id,
        runtime_id,
        live_views,
        owner_online,
        opening,
        retry,
        busy,
        continuing,
        metrics_loading: metrics.loading,
        metrics_total: metrics.total,
        model_key,
        row_cwd,
        status_bar_open: shell.status_bar_shown(),
        now: Instant::now(),
    }
}

/// Builds a [`HoldInput`] from the live workspace and protocol client.
pub(crate) fn input_from(ws: &WingsWorkspace, client: &Client) -> HoldInput {
    input_for(
        &ws.workspace,
        ws.gateway_url.as_deref(),
        &ws.live,
        &ws.shell,
        client,
    )
}

#[cfg(test)]
#[path = "status_hold_tests.rs"]
mod tests;
