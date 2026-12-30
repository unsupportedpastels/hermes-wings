//! Cross-wave live workspace glue helpers shared by `live_project`,
//! `live_client`, and `connect_card`.
use std::cell::RefCell;
#[cfg(test)]
use std::collections::HashSet;
use std::collections::{HashMap, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context, Window};
use serde_json::Value;
#[cfg(test)]
use wings_overview::model::RoutineRowModel;
use wings_protocol::api::Connection;
use wings_protocol::core::agents::profile_avatar_asset_params;
use wings_protocol::core::mail::PendingSkinChange;
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::{
    AgentAppearance, Client, NotificationEvent, NotificationTone, Phase, Tab,
};
#[cfg(test)]
use wings_protocol::http_proxy::HttpProxyClient;
#[cfg(test)]
use wings_protocol::sidebar_model::SidebarSession;
use wings_shell::model::{NavDestination, ShellState, ToastItem, ToastTone};
use wings_sidebar::model::{AgentAvatarSpec, HostConnectionState, SidebarState};
use wings_ui::custom_skin::CustomSkinPalette;

use super::subagent_sidebar_sync as sss;
use crate::bootstrap::resolve_webapp_dir;
use crate::connect_card::{clean_url, sanitize_error_message};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal;
use crate::live_client::{LiveState, ProfileAppearance, gateway_bridge_mode};
#[cfg(test)]
use crate::live_rest::{fetch_profile_appearances, fetch_routines};
use crate::secondary::SecondaryRouteRequest;
use crate::upstream::GatewayPortalUpstream;
use crate::upstream::connection_store::{
    ConnectionStore, LOCAL_CONNECTION_ID, SavedConnection, unique_connection_id,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
#[path = "overview_avatar_glue.rs"]
pub(crate) mod overview_avatar_glue;
#[path = "picker_usage_glue.rs"]
pub(crate) mod picker_usage_glue;
pub(crate) use overview_avatar_glue::overview_avatar_for_profile;
const MAX_CACHED_AVATAR_ASSETS: usize = 32;
const MAX_AVATAR_DATA_URL_BYTES: usize = 2_800_000;
const GW_TOAST_PREFIX: &str = "gw:";
/// Maps a [`ConnectionMode`] to the sidebar gateway header's [`HostConnectionState`].
pub(crate) const fn host_status_for_mode(mode: ConnectionMode) -> HostConnectionState {
    match mode {
        ConnectionMode::Fixture | ConnectionMode::Connected => HostConnectionState::Connected,
        ConnectionMode::Connecting => HostConnectionState::Connecting,
        ConnectionMode::Disconnected => HostConnectionState::Disconnected,
    }
}
/// Opens Machine Settings (`"/settings?tab=gateway"`) on the `Settings` surface.
pub(crate) fn open_gateway_settings_connect(
    ws: &mut WingsWorkspace,
    win: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.shell.select_nav(NavDestination::Settings);
    ws.shell.show_tab_bar = false;
    ws.ensure_bridge_pump(win, cx);
    ws.sync_secondary_context();
    let webapp_dir = resolve_webapp_dir(ws.options.webapp_dir.as_deref());
    let home = crate::remote_tabs::home_profile(ws).to_owned();
    let req = SecondaryRouteRequest {
        destination: NavDestination::Settings,
        theme: ws.theme,
        profile: &home,
        session_id: ws.workspace.active_session_id.as_deref(),
        webapp_dir: webapp_dir.as_deref(),
        gateway_display_url: ws.gateway_url.as_deref(),
    };
    let _ = ws.secondary.open_gateway_settings(req, win, cx);
    cx.notify();
}
/// Resolves the active `ConnectionStore` ID for `conn`, returning `"local"`
/// only for empty or loopback URLs.
pub(crate) fn resolve_connection_id(store: &mut ConnectionStore, conn: &Connection) -> String {
    let url = clean_url(&conn.url);
    if url.is_empty() || gateway_bridge_mode(Some(&url)) == "local" {
        return LOCAL_CONNECTION_ID.to_owned();
    }
    let profile = conn.profile.trim();
    let list = store.list();
    let url_ok = |e: &&SavedConnection| e.kind != "ssh" && clean_url(&e.url) == url;
    let pick = |pred: &dyn Fn(&str) -> bool| {
        list.iter()
            .filter(url_ok)
            .filter(|e| pred(e.profile.trim()))
            .max_by_key(|e| e.is_primary)
    };
    let found = (!profile.is_empty())
        .then(|| pick(&|p| p == profile))
        .flatten()
        .or_else(|| pick(&str::is_empty))
        .or_else(|| pick(&|_| true));
    if let Some(id) = found.map(|e| e.id.trim()).filter(|id| !id.is_empty()) {
        return id.to_owned();
    }
    let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let seg = rest.split('/').next().unwrap_or("");
    let fb = unique_connection_id(if seg.is_empty() { &url } else { seg }, list);
    if fb.trim().is_empty() {
        LOCAL_CONNECTION_ID.to_owned()
    } else {
        fb
    }
}
/// Updates `ws.connection_id` from `upstream`'s store for `conn`.
pub(crate) fn sync_connection_id(
    ws: &mut LoadedWorkspace,
    upstream: &GatewayPortalUpstream,
    conn: &Connection,
) {
    let id = crate::ssh_machine::connection_id(upstream, conn);
    ws.connection_id = id.clone();
    ws.overview.active_connection_id = Some(id);
}
/// Syncs `ConnectionStore` (when `persist_store` is true) and refreshes `ws.connection_id`.
pub(crate) fn sync_online_connection_store(
    ws: &mut WingsWorkspace,
    conn: &Connection,
    persist_store: bool,
) {
    if persist_store {
        ws.secondary
            .upstream()
            .with_store(|cs| crate::upstream::connection_store::sync_online(cs, conn));
    }
    sync_connection_id(&mut ws.workspace, ws.secondary.upstream(), conn);
    ws.sync_secondary_context();
}
/// Extracts trimmed `(cwd, branch, server_version)` for `build_live_status_bar`.
pub(crate) fn tab_status_fields(
    tab: Option<&Tab>,
) -> (Option<String>, Option<String>, Option<String>) {
    let cwd = tab
        .and_then(|t| trim_owned(t.chat.cwd.as_deref()))
        .or_else(|| {
            tab.and_then(|t| trim_owned(t.draft_directory.as_ref().map(|d| d.path.as_str())))
        });
    let branch = tab.and_then(|t| trim_owned(t.chat.branch.as_deref()));
    let ver = tab.and_then(|t| clean_version(t.chat.server_version.as_deref()));
    (cwd, branch, ver)
}
/// Clears cached/in-flight link previews and active hover state on `ws`.
pub(crate) fn clear_transcript_previews(ws: &mut LoadedWorkspace) {
    let t = &mut ws.transcript;
    t.pr_previews.clear();
    t.linear_previews.clear();
    t.pr_loading.clear();
    t.linear_loading.clear();
    t.clear_hover();
}
/// Advances `connection_generation`, canceling pending auth and clearing fetch/preview state.
pub(crate) fn bump_connection_generation(ws: &mut WingsWorkspace) -> u64 {
    ws.live.connection_generation = ws.live.connection_generation.wrapping_add(1);
    // Retire child handles before a new connection can reuse the same view IDs.
    crate::workspace::chat_host::clear_splits(ws);
    // Retained row callbacks can arrive before the next client projection.
    ws.workspace.sidebar.row_actions.generation = ws.live.connection_generation;
    ws.live.appearances_in_flight = false;
    ws.live.server_version_in_flight = false;
    ws.live.fetched_profiles.clear();
    ws.live.in_flight_pr.clear();
    ws.live.in_flight_linear.clear();
    ws.live.dirty_refresh.session_meta.clear();
    ws.live.dirty_refresh.fetched_cross_profile_pins = false;
    ws.live.display_status.clear();
    let _ = ws.subagent_hover.clear();
    ws.secondary.upstream().cancel_pending_connect();
    ra::system_resources_poll::abort_for_proxy(&ws.live.http_client);
    crate::live_rest::clear_link_preview_cache();
    clear_transcript_previews(&mut ws.workspace);
    ws.live.connection_generation
}
/// Resets offline connection metadata on `ws` before/without `project_client`.
pub(crate) fn reset_offline_workspace(ws: &mut LoadedWorkspace, clear_connection: bool) {
    (ws.is_online, ws.overview.avatar_override) = (false, None);
    (ws.overview.screen_thumbnail, ws.composer.editing_message) = (None, None);
    ws.sidebar.host_status = HostConnectionState::Disconnected;
    ws.sidebar.fleet_groups.clear();
    ws.transcript.attachment_images.clear();
    clear_transcript_previews(ws);
    if clear_connection {
        ws.connection_id = LOCAL_CONNECTION_ID.to_owned();
        ws.overview.active_connection_id = Some(LOCAL_CONNECTION_ID.to_owned());
    }
}
#[path = "route_allowance_glue.rs"]
pub(crate) mod ra;
pub(crate) use ra::{apply_live_status_bar, status_tick_interval, version_status};
/// Returns `1 s` while a status-bar timer chip is visible, the transcript is
/// busy or carrying wait-row state, or the expanded subagents section has
/// items; otherwise delegates to [`status_tick_interval`].
pub(crate) fn status_tick_interval_for(shell: &ShellState, ws: &LoadedWorkspace) -> Duration {
    if ws.transcript.busy
        || !ws.transcript.wait.is_idle()
        || (ws.composer.subagents.expanded && ws.composer.subagents.count() > 0)
    {
        return Duration::from_secs(1);
    }
    status_tick_interval(shell)
}
/// Reads the selected tab's cleaned `server_version`, ignoring `"unknown"`.
pub(crate) fn tab_server_version(client: &Client) -> Option<String> {
    client
        .tabs
        .get(client.selected)
        .and_then(|t| clean_version(t.chat.server_version.as_deref()))
}
/// Resolves the active git branch, preferring `tab.chat.branch` over cached project sessions.
pub(crate) fn resolve_active_branch(
    tab: &Tab,
    session_id: Option<&str>,
    live: &LiveState,
) -> Option<String> {
    trim_owned(tab.chat.branch.as_deref()).or_else(|| {
        session_id.and_then(|sid| {
            let recent = live.dirty_refresh.session_meta.for_profile(&tab.profile);
            live.cached_project_sessions
                .iter()
                .filter(|((prof, _), _)| prof == &tab.profile)
                .flat_map(|(_, rows)| rows)
                .chain(recent)
                .find(|r| r.id == sid)
                .and_then(|r| trim_owned(r.git_branch.as_deref()))
        })
    })
}
fn is_shape_kind(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| k.trim().eq_ignore_ascii_case("shape"))
}
/// Parses a `profiles.get_asset` reply into a bounded raster `data:image/*;base64,` URL.
pub(crate) fn parse_avatar_asset_reply(value: &Value) -> Option<String> {
    let data = (value["found"].as_bool() == Some(true))
        .then(|| value["data"].as_str())??
        .trim();
    if data.len() > MAX_AVATAR_DATA_URL_BYTES || data.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let (h, b) = data.split_once(',')?;
    let mime_ok = h.len() <= 22
        && h.to_ascii_lowercase()
            .strip_prefix("data:image/")
            .and_then(|s| s.strip_suffix(";base64"))
            .is_some_and(|m| matches!(m, "png" | "jpeg" | "jpg" | "webp" | "gif"));
    (mime_ok && !b.is_empty() && !b.bytes().any(|c| c.is_ascii_whitespace())).then(|| data.into())
}
fn mirror_asset(apps: &mut HashMap<String, ProfileAppearance>, name: &str, url: &str) {
    if apps
        .get(name)
        .is_none_or(|e| e.image.as_deref() != Some(url))
    {
        apps.entry(name.into()).or_default().image = Some(url.into());
    }
}
/// Stores a fetched avatar asset (bounded to [`MAX_CACHED_AVATAR_ASSETS`]) and mirrors it.
pub(crate) fn record_avatar_asset(live: &mut LiveState, name: String, data_url: String) {
    let m = &mut live.cached_avatar_assets;
    if m.contains_key(&name) || m.len() < MAX_CACHED_AVATAR_ASSETS {
        mirror_asset(&mut live.cached_appearances, &name, &data_url);
        m.insert(name, Some(data_url));
    }
}
/// Re-overlays cached `profiles.get_asset` photos onto `cached_appearances`.
pub(crate) fn reapply_cached_avatar_assets(live: &mut LiveState) {
    for (name, asset) in &live.cached_avatar_assets {
        if let Some(url) = asset.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            mirror_asset(&mut live.cached_appearances, name, url);
        }
    }
}
/// Selects sorted, deduplicated profile names eligible for `profiles.get_asset`.
pub(crate) fn collect_missing_avatar_profiles(c: &Client, live: &LiveState) -> Vec<String> {
    let seen = &live.cached_avatar_assets;
    let cap = MAX_CACHED_AVATAR_ASSETS.saturating_sub(seen.len());
    if cap == 0 {
        return Vec::new();
    }
    let mut names = Vec::new();
    let mut add = |raw: &str, has: bool| {
        let t = raw.trim();
        if has && !t.is_empty() && !seen.contains_key(t) {
            names.push(t.to_owned());
        }
    };
    c.profile_appearances()
        .iter()
        .for_each(|(n, a)| add(n, a.has_avatar));
    c.roster_rows
        .iter()
        .for_each(|r| add(&r.name, r.has_avatar));
    names.sort();
    names.dedup();
    names.retain(|n| {
        let k = live
            .cached_appearances
            .get(n)
            .and_then(|x| x.image_kind.as_deref());
        let k2 = c
            .profile_appearance(n)
            .and_then(|x| x.image_kind.as_deref());
        !is_shape_kind(k.or(k2)) && profile_avatar_asset_params(n).is_some()
    });
    names.truncate(cap);
    names
}
/// Sends one-shot `profiles.get_asset` RPCs for uncached `has_avatar` profiles (max 32).
pub(crate) fn fetch_missing_avatar_assets(
    ws: &mut WingsWorkspace,
    win: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let pending = collect_missing_avatar_profiles(&cx.global::<ProtocolClientGlobal>().0, &ws.live);
    let generation = ws.live.connection_generation;
    for name in pending {
        let Some(params) = profile_avatar_asset_params(&name) else {
            continue;
        };
        ws.live.cached_avatar_assets.insert(name.clone(), None);
        let rx = cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.agent_rpc(None, "profiles.get_asset", params)
        });
        cx.spawn_in(win, async move |weak, cx| {
            if let Ok(Ok(val)) = rx.recv().await
                && let Some(url) = parse_avatar_asset_reply(&val)
            {
                let _ = weak.update_in(cx, |this, win, cx| {
                    if !this.is_stale_conn(generation) {
                        record_avatar_asset(&mut this.live, name, url);
                        this.sync_from_client(win, cx);
                    }
                });
            }
        })
        .detach();
    }
}
/// Builds a sidebar [`AgentAvatarSpec`] from appearance metadata, roster row, and cached asset.
pub(crate) fn build_agent_avatar_spec(
    app: Option<&ProfileAppearance>,
    row: Option<&RosterAgent>,
    asset: Option<&str>,
) -> AgentAvatarSpec {
    let icon_name = app.and_then(|a| trim_owned(a.shape.as_deref()));
    let color_key = app
        .and_then(|a| trim_owned(a.color.as_deref()))
        .or_else(|| row.and_then(|r| trim_owned(r.color.as_deref())));
    let image_url = if is_shape_kind(app.and_then(|a| a.image_kind.as_deref())) {
        None
    } else {
        trim_owned(asset).or_else(|| app.and_then(|a| trim_owned(a.image.as_deref())))
    };
    AgentAvatarSpec {
        icon_name,
        color_key,
        image_url,
        ..Default::default()
    }
}
fn merge_app(
    c: Option<&ProfileAppearance>,
    w: Option<&AgentAppearance>,
) -> Option<ProfileAppearance> {
    let Some(w) = w else {
        return c.cloned();
    };
    let pick = |a: Option<&String>, b: &Option<String>| a.or(b.as_ref()).cloned();
    Some(ProfileAppearance {
        color: pick(c.and_then(|x| x.color.as_ref()), &w.color),
        shape: pick(c.and_then(|x| x.shape.as_ref()), &w.avatar_mask),
        image_kind: pick(c.and_then(|x| x.image_kind.as_ref()), &w.image_kind),
        image: pick(c.and_then(|x| x.image.as_ref()), &w.avatar_url),
        has_avatar: w.has_avatar || c.is_some_and(|x| x.has_avatar),
    })
}
/// Populates `sidebar.agent_avatars` for every live agent card (merging WS beneath REST),
/// preferring `assets` over inline `appearance.image`.
pub(crate) fn sync_live_agent_avatars_with_assets(
    sb: &mut SidebarState,
    apps: &HashMap<String, ProfileAppearance>,
    assets: &HashMap<String, Option<String>>,
    c: &Client,
    roster: &[RosterAgent],
) {
    sb.agent_avatars.clear();
    for agent in &sb.agents {
        let p = agent.profile.as_str();
        let merged = merge_app(apps.get(p), c.profile_appearance(p));
        let asset = assets.get(p).and_then(Option::as_deref);
        let row = c
            .roster_rows
            .iter()
            .chain(roster)
            .find(|r| r.name.trim() == p);
        let spec = build_agent_avatar_spec(merged.as_ref(), row, asset);
        sb.agent_avatars.insert(agent.profile.clone(), spec);
    }
}
/// Bundled optional REST sidecar reads fetched on a background worker thread.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct SidecarBatch {
    pub(super) profile: String,
    routines: Option<Vec<RoutineRowModel>>,
    pinned: Option<HashSet<String>>,
    pub(super) sessions: Option<Vec<SidebarSession>>,
    appearances: Option<HashMap<String, ProfileAppearance>>,
    profile_usage: Option<HashMap<String, usize>>,
    cross_profile_pinned: Option<Vec<(String, Vec<SidebarSession>)>>,
}
#[cfg(test)]
pub(crate) fn fetch_sidecar_batch(
    http: &HttpProxyClient,
    profile: String,
    need_apps: bool,
    need_usage: bool,
) -> SidecarBatch {
    let (pinned, sessions) = sss::fetch_sessions_parsed(http, &profile).unzip();
    let (profile_usage, cross_profile_pinned) = if need_usage {
        super::pinned::fetch_sidebar_usage_and_pinned(http, &profile)
    } else {
        (None, None)
    };
    SidecarBatch {
        routines: fetch_routines(http, &profile).ok(),
        pinned,
        sessions,
        appearances: need_apps
            .then(|| fetch_profile_appearances(http).ok())
            .flatten(),
        profile_usage,
        cross_profile_pinned,
        profile,
    }
}
#[cfg(test)]
pub(crate) fn apply_sidecar_batch(live: &mut LiveState, batch: SidecarBatch) {
    if let Some(r) = batch.routines {
        live.cached_routines.insert(batch.profile.clone(), r);
    }
    if let Some(m) = batch.sessions {
        live.dirty_refresh.session_meta.replace(&batch.profile, m);
    }
    if let Some(s) = batch.pinned {
        live.cached_pinned.insert(batch.profile.clone(), s);
    }
    if let Some(map) = batch.appearances {
        live.cached_appearances = map;
        live.fetched_appearances = true;
        reapply_cached_avatar_assets(live);
    }
    if let Some(pins) = batch.cross_profile_pinned {
        live.dirty_refresh.fetched_cross_profile_pins = true;
        let u = batch.profile_usage.as_ref();
        super::pinned::apply_cross_profile_pinned(live, &batch.profile, pins, u);
    }
    if let Some(usage) = batch.profile_usage {
        live.dirty_refresh.fetched_cross_profile_pins = true;
        live.cached_profile_usage = usage;
    }
}
/// Minimum interval between dirty-flag-triggered refreshes for the same profile.
#[cfg(test)]
pub(crate) const DIRTY_REFRESH_DEBOUNCE: Duration = Duration::from_secs(1);
/// Per-profile timestamps gating `sessions.changed` and sidecar dirty-flag refreshes,
/// plus owning session IDs for currently displayed session-scoped gateway toasts.
#[derive(Default)]
pub(crate) struct DirtyRefresh {
    sessions: HashMap<String, Instant>,
    sidecars: HashMap<String, Instant>,
    gw_toast_owners: HashMap<String, String>,
    pub(crate) session_meta: sss::SessionMetadataCache,
    pub(crate) fetched_cross_profile_pins: bool,
}
impl DirtyRefresh {
    /// Clears reconnect fetch/debounce gates, and `session_meta` unless `keep_meta`.
    pub(crate) fn clear_for(&mut self, keep_meta: bool) {
        self.sessions.clear();
        self.sidecars.clear();
        self.gw_toast_owners.clear();
        self.fetched_cross_profile_pins = false;
        if !keep_meta {
            self.session_meta.clear();
        }
    }
}
/// Drains pending `sessions.changed`, `cron.changed`, `projects.changed`,
/// gateway notification events, and `skin.changed` updates on the active online slot.
/// Dirty flags arriving inside [`DIRTY_REFRESH_DEBOUNCE`] remain set for the next tick;
/// notifications and built-in skin updates drain immediately.
pub(crate) fn drain_dirty_changes(
    ws: &mut WingsWorkspace,
    sidecars_just_fetched: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    drain_dirty_changes_at(ws, sidecars_just_fetched, Instant::now(), window, cx);
}
pub(crate) fn drain_dirty_changes_at(
    ws: &mut WingsWorkspace,
    sidecars_just_fetched: bool,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    ra::system_resources_poll::sync_at(ws, now, window, cx);
    if !ws.is_live_mode()
        || ws.live.last_phase != Some(Phase::Online)
        || !cx.has_global::<ProtocolClientGlobal>()
    {
        return;
    }
    let (notifications, pending_skin, tab_ids) =
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            let c = &mut g.0;
            if c.phase != Phase::Online {
                return (Vec::new(), None, Vec::new());
            }
            let notifications = c.take_notification_events();
            // Another machine's switch is not about the look of this one.
            let here = wings_protocol::remote_owner::decode(c.profile()).is_none();
            let pending_skin = c.take_pending_skin_change().filter(|_| here);
            let tab_ids = if notifications.is_empty() {
                Vec::new()
            } else {
                selected_tab_session_ids(c)
            };
            (notifications, pending_skin, tab_ids)
        });
    crate::update_notices::sync(ws, cx);
    crate::backend_warnings::sync(ws, cx);
    crate::chat_notices::sync(ws, cx);
    crate::toast_ttl::apply(ws, notifications, &tab_ids, cx, apply_notification_events);
    if let Some(change) = pending_skin {
        match change {
            PendingSkinChange::Builtin(slug) => ws.apply_skin(slug, cx),
            PendingSkinChange::Custom { name, colors } => {
                let palette = CustomSkinPalette::from_lookup(|k| colors.get(k).map(String::as_str));
                ws.apply_custom_skin(&name, palette, cx);
            }
        }
        ws.secondary.sync_theme(ws.theme, cx);
        crate::theme_glue::commit(ws, cx);
    }
    let visible = window.is_visible();
    crate::live_client::sync::rest::drain_network_dirty_at(
        ws,
        sidecars_just_fetched,
        visible,
        now,
        None,
        window,
        cx,
    );
    let _ = ws.drain_group_changes(visible, cx);
}
fn selected_tab_session_ids(c: &Client) -> Vec<String> {
    let Some(tab) = c.tabs.get(c.selected).filter(|t| {
        let p = t.profile.trim();
        (if p.is_empty() { "default" } else { p }) == c.profile()
    }) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for raw in [tab.chat.stored.as_str(), tab.chat.id.as_str()] {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !ids.iter().any(|s| s == trimmed) {
            ids.push(trimmed.to_owned());
        }
    }
    ids
}
fn session_matches_active(sid: &str, tab_ids: &[String], workspace_active: Option<&str>) -> bool {
    if tab_ids.is_empty() {
        workspace_active == Some(sid)
    } else {
        tab_ids.iter().any(|id| id == sid)
    }
}
const fn map_notification_tone(tone: NotificationTone) -> ToastTone {
    match tone {
        NotificationTone::Info => ToastTone::Neutral,
        NotificationTone::Success => ToastTone::Success,
        NotificationTone::Warn => ToastTone::Warning,
        NotificationTone::Error => ToastTone::Danger,
    }
}
fn apply_notification_events(
    ws: &mut WingsWorkspace,
    events: Vec<NotificationEvent>,
    tab_ids: &[String],
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let (card_token, active_secret) = (ws.active_card_token(cx), ws.secondary.active_secret());
    let secrets = [card_token.as_str(), active_secret.as_str()];
    let (mut changed, owners) = (false, &mut ws.live.dirty_refresh.gw_toast_owners);
    owners.retain(|id, _| ws.shell.toasts.iter().any(|t| t.id == *id));
    for event in events {
        match event {
            NotificationEvent::Show {
                id,
                title,
                message,
                tone,
                duration_ms: _,
                session_id,
            } => {
                let active = ws.workspace.active_session_id.as_deref();
                if session_id
                    .as_deref()
                    .is_some_and(|sid| !session_matches_active(sid, tab_ids, active))
                {
                    continue;
                }
                let clean_title = sanitize_error_message(&title, &secrets);
                if clean_title.is_empty() {
                    continue;
                }
                let clean_message = message
                    .as_deref()
                    .map(|m| sanitize_error_message(m, &secrets))
                    .filter(|m| !m.is_empty());
                let toast_id = match id {
                    Some(raw) => format!("{GW_TOAST_PREFIX}{raw}"),
                    None => {
                        let seq = ws.next_toast_id;
                        ws.next_toast_id += 1;
                        format!("{GW_TOAST_PREFIX}anon-{seq}")
                    }
                };
                if let Some(sid) = session_id {
                    owners.insert(toast_id.clone(), sid);
                } else {
                    owners.remove(&toast_id);
                }
                let mut toast = ToastItem::new(toast_id, clean_title, map_notification_tone(tone));
                toast.message = clean_message;
                ws.shell.push_toast(toast);
                changed = true;
            }
            NotificationEvent::Clear { id, session_id } => {
                let toast_id = format!("{GW_TOAST_PREFIX}{id}");
                let allow = match session_id.as_deref() {
                    None => true,
                    Some(sid) => owners.get(&toast_id).is_some_and(|owner| owner == sid),
                };
                if allow {
                    owners.remove(&toast_id);
                    changed |= ws.shell.dismiss_toast(&toast_id);
                }
            }
        }
    }
    changed
}
type RecoveryCache = Option<(u64, String)>;
fn recovery_key(generation: u64, c: &Client) -> u64 {
    static STATE: OnceLock<RandomState> = OnceLock::new();
    let r = c.recovery.reason.as_bytes();
    let k = (generation, c.profile(), c.gateway_url(), r.len(), r);
    STATE.get_or_init(RandomState::new).hash_one(k)
}
fn resolve_recovery(cache: &mut RecoveryCache, g: u64, c: &Client, s: [&str; 2]) -> Option<String> {
    if c.phase != Phase::Lost || c.recovery.reason.trim().is_empty() {
        *cache = None;
        return None;
    }
    let key = recovery_key(g, c);
    let all = [s[0], s[1], c.mail_account().map_or("", |m| &m.token)];
    if let Some((ck, cur)) = cache.as_mut()
        && *ck == key
    {
        if all.iter().any(|x| !x.trim().is_empty()) {
            *cur = sanitize_error_message(cur, &all);
        }
        if !cur.is_empty() {
            return Some(cur.clone());
        }
        *cache = None;
        return None;
    }
    let clean = sanitize_error_message(&c.recovery.reason, &all);
    *cache = (!clean.is_empty()).then(|| (key, clean.clone()));
    (!clean.is_empty()).then_some(clean)
}
/// Caches and returns the sanitized `Phase::Lost` disconnect error (or generic fallback).
pub(crate) fn lost_connect_error(l: &mut LiveState, c: &Client, s: [&str; 2]) -> Option<String> {
    let clean = resolve_recovery(&mut l.cached_recovery_reason, l.connection_generation, c, s);
    let fb = if c.recovery.retryable {
        wings_i18n::generated::strings::COMPOSER_PLACEHOLDER_RECONNECTING
    } else {
        "Disconnected from gateway."
    };
    (c.phase == Phase::Lost).then(|| clean.unwrap_or_else(|| fb.into()))
}
/// Returns (and caches) the sanitized `Phase::Lost` banner without storing raw secrets.
pub(crate) fn cached_recovery_banner(c: &Client, live: &mut LiveState) -> Option<String> {
    let ct = c
        .profile_rest_account()
        .map_or_else(String::new, |a| a.token);
    let guard = live.http_client.read().unwrap_or_else(|e| e.into_inner());
    let ht = guard.as_ref().map_or("", |h| h.connection().token.as_str());
    let g = live.connection_generation;
    resolve_recovery(&mut live.cached_recovery_reason, g, c, [&ct, ht])
}
thread_local! { static ROSTER_REASON: RefCell<Option<String>> = const { RefCell::new(None) }; }
struct RosterReasonGuard(Option<String>);
impl Drop for RosterReasonGuard {
    fn drop(&mut self) {
        let _ = ROSTER_REASON.try_with(|c| c.replace(self.0.take()));
    }
}
/// Syncs the roster snapshot while feeding the cached sanitized `Phase::Lost` reason.
pub(crate) fn sync_roster_snapshot(
    ws: &mut WingsWorkspace,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let lost = ws.live.last_phase == Some(Phase::Lost);
    let cached = lost.then(|| ws.live.cached_recovery_reason.as_ref().map(|x| x.1.clone()));
    let _g = RosterReasonGuard(ROSTER_REASON.with(|c| c.replace(cached.flatten())));
    ws.sync_roster_snapshot(w, cx);
}
/// Returns the sanitized `Phase::Lost` reason for `build_roster_snapshot_for`.
pub(crate) fn roster_recovery_reason(c: &Client) -> String {
    if let Some(s) = ROSTER_REASON.with(|cell| cell.borrow().clone()) {
        return s;
    }
    let m = c.mail_account().map_or("", |m| m.token.as_str());
    sanitize_error_message(&c.recovery.reason, &[m])
}
fn trim_owned(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    (!s.is_empty()).then(|| s.to_owned())
}
fn clean_version(raw: Option<&str>) -> Option<String> {
    trim_owned(raw).filter(|s| !s.eq_ignore_ascii_case("unknown"))
}
#[cfg(test)]
use super::pinned::parse_profile_usage;
#[cfg(test)]
use wings_shell::model::StatusBarModel;
#[cfg(test)]
#[path = "live_project_gen_tests.rs"]
mod gen_tests;
#[cfg(test)]
#[path = "live_project_glue_tests.rs"]
mod tests;
