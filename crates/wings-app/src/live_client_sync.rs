//! Shared cross-window sidecar coordination, 1-in-flight + 1-trailing coalescing,
//! and hidden-window / focus / backstop scheduling.
//!
//! All [`WingsWorkspace`] windows inside one GPUI app share [`SharedSidecarGlobal`]
//! keyed by [`ConnKey`] (gateway URL + SHA-256 auth digest + owning slot + protocol
//! `sidebar_epoch`). No raw credentials are stored here, and each GPUI
//! `TestAppContext` gets its own isolated global instance.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, BorrowAppContext, Context, EntityId, Global, Window};
use wings_protocol::api::Connection;
use wings_protocol::core::status_stack::ROSTER_POLL;
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::{normalize_base_url, os_keychain_denied};
use wings_protocol::http_proxy::{HttpProxyClient, connection_identity_digest};
use wings_protocol::remote_owner;
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::{ProfileAppearance, VERSION_RETRY_INTERVAL, live_pump};
use crate::live_rest::fetch_server_version;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

#[cfg(test)]
#[path = "sidecar_epoch_tests.rs"]
mod sidecar_epoch_tests;

#[path = "live_flight.rs"]
pub(crate) mod flight;
#[path = "inbox_read.rs"]
pub(crate) mod inbox;
#[path = "older_chats.rs"]
pub(crate) mod older;
#[path = "sidebar_pin_reads.rs"]
mod pin_reads;
#[path = "project_reads.rs"]
pub(crate) mod project_reads;
#[path = "removed_chats.rs"]
pub(crate) mod removed;
#[path = "live_client_sync_repair.rs"]
pub(crate) mod repair;
#[path = "live_client_sync_rest.rs"]
pub(crate) mod rest;
#[path = "routine_route.rs"]
pub(crate) mod routine;
#[path = "live_client_sync_rows.rs"]
pub(crate) mod rows;

pub(crate) use project_reads::{fetch_project_sessions_shared, refresh_projects_tree};

pub(crate) use flight::{FlightFinish, FlightSlot, backoff_with_jitter};
pub(crate) use repair::revalidate_if_due_at;

/// Minimum gap between `sessions.changed` flushes for the same profile
/// (matches Hermes Desktop `SESSIONS_LIST_TICK_GAP_MS = 10_000`).
pub(crate) const SESSIONS_DIRTY_DEBOUNCE: Duration = Duration::from_secs(10);
/// Minimum gap between `projects.changed` or `cron.changed` flushes for the same profile.
pub(crate) const SIDECAR_DIRTY_DEBOUNCE: Duration = Duration::from_secs(1);
/// Housekeeping timer interval while the window is hidden.
pub(crate) const HIDDEN_TICK_INTERVAL: Duration = Duration::from_secs(30);
/// Periodic visible-only conditional-GET revalidation backstop when `change_events` is active
/// (returns `304` with 0 body bytes when unchanged; deferred while the active chat is busy).
pub(crate) const SESSIONS_BACKSTOP_PUSH: Duration = Duration::from_secs(300);
/// Periodic visible-only conditional-GET revalidation backstop when `change_events` is absent.
pub(crate) const SESSIONS_BACKSTOP_POLL: Duration = Duration::from_secs(30);
/// Slow `subagent.roster` safety backstop while idle when push events are active.
pub(crate) const ROSTER_IDLE_BACKSTOP: Duration = Duration::from_secs(300);
/// Slow `subagent.roster` safety backstop while a tab is busy or running subagents (push active).
pub(crate) const ROSTER_ACTIVE_BACKSTOP: Duration = Duration::from_secs(30);
/// Slow `subagent.list` safety backstop while subagents are running (push events handle updates).
pub(crate) const SUBAGENT_LIST_BACKSTOP: Duration = Duration::from_secs(60);
/// `subagent.tail` refresh interval for an explicitly expanded row when push events are active.
pub(crate) const SUBAGENT_TAIL_PUSH_POLL: Duration = Duration::from_secs(5);
/// Revalidate once on returning from hidden if hidden for at least this long.
pub(crate) const HIDDEN_REVALIDATE_AFTER: Duration = Duration::from_secs(30);
const VERSION_RETRY_CAP: Duration = Duration::from_secs(300);
const MAX_IGNORED_SESSIONS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct ConnKey {
    url: String,
    auth_digest: [u8; 32],
    slot: u64,
    sidebar_epoch: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum SyncKey {
    ProjectsTree(String),
    ProjectSessions(String, String),
    Routines(String),
    SessionMeta(String),
    SidebarUsage,
    Inbox(String),
    Appearances,
    SessionDelta(String, String),
    LiveStates(String),
    Custom(String),
}

impl SyncKey {
    /// Returns `true` for a read a window on `prof` depends on and may retry.
    pub(super) fn serves(&self, prof: &str) -> bool {
        match self {
            Self::ProjectsTree(p) | Self::SessionMeta(p) | Self::Routines(p) => p == prof,
            Self::SidebarUsage | Self::Appearances => true,
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct SharedSidecarGlobal {
    key: Option<ConnKey>,
    next_token: u64,
    flights: HashMap<SyncKey, FlightSlot>,
    inbox: HashMap<String, inbox::Entry>,
    pub(super) projects: HashMap<String, Vec<PortalProject>>,
    pub(super) project_sessions: HashMap<(String, String), Vec<SidebarSession>>,
    routines: HashMap<String, std::sync::Arc<routine::Snapshot>>,
    routine_owners: HashMap<String, (routine::Owner, EntityId, u64)>,
    pub(super) session_meta: HashMap<String, Vec<SidebarSession>>,
    pub(super) pinned: HashMap<String, HashSet<String>>,
    pin_reads: HashMap<String, pin_reads::Source>,
    sidebar_exclusion: String,
    pub(super) appearances: Option<HashMap<String, ProfileAppearance>>,
    pub(super) profile_usage: Option<HashMap<String, usize>>,
    pub(super) cross_profile_pinned_loaded: bool,
    server_version: Option<String>,
    server_version_retry_at: Option<Instant>,
    server_version_failures: u32,
    fleet_roster_claimed: bool,
    /// This gateway has no HTTP project list for one agent.
    pub(super) tree_over_rpc: bool,
    pub(super) last_sessions_drain: HashMap<String, Instant>,
    last_others_drain: Option<Instant>,
    others_poll: inbox::OthersPoll,
    pub(super) last_projects_drain: HashMap<String, Instant>,
    pub(super) last_jobs_drain: HashMap<String, Instant>,
    pub(super) last_revalidation: HashMap<String, Instant>,
    ignored_sessions: VecDeque<String>,
    pub(super) repair: repair::RepairState,
    last_roster_poll: Option<Instant>,
    last_list_poll: HashMap<u64, Instant>,
    last_tail_poll: HashMap<(u64, String), Instant>,
    delegate_poll: HashMap<(u64, u64), Instant>,
    hidden_since: HashMap<EntityId, Instant>,
}

impl Global for SharedSidecarGlobal {}

impl SharedSidecarGlobal {
    pub(super) fn reset_for(&mut self, key: ConnKey) {
        if self.key.as_ref() == Some(&key) {
            return;
        }
        *self = Self {
            key: Some(key),
            // A late response must never consume a newer read's token after A → B → A.
            next_token: self.next_token,
            ..Self::default()
        };
    }

    pub(super) fn matches(&self, key: &ConnKey) -> bool {
        self.key.as_ref() == Some(key)
    }

    pub(super) fn is_ignored(&self, sid: &str) -> bool {
        self.ignored_sessions.iter().any(|s| s == sid)
    }

    pub(super) fn mark_ignored(&mut self, sid: String) {
        if self.is_ignored(&sid) {
            return;
        }
        if self.ignored_sessions.len() >= MAX_IGNORED_SESSIONS {
            self.ignored_sessions.pop_front();
        }
        self.ignored_sessions.push_back(sid);
    }

    pub(super) fn begin(&mut self, key: &ConnKey, sk: SyncKey, force: bool) -> Option<u64> {
        self.reset_for(key.clone());
        let next = &mut self.next_token;
        self.flights
            .entry(sk)
            .or_default()
            .begin(next, force, Instant::now())
    }

    pub(super) fn finish(
        &mut self,
        key: &ConnKey,
        sk: &SyncKey,
        tok: u64,
        ok: bool,
    ) -> (bool, bool) {
        if !self.matches(key) {
            return (false, false);
        }
        let r = self.flights.get_mut(sk).map_or((false, false), |slot| {
            let r = slot.finish(tok, ok, Instant::now());
            (r.current, r.rerun)
        });
        if r == (true, false) && matches!(sk, SyncKey::SessionDelta(..)) {
            self.flights.remove(sk);
        }
        r
    }

    pub(super) fn slot_fetched(&self, key: &ConnKey, sk: &SyncKey) -> bool {
        self.matches(key) && self.flights.get(sk).is_some_and(FlightSlot::is_fetched)
    }

    pub(super) fn has_fetched(&self, sk: &SyncKey) -> bool {
        self.flights.get(sk).is_some_and(FlightSlot::is_fetched)
    }

    pub(super) fn slot_in_flight(&self, key: &ConnKey, sk: &SyncKey) -> bool {
        self.matches(key) && self.flights.get(sk).is_some_and(FlightSlot::is_in_flight)
    }
}

/// Reusable single-flight + trailing-read gate for new/ported features sharing one
/// connection across windows (see [`flight`] module docs and `RELOAD-RULES.md` Rule 2).
/// Include profile and URL/resource in `key_suffix`.
pub(crate) fn begin_shared_flight(
    ws: &WingsWorkspace,
    key_suffix: &str,
    force: bool,
    cx: &mut App,
) -> Option<(ConnKey, u64)> {
    let key = conn_key(ws, cx)?;
    let tok = with_shared(cx, |g| {
        g.begin(&key, SyncKey::Custom(key_suffix.to_owned()), force)
    })?;
    Some((key, tok))
}

/// Completes a flight started with [`begin_shared_flight`].
pub(crate) fn finish_shared_flight(
    key: &ConnKey,
    key_suffix: &str,
    tok: u64,
    ok: bool,
    cx: &mut App,
) -> FlightFinish {
    let (current, rerun) = with_shared(cx, |g| {
        g.finish(key, &SyncKey::Custom(key_suffix.to_owned()), tok, ok)
    });
    FlightFinish { current, rerun }
}

/// Whether a read over HTTP has not been taken in yet, whatever the gateway has sent.
#[cfg(test)]
pub(crate) fn is_reading(cx: &mut App) -> bool {
    use SyncKey as K;
    with_shared(cx, |g| {
        g.flights.iter().any(|(key, slot)| {
            let http = matches!(
                key,
                K::SessionMeta(_) | K::SessionDelta(..) | K::Routines(_)
            ) || matches!(key, K::Appearances | K::SidebarUsage);
            http && slot.is_in_flight()
        })
    })
}

/// Returns `true` once per reconnect (`sidebar_epoch`) across all windows so
/// fleet-roster refresh runs once per reconnect rather than once per window (Rule 6).
pub(crate) fn claim_fleet_roster_reconnect(ws: &WingsWorkspace, cx: &mut App) -> bool {
    let Some(key) = conn_key(ws, cx) else {
        return true;
    };
    with_shared(cx, |g| {
        g.reset_for(key);
        if g.fleet_roster_claimed {
            false
        } else {
            g.fleet_roster_claimed = true;
            true
        }
    })
}

/// Clears all shared cross-window sidecar state (on sign-out or disconnect).
pub(crate) fn clear_shared(cx: &mut App) {
    if cx.has_global::<SharedSidecarGlobal>() {
        let next_token = cx.global::<SharedSidecarGlobal>().next_token;
        cx.set_global(SharedSidecarGlobal {
            next_token,
            ..Default::default()
        });
    }
    crate::link_preview_glue::clear_shared(cx);
}

#[cfg(test)]
pub(crate) fn clear_flights(cx: &mut App) {
    with_shared(cx, |g| g.flights.clear());
}

fn root_home_slot(client: &Client) -> Option<([u8; 16], Option<Connection>)> {
    // Parked online slots are sorted ascending by slot id, so slot 0 is first whenever online.
    let sessions = client.parked_online_sessions();
    let profile = norm_profile(sessions.first()?.0);
    let (slot, epoch, name) = client.upstream_rpc_epoch(Some(profile))?;
    if slot != 0 {
        return None;
    }
    let root_prof = norm_profile(&name);
    let conn = client.rest_account_for_profile(&name).filter(|conn| {
        let trimmed = conn.url.trim();
        let tab_ok = client
            .tabs
            .iter()
            .find(|t| norm_profile(&t.profile) == root_prof)
            .is_none_or(|t| client.gateway_url_for(t) == Some(conn.url.as_str()));
        tab_ok && !trimmed.is_empty() && !trimmed.contains(['?', '#', '@'])
    });
    Some((*epoch.as_bytes(), conn))
}

fn shares_root_home(
    client: &Client,
    url: &str,
    upstream: Option<&HttpProxyClient>,
    root_conn: &Connection,
) -> bool {
    if url.is_empty() {
        return false;
    }
    let root_owner = routine::Owner::of(root_conn);
    if upstream.is_some_and(|h| routine::Owner::of(h.connection()) != root_owner) {
        return false;
    }
    match client.profile_rest_account() {
        Some(active) => routine::Owner::of(&active) == root_owner,
        None => {
            client.phase != Phase::Setup
                && normalize_base_url(url) == normalize_base_url(&root_conn.url)
                && client.is_oauth() == root_conn.oauth
                && upstream.is_some()
        }
    }
}

pub(crate) fn conn_key(ws: &WingsWorkspace, cx: &App) -> Option<ConnKey> {
    let client = &cx.try_global::<Pcg>()?.0;
    let upstream = ws.secondary.upstream().http_client();
    let mut url = client.gateway_url().unwrap_or("").trim().to_owned();
    let active_epoch = *client.sidebar_epoch.as_bytes();
    // gateway_url and the upstream client belong to the home sidebar. A temporary
    // focus swap to a remote slot or another Home profile slot on the same machine
    // is not a reconnect; keep unrelated or rebound slots on their own slot/epoch.
    let (slot, sidebar_epoch) = if client.primary_agent() {
        (0, active_epoch)
    } else if remote_owner::is_remote(client.profile()) {
        client
            .upstream_rpc_epoch(Some(norm_profile(client.home_profile())))
            .filter(|(slot, _, _)| *slot == 0)
            .map_or((client.agent_slot(), active_epoch), |(_, e, _)| {
                (0, *e.as_bytes())
            })
    } else if let Some((root_epoch, Some(root_conn))) = root_home_slot(client)
        && shares_root_home(client, &url, upstream.as_ref(), &root_conn)
    {
        url = root_conn.url.trim().to_owned();
        (0, root_epoch)
    } else {
        (client.agent_slot(), active_epoch)
    };
    let auth_digest = upstream
        .as_ref()
        .map(|h| connection_identity_digest(h.connection()))
        .unwrap_or([0u8; 32]);
    Some(ConnKey {
        url,
        auth_digest,
        slot,
        sidebar_epoch,
    })
}

pub(crate) fn rest_client(ws: &WingsWorkspace) -> Option<HttpProxyClient> {
    if real_web_view_denied() || os_keychain_denied() {
        return None;
    }
    ws.secondary.upstream().http_client()
}

pub(super) fn with_shared<R>(cx: &mut App, f: impl FnOnce(&mut SharedSidecarGlobal) -> R) -> R {
    if !cx.has_global::<SharedSidecarGlobal>() {
        repair::install_hidden_cleanup(cx);
    }
    cx.update_global::<SharedSidecarGlobal, R>(|g, _| f(g))
}

pub(crate) fn fan_out_siblings(
    origin_win: AnyWindowHandle,
    key: &ConnKey,
    cx: &mut App,
    mut apply: impl FnMut(&mut WingsWorkspace) -> bool,
) {
    visit_siblings(origin_win, key, cx, |ws, _| apply(ws));
}

fn visit_siblings(
    origin_win: AnyWindowHandle,
    key: &ConnKey,
    cx: &mut App,
    mut apply: impl FnMut(&mut WingsWorkspace, EntityId) -> bool,
) {
    let origin_win = crate::hud::origin(origin_win, cx);
    let handles: Vec<_> = cx
        .windows()
        .into_iter()
        .filter(|h| *h != origin_win)
        .collect();
    for handle in handles {
        let Some(typed) = handle.downcast::<WingsWorkspace>() else {
            continue;
        };
        let _ = typed.update(cx, |ws, win, cx| {
            if !ws.is_live_mode() || conn_key(ws, cx).as_ref() != Some(key) {
                return;
            }
            if apply(ws, cx.entity_id()) {
                live_pump::sync_for_window(ws, win, cx, false);
            }
        });
    }
}

fn hydrate_window_from_shared(ws: &mut WingsWorkspace, key: &ConnKey, profile: &str, cx: &App) {
    let Some(g) = cx.try_global::<SharedSidecarGlobal>() else {
        return;
    };
    if !g.matches(key) {
        return;
    }
    let prof = norm_profile(profile);
    if let Some(ps) = g.projects.get(prof)
        && ws.live.cached_projects.get(prof) != Some(ps)
    {
        ws.live.set_cached_projects(prof.to_owned(), ps.clone());
    }
    for ((p, id), rows) in &g.project_sessions {
        if p == prof {
            let k = (p.clone(), id.clone());
            ws.live.fetched_project_sessions.insert(k.clone());
            ws.live.cached_project_sessions.insert(k, rows.clone());
        }
    }
    if let Some(snapshot) = g.routines.get(prof) {
        snapshot.install(ws, prof);
    }
    if let Some(m) = g.session_meta.get(prof) {
        ws.live.dirty_refresh.session_meta.replace(prof, m.clone());
    }
    for (p, set) in &g.pinned {
        ws.live.cached_pinned.insert(p.clone(), set.clone());
    }
    if let Some(apps) = &g.appearances {
        ws.live.cached_appearances = apps.clone();
        ws.live.fetched_appearances = true;
    }
    if let Some(usage) = &g.profile_usage {
        ws.live.cached_profile_usage = usage.clone();
        ws.live.dirty_refresh.fetched_cross_profile_pins = true;
    } else if g.cross_profile_pinned_loaded {
        ws.live.dirty_refresh.fetched_cross_profile_pins = true;
    }
    if let Some(ver) = &g.server_version {
        ws.live.server_version = Some(ver.clone());
        ws.live.server_version_retry_at = None;
    }
}

/// Ensures profile sidecars are populated (reusing shared cache or joining an
/// in-flight fetch across windows when `force == false`).
pub(crate) fn refresh_profile_sidecars(
    ws: &mut WingsWorkspace,
    profile: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let prof = norm_profile(profile).to_owned();
    with_shared(cx, |g| g.reset_for(key.clone()));
    if !force {
        hydrate_window_from_shared(ws, &key, &prof, cx);
    }
    refresh_projects_tree(ws, &prof, force, window, cx);
    crate::shell_links::refresh_inbox(ws, &prof, force, window, cx);
    inbox::read_missing(ws, window, cx);
    let Some(http) = rest_client(ws) else {
        return;
    };
    rest::refresh_session_meta_with_http(ws, &http, &prof, force, window, cx);
    rest::refresh_routines_with_http(ws, &http, &prof, force, window, cx);
    if force || ws.live.need_appearances() {
        rest::refresh_appearances_with_http(ws, &http, force, window, cx);
    }
    if force || !ws.live.dirty_refresh.fetched_cross_profile_pins {
        rest::refresh_sidebar_usage_with_http(ws, &http, &prof, force, window, cx);
    }
}

/// Fetches server version once per connection across all windows (respecting retry backoff).
pub(crate) fn maybe_fetch_server_version(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.connection_mode != ConnectionMode::Connected || ws.live.server_version.is_some() {
        return;
    }
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let now = Instant::now();
    let cached = with_shared(cx, |g| {
        g.reset_for(key.clone());
        (g.server_version.clone(), g.server_version_retry_at)
    });
    if let Some(ver) = cached.0 {
        ws.live.server_version = Some(ver);
        ws.live.server_version_retry_at = None;
        return;
    }
    if cached.1.is_some_and(|t| now < t)
        || ws.live.server_version_retry_at.is_some_and(|t| now < t)
        || ws.live.server_version_in_flight
    {
        return;
    }
    let Some(http) = rest_client(ws) else {
        return;
    };
    let Some((key, tok)) = begin_shared_flight(ws, "server.version", false, cx) else {
        return;
    };
    let (epoch, origin) = (ws.live.connection_generation, window.window_handle());
    let (tx, rx) = async_channel::bounded(1);
    let b = std::thread::Builder::new().name("wings-version".into());
    if b.spawn(move || _ = tx.send_blocking(fetch_server_version(&http).ok().flatten()))
        .is_err()
    {
        let _ = finish_shared_flight(&key, "server.version", tok, false, cx);
        return;
    }
    ws.live.server_version_in_flight = true;
    let lost = repair::Lost::new(&key, &SyncKey::Custom("server.version".into()), tok);
    cx.spawn_in(window, async move |weak, cx| {
        let ver = rx.recv().await.ok().flatten();
        let applied = weak.update_in(cx, |this, win, cx| {
            let fin = finish_shared_flight(&key, "server.version", tok, ver.is_some(), cx);
            let current = fin.current;
            if current {
                with_shared(cx, |g| {
                    if let Some(v) = &ver {
                        g.server_version = Some(v.clone());
                        g.server_version_retry_at = None;
                        g.server_version_failures = 0;
                    } else {
                        let delay = backoff_with_jitter(
                            g.server_version_failures,
                            VERSION_RETRY_INTERVAL,
                            VERSION_RETRY_CAP,
                            tok,
                        );
                        g.server_version_failures = g.server_version_failures.saturating_add(1);
                        g.server_version_retry_at = Some(Instant::now() + delay);
                    }
                });
            }
            this.finish_server_version(epoch, ver.clone(), win, cx);
            if let Some(v) = ver {
                fan_out_siblings(origin, &key, cx, |sib| {
                    if sib.live.server_version.as_deref() != Some(v.as_str()) {
                        sib.live.server_version = Some(v.clone());
                        sib.live.server_version_retry_at = None;
                        true
                    } else {
                        false
                    }
                });
            }
        });
        lost.settle(applied, cx);
    })
    .detach();
}

/// Seeds shared roster timestamp on initial connect so a second window joining
/// the same reconnect does not duplicate `subagent.roster`.
pub(crate) fn note_shared_connected(ws: &WingsWorkspace, now: Instant, cx: &mut App) -> bool {
    let Some(key) = conn_key(ws, cx) else {
        return true;
    };
    with_shared(cx, |g| {
        g.reset_for(key);
        let first = g
            .last_roster_poll
            .is_none_or(|p| now.saturating_duration_since(p) >= ROSTER_POLL);
        if first {
            g.last_roster_poll = Some(now);
        }
        first
    })
}

/// Synchronizes a window's visibility transition; returns `true` if it was hidden
/// long enough to warrant a conditional revalidation upon returning.
pub(crate) fn record_window_visibility(
    ws: &WingsWorkspace,
    entity: EntityId,
    visible: bool,
    now: Instant,
    cx: &mut App,
) -> bool {
    let Some(key) = conn_key(ws, cx) else {
        return false;
    };
    with_shared(cx, |g| {
        g.reset_for(key);
        if !visible {
            g.hidden_since.entry(entity).or_insert(now);
            false
        } else {
            g.hidden_since.remove(&entity).is_some_and(|since| {
                now.saturating_duration_since(since) >= HIDDEN_REVALIDATE_AFTER
            })
        }
    })
}

/// Synchronizes shared `last_list_poll` and `tail_poll` into `polls` before ticking so
/// two windows showing the same live tab do not double-poll `subagent.list` / `tail`.
pub(crate) fn sync_subagent_timestamps_in(
    ws: &WingsWorkspace,
    view_id: Option<u64>,
    selected_tail: Option<&str>,
    cx: &App,
) -> (Option<Instant>, Option<Instant>, Option<Instant>) {
    let Some(key) = conn_key(ws, cx) else {
        return (None, None, None);
    };
    let Some(g) = cx.try_global::<SharedSidecarGlobal>() else {
        return (None, None, None);
    };
    if !g.matches(&key) {
        return (None, None, None);
    }
    let list = view_id.and_then(|v| g.last_list_poll.get(&v).copied());
    let tail = view_id
        .zip(selected_tail)
        .and_then(|(v, id)| g.last_tail_poll.get(&(v, id.to_owned())).copied());
    (g.last_roster_poll, list, tail)
}

/// Stores updated `last_roster_poll`, `last_list_poll`, and `last_tail_poll` after ticking.
pub(crate) fn sync_subagent_timestamps_out(
    ws: &WingsWorkspace,
    roster: Option<Instant>,
    list: Option<(u64, Instant)>,
    tail: Option<(u64, String, Instant)>,
    cx: &mut App,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let live = repair::live_view_ids(cx);
    with_shared(cx, |g| {
        g.reset_for(key);
        if let Some(t) = roster
            && g.last_roster_poll.is_none_or(|p| t > p)
        {
            g.last_roster_poll = Some(t);
        }
        if let Some((v, t)) = list {
            if let Some(ref tabs) = live
                && g.last_list_poll.len() > 16
            {
                g.last_list_poll.retain(|k, _| tabs.contains(k));
            }
            repair::put_poll(&mut g.last_list_poll, v, t);
        }
        if let Some((v, id, t)) = tail {
            if let Some(ref tabs) = live
                && g.last_tail_poll.len() > 16
            {
                g.last_tail_poll.retain(|(k, _), _| tabs.contains(k));
            }
            repair::put_poll(&mut g.last_tail_poll, (v, id), t);
        }
    });
}

/// Returns the shared `delegate_task` poll timestamp for `(view_id, binding)` on the active connection.
pub(crate) fn sync_delegate_poll_in(
    ws: &WingsWorkspace,
    view_id: u64,
    binding: u64,
    cx: &App,
) -> Option<Instant> {
    let key = conn_key(ws, cx)?;
    let g = cx.try_global::<SharedSidecarGlobal>()?;
    g.matches(&key)
        .then(|| g.delegate_poll.get(&(view_id, binding)).copied())
        .flatten()
}

/// Stores the latest `delegate_task` poll timestamp for `(view_id, binding)` so multiple
/// windows viewing the same chat share one 5-second `subagent.list` cadence.
pub(crate) fn sync_delegate_poll_out(
    ws: &WingsWorkspace,
    view_id: u64,
    binding: u64,
    at: Instant,
    cx: &mut App,
) {
    let Some(key) = conn_key(ws, cx) else {
        return;
    };
    let live = repair::live_view_ids(cx);
    with_shared(cx, |g| {
        g.reset_for(key);
        if let Some(ref tabs) = live
            && g.delegate_poll.len() > 16
        {
            g.delegate_poll.retain(|(k, _), _| tabs.contains(k));
        }
        repair::put_poll(&mut g.delegate_poll, (view_id, binding), at);
    });
}

impl WingsWorkspace {
    pub(crate) fn finish_server_version(
        &mut self,
        epoch: u64,
        ver: Option<String>,
        win: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live.connection_generation == epoch {
            self.live.server_version_in_flight = false;
        }
        if self.is_stale_conn(epoch) {
            return;
        }
        if ver.is_some() {
            (self.live.server_version, self.live.server_version_retry_at) = (ver, None);
            live_pump::sync_for_window(self, win, cx, true);
        } else {
            self.live.server_version_retry_at = Some(Instant::now() + VERSION_RETRY_INTERVAL);
        }
    }

    pub(crate) fn ensure_profile_sidecars(
        &mut self,
        profile: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        refresh_profile_sidecars(self, profile, false, window, cx);
    }

    pub(crate) fn refresh_profile_sidecars(
        &mut self,
        profile: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        refresh_profile_sidecars(self, profile, true, window, cx);
    }

    /// Fetches unloaded sessions for `project_id` under `profile` (shared across windows).
    pub(crate) fn fetch_project_sessions(
        &mut self,
        profile: &str,
        project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        fetch_project_sessions_shared(self, profile, project_id, window, cx);
    }
}
