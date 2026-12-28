//! Native, on-demand Library item indexer owned by [`super::GatewayPortalUpstream`].
//!
//! Starts only when the embedded Library page calls `library.start` (never at boot or while the
//! page is unopened), runs off the UI thread so walks survive hiding or evicting the web view,
//! extracts items natively via `wings_protocol::chat_items` (so raw transcript JSON never crosses
//! `evaluateJavaScript`), orders small chats and fast tail reads ahead of huge transcripts, pages
//! `limit = 250` with adaptive fallback on oversized pages and bounded concurrency (`<= 2`,
//! dropping to `1` while a reply is running), pauses cleanly after the current chat/batch when
//! every viewer leaves Library, shares one read across windows, cancels in-flight work immediately
//! on sign-out or connection removal, checkpoints partial progress through `SavedChats`, and
//! avoids full offset-0 re-reads on quiet visits following a single incremental tail read.

#[path = "library_index_fetch.rs"]
mod fetch;
#[path = "library_index_persist.rs"]
mod persist;
#[path = "library_index_store.rs"]
mod store;
#[cfg(test)]
#[path = "library_index_tests.rs"]
mod tests;
#[path = "library_index_walk.rs"]
mod walk;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use store::{
    ChatEntry, IndexData, LIBRARY_SLOT, SessionRow, StoredItem, WalkCheckpoint, merge_items, now_ms,
};
use tokio::sync::watch;
use wings_protocol::api::Connection;
use wings_protocol::core::load_saved_library;
use wings_protocol::credentials::{normalize_base_url, runtime_headers, runtime_oauth};

use super::GatewayPortalUpstream;
use super::connection_store::delete_token_in;
use crate::live_rest::shared_runtime;

const COALESCE_DONE_MS: i64 = 1_500;
const MAX_POLL_WAIT_MS: u64 = 5_000;
const PERSIST_DEBOUNCE_MS: u64 = 750;
const NOTIFY_COALESCE_MS: u64 = 250;
const HEARTBEAT_NOTIFY_SECS: u64 = 10;
const WATCHER_IDLE_SECS: u64 = 15;

static REPLY_RUNNING: AtomicBool = AtomicBool::new(false);

/// Records whether any chat currently has a running reply so Library reads gently (`concurrency=1`).
pub(crate) fn set_reply_running(running: bool) {
    REPLY_RUNNING.store(running, Ordering::Relaxed);
}

fn reply_running() -> bool {
    REPLY_RUNNING.load(Ordering::Relaxed)
}

#[derive(Default)]
struct Inner {
    scope_key: Option<String>,
    connection: Option<Connection>,
    epoch: u64,
    data: IndexData,
    revision: u64,
    running: bool,
    done: bool,
    paused: bool,
    watchers: HashSet<String>,
    last_poll_at: Option<Instant>,
    finished_at: Option<i64>,
    last_owner: Option<String>,
    published_items: bool,
    last_list: Option<Value>,
    last_error: Option<(u16, String)>,
    failed_ids: Vec<(String, u16, String)>,
    dirty: bool,
    persist_in_flight: bool,
    last_persist_seq: Option<u64>,
    last_persisted_at: Option<Instant>,
    last_notify_at: Option<Instant>,
}

/// Process-local Library indexer shared across windows targeting the same store folder.
pub(crate) struct LibraryIndex {
    inner: Mutex<Inner>,
    notify: Condvar,
    epoch_tx: watch::Sender<u64>,
    store_dir: Option<PathBuf>,
}

/// Shared handle held by [`GatewayPortalUpstream`] so all windows default to one [`LibraryIndex`],
/// while isolated tests calling `set_store_dir` share only within the same directory.
#[derive(Clone)]
pub(crate) struct LibraryIndexHandle(Arc<Mutex<Arc<LibraryIndex>>>);

impl Default for LibraryIndexHandle {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(LibraryIndex::for_dir(None))))
    }
}

impl LibraryIndexHandle {
    fn get(&self) -> Arc<LibraryIndex> {
        Arc::clone(&lock(&self.0))
    }

    pub(crate) fn set_store_dir(&self, dir: PathBuf) {
        *lock(&self.0) = LibraryIndex::for_dir(Some(dir));
    }

    pub(crate) fn on_connection_change(
        &self,
        prev: Option<&Connection>,
        next: Option<&Connection>,
    ) {
        self.get().on_connection_change(prev, next);
    }

    pub(crate) fn on_suspend(&self) {
        self.get().on_suspend();
    }

    pub(crate) fn forget_connection(&self, conn_id: &str, unshared_url: Option<&str>) {
        self.get().forget_connection(conn_id, unshared_url);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn scope_key_for(conn: &Connection) -> String {
    let base = normalize_base_url(&conn.url);
    let mut parts = vec![base];
    if conn.oauth {
        if let Some(who) = runtime_oauth(&conn.url) {
            parts.push(format!("oauth:{}:{}", who.provider, who.user_id));
        } else {
            parts.push(format!("oauth-tok:{}", conn.token.len()));
        }
    } else if !conn.token.trim().is_empty() {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in conn.token.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        parts.push(format!("tok:{h:016x}"));
    } else {
        parts.push("anon".to_owned());
    }
    let mut hdrs = runtime_headers(&conn.url);
    hdrs.sort_unstable();
    for (k, v) in hdrs {
        parts.push(format!("{k}:{v}"));
    }
    parts.join("\0")
}

/// Clears saved Library data and (when unshared) the stored token for a removed connection.
pub(super) fn forget_removed_connection(
    up: &GatewayPortalUpstream,
    id: &str,
    unshared_url: Option<&str>,
    dir: Option<&Path>,
) {
    up.library_index.forget_connection(id, unshared_url);
    if let Some(u) = unshared_url {
        delete_token_in(dir, u, false);
    }
}

/// Dispatches `library.start`, `library.poll`, `library.leave`, and `library.snapshot` bridge calls.
pub(crate) fn handle_bridge(
    up: &GatewayPortalUpstream,
    method: &str,
    args: &[Value],
) -> Option<Value> {
    let arg = args.first().and_then(Value::as_object);
    let owner = arg
        .and_then(|o| o.get("owner"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local");
    let watch_id = arg
        .and_then(|o| o.get("watchId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let idx = up.library_index.get();
    Some(match method {
        "library.snapshot" => idx.snapshot(up, owner),
        "library.leave" => idx.leave(watch_id),
        "library.start" => {
            let limit = arg
                .and_then(|o| o.get("limit"))
                .and_then(Value::as_u64)
                .unwrap_or(30)
                .clamp(1, 60);
            let min_messages = arg
                .and_then(|o| o.get("minMessages"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1);
            let force = arg
                .and_then(|o| o.get("force"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let wid = if watch_id.is_empty() {
                "default"
            } else {
                watch_id
            };
            idx.start(up, owner, wid, limit, min_messages, force)
        }
        "library.poll" => {
            let since = arg
                .and_then(|o| o.get("sinceRevision"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let wait_ms = arg
                .and_then(|o| o.get("waitMs"))
                .and_then(Value::as_u64)
                .unwrap_or(MAX_POLL_WAIT_MS)
                .min(MAX_POLL_WAIT_MS);
            idx.poll(owner, watch_id, since, wait_ms)
        }
        _ => return None,
    })
}

fn registry() -> &'static Mutex<HashMap<Option<PathBuf>, Weak<LibraryIndex>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<Option<PathBuf>, Weak<LibraryIndex>>>> =
        OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// Bound the *whole* quit operation, including locks held by readers and
/// snapshot serialization. GPUI's quit deadline covers returned futures only.
pub fn flush_pending_saves() {
    let (done, wait) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("wings-library-quit".into())
        .spawn(move || {
            flush_live_indices();
            let _ = done.send(());
        });
    let _ = wait.recv_timeout(std::time::Duration::from_millis(150));
}

fn flush_live_indices() {
    let live = {
        let mut map = lock(registry());
        map.retain(|_, v| v.strong_count() > 0);
        map.values().filter_map(Weak::upgrade).collect()
    };
    persist::flush_indices(live);
}

impl LibraryIndex {
    fn for_dir(dir: Option<PathBuf>) -> Arc<Self> {
        let mut map = lock(registry());
        map.retain(|_, v| v.strong_count() > 0);
        if let Some(existing) = map.get(&dir).and_then(Weak::upgrade) {
            return existing;
        }
        let (epoch_tx, _) = watch::channel(0);
        let created = Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            notify: Condvar::new(),
            epoch_tx,
            store_dir: dir.clone(),
        });
        map.insert(dir, Arc::downgrade(&created));
        created
    }

    fn dir(&self) -> Option<PathBuf> {
        self.store_dir.clone()
    }

    fn bump_epoch(&self, g: &mut Inner) {
        g.epoch = g.epoch.wrapping_add(1);
        let _ = self.epoch_tx.send_replace(g.epoch);
    }

    /// Cancels any active walk immediately and clears in-memory state when the gateway or identity changes.
    fn on_connection_change(&self, prev: Option<&Connection>, next: Option<&Connection>) {
        let same =
            matches!((prev, next), (Some(a), Some(b)) if scope_key_for(a) == scope_key_for(b));
        if same {
            return;
        }
        let mut g = lock(&self.inner);
        // Ignore an offline/unrelated window clearing `None` when another gateway is active.
        if next.is_none()
            && let Some(active_key) = g.scope_key.as_deref()
            && prev.is_none_or(|p| scope_key_for(p) != active_key)
        {
            return;
        }
        self.bump_epoch(&mut g);
        g.scope_key = None;
        g.connection = None;
        g.data = IndexData::default();
        g.running = false;
        g.done = true;
        g.paused = false;
        g.watchers.clear();
        g.finished_at = None;
        g.last_owner = None;
        g.published_items = false;
        g.last_list = None;
        g.last_error = Some((503, "gateway connection changed".to_owned()));
        g.failed_ids.clear();
        g.dirty = false;
        g.persist_in_flight = false;
        g.last_persist_seq = None;
        g.revision = g.revision.wrapping_add(1);
        g.last_notify_at = Some(Instant::now());
        self.notify.notify_all();
    }

    /// Cancels any active walk while keeping cached/persisted state for transient network drops.
    fn on_suspend(&self) {
        let mut g = lock(&self.inner);
        if g.running {
            self.bump_epoch(&mut g);
            g.running = false;
            g.done = true;
            g.paused = false;
            g.watchers.clear();
            g.last_error = Some((503, "gateway connection suspended".to_owned()));
            g.revision = g.revision.wrapping_add(1);
            g.last_notify_at = Some(Instant::now());
            self.notify.notify_all();
        }
    }

    /// Drops cached and saved Library entries owned by a removed connection id (and its gateway
    /// folder when `unshared_url` is given).
    fn forget_connection(&self, conn_id: &str, unshared_url: Option<&str>) {
        let dir = self.dir();
        let mut wait =
            unshared_url.map(|url| persist::enqueue_forget_gateway(dir.clone(), url.to_owned()));
        let mut g = lock(&self.inner);
        let conn_matches = g
            .connection
            .as_ref()
            .zip(unshared_url)
            .is_some_and(|(c, u)| normalize_base_url(&c.url) == normalize_base_url(u));
        if conn_matches {
            if let Some(conn) = g.connection.clone() {
                wait = Some(persist::enqueue_forget_library(dir, conn));
            }
            self.bump_epoch(&mut g);
            g.data = IndexData::default();
            g.running = false;
            g.done = true;
            g.paused = false;
            g.watchers.clear();
            g.last_list = None;
            g.dirty = false;
            g.persist_in_flight = false;
            g.last_persist_seq = None;
            g.revision = g.revision.wrapping_add(1);
            g.last_notify_at = Some(Instant::now());
            drop(g);
            if let Some(seq) = wait {
                let _ = persist::wait_seq(seq, persist::FLUSH_TIMEOUT);
            }
            self.notify.notify_all();
            return;
        }
        let before = g.data.chats.len();
        g.data
            .chats
            .retain(|_, c| c.row_connection_id.as_deref() != Some(conn_id));
        if g.data.chats.len() != before {
            g.dirty = true;
            g.revision = g.revision.wrapping_add(1);
            g.last_notify_at = Some(Instant::now());
            if let Some(conn) = g.connection.clone() {
                let scope = g.scope_key.clone().unwrap_or_else(|| scope_key_for(&conn));
                let bytes = g.data.to_disk_bytes();
                g.dirty = false;
                let seq = persist::enqueue_save(dir, scope, conn, bytes, None);
                wait = Some(seq);
                drop(g);
                if let Some(seq) = wait {
                    let _ = persist::wait_seq(seq, persist::FLUSH_TIMEOUT);
                }
                self.notify.notify_all();
                return;
            }
        }
        drop(g);
        if let Some(seq) = wait {
            let _ = persist::wait_seq(seq, persist::FLUSH_TIMEOUT);
        }
    }

    fn ensure_loaded(&self, g: &mut Inner, conn: &Connection, dir: Option<&Path>) {
        let key = scope_key_for(conn);
        if g.scope_key.as_deref() == Some(key.as_str()) {
            g.connection = Some(conn.clone());
            return;
        }
        self.bump_epoch(g);
        g.scope_key = Some(key);
        g.connection = Some(conn.clone());
        g.data = load_saved_library(conn, LIBRARY_SLOT, dir)
            .and_then(|bytes| IndexData::from_disk_bytes(&bytes))
            .unwrap_or_default();
        g.running = false;
        g.done = false;
        g.paused = false;
        g.watchers.clear();
        g.finished_at = None;
        g.last_owner = None;
        g.published_items = false;
        g.last_list = None;
        g.last_error = None;
        g.failed_ids.clear();
        g.dirty = false;
    }

    fn response_json(g: &Inner, owner: &str, include_snapshot: bool) -> Value {
        let snapshot =
            if include_snapshot && (!g.data.chats.is_empty() || g.data.checked_at.is_some()) {
                Some(g.data.encode_wire_snapshot(owner))
            } else {
                None
            };
        let (error, status) = match &g.last_error {
            Some((code, msg)) => (Value::String(msg.clone()), json!(code)),
            None => (Value::Null, Value::Null),
        };
        let failed: Vec<Value> = g
            .failed_ids
            .iter()
            .map(|(id, code, msg)| json!({ "id": id, "status": code, "message": msg }))
            .collect();
        json!({
            "ok": true,
            "owner": owner,
            "revision": g.revision,
            "done": g.done,
            "paused": g.paused,
            "snapshot": snapshot,
            "list": if g.done && !g.paused && g.last_error.is_none() { g.last_list.clone() } else { None },
            "error": error,
            "status": status,
            "failedIds": failed,
        })
    }

    fn snapshot(&self, up: &GatewayPortalUpstream, owner: &str) -> Value {
        let Some(client) = up.http_client() else {
            return json!({ "ok": true, "owner": owner, "revision": 0, "snapshot": Value::Null });
        };
        let dir = self.dir();
        let _ = persist::flush_dir(&dir, persist::FLUSH_TIMEOUT);
        let mut g = lock(&self.inner);
        self.ensure_loaded(&mut g, client.connection(), dir.as_deref());
        let snap = (!g.data.chats.is_empty()).then(|| g.data.encode_wire_snapshot(owner));
        json!({ "ok": true, "owner": owner, "revision": g.revision, "snapshot": snap })
    }

    fn leave(&self, watch_id: &str) -> Value {
        let mut g = lock(&self.inner);
        if watch_id.is_empty() {
            g.watchers.clear();
        } else {
            g.watchers.remove(watch_id);
        }
        json!({ "ok": true, "watchers": g.watchers.len() })
    }

    fn start(
        self: &Arc<Self>,
        up: &GatewayPortalUpstream,
        owner: &str,
        watch_id: &str,
        limit: u64,
        min_messages: u64,
        force: bool,
    ) -> Value {
        let Some(client) = up.http_client() else {
            let g = lock(&self.inner);
            return json!({
                "ok": true,
                "owner": owner,
                "revision": g.revision,
                "done": true,
                "paused": false,
                "error": "no active gateway connection",
                "status": 503,
                "failedIds": [],
            });
        };
        let dir = self.dir();
        let _ = persist::flush_dir(&dir, persist::FLUSH_TIMEOUT);
        let mut g = lock(&self.inner);
        self.ensure_loaded(&mut g, client.connection(), dir.as_deref());
        g.watchers.insert(watch_id.to_owned());
        g.last_poll_at = Some(Instant::now());
        if g.running {
            return Self::response_json(&g, owner, true);
        }
        let fresh_done = g.done
            && !g.paused
            && !force
            && g.last_error.is_none()
            && g.last_list.is_some()
            && g.last_owner.as_deref() != Some(owner)
            && now_ms().saturating_sub(g.finished_at.unwrap_or(0)) < COALESCE_DONE_MS;
        if fresh_done {
            g.last_owner = Some(owner.to_owned());
            return Self::response_json(&g, owner, true);
        }
        let Some(rt) = shared_runtime() else {
            return json!({
                "ok": true,
                "owner": owner,
                "revision": g.revision,
                "done": true,
                "paused": false,
                "error": "background runtime unavailable",
                "status": 503,
                "failedIds": [],
            });
        };
        g.running = true;
        g.done = false;
        g.paused = false;
        g.last_owner = Some(owner.to_owned());
        g.published_items = g.data.chats.values().any(|c| !c.items.is_empty());
        g.last_error = None;
        g.failed_ids.clear();
        g.revision = g.revision.wrapping_add(1);
        g.last_notify_at = Some(Instant::now());
        let epoch = g.epoch;
        let has_cached = !g.data.chats.is_empty();
        let reply = Self::response_json(&g, owner, has_cached);
        let mut epoch_rx = self.epoch_tx.subscribe();
        drop(g);

        let index = Arc::clone(self);
        let up_clone = up.clone();
        rt.spawn(async move {
            tokio::select! {
                () = index.run_sync(up_clone, client, epoch, limit, min_messages, dir) => {}
                () = async {
                    let _ = epoch_rx.wait_for(|&e| e != epoch).await;
                } => {}
            }
        });
        reply
    }

    fn poll(&self, owner: &str, watch_id: &str, since_revision: u64, wait_ms: u64) -> Value {
        let mut g = lock(&self.inner);
        if !watch_id.is_empty() {
            g.watchers.insert(watch_id.to_owned());
        }
        g.last_poll_at = Some(Instant::now());
        if g.revision > since_revision || g.done {
            return Self::response_json(&g, owner, true);
        }
        let timeout = Duration::from_millis(wait_ms.min(MAX_POLL_WAIT_MS));
        let (g, _) = self
            .notify
            .wait_timeout_while(g, timeout, |st| st.revision <= since_revision && !st.done)
            .unwrap_or_else(|p| p.into_inner());
        let changed = g.revision > since_revision || g.done;
        Self::response_json(&g, owner, changed)
    }

    fn is_live(&self, epoch: u64) -> bool {
        lock(&self.inner).epoch == epoch
    }

    fn should_continue(&self, epoch: u64) -> bool {
        let g = lock(&self.inner);
        g.epoch == epoch
            && !g.watchers.is_empty()
            && g.last_poll_at
                .is_none_or(|t| t.elapsed() < Duration::from_secs(WATCHER_IDLE_SECS))
    }

    fn note_persist_finished(&self, epoch: u64) {
        let mut g = lock(&self.inner);
        g.persist_in_flight = false;
        if g.epoch == epoch {
            g.last_persisted_at = Some(Instant::now());
        }
    }

    fn maybe_persist(
        self: &Arc<Self>,
        epoch: u64,
        conn: &Connection,
        dir: Option<&Path>,
        force: bool,
    ) -> Option<u64> {
        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return None;
        }
        if !g.dirty {
            return (force && g.persist_in_flight)
                .then_some(g.last_persist_seq)
                .flatten();
        }
        if !force
            && (g.persist_in_flight
                || g.last_persisted_at
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(PERSIST_DEBOUNCE_MS)))
        {
            return None;
        }
        g.dirty = false;
        g.persist_in_flight = true;
        let scope = g.scope_key.clone().unwrap_or_else(|| scope_key_for(conn));
        let payload = g.data.to_disk_bytes();
        let seq = persist::enqueue_save(
            dir.map(Path::to_path_buf),
            scope,
            conn.clone(),
            payload,
            Some((Arc::downgrade(self), epoch)),
        );
        g.last_persist_seq = Some(seq);
        Some(seq)
    }

    fn fail_sync(&self, epoch: u64, status: u16, msg: String) {
        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return;
        }
        g.running = false;
        g.done = true;
        g.paused = false;
        g.watchers.clear();
        g.last_error = Some((status, msg));
        g.revision = g.revision.wrapping_add(1);
        g.last_notify_at = Some(Instant::now());
        self.notify.notify_all();
    }

    fn commit_chat(&self, epoch: u64, key: &str, update: impl FnOnce(&mut IndexData)) {
        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return;
        }
        let prev_u = g.data.chats.get(key).map_or(0, |c| c.updated_at);
        let prev_items = g.data.chats.get(key).map(|c| c.items.clone());
        update(&mut g.data);
        let mut items_changed = true;
        if let Some(entry) = g.data.chats.get_mut(key) {
            items_changed = prev_items.as_deref() != Some(entry.items.as_slice());
            entry.updated_at = now_ms().max(prev_u + 1);
        }
        g.dirty = true;
        let first_items = !g.published_items && g.data.chats.values().any(|c| !c.items.is_empty());
        let elapsed = g.last_notify_at.map_or(Duration::MAX, |t| t.elapsed());
        let due = first_items
            || (items_changed && elapsed >= Duration::from_millis(NOTIFY_COALESCE_MS))
            || elapsed >= Duration::from_secs(HEARTBEAT_NOTIFY_SECS);
        if due {
            if first_items {
                g.published_items = true;
            }
            g.revision = g.revision.wrapping_add(1);
            g.last_notify_at = Some(Instant::now());
            self.notify.notify_all();
        }
    }

    async fn pause_sync(self: &Arc<Self>, epoch: u64, conn: &Connection, dir: Option<&Path>) {
        if let Some(seq) = self.maybe_persist(epoch, conn, dir, true) {
            persist::wait_async(seq).await;
        }
        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return;
        }
        g.running = false;
        g.done = true;
        g.paused = true;
        g.revision = g.revision.wrapping_add(1);
        g.last_notify_at = Some(Instant::now());
        self.notify.notify_all();
    }

    async fn finish_sync(
        self: &Arc<Self>,
        epoch: u64,
        conn: &Connection,
        dir: Option<&Path>,
        failed_ids: Vec<(String, u16, String)>,
        all_failed: bool,
    ) {
        {
            let mut g = lock(&self.inner);
            if g.epoch != epoch {
                return;
            }
            if !all_failed {
                g.data.checked_at = Some(now_ms());
                g.dirty = true;
            }
        }
        // Persist before flipping `done = true` without blocking the HTTP worker threads.
        if let Some(seq) = self.maybe_persist(epoch, conn, dir, true) {
            persist::wait_async(seq).await;
        }
        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return;
        }
        let now = now_ms();
        g.running = false;
        g.done = true;
        g.paused = false;
        g.watchers.clear();
        g.finished_at = Some(now);
        if all_failed {
            let status = failed_ids.first().map_or(502, |f| f.1);
            g.last_error = Some((status, "Failed to read recent chats".to_owned()));
        }
        g.failed_ids = failed_ids;
        g.revision = g.revision.wrapping_add(1);
        g.last_notify_at = Some(Instant::now());
        self.notify.notify_all();
    }

    fn save_checkpoint(
        &self,
        epoch: u64,
        key: &str,
        row: &SessionRow,
        next_offset: u64,
        last_row_id: Option<i64>,
        items: &[StoredItem],
    ) {
        let cp = last_row_id.map(|r| WalkCheckpoint {
            source_marker: row.marker.clone(),
            next_offset,
            last_row_id: r,
            items: items.to_vec(),
        });
        self.commit_chat(epoch, key, |d| {
            let entry = d.chats.entry(key.to_owned()).or_insert_with(|| ChatEntry {
                session_id: row.id.clone(),
                profile: row.profile.clone(),
                row_connection_id: row.row_connection_id.clone(),
                title: row.title.clone(),
                last_active_ms: row.last_active_ms,
                marker: None,
                indexed_count: None,
                last_row_id: None,
                updated_at: 0,
                items: Vec::new(),
                checkpoint: None,
            });
            entry.title.clone_from(&row.title);
            entry.last_active_ms = row.last_active_ms;
            // Merge so existing items stay visible while a full re-scan is in flight;
            // `upsert_complete` replaces with the exact final set when the walk ends.
            entry.items = merge_items(&entry.items, items.to_vec());
            entry.checkpoint = cp;
        });
    }

    fn mark_deleted(&self, epoch: u64, key: &str) {
        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return;
        }
        let prev_u = g.data.chats.remove(key).map_or(0, |c| c.updated_at);
        g.data
            .removed
            .insert(key.to_owned(), now_ms().max(prev_u + 1));
        g.dirty = true;
        g.revision = g.revision.wrapping_add(1);
        g.last_notify_at = Some(Instant::now());
        self.notify.notify_all();
    }
}
