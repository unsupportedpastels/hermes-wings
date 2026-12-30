//! In-memory settings cache, in-flight singleflight coalescing, and route prefetch
//! for [`GatewayPortalUpstream`].
//!
//! Schema (`/api/config/schema`) and provider catalogs (`/api/model/options`, excluding
//! explicit `refresh=1` and `picker_usage=1`) are served stale-while-revalidate across
//! settings opens (including after the webview is dropped and recreated) and refreshed
//! in the background. Saved settings (`/api/config`, `/api/delegation/routing`) are
//! never returned from cache to `api_request`; they are kept strictly as read-only
//! previews behind `settings.preview` so the page cannot edit or autosave from an old
//! record. Everything stays in memory only (never on disk or in logs) and is dropped on
//! gateway/account change, sign-out, reconnect, agent change, and mutating writes.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use serde_json::{Value, json};
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest, connection_identity_digest};
use wings_webview::embed::{UpstreamError, UpstreamResponse};

use super::{lock_or, map_proxy_error};

#[path = "upstream_settings_cache_dispatch.rs"]
mod dispatch;
#[path = "upstream_settings_cache_rules.rs"]
mod rules;

use rules::{canonical_query, has_no_store, hash_bytes, is_preview_eligible, normalize_opt};

pub(crate) const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_SWR_ENTRIES: usize = 16;
const MAX_PREVIEW_ENTRIES: usize = 16;

pub(super) type FlightResult = Result<UpstreamResponse, UpstreamError>;

/// Emitted when a background refresh replaces a previously served SWR entry with different bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CacheUpdate {
    pub path: String,
    pub query: String,
    pub profile: String,
    pub connection_id: String,
}

impl CacheUpdate {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "query": self.query,
            "profile": self.profile,
            "connectionId": self.connection_id,
        })
    }
}

pub(crate) type UpdateCallback = Arc<dyn Fn(CacheUpdate) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct CacheKey {
    pub(super) connection_id: String,
    pub(super) profile: String,
    pub(super) path: String,
    pub(super) query: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct FlightKey {
    pub(super) epoch: u64,
    pub(super) digest: [u8; 32],
    pub(super) key: CacheKey,
}

pub(super) struct SwrEntry {
    pub(super) reply: UpstreamResponse,
    pub(super) hash: u64,
    pub(super) visit: u64,
    bytes: usize,
    pub(super) touched: u64,
}

struct PreviewEntry {
    body: Vec<u8>,
    bytes: usize,
    touched: u64,
}

#[derive(Default)]
pub(super) struct InFlightSlot {
    outcome: Mutex<Option<FlightResult>>,
    ready: Condvar,
}

impl InFlightSlot {
    fn finish(&self, res: FlightResult) {
        let mut guard = lock_or(&self.outcome);
        if guard.is_none() {
            *guard = Some(res);
            self.ready.notify_all();
        }
    }

    pub(super) fn wait(&self) -> FlightResult {
        let mut guard = lock_or(&self.outcome);
        loop {
            if let Some(res) = guard.as_ref() {
                return res.clone();
            }
            guard = self.ready.wait(guard).unwrap_or_else(|p| p.into_inner());
        }
    }
}

struct FlightGuard {
    cache: Arc<SettingsCache>,
    flight_key: FlightKey,
    slot: Arc<InFlightSlot>,
    settled: bool,
}

impl FlightGuard {
    fn complete(mut self, res: FlightResult) -> FlightResult {
        self.settled = true;
        self.slot.finish(res.clone());
        res
    }
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.cache.remove_flight(&self.flight_key, &self.slot);
            self.slot.finish(Err(UpstreamError::Transport(
                "in-flight settings request cancelled".to_owned(),
            )));
        }
    }
}

pub(super) struct Inner {
    pub(super) epoch: u64,
    pub(super) visit_seq: u64,
    tick: u64,
    seeded_rev: u64,
    conn_digest: Option<[u8; 32]>,
    pub(super) active_profile: String,
    own_id: String,
    pub(super) swr: HashMap<CacheKey, SwrEntry>,
    previews: HashMap<CacheKey, PreviewEntry>,
    pub(super) in_flight: HashMap<FlightKey, Arc<InFlightSlot>>,
    total_bytes: usize,
    on_update: Option<UpdateCallback>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            epoch: 1,
            visit_seq: 1,
            tick: 0,
            seeded_rev: 0,
            conn_digest: None,
            active_profile: String::new(),
            own_id: String::new(),
            swr: HashMap::new(),
            previews: HashMap::new(),
            in_flight: HashMap::new(),
            total_bytes: 0,
            on_update: None,
        }
    }
}

impl Inner {
    pub(super) fn own_id(&self) -> &str {
        match self.own_id.trim() {
            "" => "local",
            id => id,
        }
    }

    pub(super) fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn clear_entries(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.swr.clear();
        self.previews.clear();
        self.in_flight.clear();
        self.total_bytes = 0;
    }

    pub(super) fn insert_swr(
        &mut self,
        key: CacheKey,
        reply: UpstreamResponse,
        hash: u64,
        visit: u64,
    ) {
        let bytes = reply.body.len();
        if bytes > MAX_ENTRY_BYTES {
            return;
        }
        let touched = self.next_tick();
        if let Some(prev) = self.swr.insert(
            key,
            SwrEntry {
                reply,
                hash,
                visit,
                bytes,
                touched,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_lru();
    }

    fn insert_preview(&mut self, key: CacheKey, body: Vec<u8>) {
        let bytes = body.len();
        if bytes > MAX_ENTRY_BYTES {
            return;
        }
        let touched = self.next_tick();
        if let Some(prev) = self.previews.insert(
            key,
            PreviewEntry {
                body,
                bytes,
                touched,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_lru();
    }

    fn evict_lru(&mut self) {
        while self.swr.len() > MAX_SWR_ENTRIES {
            let Some(k) = self
                .swr
                .iter()
                .min_by_key(|(_, e)| e.touched)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(old) = self.swr.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            }
        }
        while self.previews.len() > MAX_PREVIEW_ENTRIES {
            let Some(k) = self
                .previews
                .iter()
                .min_by_key(|(_, e)| e.touched)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(old) = self.previews.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            }
        }
        while self.total_bytes > MAX_TOTAL_BYTES {
            let oldest_swr = self
                .swr
                .iter()
                .min_by_key(|(_, e)| e.touched)
                .map(|(k, e)| (k.clone(), e.touched));
            let oldest_prev = self
                .previews
                .iter()
                .min_by_key(|(_, e)| e.touched)
                .map(|(k, e)| (k.clone(), e.touched));
            match (oldest_swr, oldest_prev) {
                (Some((ks, ts)), Some((_, tp))) if ts <= tp => {
                    if let Some(old) = self.swr.remove(&ks) {
                        self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                    }
                }
                (_, Some((kp, _))) => {
                    if let Some(old) = self.previews.remove(&kp) {
                        self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                    }
                }
                (Some((ks, _)), None) => {
                    if let Some(old) = self.swr.remove(&ks) {
                        self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                    }
                }
                (None, None) => break,
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct SettingsCache(pub(super) Mutex<Inner>);

impl SettingsCache {
    pub(crate) fn set_connection(&self, conn: Option<&Connection>) {
        let mut inner = lock_or(&self.0);
        inner.conn_digest = conn.map(connection_identity_digest);
        inner.active_profile = conn.map_or_else(String::new, |c| c.profile.trim().to_owned());
    }

    pub(crate) fn set_own_id(&self, id: &str) {
        let mut inner = lock_or(&self.0);
        if inner.own_id != id {
            id.clone_into(&mut inner.own_id);
            inner.clear_entries();
        }
    }

    pub(crate) fn forget(&self) {
        let mut inner = lock_or(&self.0);
        inner.clear_entries();
        inner.conn_digest = None;
        inner.active_profile.clear();
        inner.seeded_rev = 0;
    }

    pub(super) fn forget_for_write(&self) {
        let mut inner = lock_or(&self.0);
        inner.clear_entries();
    }

    pub(crate) fn begin_visit(&self) -> u64 {
        let mut inner = lock_or(&self.0);
        inner.visit_seq = inner.visit_seq.wrapping_add(1).max(1);
        inner.visit_seq
    }

    pub(crate) fn set_on_update(&self, cb: UpdateCallback) {
        lock_or(&self.0).on_update = Some(cb);
    }

    pub(crate) fn clear_on_update(&self) {
        lock_or(&self.0).on_update = None;
    }

    /// Seeds the `GET /api/model/options?explicit_only=1` SWR entry from an unscoped native
    /// `model.options` snapshot (with `visit = 0` so the next visit serves it and refreshes).
    pub(crate) fn seed_model_options(
        &self,
        expected_digest: [u8; 32],
        profile: &str,
        rev: u64,
        body: &[u8],
    ) -> bool {
        if body.is_empty() || body.len() > MAX_ENTRY_BYTES {
            return false;
        }
        let mut inner = lock_or(&self.0);
        if inner.conn_digest != Some(expected_digest) || rev <= inner.seeded_rev {
            return false;
        }
        let key = CacheKey {
            connection_id: inner.own_id().to_owned(),
            profile: profile.trim().to_owned(),
            path: "/api/model/options".to_owned(),
            query: "explicit_only=1".to_owned(),
        };
        if inner
            .swr
            .get(&key)
            .is_some_and(|e| e.visit >= inner.visit_seq)
        {
            return false;
        }
        inner.seeded_rev = rev;
        let reply = UpstreamResponse {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: body.to_vec(),
        };
        inner.insert_swr(key, reply, hash_bytes(body), 0);
        true
    }

    pub(crate) fn get_preview(
        &self,
        connection_id: Option<&str>,
        profile: Option<&str>,
        path: &str,
        query: Option<&str>,
    ) -> Option<Value> {
        let trimmed = path.trim();
        let (q_prof, sorted_query) = canonical_query(query);
        if !is_preview_eligible(trimmed, &sorted_query) {
            return None;
        }
        let mut inner = lock_or(&self.0);
        let eff_conn = normalize_opt(connection_id).unwrap_or_else(|| inner.own_id().to_owned());
        if eff_conn != inner.own_id() {
            return None;
        }
        let eff_prof = normalize_opt(profile)
            .or(q_prof)
            .unwrap_or_else(|| inner.active_profile.clone());
        let key = CacheKey {
            connection_id: eff_conn,
            profile: eff_prof,
            path: trimmed.to_owned(),
            query: sorted_query,
        };
        let touched = inner.next_tick();
        let entry = inner.previews.get_mut(&key)?;
        entry.touched = touched;
        serde_json::from_slice(&entry.body).ok()
    }

    #[cfg(test)]
    pub(crate) fn memory_bytes(&self) -> (usize, usize, usize) {
        let inner = lock_or(&self.0);
        let swr_b: usize = inner.swr.values().map(|e| e.bytes).sum();
        let prev_b: usize = inner.previews.values().map(|e| e.bytes).sum();
        (swr_b, prev_b, inner.swr.len() + inner.previews.len())
    }

    fn remove_flight(&self, fk: &FlightKey, slot: &Arc<InFlightSlot>) {
        let mut inner = lock_or(&self.0);
        if inner
            .in_flight
            .get(fk)
            .is_some_and(|cur| Arc::ptr_eq(cur, slot))
        {
            inner.in_flight.remove(fk);
        }
    }

    fn record_flight_result(
        &self,
        fk: &FlightKey,
        slot: &Arc<InFlightSlot>,
        meta: RecordMeta,
        res: &FlightResult,
    ) -> Option<(UpdateCallback, CacheUpdate)> {
        let mut inner = lock_or(&self.0);
        if inner
            .in_flight
            .get(fk)
            .is_some_and(|cur| Arc::ptr_eq(cur, slot))
        {
            inner.in_flight.remove(fk);
        }
        if inner.epoch != fk.epoch || !meta.cacheable {
            return None;
        }
        let Ok(reply) = res else {
            return None;
        };
        if reply.status != 200 || has_no_store(&reply.headers) || reply.body.len() > MAX_ENTRY_BYTES
        {
            return None;
        }
        let mut notify = None;
        if meta.is_swr {
            let new_hash = hash_bytes(&reply.body);
            inner.insert_swr(fk.key.clone(), reply.clone(), new_hash, meta.visit);
            if let Some(old_hash) = meta.notify_if_diff
                && old_hash != new_hash
                && let Some(cb) = inner.on_update.clone()
            {
                notify = Some((
                    cb,
                    CacheUpdate {
                        path: fk.key.path.clone(),
                        query: fk.key.query.clone(),
                        profile: fk.key.profile.clone(),
                        connection_id: fk.key.connection_id.clone(),
                    },
                ));
            }
        }
        if meta.is_preview {
            inner.insert_preview(fk.key.clone(), reply.body.clone());
        }
        notify
    }
}

#[derive(Clone, Copy)]
pub(super) struct RecordMeta {
    pub(super) cacheable: bool,
    pub(super) is_swr: bool,
    pub(super) is_preview: bool,
    pub(super) visit: u64,
    pub(super) notify_if_diff: Option<u64>,
}

pub(super) struct SpawnedFlight {
    pub(super) client: HttpProxyClient,
    pub(super) request: ProxyRequest,
    pub(super) flight_key: FlightKey,
    pub(super) slot: Arc<InFlightSlot>,
    pub(super) meta: RecordMeta,
}

pub(super) fn spawn_flight(cache: Arc<SettingsCache>, name: &'static str, job: SpawnedFlight) {
    let fallback_cache = Arc::clone(&cache);
    let fallback_fk = job.flight_key.clone();
    let fallback_slot = Arc::clone(&job.slot);
    let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
        let _ = run_flight(
            &cache,
            &job.client,
            job.request,
            job.flight_key,
            job.slot,
            job.meta,
        );
    });
    if spawned.is_err() {
        fallback_cache.remove_flight(&fallback_fk, &fallback_slot);
        fallback_slot.finish(Err(UpstreamError::Transport(
            "failed to spawn settings request".to_owned(),
        )));
    }
}

pub(super) fn forward_once(client: &HttpProxyClient, mut request: ProxyRequest) -> FlightResult {
    let path = request.path.clone();
    let response = client.forward_passthrough(&request);
    let (method, owner) = (request.method.as_str(), Some(&*client.connection().url));
    crate::device_consent::after_answer(method, &path, owner, &response);
    wings_protocol::secret::wipe_body(&path, &mut request.body);
    let response = response.map_err(map_proxy_error)?;
    let mut resp_headers = vec![("content-type".to_owned(), response.content_type)];
    resp_headers.extend(response.extra_headers);
    Ok(UpstreamResponse {
        status: response.status,
        headers: resp_headers,
        body: response.body,
    })
}

pub(super) fn run_flight(
    cache: &Arc<SettingsCache>,
    client: &HttpProxyClient,
    request: ProxyRequest,
    flight_key: FlightKey,
    slot: Arc<InFlightSlot>,
    meta: RecordMeta,
) -> FlightResult {
    let guard = FlightGuard {
        cache: Arc::clone(cache),
        flight_key: flight_key.clone(),
        slot: Arc::clone(&slot),
        settled: false,
    };
    let res = forward_once(client, request);
    let notify = cache.record_flight_result(&flight_key, &slot, meta, &res);
    let out = guard.complete(res);
    if let Some((cb, upd)) = notify {
        cb(upd);
    }
    out
}

#[cfg(test)]
#[path = "upstream_settings_cache_tests.rs"]
mod tests;
