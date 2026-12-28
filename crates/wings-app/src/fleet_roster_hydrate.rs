//! Concurrent per-gateway Bot Mode `profiles.list` session-summary hydration
//! (`2_000 ms` budget, `install_id` guard, metadata-only projection) plus
//! owner-qualified Classic/Portal tab dot resolution.
use super::{InFlightKey, Pcg, flight_key, parse_status_install_id};
use crate::connect_card::sanitize_error_message;
use crate::live_client::extract_loopback_addr;
use crate::live_project::live_sidebar_hydrate::{
    OwnedSessionStatus, OwnedStatusMap, build_owned_session_statuses, resolve_owned_dot_state,
};
use crate::live_rest::shared_runtime;
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use crate::workspace::WingsWorkspace;
use gpui::{Context, EntityId, Window};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use wings_protocol::api::Connection;
use wings_protocol::core::unread_owner::{
    OwnerScope, normalize_connection_id, normalize_profile, owner_unread_id,
};
use wings_protocol::core::{Client, Tab, WorkspaceMode};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::fleet_roster::FleetRoster;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_protocol::sidebar_model::SessionDotState;
use wings_webview::guards::real_web_view_denied;

#[path = "fleet_roster_reconcile.rs"]
pub(crate) mod reconcile;

/// Per-gateway optional hydration budget matching `READ_BUDGET_MS = 2000`.
pub(crate) const READ_BUDGET: Duration = Duration::from_millis(2_000);
const MAX_CONCURRENT_HYDRATES: usize = 4;
const PROFILES_PATH: &str = "/api/profiles";
const INCLUDE_SESSIONS_QUERY: &str = "include_sessions=true";
const SUMMARY_KEYS: [&str; 3] = ["canonical_session", "last_session", "worker_session"];
const MAX_CACHED_WINDOWS: usize = 64;

pub(super) fn trim_slice(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}
pub(super) fn trim_opt(s: &str) -> Option<String> {
    trim_slice(s).map(str::to_owned)
}
pub(super) fn trim_or(s: &str, fb: &str) -> String {
    trim_slice(s).unwrap_or(fb).into()
}
pub(super) fn first_str(vs: &[Option<&Value>]) -> Option<String> {
    vs.iter()
        .find_map(|v| v.and_then(Value::as_str).and_then(trim_opt))
}
pub(super) fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("ws://"))
    else {
        return false;
    };
    let origin = rest.split(['/', '?', '#']).next().unwrap_or("");
    extract_loopback_addr(&format!("http://{origin}")).is_some()
}
pub(super) fn sanitize_err(raw: &str, tok: &str) -> String {
    let sec = if tok.is_empty() { &[][..] } else { &[tok][..] };
    trim_or(&sanitize_error_message(raw, sec), "connection failed")
}
pub(super) async fn race_cancel<T, F: std::future::Future<Output = T>>(
    c: &watch::Receiver<bool>,
    fut: F,
) -> Option<T> {
    let mut rx = c.clone();
    let (mut cf, mut ff) = (std::pin::pin!(rx.wait_for(|&v| v)), std::pin::pin!(fut));
    std::future::poll_fn(|cx| {
        if cf.as_mut().poll(cx).is_ready() {
            std::task::Poll::Ready(None)
        } else {
            ff.as_mut().poll(cx).map(Some)
        }
    })
    .await
}

/// Only the three session summary fields projected from a remote peer's `profiles.list`.
/// `Some(Value::Null)` means explicitly empty; `None` means omitted by an older gateway.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RemoteSessionSummaries {
    pub(crate) canonical_session: Option<Value>,
    pub(crate) last_session: Option<Value>,
    pub(crate) worker_session: Option<Value>,
}

impl RemoteSessionSummaries {
    fn is_empty(&self) -> bool {
        self.canonical_session.is_none()
            && self.last_session.is_none()
            && self.worker_session.is_none()
    }
    fn get(&self, key: &str) -> Option<&Value> {
        match key {
            "canonical_session" => self.canonical_session.as_ref(),
            "last_session" => self.last_session.as_ref(),
            "worker_session" => self.worker_session.as_ref(),
            _ => None,
        }
    }
}

/// Cache key binding a remote summary to `(connection_id, install_id, target_profile)`.
pub(crate) type SummaryKey = (String, Option<String>, String);
pub(crate) type SummaryMap = HashMap<SummaryKey, RemoteSessionSummaries>;

/// One per-gateway hydration target (never one dial per profile).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HydrateTarget {
    pub(crate) connection_id: String,
    pub(crate) install_id: Option<String>,
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) oauth: bool,
    pub(crate) profile: String,
}

type HydrateFlightMap = HashMap<InFlightKey, (u64, watch::Sender<bool>)>;
type HydrateCacheMap = HashMap<InFlightKey, SummaryMap>;
type InstallMap = HashMap<String, Option<String>>;

fn flights() -> &'static Mutex<HydrateFlightMap> {
    static MAP: OnceLock<Mutex<HydrateFlightMap>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache() -> &'static Mutex<HydrateCacheMap> {
    static MAP: OnceLock<Mutex<HydrateCacheMap>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn norm_install_id(raw: Option<&str>) -> Option<String> {
    raw.and_then(trim_opt)
}

fn searchable_installs(roster: &FleetRoster) -> InstallMap {
    roster
        .sources
        .iter()
        .filter(|s| s.is_searchable())
        .filter_map(|s| {
            let cid = trim_slice(&s.connection_id)?;
            Some((cid.to_owned(), norm_install_id(s.install_id.as_deref())))
        })
        .collect()
}

fn snapshot_installs(sources: &Value) -> InstallMap {
    let mut out = HashMap::new();
    for src in sources.as_array().into_iter().flatten() {
        let Some(cid) = src
            .get("connectionId")
            .and_then(Value::as_str)
            .and_then(trim_slice)
        else {
            continue;
        };
        out.insert(cid.to_owned(), parse_status_install_id(src));
    }
    out
}

fn prune_summaries(entries: &mut SummaryMap, ready: &InstallMap) {
    entries.retain(|(cid, iid, _), _| ready.get(cid).is_some_and(|cur| cur == iid));
}

pub(super) fn prune_cached_summaries(id: EntityId, roster: &FleetRoster) {
    let k = flight_key(id);
    let mut guard = cache().lock().unwrap_or_else(|p| p.into_inner());
    let Some(entries) = guard.get_mut(&k) else {
        return;
    };
    let ready = searchable_installs(roster);
    prune_summaries(entries, &ready);
    if entries.is_empty() {
        guard.remove(&k);
    }
}

pub(super) fn cancel_in_flight(id: EntityId, pred: impl FnOnce(u64) -> bool) {
    let k = flight_key(id);
    let prev = flights()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&k);
    if let Some((cur, tx)) = prev {
        if pred(cur) {
            let _ = tx.send_replace(true);
            cache().lock().unwrap_or_else(|p| p.into_inner()).remove(&k);
        } else {
            flights()
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(k, (cur, tx));
        }
    }
}

fn begin_hydrate(k: InFlightKey, gen_id: u64) -> (watch::Sender<bool>, watch::Receiver<bool>) {
    let (tx, rx) = watch::channel(false);
    if let Some((_, prev)) = flights()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(k, (gen_id, tx.clone()))
    {
        let _ = prev.send_replace(true);
    }
    (tx, rx)
}

fn is_current_hydrate(k: InFlightKey, tx: &watch::Sender<bool>) -> bool {
    flights()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&k)
        .is_some_and(|(_, t)| t.same_channel(tx))
}

fn finish_hydrate_slot(k: InFlightKey, tx: &watch::Sender<bool>) {
    let mut g = flights().lock().unwrap_or_else(|p| p.into_inner());
    if g.get(&k).is_some_and(|(_, t)| t.same_channel(tx)) {
        g.remove(&k);
    }
}

/// Parses a remote `profiles.list` / `GET /api/profiles` payload, rejecting `install_id` mismatch
/// and projecting strictly `{ canonical_session, last_session, worker_session }`.
pub(crate) fn parse_remote_roster_snapshot(
    body: &Value,
    expected_install_id: Option<&str>,
) -> Option<HashMap<String, RemoteSessionSummaries>> {
    let got_iid = parse_status_install_id(body);
    if let (Some(want), Some(got)) = (expected_install_id.and_then(trim_slice), got_iid.as_deref())
        && want != got
    {
        return None;
    }
    let rows = body.get("profiles")?.as_array()?;
    let mut out = HashMap::new();
    for row in rows {
        let Some(obj) = row.as_object() else { continue };
        let Some(name) = obj.get("name").and_then(Value::as_str).and_then(trim_slice) else {
            continue;
        };
        let summary = RemoteSessionSummaries {
            canonical_session: obj.get("canonical_session").cloned(),
            last_session: obj.get("last_session").cloned(),
            worker_session: obj.get("worker_session").cloned(),
        };
        if !summary.is_empty() {
            out.insert(name.to_owned(), summary);
        }
    }
    Some(out)
}

/// Selects at most one hydration target per reachable non-active gateway, preferring `"default"`.
/// Purely in-memory: never opens the credential store on the caller thread.
pub(crate) fn select_hydrate_targets(
    roster: &FleetRoster,
    active_conn: &str,
    saved: &[SavedConnection],
) -> Vec<HydrateTarget> {
    let active = active_conn.trim();
    let isolated = os_keychain_denied() || real_web_view_denied();
    let ready: HashMap<&str, Option<String>> = roster
        .sources
        .iter()
        .filter(|s| {
            let cid = s.connection_id.trim();
            !cid.is_empty() && cid != active && s.is_searchable()
        })
        .map(|s| {
            (
                s.connection_id.trim(),
                norm_install_id(s.install_id.as_deref()),
            )
        })
        .collect();
    if ready.is_empty() {
        return Vec::new();
    }
    let mut chosen: HashMap<String, String> = HashMap::new();
    for agent in &roster.agents {
        let cid = agent.connection_id.trim();
        if !agent.reachable || !ready.contains_key(cid) {
            continue;
        }
        let target = trim_slice(&agent.target_profile).unwrap_or(agent.profile.trim());
        if target.is_empty() {
            continue;
        }
        if !chosen.contains_key(cid) || target == "default" {
            chosen.insert(cid.to_owned(), target.to_owned());
        }
    }
    let mut out = Vec::new();
    for e in saved {
        let cid = e.id.trim();
        let Some(profile) = chosen.remove(cid) else {
            continue;
        };
        let url = e.url.trim();
        if url.is_empty()
            || e.kind.trim().eq_ignore_ascii_case("ssh")
            || (isolated && !is_loopback_http(url))
        {
            continue;
        }
        let oauth = e.kind.trim().eq_ignore_ascii_case("cloud")
            || e.auth_mode.trim().eq_ignore_ascii_case("oauth");
        out.push(HydrateTarget {
            connection_id: cid.to_owned(),
            install_id: ready.get(cid).cloned().flatten(),
            url: url.to_owned(),
            token: String::new(),
            oauth,
            profile,
        });
    }
    out
}

/// Fills missing tokens on the hydration worker thread, reusing `preloaded` results
/// from the enumeration worker when present.
pub(crate) fn resolve_target_tokens_with(
    targets: &mut [HydrateTarget],
    preloaded: &HashMap<String, String>,
    allow_kc: bool,
    cancel: &watch::Receiver<bool>,
    mut load: impl FnMut(&str, bool) -> Option<String>,
) {
    if !allow_kc {
        return;
    }
    for t in targets {
        if *cancel.borrow() {
            break;
        }
        if !t.token.is_empty() {
            continue;
        }
        if let Some(tok) = preloaded.get(&t.connection_id) {
            t.token.clone_from(tok);
        } else {
            t.token = load(&t.url, t.oauth).unwrap_or_default();
        }
    }
}

/// Spawns the `wings-fleet-hydrate` worker so all peer token reads and HTTP fetches
/// execute off the caller UI thread.
pub(crate) fn spawn_hydrate_worker<F>(
    mut targets: Vec<HydrateTarget>,
    preloaded: HashMap<String, String>,
    allow_kc: bool,
    budget: Duration,
    cancel_rx: watch::Receiver<bool>,
    tx: async_channel::Sender<SummaryMap>,
    mut load: F,
) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: FnMut(&str, bool) -> Option<String> + Send + 'static,
{
    std::thread::Builder::new()
        .name("wings-fleet-hydrate".into())
        .spawn(move || {
            resolve_target_tokens_with(&mut targets, &preloaded, allow_kc, &cancel_rx, &mut load);
            drop(preloaded);
            if *cancel_rx.borrow() {
                return;
            }
            let summaries = hydrate_targets_blocking(targets, budget, &cancel_rx);
            if !*cancel_rx.borrow() {
                let _ = tx.send_blocking(summaries);
            }
        })
}

async fn fetch_target(
    t: HydrateTarget,
    budget: Duration,
    cancel: watch::Receiver<bool>,
) -> Option<(
    String,
    Option<String>,
    HashMap<String, RemoteSessionSummaries>,
)> {
    let conn = Connection {
        url: t.url,
        token: t.token,
        oauth: t.oauth,
        profile: t.profile,
    };
    let client = HttpProxyClient::new(conn).ok()?;
    let req = ProxyRequest {
        method: "GET".into(),
        path: PROFILES_PATH.into(),
        query: Some(INCLUDE_SESSIONS_QUERY.into()),
        profile: Some(client.connection().profile.clone()),
        ..Default::default()
    };
    let resp = race_cancel(
        &cancel,
        tokio::time::timeout(budget, client.forward_async(&req)),
    )
    .await?
    .ok()?
    .ok()?;
    if !(200..=299).contains(&resp.status) {
        return None;
    }
    let body: Value = serde_json::from_slice(&resp.body).ok()?;
    let iid = norm_install_id(t.install_id.as_deref());
    parse_remote_roster_snapshot(&body, iid.as_deref()).map(|rows| (t.connection_id, iid, rows))
}

/// Runs bounded concurrent per-gateway summary hydration within `budget`.
pub(crate) fn hydrate_targets_blocking(
    targets: Vec<HydrateTarget>,
    budget: Duration,
    cancel: &watch::Receiver<bool>,
) -> SummaryMap {
    if targets.is_empty() || *cancel.borrow() {
        return HashMap::new();
    }
    let Some(rt) = shared_runtime() else {
        return HashMap::new();
    };
    let c = cancel.clone();
    let run = move || {
        rt.block_on(async move {
            let (sem, mut set) = (
                Arc::new(Semaphore::new(MAX_CONCURRENT_HYDRATES)),
                JoinSet::new(),
            );
            for t in targets {
                let (ps, cc) = (Arc::clone(&sem), c.clone());
                set.spawn(async move {
                    let _p = ps.acquire_owned().await.ok()?;
                    fetch_target(t, budget, cc).await
                });
            }
            let mut merged = HashMap::new();
            while let Some(res) = race_cancel(&c, set.join_next()).await {
                match res {
                    Some(Ok(Some((cid, iid, rows)))) => {
                        for (prof, s) in rows {
                            merged.insert((cid.clone(), iid.clone(), prof), s);
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            set.abort_all();
            merged
        })
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(run).join().unwrap_or_default())
    } else {
        run()
    }
}

fn apply_summaries_with_installs(
    snap: &mut (Value, Value),
    summaries: &SummaryMap,
    installs: &InstallMap,
) -> bool {
    if summaries.is_empty() {
        return false;
    }
    let Some(arr) = snap.0.as_array_mut() else {
        return false;
    };
    let mut changed = false;
    for item in arr {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let Some(cid) = obj
            .get("connectionId")
            .and_then(Value::as_str)
            .and_then(trim_slice)
            .map(str::to_owned)
        else {
            continue;
        };
        let Some(iid) = installs.get(&cid).cloned() else {
            continue;
        };
        let target = obj
            .get("targetProfile")
            .or_else(|| obj.get("profile"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Some(prof) = target else { continue };
        let Some(sum) = summaries.get(&(cid, iid, prof)) else {
            continue;
        };
        changed |= insert_summary_fields(obj, sum);
    }
    changed
}

/// Merges strictly `{ canonical_session, last_session, worker_session }` into `snap.0`
/// for matching `(connectionId, installId, targetProfile)` entries, leaving all union
/// presentation metadata (`display_name`, `title`, `ui_meta`, etc.) intact.
pub(crate) fn apply_summaries_to_snapshot(
    snap: &mut (Value, Value),
    summaries: &SummaryMap,
) -> bool {
    if summaries.is_empty() {
        return false;
    }
    let installs = snapshot_installs(&snap.1);
    apply_summaries_with_installs(snap, summaries, &installs)
}

fn insert_summary_fields(obj: &mut Map<String, Value>, sum: &RemoteSessionSummaries) -> bool {
    let mut changed = false;
    for k in SUMMARY_KEYS {
        if let Some(val) = sum.get(k)
            && obj.get(k) != Some(val)
        {
            obj.insert(k.into(), val.clone());
            changed = true;
        }
    }
    changed
}

/// Prunes cached summaries whose `install_id` changed or whose source is no longer
/// searchable, then overlays the surviving matching summaries onto `snap`.
pub(super) fn apply_cached_summaries(
    id: EntityId,
    snap: &mut (Value, Value),
    roster: &FleetRoster,
) {
    let k = flight_key(id);
    let mut guard = cache().lock().unwrap_or_else(|p| p.into_inner());
    let Some(entries) = guard.get_mut(&k) else {
        return;
    };
    let ready = searchable_installs(roster);
    prune_summaries(entries, &ready);
    if entries.is_empty() {
        guard.remove(&k);
    } else {
        let _ = apply_summaries_with_installs(snap, entries, &ready);
    }
}

/// Prunes superseded cached entries against `roster` and commits only entries whose
/// `(connection_id, install_id)` still matches a searchable source.
pub(super) fn commit_hydrated_summaries(
    key: InFlightKey,
    roster: Option<&FleetRoster>,
    mut summaries: SummaryMap,
) -> SummaryMap {
    let mut cg = cache().lock().unwrap_or_else(|p| p.into_inner());
    let Some(roster) = roster else {
        cg.remove(&key);
        return HashMap::new();
    };
    let ready = searchable_installs(roster);
    prune_summaries(&mut summaries, &ready);
    if let Some(existing) = cg.get_mut(&key) {
        prune_summaries(existing, &ready);
        if existing.is_empty() {
            cg.remove(&key);
        }
    }
    if summaries.is_empty() {
        return HashMap::new();
    }
    if cg.len() >= MAX_CACHED_WINDOWS && !cg.contains_key(&key) {
        cg.clear();
    }
    cg.entry(key).or_default().extend(summaries.clone());
    summaries
}

/// Schedules asynchronous peer hydration after the active/union roster has already published.
pub(super) fn schedule_hydrate(
    window: &mut Window,
    gen_id: u64,
    roster: &FleetRoster,
    saved: &[SavedConnection],
    cdir: Option<PathBuf>,
    preloaded_tokens: HashMap<String, String>,
    cx: &mut Context<WingsWorkspace>,
) {
    let entity_id = cx.entity_id();
    prune_cached_summaries(entity_id, roster);
    let active = roster
        .sources
        .first()
        .map_or("", |s| s.connection_id.as_str());
    if cx.has_global::<Pcg>()
        && reconcile::sync_roster_installs(
            &mut cx.global_mut::<Pcg>().0,
            active,
            &searchable_installs(roster),
        )
    {
        cx.notify();
    }
    let targets = select_hydrate_targets(roster, active, saved);
    if targets.is_empty() {
        return;
    }
    let snapshot_rev = cx
        .try_global::<Pcg>()
        .map_or(0, |g| g.0.with_unread_owner(|s| s.roster_revision));
    let key = flight_key(entity_id);
    let (cancel_tx, cancel_rx) = begin_hydrate(key, gen_id);
    let (tx, rx) = async_channel::bounded(1);
    let allow_kc = !(os_keychain_denied() || real_web_view_denied());
    let spawned = spawn_hydrate_worker(
        targets,
        preloaded_tokens,
        allow_kc,
        READ_BUDGET,
        cancel_rx,
        tx,
        move |url, oauth| load_token_in(cdir.as_deref(), url, oauth),
    );
    if spawned.is_err() {
        finish_hydrate_slot(key, &cancel_tx);
        return;
    }
    cx.spawn_in(window, async move |weak, cx| {
        let out = rx.recv().await.ok().unwrap_or_default();
        let _ = weak.update_in(cx, |this, _, cx| {
            let current = is_current_hydrate(key, &cancel_tx) && !this.is_stale_conn(gen_id);
            finish_hydrate_slot(key, &cancel_tx);
            if !current {
                return;
            }
            let summaries =
                commit_hydrated_summaries(key, this.live.cached_fleet_roster.as_ref(), out);
            if summaries.is_empty() {
                return;
            }
            let mut dirty = false;
            if cx.has_global::<Pcg>() {
                dirty |= reconcile::reconcile_remote_summaries(
                    &mut cx.global_mut::<Pcg>().0,
                    &summaries,
                    snapshot_rev,
                );
            }
            if let Some(snap) = this.live.last_roster_snapshot.as_mut()
                && apply_summaries_to_snapshot(snap, &summaries)
            {
                this.secondary
                    .upstream()
                    .set_roster_snapshot(snap.0.clone(), snap.1.clone());
                dirty = true;
            }
            if dirty {
                cx.notify();
            }
        });
    })
    .detach();
}

/// Resolves a Classic/Portal tab's status dot using owner-qualified Bot Chat root markers
/// and a lazily populated owner-status map shared across the tab projection pass.
pub(crate) fn tab_owner_unread_dot(
    client: &Client,
    connection_id: &str,
    tab: &Tab,
    dots: &HashMap<String, SessionDotState>,
    owned_cache: &mut Option<OwnedStatusMap>,
    active: bool,
) -> SessionDotState {
    let unread_flag = tab.unread && !active;
    let sid = [tab.chat.stored.as_str(), tab.chat.id.as_str()]
        .into_iter()
        .find(|s| !s.is_empty());
    let ask = tab.needs_input() || sid.is_some_and(|id| client.waits_elsewhere(id));
    let local_fallback = match (ask, tab.chat.busy, unread_flag) {
        (true, _, _) => SessionDotState::NeedsInput,
        (_, true, _) => SessionDotState::Working,
        (_, _, true) => SessionDotState::Unread,
        _ => SessionDotState::Idle,
    };
    let conn = normalize_connection_id(Some(connection_id));
    let prof = normalize_profile(&tab.profile);
    let root = client
        .bot_canonical_identity_for_tab(tab)
        .map(|(r, _)| r.to_owned())
        .or_else(|| {
            (tab.workspace_mode == WorkspaceMode::Bots)
                .then_some(sid)
                .flatten()
                .and_then(|id| {
                    let scope = OwnerScope::new(conn, prof);
                    client.with_unread_owner(|s| {
                        s.bot_chat_unread_owner(id, &scope).map(|c| c.id.clone())
                    })
                })
        });
    let marked = !active
        && root
            .as_deref()
            .is_some_and(|r| client.with_unread_owner(|s| s.has_owner_marker(conn, prof, r)));
    let Some(id) = sid else {
        return if marked && local_fallback == SessionDotState::Idle {
            SessionDotState::Unread
        } else {
            local_fallback
        };
    };
    let is_active_prof = normalize_profile(client.profile()) == prof;
    let bare = if is_active_prof {
        dots.get(id).copied().unwrap_or(local_fallback)
    } else if local_fallback != SessionDotState::Idle {
        local_fallback
    } else if let Some(entry) = client.roster_entry_for_tab_owner(tab, Some(conn)) {
        if entry.subagents > 0 {
            SessionDotState::Delegating
        } else if entry.background > 0 {
            SessionDotState::Background
        } else {
            SessionDotState::Idle
        }
    } else {
        SessionDotState::Idle
    };
    if root.is_some() || !is_active_prof {
        let owned = owned_cache.get_or_insert_with(|| build_owned_session_statuses(client, conn));
        let state = resolve_owned_dot_state(id, Some((conn, prof)), bare, owned, None, marked);
        // After a reset the gateway keys the turn by the chat's owner; the tab shows a newer segment.
        let owner_work = root.as_deref().filter(|r| *r != id).and_then(|r| {
            match owned.get(&owner_unread_id(r, prof, conn)) {
                Some(OwnedSessionStatus::Claim(k)) if k.live_state_rank().is_some() => Some(*k),
                _ => None,
            }
        });
        let state = match state.live_state_rank() {
            Some(_) => state,
            None => owner_work.unwrap_or(state),
        };
        if active && state == SessionDotState::Unread {
            SessionDotState::Idle
        } else {
            state
        }
    } else if active && bare == SessionDotState::Unread {
        SessionDotState::Idle
    } else {
        bare
    }
}

#[cfg(test)]
#[path = "fleet_roster_hydrate_tests.rs"]
mod tests;
