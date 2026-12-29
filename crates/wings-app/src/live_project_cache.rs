//! Owner-scoped memoization cache, `O(N + P)` project bucketing, and hot-path
//! projection helpers stored inside [`LiveState`] (never a global `static`).
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::discriminant;

use serde_json::Value;
use wings_composer::model::ComposerState;
use wings_overview::model::RoutineRowModel;
use wings_platform::app_log;
use wings_protocol::core::effort::{ModelToggles, Options as EffortOptions};
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::subagents::{LiveWorkEntry, SubagentProgress};
use wings_protocol::core::{Client, Model, Phase, Session, SessionExtras, Tab};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::fleet_roster::{FleetAgentEntry, FleetRoster, FleetRosterSource};
use wings_protocol::sidebar_model::{
    ActiveProjectSummary, PortalProject, SessionDotState, SessionOrdering, SidebarSession,
    sort_portal_sessions,
};
use wings_sidebar::model::{BranchClusterModel, ProjectRowModel};
use wings_transcript::model::TranscriptState;

use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::{LiveState, ProfileAppearance, format_history_log};
use crate::prefs;
use crate::workspace_mutations::norm_profile;
#[path = "live_project_reconnect.rs"]
pub(crate) mod reconnect;

macro_rules! feed {
    ($h:expr; $($e:expr),+ $(,)?) => {{ $( $h.feed(&$e); )+ }};
}

/// 128-bit digest produced by the internal dual hasher for memoization keys and guards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Digest(pub(crate) u64, pub(crate) u64);

/// Key identifying the last desktop-JSON roster snapshot emitted to the bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RosterEmitKey {
    /// Serialized from [`FleetRoster::to_desktop_json`].
    Fleet {
        rev: u64,
        content: Digest,
        primary: Digest,
    },
    /// Serialized from `build_roster_snapshot_for`.
    Fallback(Digest),
}

/// Borrowed inputs hashed into a sidebar/agent projection key.
pub(crate) struct SidebarKeyInput<'a> {
    pub(crate) client: &'a Client,
    pub(crate) live: &'a LiveState,
    pub(crate) ws: &'a LoadedWorkspace,
    pub(crate) roster: &'a [RosterAgent],
    pub(crate) active_profile: &'a str,
    pub(crate) active_sid: Option<&'a str>,
    pub(crate) dots: &'a HashMap<String, SessionDotState>,
    pub(crate) now_epoch_s: i64,
}

/// Deterministic hit/miss counters for unit tests (owner-scoped, never global).
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheStats {
    pub(crate) sidebar_hits: usize,
    pub(crate) sidebar_misses: usize,
    pub(crate) models_hits: usize,
    pub(crate) models_misses: usize,
    pub(crate) roster_json_builds: usize,
    pub(crate) sync_runs: usize,
    pub(crate) sync_skips: usize,
    pub(crate) history_polls: usize,
}

/// Per-window projection memoization state owned by [`LiveState`].
#[derive(Default)]
pub(crate) struct ProjectCache {
    sidebar: Option<(Digest, Digest)>,
    models: Option<(Digest, Digest)>,
    effort: Option<(Digest, Digest)>,
    fleet_roster_rev: u64,
    last_roster_key: Option<RosterEmitKey>,
    skip_metadata_scan: bool,
    pub(crate) finished: super::reuse::Finished,
    pub(crate) saved_projections: super::reuse::saved_projection::SavedProjections,
    pub(crate) picker: super::live_project_glue::picker_usage_glue::PickerProjectionState,
    pub(crate) reconnect: reconnect::ReconnectState,
    #[cfg(test)]
    pub(crate) stats: CacheStats,
}

impl ProjectCache {
    /// Clears all memoized keys and guards while keeping monotonic `fleet_roster_rev`.
    pub(crate) fn clear(&mut self) {
        (self.sidebar, self.models, self.effort) = (None, None, None);
        (self.last_roster_key, self.skip_metadata_scan) = (None, false);
        self.finished = super::reuse::Finished::default();
        self.saved_projections.clear();
    }
    /// Returns `true` when the cached sidebar projection matches `(key, guard)`.
    pub(crate) fn check_sidebar(&mut self, key: Digest, guard: Digest) -> bool {
        let hit = self.sidebar == Some((key, guard));
        #[cfg(test)]
        if hit {
            self.stats.sidebar_hits += 1;
        } else {
            self.stats.sidebar_misses += 1;
        }
        hit
    }
    /// Stores the latest sidebar projection `(key, guard)` after a rebuild.
    pub(crate) fn store_sidebar(&mut self, key: Digest, guard: Digest) {
        self.sidebar = Some((key, guard));
    }
    /// Updates the stored sidebar guard after archived-view projection mutates visible rows.
    pub(crate) fn refresh_sidebar_guard(&mut self, guard: Digest) {
        if let Some((_, g)) = &mut self.sidebar {
            *g = guard;
        }
    }
    /// Returns `true` when the cached model catalog projection matches `(key, guard)`.
    pub(crate) fn check_models(&mut self, key: Digest, guard: Digest) -> bool {
        let hit = self.models == Some((key, guard));
        #[cfg(test)]
        if hit {
            self.stats.models_hits += 1;
        } else {
            self.stats.models_misses += 1;
        }
        hit
    }
    pub(crate) fn store_models(&mut self, key: Digest, guard: Digest) {
        self.models = Some((key, guard));
    }
    pub(crate) fn invalidate_models(&mut self) {
        self.models = None;
    }
    pub(crate) fn check_effort(&self, key: Digest, guard: Digest) -> bool {
        self.effort == Some((key, guard))
    }
    pub(crate) fn store_effort(&mut self, key: Digest, guard: Digest) {
        self.effort = Some((key, guard));
    }
    /// Temporarily permits `sync_sidebar_metadata` to skip the row scan when `!show_archived`.
    pub(crate) fn set_skip_metadata_scan(&mut self, skip: bool) {
        self.skip_metadata_scan = skip;
    }
    /// Returns `true` while an unchanged sidebar projection is invoking metadata sync.
    pub(crate) const fn skip_metadata_scan(&self) -> bool {
        self.skip_metadata_scan
    }
    /// Returns the monotonic revision counter for applied `FleetRoster` updates.
    pub(crate) const fn fleet_roster_rev(&self) -> u64 {
        self.fleet_roster_rev
    }
    /// Increments and returns the monotonic `FleetRoster` revision counter.
    pub(crate) fn bump_fleet_roster_rev(&mut self) -> u64 {
        self.fleet_roster_rev = self.fleet_roster_rev.wrapping_add(1);
        self.fleet_roster_rev
    }
    /// Returns `true` when `key` matches the last emitted roster snapshot key.
    pub(crate) fn matches_roster_key(&self, key: RosterEmitKey) -> bool {
        self.last_roster_key == Some(key)
    }
    /// Records `key` as the most recently emitted roster snapshot key.
    pub(crate) fn set_roster_key(&mut self, key: RosterEmitKey) {
        self.last_roster_key = Some(key);
    }
    /// Records a `to_desktop_json()` / `build_roster_snapshot_for()` invocation in tests.
    #[inline]
    pub(crate) fn record_roster_json_build(&mut self) {
        #[cfg(test)]
        {
            self.stats.roster_json_builds += 1;
        }
    }
    /// Records a `Client::poll_history` invocation in tests when `polled` is `true`.
    #[inline]
    pub(crate) fn record_history_poll_if(&mut self, polled: bool) {
        #[cfg(test)]
        if polled {
            self.stats.history_polls += 1;
        }
        #[cfg(not(test))]
        let _ = polled;
    }
}

/// Decides whether `receive_live_events` must invoke `sync_from_client`.
pub(crate) fn should_sync_receive(
    live: &mut LiveState,
    active_profile: &str,
    client: &Client,
    had_events: bool,
    hk_dirty: bool,
) -> bool {
    let drifted = live.last_phase != Some(client.phase)
        || norm_profile(active_profile) != norm_profile(client.profile());
    let run = had_events || hk_dirty || drifted;
    #[cfg(test)]
    if run {
        live.project_cache.stats.sync_runs += 1;
    } else {
        live.project_cache.stats.sync_skips += 1;
    }
    run
}

/// Returns `true` when the status bar open flag or selected status view changed.
pub(crate) fn status_view_dirty(l: &LiveState, open: bool, view: Option<(u64, u64)>) -> bool {
    (l.last_status_bar_open, l.last_status_view) != (Some(open), view)
}

/// Returns a digest of per-tab `history.is_loading()` flags to catch empty-page finishes.
pub(crate) fn history_loading_digest(client: &Client) -> Digest {
    let mut h = Dual::new();
    h.feed(&client.tabs.len());
    for t in &client.tabs {
        feed!(h; t.view_id, t.history.is_loading());
    }
    h.finish()
}

pub(crate) use reconnect::{clear_disconnect_ui, clear_online_ui, clear_reconnect_caches};

/// Deduplicates per-tab history errors, appends new ones to the app log, and returns messages.
pub(crate) fn log_new_history_errors(
    seen: &mut HashMap<u64, &'static str>,
    errors: Vec<(u64, &'static str)>,
) -> Vec<&'static str> {
    seen.retain(|vid, _| errors.iter().any(|(v, _)| v == vid));
    let dir = (!os_keychain_denied()).then(app_log::config_dir).flatten();
    let mut fresh = Vec::new();
    for (view_id, err) in errors {
        if seen.insert(view_id, err) != Some(err) {
            if let Some(d) = dir.as_deref() {
                let _ = app_log::append_line_in(d, &format_history_log(err));
            }
            fresh.push(err);
        }
    }
    fresh
}

/// Returns `true` when switching sessions/views requires clearing transient transcript maps.
pub(crate) fn should_clear_transcript_maps(
    prev: Option<&str>,
    next: Option<&str>,
    had_prev_view: bool,
    same_view: bool,
) -> bool {
    match (prev, next) {
        (Some(a), Some(b)) => a != b,
        (Some(_), None) => true,
        (None, _) => had_prev_view && !same_view,
    }
}

/// Clears unbounded per-session expansion and clarify-draft maps on `transcript`.
pub(crate) fn clear_transcript_session_maps(transcript: &mut TranscriptState) {
    transcript.expanded_code_blocks.clear();
    transcript.expanded_notices.clear();
    transcript.expanded_errors.clear();
    transcript.error_ui = Default::default();
    transcript.reasoning_overrides.clear();
    transcript.clarify_selections.clear();
    transcript.clarify_drafts.clear();
}

/// Computes the active-session fingerprint used by `sidebar_filter` when `show_archived` is set.
pub(crate) fn archived_active_fingerprint(client: &Client, live: &LiveState, prof: &str) -> u64 {
    let mut h = DefaultHasher::new();
    (client.phase == Phase::Online, client.sidebar_epoch).hash(&mut h);
    client.sessions.len().hash(&mut h);
    for s in &client.sessions {
        let ex = client.session_extras.get(&s.id);
        (
            &s.id,
            &s.title,
            ex.is_some_and(|e| e.archived),
            ex.is_some_and(|e| e.unread),
        )
            .hash(&mut h);
    }
    if let Some(pins) = live.cached_pinned.get(prof) {
        let mut sorted: Vec<&str> = pins.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        sorted.hash(&mut h);
    }
    let want = norm_profile(prof);
    let proj_n: usize = live
        .cached_project_sessions
        .iter()
        .filter(|((p, _), _)| norm_profile(p) == want)
        .map(|(_, v)| v.len())
        .sum();
    (live.fetched_project_sessions.len(), proj_n).hash(&mut h);
    h.finish()
}

/// Builds the deduplicated roster order for sidebar projection with `active_profile` present.
pub(crate) fn normalized_roster(client: &Client, active_profile: &str) -> Vec<RosterAgent> {
    let mut roster = client.effective_roster();
    if roster.is_empty() {
        let profiles = client.agent_profiles();
        if profiles.is_empty() {
            roster.push(RosterAgent::from_name(active_profile.to_owned()));
        } else {
            roster.extend(profiles.iter().cloned().map(RosterAgent::from_name));
        }
    }
    let mut seen = HashSet::with_capacity(roster.len());
    roster.retain(|r| !r.name.trim().is_empty() && seen.insert(r.name.trim().to_owned()));
    if !roster.iter().any(|r| r.name == active_profile) {
        roster.insert(0, RosterAgent::from_name(active_profile.to_owned()));
    }
    roster
}

/// Buckets unpinned `visible` sessions into active projects and `ungrouped` in `O(N + P)` time,
/// sorting each bucket with [`sort_portal_sessions`] and omitting sessions of archived projects.
pub(crate) fn bucket_and_sort_sessions<'a>(
    visible: &[SidebarSession],
    active_projects: &'a [ActiveProjectSummary],
    projects: &[PortalProject],
    dots: &HashMap<String, SessionDotState>,
) -> (HashMap<&'a str, Vec<SidebarSession>>, Vec<SidebarSession>) {
    let mut by_project: HashMap<&'a str, Vec<SidebarSession>> =
        HashMap::with_capacity(active_projects.len());
    for s in active_projects {
        by_project.entry(s.project.id.as_str()).or_default();
    }
    let archived: HashSet<&str> = projects
        .iter()
        .filter(|p| p.archived)
        .map(|p| p.id.as_str())
        .collect();
    let mut ungrouped = Vec::new();
    for s in visible.iter().filter(|s| !s.pinned) {
        let pid = s
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        if let Some(pid) = pid {
            if let Some(bucket) = by_project.get_mut(pid) {
                bucket.push(s.clone());
            } else if !archived.contains(pid) {
                ungrouped.push(s.clone());
            }
        } else {
            ungrouped.push(s.clone());
        }
    }
    for rows in by_project.values_mut() {
        sort_portal_sessions(rows, SessionOrdering::Updated, dots);
    }
    sort_portal_sessions(&mut ungrouped, SessionOrdering::Updated, dots);
    (by_project, ungrouped)
}

/// Computes the 128-bit memoization key for the sidebar/agent/overview projection section.
pub(crate) fn sidebar_key(input: &SidebarKeyInput<'_>) -> Digest {
    let (c, l, ws, mut h) = (input.client, input.live, input.ws, Dual::new());
    feed!(h; discriminant(&c.phase), input.active_profile, l.connection_generation,
        ws.connection_id, ws.host_label, ws.sidebar.filter.show_archived, ws.sidebar.filter.hide_messaging,
        ws.sidebar.filter.narrowing_statuses(), ws.sidebar.search_query.trim(), c.sidebar_epoch,
        c.approval_revision, c.cursor.is_empty(), c.selected, input.active_sid,
        input.now_epoch_s.div_euclid(60), l.project_cache.fleet_roster_rev(), c.sessions.len());
    c.sessions.iter().for_each(|s| hash_session(&mut h, s));
    h.unordered(&c.session_extras, |eh, (id, ex)| {
        eh.feed(id);
        hash_session_extras(eh, ex);
    });
    h.unordered(&c.live_work_roster, |eh, (id, e)| {
        eh.feed(id);
        hash_live_work(eh, e);
    });
    h.unordered(&c.profile_rosters, |eh, (p, pr)| {
        feed!(eh; p, pr.answered());
        eh.unordered(&pr.entries, |ih, (id, e)| {
            ih.feed(id);
            hash_live_work(ih, e);
        });
    });
    h.unordered(&c.agent_screens, |eh, (p, t)| feed!(eh; p, discriminant(t)));
    h.unordered(c.display_state.tones(), |eh, (p, t)| feed!(eh; p, *t));
    h.feed(&c.display_state.floor_epoch());
    h.unordered(c.display_state.epochs(), |eh, (p, e)| feed!(eh; p, *e));
    h.unordered(
        l.display_status
            .entries()
            .filter(|(_, e)| e.tone.is_some() || e.unavailable),
        |eh, (p, e)| feed!(eh; p, e.tone, e.event_epoch, e.unavailable),
    );
    h.unordered(
        &l.project_cache.reconnect.stale_tones,
        |eh, (p, t)| feed!(eh; p, *t),
    );
    h.feed(&input.roster.len());
    input
        .roster
        .iter()
        .for_each(|r| hash_roster_agent(&mut h, r));
    h.feed(&c.roster_rows.len());
    c.roster_rows
        .iter()
        .for_each(|r| hash_roster_agent(&mut h, r));
    h.unordered(c.profile_appearances(), |eh, (p, a)| {
        feed!(eh; p, a.avatar_mask, a.color, a.avatar_url, a.has_avatar, a.image_kind);
    });
    h.feed(&c.tabs.len());
    for (i, t) in c.tabs.iter().enumerate() {
        hash_tab(&mut h, t, i == c.selected);
        h.feed(&c.tab_subagents(t));
    }
    c.signals().iter().for_each(|(p, s)| feed!(h; p, s));
    h.unordered(c.machines(), |eh, (id, said)| feed!(eh; id, said));
    h.unordered(input.dots, |eh, (id, d)| feed!(eh; id, discriminant(d)));
    h.unordered(&l.cached_pinned, |eh, (p, set)| {
        eh.feed(p);
        eh.unordered(set, |ih, s| ih.feed(s));
    });
    h.unordered(&l.cached_projects, |eh, (p, ps)| {
        feed!(eh; p, ps.len());
        ps.iter().for_each(|x| hash_portal_project(eh, x));
    });
    h.unordered(&l.cached_project_sessions, |eh, ((p, pid), rows)| {
        feed!(eh; p, pid, rows.len());
        rows.iter().for_each(|r| hash_sidebar_session(eh, r));
    });
    let meta = l
        .dirty_refresh
        .session_meta
        .for_profile(input.active_profile);
    h.feed(&meta.len());
    meta.iter().for_each(|r| hash_sidebar_session(&mut h, r));
    for agent in input
        .roster
        .iter()
        .filter(|r| r.name != input.active_profile)
    {
        let p = agent.name.as_str();
        let rows = l.dirty_refresh.session_meta.for_profile(p);
        let pins = super::pinned::cached_pinned_for(&l.cached_pinned, p);
        h.feed(p);
        for r in rows
            .iter()
            .filter(|r| super::pinned::is_meta_row_pinned(r, pins))
        {
            hash_sidebar_session(&mut h, r);
        }
        h.feed(&0u8);
    }
    h.unordered(&l.cached_profile_usage, |eh, (p, n)| feed!(eh; p, *n));
    h.unordered(&l.cached_routines, |eh, (p, rs)| {
        feed!(eh; p, rs.len());
        rs.iter().for_each(|r| hash_routine(eh, r));
    });
    h.unordered(&l.cached_appearances, |eh, (p, a)| {
        hash_appearance(eh, p, a)
    });
    h.unordered(&l.cached_avatar_assets, |eh, (p, asset)| {
        feed!(eh; p, asset.is_some());
        if let Some(url) = asset.as_deref() {
            let mir = l.cached_appearances.get(p).and_then(|a| a.image.as_deref()) == Some(url);
            eh.feed(&mir);
            if !mir {
                eh.feed(url);
            }
        }
    });
    h.feed(&l.cached_fleet_roster.as_ref().map(hash_fleet_roster));
    hash_expanded_state(&mut h, ws);
    hash_prefs_stamp(&mut h);
    h.finish()
}

/// Computes a structural guard of `ws` fields mutated by sidebar projection so external
/// resets (such as `reset_offline_workspace` or local session pruning) force a rebuild.
pub(crate) fn sidebar_ws_guard(ws: &LoadedWorkspace) -> Digest {
    let (mut h, sb) = (Dual::new(), &ws.sidebar);
    feed!(h; ws.is_online, ws.active_profile, sb.selected_agent, discriminant(&sb.host_status),
        ws.overview.avatar_override.is_some(), ws.overview.needs_you.len(),
        ws.overview.agent.bot_mode_loaded, ws.overview.agent.screen_tone,
        ws.overview.routines.len(), ws.transcript.agent_name, ws.composer.placeholder,
        ws.agents.len(), sb.agents.len(), sb.projects.len(), sb.pinned.len(), sb.clusters.len(),
        sb.agent_projects.len(), sb.agent_clusters.len(), sb.agent_avatars.len(),
        sb.fleet_groups.len(), sb.hidden_agents.len(), sb.agent_chat_count_more.len());
    for a in &ws.agents {
        feed!(h; a.card.profile, a.card.display_name, a.card.project_count,
            a.card.active_chat_count, a.projects.len(), a.pinned.len(), a.clusters.len(),
            a.routines.len());
    }
    let (mut pc, mut ps, mut pcl, mut pk) = (0usize, 0usize, 0usize, 0usize);
    for p in &sb.projects {
        pc = pc.wrapping_add(p.count);
        ps = ps.wrapping_add(p.sessions.len());
        pcl = pcl.wrapping_add(p.clusters.len());
        pk = pk.wrapping_add(p.clusters.iter().map(|c| c.children.len()).sum::<usize>());
    }
    let ck: usize = sb.clusters.iter().map(|c| c.children.len()).sum();
    let fa: usize = sb.fleet_groups.iter().map(|g| g.agents.len()).sum();
    feed!(h; pc, ps, pcl, pk, ck, fa);
    h.finish()
}

/// Computes the 128-bit cache key for `project_models_and_effort`'s catalog projection.
pub(crate) fn models_key(c: &Client, l: &LiveState, active: &Model) -> Digest {
    let mut h = Dual::new();
    let extra = super::live_project_glue::picker_usage_glue::models_usage_and_pref_digest(c, l);
    feed!(h; active.provider, active.model, c.default_model.model, !c.model_catalog.is_empty(), extra);
    if !c.model_catalog.is_empty() {
        h.feed(&c.model_catalog.len());
        for p in &c.model_catalog {
            feed!(h; p.slug, p.name, p.has_featured(), p.featured_models, p.models.len());
            for id in &p.models {
                feed!(h; id, p.capabilities.get(id).and_then(|x| x.context_window));
            }
        }
    } else {
        h.feed(&c.models.len());
        c.models.iter().for_each(|m| feed!(h; m.provider, m.model));
    }
    h.finish()
}

/// Computes a structural guard of projected model collections on `live` and `ws`.
pub(crate) fn models_guard(l: &LiveState, ws: &LoadedWorkspace) -> Digest {
    let mut h = Dual::new();
    let mp = &ws.composer.model_picker;
    feed!(h; l.model_lookup.len(), ws.available_models.len(), ws.composer.available_models.len(),
        ws.composer.searchable_models.len(), ws.default_model_id, ws.composer.model_id,
        ws.composer.model_display, mp.density, mp.available_slugs.len(), mp.favorites,
        mp.collapsed_providers, mp.provider_chips.len(), mp.slug_grouped, mp.refreshing, mp.error);
    h.finish()
}

/// Computes the 128-bit cache key for composer effort levels and model toggles.
pub(crate) fn effort_key(
    binding: Option<u64>,
    eo: Option<EffortOptions>,
    persistent: bool,
    toggles: Option<ModelToggles>,
    daybreak_enabled: bool,
) -> Digest {
    let mut h = Dual::new();
    feed!(h; binding, persistent, daybreak_enabled,
        eo.map(|e| (e.binding, e.current, e.wire, e.default, e.allowed, e.pending)),
        toggles.map(|t| (t.fast, t.ultrafast, t.daybreak, t.extended_context.map(|x| x.0))));
    h.finish()
}

/// Computes a structural guard of composer effort and toggle state.
pub(crate) fn effort_guard(binding: Option<u64>, cp: &ComposerState) -> Digest {
    let mut h = Dual::new();
    feed!(h; binding, cp.effort_levels.len(), cp.options.len(),
        cp.selected_effort.map(|e| discriminant(&e)), cp.effort_label,
        cp.model_picker.p2.daybreak_enabled);
    h.finish()
}

/// Computes a 128-bit structural digest of a [`FleetRoster`].
pub(crate) fn hash_fleet_roster(r: &FleetRoster) -> Digest {
    let mut h = Dual::new();
    feed!(h; r.partial, r.agents.len(), r.sources.len());
    r.agents.iter().for_each(|a| hash_fleet_agent(&mut h, a));
    r.sources.iter().for_each(|s| hash_fleet_source(&mut h, s));
    h.finish()
}

/// Builds a [`RosterEmitKey::Fleet`] from `(rev, roster, primary_id)`.
pub(crate) fn fleet_roster_emit_key(rev: u64, r: &FleetRoster, primary_id: &str) -> RosterEmitKey {
    let mut ph = Dual::new();
    ph.feed(primary_id);
    RosterEmitKey::Fleet {
        rev,
        content: hash_fleet_roster(r),
        primary: ph.finish(),
    }
}

/// Builds a [`RosterEmitKey::Fallback`] from inputs consumed by `build_roster_snapshot_for`.
pub(crate) fn fallback_roster_emit_key(
    c: &Client,
    connection_id: Option<&str>,
    lost_error: Option<&str>,
) -> RosterEmitKey {
    let (mut h, roster) = (Dual::new(), c.effective_roster());
    feed!(h; discriminant(&c.phase), c.gateway_url(), connection_id, c.profile(), lost_error,
        roster.len());
    roster.iter().for_each(|r| hash_roster_agent(&mut h, r));
    RosterEmitKey::Fallback(h.finish())
}

struct Dual(DefaultHasher, DefaultHasher);
impl Dual {
    fn new() -> Self {
        let (mut a, mut b) = (DefaultHasher::new(), DefaultHasher::new());
        0x9e37_79b9_7f4a_7c15u64.hash(&mut a);
        0xbf58_476d_1ce4_e5b9u64.hash(&mut b);
        Self(a, b)
    }
    fn feed<T: Hash + ?Sized>(&mut self, v: &T) {
        v.hash(&mut self.0);
        v.hash(&mut self.1);
    }
    fn unordered<I: IntoIterator>(&mut self, iter: I, mut f: impl FnMut(&mut Self, I::Item)) {
        let (mut n, mut x0, mut s0, mut x1, mut s1) = (0usize, 0u64, 0u64, 0u64, 0u64);
        for item in iter {
            let mut eh = Self::new();
            f(&mut eh, item);
            let d = eh.finish();
            (n, x0, x1) = (n + 1, x0 ^ d.0, x1 ^ d.1);
            (s0, s1) = (s0.wrapping_add(d.0), s1.wrapping_add(d.1));
        }
        feed!(self; n, x0, s0, x1, s1);
    }
    fn finish(self) -> Digest {
        Digest(self.0.finish(), self.1.finish())
    }
}

fn fbits(v: f64) -> u64 {
    if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}
fn hash_session(h: &mut Dual, s: &Session) {
    feed!(h; s.id, s.title, s.detail, fbits(s.active_at), s.busy);
}
fn hash_session_extras(h: &mut Dual, e: &SessionExtras) {
    feed!(h; e.durable_id, e.unread, e.archived, e.source, e.tokens, fbits(e.created_at),
        fbits(e.cost_usd), e.project_id, e.parent_session_id, e.reset_from, e.is_internal_child,
        e.delegating, e.background, e.lineage_ids, e.preview, e.cwd, e.git_branch,
        e.subagents.len());
    for sa in &e.subagents {
        feed!(h; sa.id, sa.label, sa.running, sa.failed);
    }
}
fn hash_live_work(h: &mut Dual, e: &LiveWorkEntry) {
    feed!(h; e.subagents, e.background, e.tasks.iter().filter(|t| t.status.is_live()).count());
}
fn hash_roster_agent(h: &mut Dual, r: &RosterAgent) {
    feed!(h; r.name, r.handle, r.ui_title, r.title, r.display_name,
        r.display_name_from_machine, r.color, r.has_avatar);
}
fn hash_tab(h: &mut Dual, t: &Tab, selected: bool) {
    feed!(h; t.view_id, t.profile, t.binding, t.unread, t.chat.busy, t.show_question(), t.secret_waiting,
        t.chat.id, t.chat.stored, t.chat.title, t.chat.questions.len(), t.chat.subagents.len());
    for q in &t.chat.questions {
        hash_value(h, &q.id);
        feed!(h; q.approval, q.waiting, q.generation);
        if selected {
            hash_value(h, &q.data);
        }
    }
    t.chat.subagents.iter().for_each(|sa| hash_subagent(h, sa));
}
fn hash_subagent(h: &mut Dual, sa: &SubagentProgress) {
    feed!(h; sa.id, sa.session_id, sa.delegation_id, discriminant(&sa.status), sa.goal,
        sa.updated_at_ms, sa.duration_ms, sa.current_tool, sa.summary, sa.stream.len());
}
fn hash_portal_project(h: &mut Dual, p: &PortalProject) {
    feed!(h; p.id, p.connection_id, p.profile, p.slug, p.name, p.primary_path, p.icon, p.color,
        p.archived, p.is_auto, p.is_no_project, p.session_count, p.folders, p.agents,
        p.session_ids, p.repos.len());
    for repo in &p.repos {
        feed!(h; repo.path, repo.groups.len());
        for l in &repo.groups {
            feed!(h; l.path, l.label, l.is_git, l.is_kanban, l.sessions);
        }
    }
}
fn hash_sidebar_session(h: &mut Dual, s: &SidebarSession) {
    feed!(h; s.id, s.connection_id, s.profile, s.title, s.preview, s.source, s.message_count,
        fbits(s.started_at), s.last_active.map(fbits), s.is_active, s.running, s.cwd, s.git_branch,
        s.project_id, s.parent_session_id, s.branched_from, s.reset_from, s.lineage_root_id,
        s.first_branch_message, s.lineage_ids, s.pinned, s.unread, s.archived, s.hidden,
        s.is_internal_child, s.provisional, s.from_snapshot);
}
fn hash_routine(h: &mut Dual, r: &RoutineRowModel) {
    feed!(h; r.id, r.name, r.schedule_label, r.enabled, r.last_run_label, r.failed, r.overdue);
}
fn hash_appearance(h: &mut Dual, p: &str, a: &ProfileAppearance) {
    feed!(h; p, a.color, a.shape, a.image_kind, a.image, a.has_avatar);
}
fn hash_fleet_agent(h: &mut Dual, a: &FleetAgentEntry) {
    feed!(h; a.connection_id, a.connection_kind, a.connection_label, a.profile, a.target_profile,
        a.handle, a.reachable, a.display_name, a.display_name_from_machine, a.title, a.has_avatar,
        a.color, a.shape, a.image_kind);
}
fn hash_fleet_source(h: &mut Dual, s: &FleetRosterSource) {
    feed!(h; s.connection_id, s.label, s.kind, s.reachable, s.deferred, s.error,
        s.needs_sign_in, s.install_id);
}
fn hash_exp_projects(h: &mut Dual, rows: &[ProjectRowModel]) {
    for p in rows {
        if p.expanded {
            feed!(h; 1u8, p.id);
        }
        for c in p.clusters.iter().filter(|c| c.expanded) {
            feed!(h; 2u8, p.id, c.parent.id);
        }
    }
    h.feed(&0u8);
}
fn hash_exp_clusters(h: &mut Dual, clusters: &[BranchClusterModel]) {
    clusters
        .iter()
        .filter(|c| c.expanded)
        .for_each(|c| h.feed(&c.parent.id));
    h.feed(&0u8);
}
fn hash_expanded_state(h: &mut Dual, ws: &LoadedWorkspace) {
    h.feed(&ws.agents.len());
    for a in &ws.agents {
        h.feed(&a.card.profile);
        hash_exp_projects(h, &a.projects);
        hash_exp_clusters(h, &a.clusters);
    }
    let sb = &ws.sidebar;
    h.feed(&sb.selected_agent);
    h.unordered(&sb.agent_projects, |eh, (p, r)| {
        feed!(eh; p, r.is_empty());
        hash_exp_projects(eh, r);
    });
    h.unordered(&sb.agent_clusters, |eh, (p, r)| {
        feed!(eh; p, r.is_empty());
        hash_exp_clusters(eh, r);
    });
    hash_exp_projects(h, &sb.projects);
    hash_exp_clusters(h, &sb.clusters);
}
fn hash_prefs_stamp(h: &mut Dual) {
    let Some(path) = prefs::default_path() else {
        return h.feed(&false);
    };
    let meta = fs::symlink_metadata(&path).ok();
    feed!(h; true, path.as_os_str(), meta.as_ref().map(|m| (m.modified().ok(), m.len())));
    #[cfg(unix)]
    if let Some(m) = meta {
        use std::os::unix::fs::MetadataExt;
        feed!(h; m.dev(), m.ino());
    }
}
fn hash_value(h: &mut Dual, v: &Value) {
    match v {
        Value::Null => h.feed(&0u8),
        Value::Bool(b) => feed!(h; 1u8, *b),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                feed!(h; 2u8, u);
            } else if let Some(i) = n.as_i64() {
                feed!(h; 3u8, i);
            } else if let Some(f) = n.as_f64() {
                feed!(h; 4u8, fbits(f));
            }
        }
        Value::String(s) => feed!(h; 5u8, s),
        Value::Array(arr) => {
            feed!(h; 6u8, arr.len());
            arr.iter().for_each(|x| hash_value(h, x));
        }
        Value::Object(map) => {
            h.feed(&7u8);
            h.unordered(map, |eh, (k, val)| {
                eh.feed(k);
                hash_value(eh, val);
            });
        }
    }
}
