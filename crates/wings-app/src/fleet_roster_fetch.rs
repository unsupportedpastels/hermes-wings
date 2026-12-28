//! Host-side concurrent multi-machine fleet roster enumerator.
//!
//! Reads non-secret connection metadata from `ConnectionStore` and resolves
//! tokens strictly on the host via `load_token_in` (only when
//! `allow_keychain && !os_keychain_denied()`). Tokens and auth headers are
//! never logged or stored in `RosterSourceInput` or `FleetRoster`, and
//! deferred connections (`ssh`, or `local` while primary is remote) are never
//! dialed or spawned during enumeration.
use crate::connect_card::sanitize_error_message;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::{ProfileAppearance, gateway_bridge_mode, redact_display_url};
use crate::live_project::cache;
use crate::live_rest::shared_runtime;
use crate::upstream::GatewayPortalUpstream as Up;
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use gpui::{Context, EntityId, Window};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Phase, mentions::RosterAgent};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::fleet_roster::{
    CONNECT_ON_DEMAND, DEFAULT_PROFILE, FleetRoster, LOCAL_CONNECTION_ID as LOCAL_ID,
    LOCAL_CONNECTION_LABEL as LOCAL_LABEL, RosterProfileInput, RosterSourceInput,
    build_fleet_roster,
};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};
use wings_webview::guards::real_web_view_denied;
#[path = "fleet_sidebar_glue.rs"]
pub(crate) mod fleet_sidebar_glue;
#[path = "fleet_roster_hydrate.rs"]
pub(crate) mod hydrate;
use fleet_sidebar_glue::fleet_machines;
use hydrate::{
    first_str, is_loopback_http, race_cancel, sanitize_err, trim_opt, trim_or, trim_slice,
};
const MAX_SECONDARY: usize = 16;
const MAX_CONCURRENT_PROBES: usize = 4;
const FETCH_TIMEOUT: Duration = Duration::from_secs(4);
const FRESH_TTL: Duration = Duration::from_secs(60);
const PARTIAL_TTL: Duration = Duration::from_secs(5);
const STATUS_PATH: &str = "/api/status";
const PROFILES_PATH: &str = "/api/profiles";
type CancelRx = watch::Receiver<bool>;
type CancelTx = watch::Sender<bool>;
type InFlightKey = (std::thread::ThreadId, EntityId);
type InFlightMap = HashMap<InFlightKey, (u64, CancelTx)>;
type ProbeJob = (usize, SavedConnection, String, bool, String);
fn flight_key(id: EntityId) -> InFlightKey {
    (std::thread::current().id(), id)
}
fn with_in_flight<R>(f: impl FnOnce(&mut InFlightMap) -> R) -> R {
    static MAP: OnceLock<Mutex<InFlightMap>> = OnceLock::new();
    let m = MAP.get_or_init(|| Mutex::new(HashMap::new()));
    f(&mut m.lock().unwrap_or_else(|p| p.into_inner()))
}
fn begin_in_flight(id: EntityId, gen_id: u64) -> (CancelTx, CancelRx) {
    let ((tx, rx), k) = (watch::channel(false), flight_key(id));
    if let Some((_, p)) = with_in_flight(|g| g.insert(k, (gen_id, tx.clone()))) {
        let _ = p.send_replace(true);
    }
    (tx, rx)
}
fn cancel_in_flight_if(id: EntityId, pred: impl FnOnce(u64) -> bool) -> bool {
    let k = flight_key(id);
    let hit = with_in_flight(|g| {
        g.get(&k)
            .is_some_and(|(c, _)| pred(*c))
            .then(|| g.remove(&k))
            .flatten()
    });
    if let Some((_, prev)) = hit {
        let _ = prev.send_replace(true);
        return true;
    }
    false
}
fn remove_if_same(k: InFlightKey, tx: &CancelTx) -> bool {
    with_in_flight(|g| {
        g.get(&k)
            .is_some_and(|(_, t)| t.same_channel(tx))
            .then(|| g.remove(&k))
            .is_some()
    })
}
struct InFlightGuard(InFlightKey, CancelTx);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let _ = self.1.send_replace(true);
        let _ = remove_if_same(self.0, &self.1);
    }
}
/// Builds the active machine's [`RosterSourceInput`] from `client.roster_rows`
/// and `client.profile_appearances()`, matching `build_roster_snapshot_for`.
pub(crate) fn primary_source_from_client(
    client: &Client,
    conn_id: &str,
    label: &str,
    kind: &str,
    reachable: bool,
    install_id: Option<&str>,
    secrets: &[&str],
) -> RosterSourceInput {
    let apps = client.profile_appearances();
    let profiles = collect_primary_roster(client, reachable)
        .iter()
        .map(|r| {
            let (p, a) = (r.name.trim().to_owned(), apps.get(r.name.trim()));
            let mut it = RosterProfileInput::from_profile(p);
            (it.display_name, it.title) = (trim_opt(&r.display_name), trim_opt(r.title_text()));
            it.display_name_from_machine = r.display_name_from_machine;
            it.has_avatar = r.has_avatar || a.is_some_and(|x| x.has_avatar);
            let col = a.and_then(|x| x.color.as_deref()).or(r.color.as_deref());
            it.color = col.and_then(trim_opt);
            it.shape = a.and_then(|x| x.avatar_mask.as_deref()).and_then(trim_opt);
            it.image_kind = a.and_then(|x| x.image_kind.as_deref()).and_then(trim_opt);
            it
        })
        .collect();
    let error = (!reachable && client.phase == Phase::Lost)
        .then(|| sanitize_error_message(&client.recovery.reason, secrets))
        .filter(|s| !s.is_empty());
    let mut src = RosterSourceInput {
        connection_id: conn_id.into(),
        connection_kind: kind.into(),
        connection_label: label.into(),
        install_id: install_id.and_then(trim_opt),
        reachable,
        ..Default::default()
    };
    (src.error, src.profiles) = (error, profiles);
    src
}
/// Returns `true` for connections skipped during enumeration (`ssh`, or
/// `local` when `primary_is_remote`).
pub(crate) fn is_deferred_connection(entry: &SavedConnection, primary_is_remote: bool) -> bool {
    let k = entry.kind.trim();
    let is_local = k.eq_ignore_ascii_case("local")
        || (k.is_empty() && entry.id.trim().eq_ignore_ascii_case(LOCAL_ID));
    k.eq_ignore_ascii_case("ssh") || (primary_is_remote && is_local)
}
fn is_primary_remote(primary: &RosterSourceInput, purl: &str) -> bool {
    gateway_bridge_mode(trim_slice(purl)) != "local"
        || matches!(
            primary.connection_kind.trim().to_ascii_lowercase().as_str(),
            "remote" | "cloud" | "ssh"
        )
}
/// Extracts `install_id` (or `installId`) from a `GET /api/status` body.
pub(crate) fn parse_status_install_id(body: &Value) -> Option<String> {
    first_str(&[body.get("install_id"), body.get("installId")])
        .filter(|s| !s.chars().any(char::is_control))
}
/// Extracts credential-free [`RosterProfileInput`] rows from `GET /api/profiles`.
pub(crate) fn parse_fleet_profiles(body: &Value) -> Vec<RosterProfileInput> {
    let items = body
        .as_array()
        .or_else(|| body.get("profiles").and_then(Value::as_array))
        .map_or(&[][..], Vec::as_slice);
    let (mut seen, mut out) = (HashSet::with_capacity(items.len()), Vec::new());
    for entry in items {
        if let Some(it) = parse_profile_entry(entry)
            && seen.insert(it.profile.clone())
        {
            out.push(it);
        }
    }
    out
}
/// Enumerates `primary` and up to 16 non-primary saved connections into a
/// deduplicated [`FleetRoster`] (zero network calls when no other exists).
pub(crate) fn enumerate_fleet_roster(
    p: RosterSourceInput,
    pid: &str,
    purl: &str,
    saved: &[SavedConnection],
    allow_keychain: bool,
) -> FleetRoster {
    enumerate_in(p, pid, purl, saved, allow_keychain, None)
}
struct ProbeCfg<'a>(Option<HttpProxyClient>, Duration, &'a CancelRx);
fn enumerate_in(
    primary: RosterSourceInput,
    pid: &str,
    purl: &str,
    saved: &[SavedConnection],
    allow_kc: bool,
    cdir: Option<&Path>,
) -> FleetRoster {
    let (_tx, rx) = watch::channel(false);
    let cfg = ProbeCfg(None, FETCH_TIMEOUT, &rx);
    enumerate_with_cfg(primary.clone(), (pid, purl), saved, (allow_kc, cdir), cfg)
        .unwrap_or_else(|| build_fleet_roster(&[primary], pid))
}
fn enumerate_with_cfg(
    primary: RosterSourceInput,
    ids: (&str, &str),
    saved: &[SavedConnection],
    kc: (bool, Option<&Path>),
    cfg: ProbeCfg<'_>,
) -> Option<FleetRoster> {
    enumerate_with_tokens(primary, ids, saved, kc, cfg).map(|(r, _)| r)
}
fn enumerate_with_tokens(
    mut primary: RosterSourceInput,
    (pid, purl): (&str, &str),
    saved: &[SavedConnection],
    (allow_kc, cdir): (bool, Option<&Path>),
    cfg: ProbeCfg<'_>,
) -> Option<(FleetRoster, HashMap<String, String>)> {
    let others = secondary_entries(saved, pid);
    let (remote, isolated) = (
        is_primary_remote(&primary, purl),
        os_keychain_denied() || real_web_view_denied(),
    );
    let mut all = Vec::with_capacity(1 + others.len());
    all.push(primary.clone());
    all.resize_with(1 + others.len(), RosterSourceInput::default);
    let (mut pending, mut tokens) = (Vec::new(), HashMap::new());
    for (idx, e) in others.into_iter().enumerate() {
        if *cfg.2.borrow() {
            return None;
        }
        let url = e.url.trim();
        if is_deferred_connection(e, remote) || url.is_empty() {
            let mut s = base_source(e);
            (s.deferred, s.error) = (true, Some(CONNECT_ON_DEMAND.into()));
            if e.kind.trim().eq_ignore_ascii_case("ssh") {
                s.profiles = vec![RosterProfileInput::from_profile(DEFAULT_PROFILE)];
            }
            all[1 + idx] = s;
        } else if isolated && !is_loopback_http(url) {
            all[1 + idx] = failed_source(e, "network blocked in isolated mode");
        } else {
            let oauth = e.kind.trim().eq_ignore_ascii_case("cloud")
                || e.auth_mode.trim().eq_ignore_ascii_case("oauth");
            let tok = (allow_kc && !isolated)
                .then(|| load_token_in(cdir, url, oauth))
                .flatten()
                .unwrap_or_default();
            if allow_kc && !isolated {
                tokens.insert(e.id.trim().to_owned(), tok.clone());
            }
            pending.push((1 + idx, e.clone(), url.to_owned(), oauth, tok));
        }
    }
    if !pending.is_empty() {
        let Some(rt) = shared_runtime() else {
            for (slot, e, ..) in pending {
                all[slot] = failed_source(&e, "background runtime unavailable");
            }
            return Some((build_fleet_roster(&all, pid), tokens));
        };
        let (ph, to, c) = (cfg.0, cfg.1, cfg.2.clone());
        let run = move || rt.block_on(run_bounded_probes(pending, ph, to, c));
        let (p_iid, probed) = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|s| s.spawn(run).join().ok().flatten())?
        } else {
            run()?
        };
        if p_iid.is_some() {
            primary.install_id = p_iid;
            all[0] = primary;
        }
        for (slot, src) in probed {
            all[slot] = src;
        }
    }
    (!*cfg.2.borrow()).then(|| (build_fleet_roster(&all, pid), tokens))
}
enum ProbeItem {
    Primary(Option<String>),
    Secondary(usize, RosterSourceInput),
}
async fn run_bounded_probes(
    pending: Vec<ProbeJob>,
    primary_http: Option<HttpProxyClient>,
    timeout: Duration,
    cancel: CancelRx,
) -> Option<(Option<String>, Vec<(usize, RosterSourceInput)>)> {
    let (sem, mut set, expected) = (
        Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES)),
        JoinSet::new(),
        pending.len(),
    );
    for (slot, e, url, oauth, tok) in pending {
        let (ps, c) = (Arc::clone(&sem), cancel.clone());
        set.spawn(async move {
            let Ok(_p) = ps.acquire_owned().await else {
                return ProbeItem::Secondary(slot, failed_source(&e, "probe interrupted"));
            };
            let mut conn = Connection::default();
            (conn.url, conn.token, conn.oauth, conn.profile) =
                (url, tok.clone(), oauth, e.profile.trim().into());
            let src = match HttpProxyClient::new(conn) {
                Ok(cl) => match race_cancel(
                    &c,
                    tokio::time::timeout(timeout, probe_async(&e, &cl, &tok)),
                )
                .await
                {
                    Some(Ok(s)) => s,
                    Some(Err(_)) => failed_source(&e, "request timed out"),
                    None => failed_source(&e, "cancelled"),
                },
                Err(err) => failed_source(&e, &sanitize_err(&err.to_string(), &tok)),
            };
            ProbeItem::Secondary(slot, src)
        });
    }
    if let Some(http) = primary_http {
        let c = cancel.clone();
        set.spawn(async move {
            let out = race_cancel(
                &c,
                tokio::time::timeout(timeout, get_json(&http, STATUS_PATH, "")),
            )
            .await;
            ProbeItem::Primary(match out {
                Some(Ok(GetOut::Json(v))) => parse_status_install_id(&v),
                _ => None,
            })
        });
    }
    let (mut p_iid, mut out) = (None, Vec::with_capacity(expected));
    while let Some(next) = race_cancel(&cancel, set.join_next()).await {
        match next {
            Some(Ok(ProbeItem::Primary(id))) => p_iid = id,
            Some(Ok(ProbeItem::Secondary(slot, src))) => out.push((slot, src)),
            Some(Err(_)) => {}
            None => return (!*cancel.borrow()).then_some((p_iid, out)),
        }
    }
    set.abort_all();
    None
}
/// Emits `cached_fleet_roster.to_desktop_json()` when online and matching the
/// active primary, else `build_roster_snapshot_for`, and triggers a refresh.
pub(crate) fn sync_roster_snapshot(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let (snap_update, online, changed, next_key, pid) = {
        let c = &cx.global::<Pcg>().0;
        let online = c.phase == Phase::Online;
        let pid = active_primary_id(c, &ws.workspace.connection_id);
        let hit = online
            .then_some(ws.live.cached_fleet_roster.as_ref())
            .flatten()
            .filter(|r| matches_primary(r, &pid));
        let has_prev = ws.live.last_roster_snapshot.is_some();
        if let Some(r) = hit {
            let rev = ws.live.project_cache.fleet_roster_rev();
            let key = cache::fleet_roster_emit_key(rev, r, &pid);
            let snap = (!(has_prev && ws.live.project_cache.matches_roster_key(key))).then(|| {
                let mut s = r.to_desktop_json();
                hydrate::apply_cached_summaries(cx.entity_id(), &mut s, r);
                s
            });
            (snap, true, primary_profiles_changed(c, r, &pid), key, pid)
        } else {
            let cid = Some(ws.workspace.connection_id.as_str());
            let lost_err = (c.phase == Phase::Lost)
                .then(|| crate::live_project::live_project_glue::roster_recovery_reason(c));
            let key = cache::fallback_roster_emit_key(c, cid, lost_err.as_deref());
            let snap = (!(has_prev && ws.live.project_cache.matches_roster_key(key))).then(|| {
                let mut s = crate::live_project_rows::build_roster_snapshot_for(c, cid);
                if let Some(u) = c.gateway_url()
                    && let Some(l) = ws.live.host_labels.custom_for_url(u, c.profile())
                {
                    apply_snapshot_label(&mut s, &pid, &l);
                }
                s
            });
            (snap, online, false, key, pid)
        }
    };
    if cx.global::<Pcg>().0.unread_connection_id() != pid {
        cx.global_mut::<Pcg>()
            .0
            .set_unread_connection_id(Some(&pid));
    }
    let gen_now = ws.live.connection_generation;
    hydrate::cancel_in_flight(cx.entity_id(), |cur| !online || cur != gen_now);
    if cancel_in_flight_if(cx.entity_id(), |cur| !online || cur != gen_now) {
        ws.live.fleet_roster_in_flight = false;
    }
    if let Some(snap) = snap_update {
        ws.live.project_cache.record_roster_json_build();
        if ws.live.last_roster_snapshot.as_ref() != Some(&snap) {
            ws.secondary.publish_roster(&snap, cx);
            ws.live.last_roster_snapshot = Some(snap);
        }
    }
    ws.live.project_cache.set_roster_key(next_key);
    if online {
        refresh_fleet_roster_if_stale(ws, window, cx, changed);
    }
}
/// Strictly on-demand fleet refresh (60s TTL when complete, 5s when partial).
pub(crate) fn refresh_fleet_roster_if_stale(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
    force: bool,
) {
    if os_keychain_denied()
        || real_web_view_denied()
        || ws.options.state_preset.is_some()
        || ws.live.fleet_roster_in_flight
        || !ws.is_live_mode()
        || ws.connection_mode != ConnectionMode::Connected
        || !cx.has_global::<Pcg>()
    {
        return;
    }
    let load = |u: &Up| u.with_store(|s| (s.list().to_vec(), s.dir().map(Path::to_path_buf)));
    refresh_fleet_roster_if_stale_with(ws, window, cx, force, load);
}
pub(crate) fn refresh_fleet_roster_if_stale_with(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
    force: bool,
    load_store: impl FnOnce(&Up) -> (Vec<SavedConnection>, Option<PathBuf>),
) {
    let pid = active_primary_id(&cx.global::<Pcg>().0, &ws.workspace.connection_id);
    if !force && is_cache_fresh(ws, &pid) {
        return;
    }
    let (card_tok, conn_tok) = (ws.active_card_token(cx), ws.secondary.active_secret());
    let up = ws.secondary.upstream();
    let (saved, cdir) = load_store(up);
    let saved = fleet_machines::split_folded(ws, saved);
    let up = ws.secondary.upstream();
    let (purl, primary) = {
        let c = &cx.global::<Pcg>().0;
        let url = c.gateway_url().unwrap_or_default().to_owned();
        let bk = gateway_bridge_mode(trim_slice(&url));
        let entry = saved.iter().find(|e| e.id.trim() == pid);
        let kind = entry.and_then(|e| trim_slice(&e.kind)).unwrap_or(bk);
        let lbl = primary_label(entry, bk, &url);
        let (mail, on) = (
            c.mail_account().map_or("", |m| &m.token),
            c.phase == Phase::Online,
        );
        let sec = [card_tok.as_str(), conn_tok.as_str(), mail];
        let mut src = primary_source_from_client(c, &pid, &lbl, kind, on, None, &sec);
        merge_cached_appearances(&mut src.profiles, &ws.live.cached_appearances);
        (url, src)
    };
    let others = secondary_entries(&saved, &pid);
    let targets = fleet_sidebar_glue::saved_target_keys(&others);
    if others.is_empty() {
        return apply_with_targets(ws, build_fleet_roster(&[primary], &pid), &targets, cx);
    }
    let remote = is_primary_remote(&primary, &purl);
    let has_live = others
        .iter()
        .any(|e| !is_deferred_connection(e, remote) && !e.url.trim().is_empty());
    if !has_live {
        let r = match cdir.as_deref() {
            Some(d) => enumerate_in(primary, &pid, &purl, &saved, false, Some(d)),
            None => enumerate_fleet_roster(primary, &pid, &purl, &saved, false),
        };
        return apply_with_targets(ws, r, &targets, cx);
    }
    let (entity_id, gen_id, p_http) = (
        cx.entity_id(),
        ws.live.connection_generation,
        up.http_client(),
    );
    let (cancel_tx, cancel_rx) = begin_in_flight(entity_id, gen_id);
    let guard = InFlightGuard(flight_key(entity_id), cancel_tx);
    let (tx, rx) = async_channel::bounded(1);
    ws.live.fleet_roster_in_flight = true;
    let (saved_h, cdir_h) = (saved.clone(), cdir.clone());
    let res = std::thread::Builder::new()
        .name("wings-fleet-roster".into())
        .spawn(move || {
            let cfg = ProbeCfg(p_http, FETCH_TIMEOUT, &cancel_rx);
            if let Some(r) =
                enumerate_with_tokens(primary, (&pid, &purl), &saved, (true, cdir.as_deref()), cfg)
            {
                let _ = tx.send_blocking(r);
            }
        });
    if res.is_err() {
        drop(guard);
        ws.live.fleet_roster_in_flight = false;
        return;
    }
    cx.spawn_in(window, async move |weak, cx| {
        let (out, tokens) = rx
            .recv()
            .await
            .ok()
            .map_or((None, HashMap::new()), |(r, t)| (Some(r), t));
        let _ = weak.update_in(cx, |this, win, cx| {
            let applied = finish_fetch_with_targets(this, gen_id, guard, out, &targets, cx);
            if applied && let Some(r) = this.live.cached_fleet_roster.clone() {
                hydrate::schedule_hydrate(win, gen_id, &r, &saved_h, cdir_h, tokens, cx);
            }
        });
    })
    .detach();
}
#[cfg(test)]
fn finish_fetch(
    ws: &mut WingsWorkspace,
    gen_id: u64,
    guard: InFlightGuard,
    out: Option<FleetRoster>,
    cx: &mut Context<WingsWorkspace>,
) {
    let _ = finish_fetch_with_targets(ws, gen_id, guard, out, &HashMap::new(), cx);
}
fn finish_fetch_with_targets(
    ws: &mut WingsWorkspace,
    gen_id: u64,
    guard: InFlightGuard,
    out: Option<FleetRoster>,
    targets: &fleet_sidebar_glue::TargetKeyMap,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let (cancelled, is_cur) = (*guard.1.borrow(), remove_if_same(guard.0, &guard.1));
    drop(guard);
    if ws.live.connection_generation == gen_id && is_cur {
        ws.live.fleet_roster_in_flight = false;
    }
    if !cancelled
        && is_cur
        && !ws.is_stale_conn(gen_id)
        && cx.has_global::<Pcg>()
        && let Some(roster) = out
    {
        let cur = active_primary_id(&cx.global::<Pcg>().0, &ws.workspace.connection_id);
        if matches_primary(&roster, &cur) {
            apply_with_targets(ws, roster, targets, cx);
            return true;
        }
    }
    false
}
#[cfg(test)]
pub(crate) fn apply_fleet_roster(
    ws: &mut WingsWorkspace,
    r: FleetRoster,
    cx: &mut Context<WingsWorkspace>,
) {
    apply_with_targets(ws, r, &HashMap::new(), cx);
}
fn apply_with_targets(
    ws: &mut WingsWorkspace,
    r: FleetRoster,
    targets: &fleet_sidebar_glue::TargetKeyMap,
    cx: &mut Context<WingsWorkspace>,
) {
    let r = fleet_sidebar_glue::merge_transient_roster(
        flight_key(cx.entity_id()),
        ws.live.cached_fleet_roster.as_ref(),
        r,
        targets,
    );
    let r = fleet_machines::keep_folded(ws, r);
    let same = ws.live.cached_fleet_roster.as_ref() == Some(&r);
    let rev = if same {
        ws.live.project_cache.fleet_roster_rev()
    } else {
        ws.live.project_cache.bump_fleet_roster_rev()
    };
    let pid = r.sources.first().map_or("", |s| s.connection_id.as_str());
    let key = cache::fleet_roster_emit_key(rev, &r, pid);
    let snap = if ws.live.last_roster_snapshot.is_some()
        && ws.live.project_cache.matches_roster_key(key)
    {
        None
    } else {
        ws.live.project_cache.record_roster_json_build();
        let mut s = r.to_desktop_json();
        hydrate::apply_cached_summaries(cx.entity_id(), &mut s, &r);
        Some(s)
    };
    (ws.live.cached_fleet_roster, ws.live.fleet_roster_fetched_at) =
        (Some(r), Some(Instant::now()));
    ws.live.project_cache.set_roster_key(key);
    let mut changed = fleet_sidebar_glue::sync_workspace_fleet_groups(ws);
    if !same {
        crate::pin_sync_glue::sync_sidebar_state(ws, cx);
    }
    if let Some(snap) = snap
        && ws.live.last_roster_snapshot.as_ref() != Some(&snap)
    {
        ws.secondary.publish_roster(&snap, cx);
        ws.live.last_roster_snapshot = Some(snap);
        changed = true;
    }
    if changed {
        cx.notify();
    }
}
fn is_cache_fresh(ws: &WingsWorkspace, pid: &str) -> bool {
    let live = &ws.live;
    let (Some(at), Some(c)) = (live.fleet_roster_fetched_at, &live.cached_fleet_roster) else {
        return false;
    };
    matches_primary(c, pid) && at.elapsed() < if c.partial { PARTIAL_TTL } else { FRESH_TTL }
}
fn apply_snapshot_label(snap: &mut (Value, Value), pid: &str, label: &str) {
    for (arr, k) in [(&mut snap.1, "label"), (&mut snap.0, "connectionLabel")] {
        for item in arr.as_array_mut().into_iter().flatten() {
            let hit = item.get("connectionId").and_then(Value::as_str) == Some(pid);
            if hit && let Some(obj) = item.as_object_mut() {
                obj.insert(k.into(), Value::String(label.into()));
            }
        }
    }
}
fn matches_primary(r: &FleetRoster, pid: &str) -> bool {
    r.sources.first().is_some_and(|s| s.connection_id == pid)
}
fn secondary_entries<'a>(saved: &'a [SavedConnection], pid: &str) -> Vec<&'a SavedConnection> {
    let (pid, mut seen) = (pid.trim(), HashSet::new());
    saved
        .iter()
        .filter(|e| {
            let id = e.id.trim();
            !id.is_empty() && id != pid && seen.insert(id.to_owned())
        })
        .take(MAX_SECONDARY)
        .collect()
}

fn active_primary_id(c: &Client, ws_id: &str) -> String {
    if gateway_bridge_mode(c.gateway_url()) == "local" {
        LOCAL_ID.into()
    } else {
        trim_or(ws_id, LOCAL_ID)
    }
}
fn primary_label(saved: Option<&SavedConnection>, base_kind: &str, url: &str) -> String {
    if let Some(l) = saved.and_then(|c| trim_slice(&c.label)) {
        return l.into();
    }
    if base_kind == "local" {
        return LOCAL_LABEL.into();
    }
    let origin = redact_display_url(url);
    trim_or(origin.trim_end_matches('/'), "Remote gateway")
}
fn collect_primary_roster(c: &Client, reachable: bool) -> Vec<RosterAgent> {
    let (mut seen, mut rows) = (HashSet::new(), c.effective_roster());
    rows.retain(|r| !r.name.trim().is_empty() && seen.insert(r.name.trim().to_owned()));
    if rows.is_empty() && reachable {
        rows.push(RosterAgent::from_name(trim_or(
            c.profile(),
            DEFAULT_PROFILE,
        )));
    }
    rows
}
fn primary_profiles_changed(c: &Client, cached: &FleetRoster, pid: &str) -> bool {
    let cur = collect_primary_roster(c, c.phase == Phase::Online);
    let a: HashSet<&str> = cur.iter().map(|r| r.name.trim()).collect();
    let b: HashSet<&str> = cached
        .agents
        .iter()
        .filter(|x| x.connection_id == pid)
        .map(|x| x.profile.as_str())
        .collect();
    a != b
}
fn merge_cached_appearances(ps: &mut [RosterProfileInput], m: &HashMap<String, ProfileAppearance>) {
    let fill = |dst: &mut Option<String>, src: &Option<String>| {
        if dst.is_none() {
            *dst = src.as_deref().and_then(trim_opt);
        }
    };
    for p in ps {
        if let Some(a) = m.get(&p.profile) {
            fill(&mut p.color, &a.color);
            fill(&mut p.shape, &a.shape);
            fill(&mut p.image_kind, &a.image_kind);
            p.has_avatar |= a.has_avatar;
        }
    }
}
enum GetOut {
    Json(Value),
    Auth,
    Http(u16),
    Err(String),
}

async fn probe_async(e: &SavedConnection, c: &HttpProxyClient, tok: &str) -> RosterSourceInput {
    let mut out = base_source(e);
    let auth = |o: &mut RosterSourceInput| {
        (o.needs_sign_in, o.error) = (true, Some("Sign in required".into()));
    };
    match get_json(c, STATUS_PATH, tok).await {
        GetOut::Json(v) => out.install_id = parse_status_install_id(&v),
        GetOut::Auth => {
            auth(&mut out);
            return out;
        }
        GetOut::Http(_) => {}
        GetOut::Err(err) => {
            out.error = Some(err);
            return out;
        }
    }
    match get_json(c, PROFILES_PATH, tok).await {
        GetOut::Json(v) => (out.reachable, out.profiles) = (true, parse_fleet_profiles(&v)),
        GetOut::Auth => auth(&mut out),
        GetOut::Http(code) => out.error = Some(format!("HTTP {code}")),
        GetOut::Err(err) => out.error = Some(err),
    }
    out
}

async fn get_json(c: &HttpProxyClient, path: &str, tok: &str) -> GetOut {
    let mut req = ProxyRequest::default();
    (req.method, req.path) = ("GET".into(), path.into());
    match c.forward_async(&req).await {
        Ok(r) if matches!(r.status, 401 | 403) => GetOut::Auth,
        Ok(r) if (200..=299).contains(&r.status) => serde_json::from_slice(&r.body).map_or_else(
            |_| GetOut::Err("invalid JSON response".into()),
            GetOut::Json,
        ),
        Ok(r) => GetOut::Http(r.status),
        Err(ProxyError::HttpStatus(401 | 403)) => GetOut::Auth,
        Err(e) => GetOut::Err(sanitize_err(&e.to_string(), tok)),
    }
}

fn parse_profile_entry(v: &Value) -> Option<RosterProfileInput> {
    if let Some(s) = v.as_str() {
        return Some(RosterProfileInput::from_profile(valid_name(s)?));
    }
    let o = v.as_object()?;
    let name = first_str(&[o.get("name"), o.get("profile")])?;
    let b = &v["ui_meta"]["hermes-bots"];
    let mut it = RosterProfileInput::from_profile(valid_name(&name)?);
    it.target_profile =
        first_str(&[o.get("target_profile"), o.get("targetProfile")]).and_then(|s| valid_name(&s));
    it.display_name = first_str(&[o.get("display_name"), o.get("displayName")]);
    it.display_name_from_machine =
        o.get("display_name_from_machine").and_then(Value::as_bool) == Some(true);
    it.title = first_str(&[b.get("title"), o.get("bot_title"), o.get("title")]);
    it.has_avatar = o.get("has_avatar").and_then(Value::as_bool) == Some(true);
    it.color = first_str(&[b.get("color"), o.get("color")]);
    let s1 = first_str(&[b.get("shape"), b.get("avatar_mask")]);
    it.shape = s1.or_else(|| first_str(&[o.get("shape"), o.get("avatar_mask")]));
    it.image_kind = first_str(&[b.get("imageKind"), b.get("image_kind")]);
    Some(it)
}

fn valid_name(raw: &str) -> Option<String> {
    let t = raw.trim();
    let ok = !matches!(t, "" | "." | "..")
        && !t.contains(['/', '\\'])
        && !t.chars().any(char::is_control);
    ok.then(|| t.into())
}

fn base_source(e: &SavedConnection) -> RosterSourceInput {
    let (id, kind, mut s) = (
        e.id.trim().to_owned(),
        e.kind.trim().to_owned(),
        RosterSourceInput::default(),
    );
    let fallback = if kind.eq_ignore_ascii_case("local") || id.eq_ignore_ascii_case(LOCAL_ID) {
        LOCAL_LABEL
    } else {
        &id
    };
    (s.connection_kind, s.connection_label) = (kind, trim_or(&e.label, fallback));
    s.connection_id = id;
    s
}

fn failed_source(e: &SavedConnection, err: &str) -> RosterSourceInput {
    let mut s = base_source(e);
    s.error = Some(err.into());
    s
}

#[cfg(test)]
#[path = "fleet_roster_fetch_tests.rs"]
mod tests;
