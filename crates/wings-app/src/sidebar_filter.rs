//! Live-session metadata hydration, archived-view projection, and sidebar filter action dispatch
//! supporting `PortalFilterMenu`.

use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{Context, Window};
use serde_json::Value;
use wings_protocol::core::{Client, Phase, Session, is_placeholder_title};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::sidebar_model::{
    PortalProject, SidebarFilterOptions, SidebarSession, active_portal_projects,
    build_pinned_entries, filter_sidebar_sessions, merge_explicit_project_sessions,
    resolve_dot_state,
};
use wings_sidebar::model::{ChatRowModel, SidebarAction, encode_sort_f64};
use wings_sidebar::sidebar_states::each_chat;

use crate::fixture_loader::{LoadedWorkspace, SessionRecord};
use crate::fixture_parse::format_relative_time;
use crate::globals::RuntimeGlobal;
use crate::live_client::LiveState;
use crate::live_project::subagent_sidebar_sync as sss;
use crate::live_rest::cond::{fetch_archived_page, parse_archived_entry as parse_entry};
use crate::live_rest::percent_encode;
use crate::runtime::Wake;
use crate::upstream::SharedHttpProxy;
use crate::workspace::WingsWorkspace;

const ARCHIVED_PAGE_SIZE: usize = 500;
const MAX_ARCHIVED_PAGES: usize = 4;
pub(crate) const MAX_ARCHIVED_SCOPES: usize = 4;
pub(crate) const MAX_ARCHIVED_ENTRIES_PER_SCOPE: usize = 2_000;
pub(crate) const MAX_ARCHIVED_TOTAL_ENTRIES: usize = 8_000;
const ARCHIVED_TTL: Duration = Duration::from_secs(30);

type Scope = (usize, u64, String, String);
type Entry = (SidebarSession, u64, f64);
type ProxyWeak = Weak<RwLock<Option<HttpProxyClient>>>;

fn new_bucket(http: &SharedHttpProxy, seq: u64) -> Bucket {
    Bucket {
        owner: Arc::downgrade(http),
        seq,
        touched: seq,
        in_flight: false,
        in_flight_fp: None,
        last_attempt: None,
        fingerprint: None,
        entries: Vec::new(),
    }
}
struct Bucket {
    owner: ProxyWeak,
    seq: u64,
    touched: u64,
    in_flight: bool,
    in_flight_fp: Option<u64>,
    last_attempt: Option<Instant>,
    fingerprint: Option<u64>,
    entries: Vec<Entry>,
}
struct OwnerState {
    owner: ProxyWeak,
    was_online: bool,
    last_epoch: u64,
    last_ctx: Option<(String, String)>,
    show_archived: bool,
    notify_tx: Option<async_channel::Sender<()>>,
    wake: Option<Wake>,
}
#[derive(Default)]
struct ArchiveStore {
    buckets: HashMap<Scope, Bucket>,
    cached: HashMap<Scope, Arc<[Entry]>>,
    owners: HashMap<usize, OwnerState>,
    pending_wake: HashSet<usize>,
}
impl ArchiveStore {
    fn evict_one(&mut self, keep: Option<&Scope>) -> Option<usize> {
        let old = self
            .buckets
            .iter()
            .filter(|(k, _)| Some(*k) != keep)
            .min_by_key(|(_, b)| b.touched)
            .map(|(k, _)| k.clone())?;
        self.buckets.remove(&old);
        Some(self.cached.remove(&old).map_or(0, |v| v.len()))
    }
    fn evict_oldest(&mut self, keep: Option<&Scope>, max_scopes: usize) {
        while self.buckets.len() > max_scopes && self.evict_one(keep).is_some() {}
        let mut total: usize = self.cached.values().map(|v| v.len()).sum();
        while total > MAX_ARCHIVED_TOTAL_ENTRIES {
            let Some(dropped) = self.evict_one(keep) else {
                break;
            };
            total = total.saturating_sub(dropped);
        }
    }
    fn store_entries(&mut self, scope: &Scope, mut rows: Vec<Entry>) {
        rows.truncate(MAX_ARCHIVED_ENTRIES_PER_SCOPE);
        if let Some(b) = self.buckets.get_mut(scope) {
            b.entries.clear();
        }
        self.cached.insert(scope.clone(), Arc::from(rows));
        self.evict_oldest(Some(scope), MAX_ARCHIVED_SCOPES);
    }
}

static TICK: AtomicU64 = AtomicU64::new(1);
static STORE: OnceLock<Mutex<ArchiveStore>> = OnceLock::new();

fn next_tick() -> u64 {
    TICK.fetch_add(1, Ordering::Relaxed)
}
fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
fn now_epoch_s() -> i64 {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH);
    dur.map(|d| d.as_secs() as i64).unwrap_or(0)
}
fn trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}
fn norm_profile(raw: &str) -> &str {
    trimmed(Some(raw)).unwrap_or("default")
}
fn with_store<R>(f: impl FnOnce(&mut ArchiveStore) -> R) -> R {
    let lock = STORE.get_or_init(Default::default);
    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
    let ArchiveStore {
        buckets,
        cached,
        owners,
        pending_wake,
    } = &mut *st;
    buckets.retain(|_, b| b.owner.strong_count() > 0);
    cached.retain(|k, _| buckets.contains_key(k));
    owners.retain(|_, o| o.owner.strong_count() > 0);
    pending_wake.retain(|k| owners.contains_key(k));
    f(&mut st)
}
/// Returns `true` once when a fallback archived-fetch wake arrived for `live`.
pub(crate) fn take_pending_archived_wake(live: &LiveState) -> bool {
    let Some(lock) = STORE.get() else {
        return false;
    };
    let ptr = Arc::as_ptr(&live.http_client) as usize;
    lock.lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_wake
        .remove(&ptr)
}
fn owner_mut<'a>(
    owners: &'a mut HashMap<usize, OwnerState>,
    http: &SharedHttpProxy,
    ptr: usize,
) -> &'a mut OwnerState {
    owners.entry(ptr).or_insert_with(|| OwnerState {
        owner: Arc::downgrade(http),
        was_online: false,
        last_epoch: 0,
        last_ctx: None,
        show_archived: false,
        notify_tx: None,
        wake: None,
    })
}
fn mark_bucket_stale(b: &mut Bucket) {
    (b.last_attempt, b.fingerprint, b.in_flight, b.in_flight_fp) = (None, None, false, None);
    b.seq = next_tick();
}
/// Marks cached archived buckets for `live` (and any sibling window on the same
/// gateway URL) stale while keeping last-good entries intact on HTTP errors.
pub(crate) fn invalidate_archived_cache_for(live: &LiveState) {
    let ptr = Arc::as_ptr(&live.http_client) as usize;
    let url = live
        .http_client
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|c| c.connection().url.clone())
        .filter(|u| !u.is_empty());
    with_store(|st| {
        for (k, b) in &mut st.buckets {
            if k.0 == ptr || url.as_deref().is_some_and(|u| k.2 == u) {
                mark_bucket_stale(b);
            }
        }
    });
}
/// Marks all cached archived buckets stale so the next archived view projection
/// refetches fresh rows while keeping last-good entries intact on HTTP errors.
#[cfg(test)]
pub(crate) fn invalidate_archived_cache() {
    with_store(|st| st.buckets.values_mut().for_each(mark_bucket_stale));
}
fn cancel_owner_inflight(st: &mut ArchiveStore, ptr: usize, drop_notify: bool) {
    for (k, b) in &mut st.buckets {
        if k.0 == ptr {
            (b.in_flight, b.in_flight_fp, b.seq) = (false, None, next_tick());
        }
    }
    if drop_notify && let Some(o) = st.owners.get_mut(&ptr) {
        (o.show_archived, o.notify_tx) = (false, None);
    }
}
fn is_seq_current(scope: &Scope, seq: u64) -> bool {
    with_store(|st| st.buckets.get(scope).is_some_and(|b| b.seq == seq))
}
struct InFlightGuard {
    scope: Scope,
    seq: u64,
    armed: bool,
}
impl InFlightGuard {
    fn new(scope: Scope, seq: u64) -> Self {
        Self {
            scope,
            seq,
            armed: true,
        }
    }
    fn disarm(mut self) {
        self.armed = false;
    }
}
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        with_store(|st| {
            if let Some(b) = st.buckets.get_mut(&self.scope)
                && b.seq == self.seq
            {
                (b.in_flight, b.in_flight_fp) = (false, None);
            }
        });
    }
}
fn finish_archived(scope: &Scope, seq: u64, fp: u64, res: Result<Option<Vec<Entry>>, ()>) {
    let (now, tick) = (Instant::now(), next_tick());
    let (mut wake_tx, mut wake_rt) = (None, None);
    with_store(|st| {
        let show_archived = st.owners.get(&scope.0).is_some_and(|o| o.show_archived);
        let Some(b) = st.buckets.get_mut(scope) else {
            return;
        };
        if b.seq != seq || !st.owners.contains_key(&scope.0) {
            return;
        }
        (b.in_flight, b.in_flight_fp, b.last_attempt) = (false, None, Some(now));
        (b.fingerprint, b.touched) = (Some(fp), tick);
        if let Ok(Some(rows)) = res
            && show_archived
        {
            if let Some(o) = st.owners.get(&scope.0) {
                (wake_tx, wake_rt) = (o.notify_tx.clone(), o.wake.clone());
            }
            st.store_entries(scope, rows);
        }
    });
    if wake_tx.is_none_or(|tx| tx.try_send(()).is_err())
        && let Some(w) = wake_rt
    {
        with_store(|st| {
            if st.owners.contains_key(&scope.0) {
                st.pending_wake.insert(scope.0);
            }
        });
        w.signal();
    }
}
fn active_fingerprint(client: &Client, live: &LiveState, prof: &str) -> u64 {
    crate::live_project::cache::archived_active_fingerprint(client, live, prof)
}
#[cfg(test)]
fn fetch_archived(
    http: &HttpProxyClient,
    prof: &str,
    conn: &str,
    is_current: impl Fn() -> bool,
) -> Result<Vec<Entry>, String> {
    Ok(fetch_archived_conditional(http, prof, conn, false, is_current)?.unwrap_or_default())
}
fn fetch_archived_conditional(
    http: &HttpProxyClient,
    prof: &str,
    conn: &str,
    single_page_cached: bool,
    is_current: impl Fn() -> bool,
) -> Result<Option<Vec<Entry>>, String> {
    let (prof, mut out, mut seen, mut offset) =
        (norm_profile(prof), vec![], HashSet::new(), 0usize);
    let enc = percent_encode(prof);
    for _ in 0..MAX_ARCHIVED_PAGES {
        if !is_current() {
            return Err("cancelled".to_owned());
        }
        let skip = offset == 0 && single_page_cached;
        let Some(val) = fetch_archived_page(http, &enc, ARCHIVED_PAGE_SIZE, offset, skip)? else {
            return Ok(None);
        };
        let bad = || "invalid archived sessions response JSON".to_owned();
        let rows = val
            .get("sessions")
            .and_then(Value::as_array)
            .ok_or_else(bad)?;
        if rows.is_empty() {
            break;
        }
        let total = val
            .get("total")
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        let page_limit = val
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n > 0)
            .map_or(ARCHIVED_PAGE_SIZE, |n| n.min(ARCHIVED_PAGE_SIZE));
        let (mut archived_rows, mut added_new) = (0usize, 0usize);
        for item in rows {
            if out.len() >= MAX_ARCHIVED_ENTRIES_PER_SCOPE {
                break;
            }
            if let Some(e) = parse_entry(item, prof, conn) {
                archived_rows += 1;
                if seen.insert(e.0.id.clone()) {
                    out.push(e);
                    added_new += 1;
                }
            }
        }
        let step = archived_rows.min(page_limit);
        let prev = offset;
        offset = offset.saturating_add(step);
        if offset == prev
            || added_new == 0
            || out.len() >= MAX_ARCHIVED_ENTRIES_PER_SCOPE
            || total.is_some_and(|t| offset >= t)
            || (total.is_none() && step < page_limit)
        {
            break;
        }
    }
    Ok(Some(out))
}
fn apply_tab_title(client: &Client, profile: &str, row: &mut SidebarSession) {
    let tab = client
        .tabs
        .iter()
        .find(|t| t.profile == profile && t.owns_session(&row.id));
    if let Some(t) = tab.map(|t| t.chat.title.trim())
        && !t.is_empty()
        && !is_placeholder_title(t)
    {
        row.title = Some(t.to_owned());
    }
}
fn rebuild_archived_active_agent(
    client: &Client,
    live: &LiveState,
    ws: &mut LoadedWorkspace,
    archived: &[Entry],
) {
    let profile = ws.active_profile.clone();
    let (empty_p, empty_pin) = (Vec::<PortalProject>::new(), HashSet::<String>::new());
    let pins = live.cached_pinned.get(&profile).unwrap_or(&empty_pin);
    let projects = live.cached_projects.get(&profile).unwrap_or(&empty_p);
    let ps = ws.sidebar.projects.iter();
    let expanded: HashSet<String> = ps.filter(|p| p.expanded).map(|p| p.id.clone()).collect();
    let expanded_clusters = sss::collect_expanded_clusters(ws);
    let selected_sid = ws
        .sidebar
        .selected_agent
        .as_deref()
        .is_none_or(|a| a == profile)
        .then_some(ws.active_session_id.as_deref())
        .flatten();
    let (conn, po) = (Some(ws.connection_id.clone()), Some(profile.clone()));
    let to_sb = |s: &Session| {
        let ex = client.session_extras.get(&s.id);
        SidebarSession::from_core(s, ex, conn.clone(), po.clone(), pins.contains(&s.id), false)
    };
    let mut core: Vec<SidebarSession> = client.sessions.iter().map(to_sb).collect();
    let is_act = |s: &&Session| !client.session_extras.get(&s.id).is_some_and(|e| e.archived);
    let act_it = client.sessions.iter().filter(is_act).map(|s| s.id.as_str());
    let act_ids: HashSet<&str> = act_it.collect();
    let mut seen: HashSet<String> = core.iter().map(|s| s.id.clone()).collect();
    for (row, _, _) in archived {
        if !act_ids.contains(row.id.as_str()) && seen.insert(row.id.clone()) {
            let mut m = row.clone();
            m.pinned |= pins.contains(&row.id);
            apply_tab_title(client, &profile, &mut m);
            core.push(m);
        }
    }
    let cache = &live.cached_project_sessions;
    merge_explicit_project_sessions(&mut core, projects, cache, &profile, |row| {
        row.pinned |= pins.contains(&row.id);
        apply_tab_title(client, &profile, row);
    });
    sss::enrich_core_sessions(
        &mut core,
        live.dirty_refresh.session_meta.for_profile(&profile),
    );
    let mut opts = SidebarFilterOptions::default();
    (opts.profile, opts.include_archived) = (po, true);
    let visible = filter_sidebar_sessions(&core, &opts);
    let (now_s, dots, guards) = (now_epoch_s(), &ws.session_dots, HashMap::new());
    let now_ms = now_s.saturating_mul(1000);
    let act_projs = active_portal_projects(projects, &visible, Some(&profile), None);
    let (by_proj, ungrouped) =
        crate::live_project::cache::bucket_and_sort_sessions(&visible, &act_projs, projects, dots);
    let project_rows: Vec<_> = act_projs
        .iter()
        .map(|sum| {
            let rows = by_proj
                .get(sum.project.id.as_str())
                .map_or(&[][..], Vec::as_slice);
            let exp = expanded.contains(&sum.project.id);
            let exp_cls = expanded_clusters.get(&(profile.clone(), Some(sum.project.id.clone())));
            let mut row =
                sss::build_project_row(sum, rows, dots, selected_sid, exp, exp_cls, now_s);
            row.mark_read(live.has_read_project(&profile, &row.id));
            row
        })
        .collect();
    let pinned: Vec<ChatRowModel> = build_pinned_entries(&visible, dots, &guards, now_ms)
        .iter()
        .map(|e| {
            let rel = format_relative_time(e.session.recency(), now_s);
            let mut r = ChatRowModel::from_pinned(e, rel, false);
            r.dot_state = resolve_dot_state(&e.session, dots, None, now_ms, None);
            r
        })
        .collect();
    let un_exp = expanded_clusters.get(&(profile.clone(), None));
    let clusters = sss::build_cluster_models(&ungrouped, dots, selected_sid, un_exp, now_s);
    (ws.sidebar.projects, ws.sidebar.pinned, ws.sidebar.clusters) =
        (project_rows, pinned, clusters);
    // Every chat here is archived, so no row says so.
    each_chat(&mut ws.sidebar, |row| row.archived_tag = false);
    if let Some(id) = ws.active_session_id.as_deref() {
        ws.sidebar.sync_selected_session(id);
    }
}
/// Forwards `SessionExtras` metadata onto projected `ChatRowModel` entries, closes the filter
/// popover on profile/gateway switch, and keeps the archived-only view populated when enabled.
pub(crate) fn sync_sidebar_metadata(client: &Client, live: &LiveState, ws: &mut LoadedWorkspace) {
    sync_sidebar_metadata_inner(client, live, ws, || {});
}
#[cfg(test)]
pub(crate) fn sync_sidebar_metadata_with_fp(
    client: &Client,
    live: &LiveState,
    ws: &mut LoadedWorkspace,
    on_fp: impl FnOnce(),
) {
    sync_sidebar_metadata_inner(client, live, ws, on_fp);
}
fn sync_sidebar_metadata_inner(
    client: &Client,
    live: &LiveState,
    ws: &mut LoadedWorkspace,
    on_fp: impl FnOnce(),
) {
    let ptr = Arc::as_ptr(&live.http_client) as usize;
    let prof = norm_profile(&ws.active_profile).to_owned();
    let http_opt = live
        .http_client
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let url = http_opt
        .as_ref()
        .map_or_else(String::new, |c| c.connection().url.clone());
    let (online, show) = (
        client.phase == Phase::Online,
        ws.sidebar.filter.show_archived,
    );
    let scope = show.then(|| (ptr, live.connection_generation, url.clone(), prof.clone()));
    let fp = (show && online && http_opt.is_some()).then(|| {
        on_fp();
        active_fingerprint(client, live, &ws.active_profile)
    });
    let (epoch_h, now) = (hash_of(&client.sidebar_epoch), Instant::now());
    let (ctx_changed, archived, spawn_seq) = with_store(|st| {
        let o = owner_mut(&mut st.owners, &live.http_client, ptr);
        let cur = (url, prof.clone());
        let changed = o.last_ctx.as_ref().is_some_and(|p| p != &cur);
        let reconn = online && (!o.was_online || (o.last_epoch != 0 && o.last_epoch != epoch_h));
        let hid = o.show_archived && !show;
        (o.last_ctx, o.was_online, o.show_archived) = (Some(cur), online, show);
        if online {
            o.last_epoch = epoch_h;
        }
        if hid {
            cancel_owner_inflight(st, ptr, true);
        }
        if reconn {
            st.buckets
                .iter_mut()
                .filter(|(k, _)| k.0 == ptr)
                .for_each(|(_, b)| mark_bucket_stale(b));
        }
        let Some(scope) = scope.as_ref() else {
            return (changed, None, None);
        };
        let mut seq_out = None;
        if let Some(fp) = fp {
            let stale = st.buckets.get(scope).is_none_or(|b| {
                b.last_attempt
                    .is_none_or(|t| now.saturating_duration_since(t) >= ARCHIVED_TTL)
                    || b.fingerprint != Some(fp)
            });
            let dup = st
                .buckets
                .get(scope)
                .is_some_and(|b| b.in_flight && b.in_flight_fp == Some(fp));
            if stale && !dup {
                if !st.buckets.contains_key(scope) {
                    st.evict_oldest(None, MAX_ARCHIVED_SCOPES.saturating_sub(1));
                }
                let seq = next_tick();
                let b = st
                    .buckets
                    .entry(scope.clone())
                    .or_insert_with(|| new_bucket(&live.http_client, seq));
                (b.seq, b.touched, b.in_flight, b.in_flight_fp) = (seq, seq, true, Some(fp));
                seq_out = Some(seq);
            }
        }
        (changed, st.cached.get(scope).map(Arc::clone), seq_out)
    });
    if ctx_changed {
        ws.sidebar.close_filter_menu();
    }
    if let (Some(seq), Some(http), Some(scope), Some(fp)) = (spawn_seq, http_opt, scope, fp) {
        let single_page = archived
            .as_ref()
            .is_some_and(|v| v.len() < ARCHIVED_PAGE_SIZE);
        let (sc_chk, sc_done, conn_id) = (scope.clone(), scope.clone(), ws.connection_id.clone());
        let b = std::thread::Builder::new().name("wings-archived-sessions".into());
        let ok = b.spawn(move || {
            let guard = InFlightGuard::new(sc_done, seq);
            let res = fetch_archived_conditional(&http, &prof, &conn_id, single_page, || {
                is_seq_current(&sc_chk, seq)
            });
            finish_archived(&guard.scope, seq, fp, res.map_err(|_| ()));
            guard.disarm();
        });
        if ok.is_err() {
            finish_archived(&scope, seq, fp, Err(()));
        }
    }
    if !show && live.project_cache.skip_metadata_scan() {
        return;
    }
    let archived = archived.as_deref().unwrap_or(&[]);
    if show {
        rebuild_archived_active_agent(client, live, ws, archived);
    }
    let metrics: HashMap<&str, (u64, f64)> = archived
        .iter()
        .map(|e| (e.0.id.as_str(), (e.1, e.2)))
        .collect();
    let act_at: HashMap<&str, f64> = client
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), s.active_at))
        .collect();
    ws.sidebar.visit_all_rows_mut(|row| {
        if let Some(ex) = client.session_extras.get(&row.id) {
            (row.tokens, row.cost_usd_bits) = (ex.tokens, encode_sort_f64(ex.cost_usd));
            if ex.created_at.is_finite() && ex.created_at > 0.0 {
                row.created_at_bits = encode_sort_f64(ex.created_at);
            }
            if row.source.trim().is_empty() && !ex.source.trim().is_empty() {
                row.source = ex.source.clone();
            }
            row.archived |= ex.archived;
        }
        if let Some(&(tokens, cost)) = metrics.get(row.id.as_str()) {
            if row.tokens == 0 {
                row.tokens = tokens;
            }
            if row.cost_usd_bits == 0 {
                row.cost_usd_bits = encode_sort_f64(cost);
            }
        }
        if let Some(&at) = act_at.get(row.id.as_str())
            && at.is_finite()
            && at > 0.0
            && row.updated_at_bits == 0
        {
            row.updated_at_bits = encode_sort_f64(at);
        }
    });
}
fn hydrate_row(row: &mut ChatRowModel, sessions: &HashMap<String, SessionRecord>) {
    let Some(rec) = sessions.get(&row.id) else {
        return;
    };
    if row.tokens == 0 {
        let total = rec
            .input_tokens
            .unwrap_or(0)
            .saturating_add(rec.output_tokens.unwrap_or(0));
        if total > 0 {
            row.tokens = total;
        }
    }
    if row.created_at_bits == 0
        && let Some(started) = rec.started_at
    {
        row.created_at_bits = encode_sort_f64(started as f64);
    }
}
fn hydrate_fixture_metrics(ws: &mut LoadedWorkspace) {
    let sessions = &ws.sessions;
    ws.sidebar.visit_all_rows_mut(|r| hydrate_row(r, sessions));
    for agent in &mut ws.agents {
        sss::visit_project_rows_mut(&mut agent.projects, |r| hydrate_row(r, sessions));
        let cr = agent
            .clusters
            .iter_mut()
            .flat_map(|c| std::iter::once(&mut c.parent).chain(&mut c.children));
        for row in agent.pinned.iter_mut().chain(cr) {
            hydrate_row(row, sessions);
        }
    }
}
impl WingsWorkspace {
    fn ensure_archived_notify(&self, window: &mut Window, cx: &mut Context<Self>) {
        let ptr = Arc::as_ptr(&self.live.http_client) as usize;
        let wake = cx
            .try_global::<RuntimeGlobal>()
            .and_then(RuntimeGlobal::handle)
            .map(|h| h.inbox().wake.clone());
        let rx = with_store(|st| {
            let o = owner_mut(&mut st.owners, &self.live.http_client, ptr);
            (o.show_archived, o.wake) = (true, wake);
            if o.notify_tx.as_ref().is_some_and(|tx| !tx.is_closed()) {
                return None;
            }
            let (tx, rx) = async_channel::bounded(1);
            o.notify_tx = Some(tx);
            Some(rx)
        });
        if let Some(rx) = rx {
            cx.spawn_in(window, async move |weak, cx| {
                while rx.recv().await.is_ok() {
                    if weak
                        .update_in(cx, |t, w, cx| t.sync_from_client(w, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
    }
    pub(crate) fn apply_sidebar_filter(
        &mut self,
        action: SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev = crate::secondary::bridge_push_glue::snapshot_filter(self);
        if !self.workspace.sidebar.apply(action) {
            return;
        }
        crate::secondary::bridge_push_glue::persist_filter(self, prev, cx);
        let now_archived = self.workspace.sidebar.filter.show_archived;
        if prev.1 != now_archived && self.is_live_mode() {
            if now_archived {
                self.ensure_archived_notify(window, cx);
                invalidate_archived_cache_for(&self.live);
            } else {
                let ptr = Arc::as_ptr(&self.live.http_client) as usize;
                with_store(|st| cancel_owner_inflight(st, ptr, true));
            }
            self.sync_live_after(window, cx);
        } else if !self.is_live_mode() {
            hydrate_fixture_metrics(&mut self.workspace);
        }
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) fn test_store_archived_batch(
    http: &SharedHttpProxy,
    gen_id: u64,
    profile: &str,
    sessions: Option<Vec<SidebarSession>>,
) -> (usize, usize, Option<(usize, usize)>) {
    let ptr = Arc::as_ptr(http) as usize;
    let scope: Scope = (ptr, gen_id, String::new(), profile.to_owned());
    with_store(|st| {
        if let Some(rows) = sessions {
            let seq = next_tick();
            owner_mut(&mut st.owners, http, ptr).show_archived = true;
            st.buckets.insert(scope.clone(), new_bucket(http, seq));
            st.store_entries(&scope, rows.into_iter().map(|s| (s, 0, 0.0)).collect());
        }
        let info = st
            .cached
            .get(&scope)
            .map(|a| (a.len(), Arc::as_ptr(a) as *const () as usize));
        (
            st.buckets.len(),
            st.cached.values().map(|v| v.len()).sum(),
            info,
        )
    })
}
#[cfg(test)]
#[path = "sidebar_filter_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sidebar_filter_owner_tests.rs"]
mod m1_tests;
