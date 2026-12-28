//! Target-scoped stale-while-revalidate reconnect tracking for [`super::ProjectCache`].
use std::collections::HashMap;

use wings_protocol::chat_items::ScreenTone;
use wings_protocol::core::{Client, Phase};

use crate::fixture_loader::{LoadedAgent, LoadedWorkspace};
use crate::live_client::{LiveState, redact_display_url};
use crate::live_project::display;
use wings_shell::model::ShellState;

/// Tracks the last online `(connection_id, normalized_gateway_url)` target and
/// keeps stale screen tones visible across same-target reconnects until refreshed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReconnectState {
    pub(crate) last_target: Option<(String, String)>,
    pub(crate) stale_tones: HashMap<String, ScreenTone>,
    /// The painted chat `(view, stored id)` waiting for its gateway.
    pub(crate) waiting: Option<(u64, String)>,
    /// That wait outlasted a normal chat switch.
    pub(crate) paused: bool,
}

impl ReconnectState {
    /// Normalizes `(connection_id, gateway_url)` for target equality checks.
    pub(crate) fn target_key(connection_id: &str, gateway_url: &str) -> (String, String) {
        let cid = connection_id.trim();
        let cid = if cid.is_empty() { "local" } else { cid };
        let url = gateway_url.trim().trim_end_matches('/');
        (cid.to_owned(), url.to_owned())
    }

    /// Snapshots cached and projected screen tones so `is_bot` does not flash while revalidating.
    pub(crate) fn capture_stale_tones(
        &mut self,
        ds: &display::DisplayStatusCache,
        agents: &[LoadedAgent],
    ) {
        for agent in agents {
            if let Some(tone) = agent
                .overview
                .screen_tone
                .filter(|t| *t != ScreenTone::Unknown && *t != ScreenTone::Unavailable)
            {
                self.stale_tones.insert(agent.card.profile.clone(), tone);
            }
        }
        for (profile, entry) in ds.entries() {
            if let Some(tone) = entry
                .tone
                .filter(|t| *t != ScreenTone::Unknown && *t != ScreenTone::Unavailable)
            {
                self.stale_tones.insert(profile.clone(), tone);
            }
        }
    }

    /// Clears target identity and stale tones on `Phase::Setup` or target change.
    pub(crate) fn clear(&mut self) {
        self.last_target = None;
        self.stale_tones.clear();
    }

    /// Records `target` as the active online target.
    pub(crate) fn set_target(&mut self, target: (String, String)) {
        self.last_target = Some(target);
    }
}

/// Drops any stale tone entry once live protocol state or `display.status` produces a tone.
pub(crate) fn prune_settled_stale_tones(client: &Client, live: &mut LiveState) {
    if !live.project_cache.reconnect.stale_tones.is_empty() {
        let ds = &live.display_status;
        live.project_cache
            .reconnect
            .stale_tones
            .retain(|p, _| display::resolve_screen_tone(client, ds, p).is_none());
    }
}

/// Resolves `profile`'s screen tone, falling back to `stale_tones` during same-target reconnect.
pub(crate) fn resolve_screen_tone_swr(
    client: &Client,
    live: &LiveState,
    profile: &str,
) -> Option<ScreenTone> {
    display::resolve_screen_tone(client, &live.display_status, profile).or_else(|| {
        live.project_cache
            .reconnect
            .stale_tones
            .get(profile)
            .copied()
    })
}

/// Clears transient online UI overlays while preserving stale sidecar caches across drops.
pub(crate) fn clear_online_ui(l: &mut LiveState, s: &mut ShellState, ws: &mut LoadedWorkspace) {
    s.context_usage_panel = None;
    ws.overview.screen_thumbnail = None;
    ws.composer.subagents = Default::default();
    l.subagent_polls.on_disconnect();
    l.presence.reset();
    l.prompt_history.reset();
    l.project_cache
        .reconnect
        .capture_stale_tones(&l.display_status, &ws.agents);
    l.dirty_refresh.fetched_cross_profile_pins = false;
    l.project_cache.clear();
}

/// Clears online UI on disconnect and additionally hard-clears target caches on `Phase::Setup`.
pub(crate) fn clear_disconnect_ui(
    l: &mut LiveState,
    s: &mut ShellState,
    ws: &mut LoadedWorkspace,
    phase: Phase,
) {
    clear_online_ui(l, s, ws);
    if phase == Phase::Setup {
        clear_target_caches(l);
    }
}

/// Hard-clears all per-target profile, project, usage, display, and reconnect caches.
pub(crate) fn clear_target_caches(l: &mut LiveState) {
    l.fetched_profiles.clear();
    l.dirty_refresh.clear_for(false);
    l.cached_project_sessions.clear();
    l.fetched_project_sessions.clear();
    l.cached_profile_usage.clear();
    l.display_status.clear();
    l.project_cache.clear();
    l.project_cache.reconnect.clear();
}

/// Revalidates fetch gates on same-target reconnect, or hard-clears on target change.
pub(crate) fn clear_reconnect_caches(l: &mut LiveState, ws: &LoadedWorkspace, url: Option<&str>) {
    let next = url
        .filter(|u| !u.trim().is_empty())
        .map(|u| ReconnectState::target_key(&ws.connection_id, u));
    if next.is_some() && next == l.project_cache.reconnect.last_target {
        l.project_cache
            .reconnect
            .capture_stale_tones(&l.display_status, &ws.agents);
        l.fetched_profiles.clear();
        l.fetched_project_sessions.clear();
        l.dirty_refresh.clear_for(true);
        l.project_cache.clear();
    } else {
        clear_target_caches(l);
        if let Some(t) = next {
            l.project_cache.reconnect.set_target(t);
        }
    }
}

/// Clears Setup-only sidecar metadata or hard-clears on an explicit target switch.
pub(crate) fn clear_for_client(client: &Client, ws: &LoadedWorkspace, live: &mut LiveState) {
    if client.phase == Phase::Setup {
        live.dirty_refresh.session_meta.clear();
        live.dirty_refresh.fetched_cross_profile_pins = false;
        live.project_cache.reconnect.clear();
    } else if let Some(url) = client.gateway_url().filter(|u| !u.trim().is_empty()) {
        let next = ReconnectState::target_key(&ws.connection_id, &redact_display_url(url));
        if live
            .project_cache
            .reconnect
            .last_target
            .as_ref()
            .is_some_and(|prev| prev != &next)
        {
            clear_target_caches(live);
        }
    }
}

/// Snapshot of online tab identity captured before `project_client_at` updates `ws`.
pub(crate) struct OnlineTabSnap {
    prev_online: bool,
    prev_view: Option<u64>,
    prev_sid: Option<String>,
}

/// Captures `(is_online, view_id, active_session_id)` before projection updates them.
pub(crate) fn capture_tab_snap(ws: &LoadedWorkspace, live: &LiveState) -> OnlineTabSnap {
    OnlineTabSnap {
        prev_online: ws.is_online,
        prev_view: live.last_timeline_rev.map(|(v, _, _)| v),
        prev_sid: ws.active_session_id.clone(),
    }
}

/// Returns the previous status-bar branch only when staying connected on the same tab/session.
pub(crate) fn take_prev_branch(
    snap: &OnlineTabSnap,
    connected: bool,
    client: &Client,
    ws: &LoadedWorkspace,
    shell: &mut ShellState,
) -> Option<String> {
    let cur_view = client.tabs.get(client.selected).map(|t| t.view_id);
    let stay = snap.prev_online
        && connected
        && snap.prev_view.is_some()
        && snap.prev_view == cur_view
        && snap.prev_sid.as_deref() == ws.active_session_id.as_deref();
    stay.then(|| shell.status_bar.branch.take()).flatten()
}
