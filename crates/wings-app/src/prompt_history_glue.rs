//! Owner-scoped `prompt.history.{list,add}` wiring combining
//! [`wings_protocol::prompt_history::PromptHistorySync`] with bounded
//! [`wings_composer::history_ghost::PromptHistoryCache`] entries for composer ghost completion.
//!
//! State lives per-workspace inside `LiveState` (never a global `static`), is bounded by
//! [`PROMPT_HISTORY_MAX_CONNECTIONS`], [`PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION`], and
//! [`wings_protocol::prompt_history::PROMPT_HISTORY_MAX_ENTRIES`], resets on disconnect / offline reset / collapsed reconnect,
//! and fences stale async RPC completions with both monotonic generation counters and
//! [`PromptHistorySync`] request tokens.

use std::collections::BTreeMap;
use std::time::Instant;

use gpui::{BorrowAppContext, Context};
use serde_json::Value;
use wings_composer::history_ghost::PromptHistoryCache;
use wings_protocol::core::Phase;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::prompt_history::{
    PROMPT_HISTORY_ADD_METHOD, PROMPT_HISTORY_LIST_METHOD, PROMPT_HISTORY_MAX_CONNECTIONS,
    PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION, PromptHistoryAddDecision,
    PromptHistoryConnectionState, PromptHistoryListDecision, PromptHistoryListRequest,
    PromptHistoryScope, PromptHistorySync, parse_add_response, parse_list_response,
};
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

const DEFAULT_CONNECTION_ID: &str = "local";

/// Normalizes a workspace connection identifier, defaulting empty/blank values to `"local"`.
pub(crate) fn normalized_connection_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_CONNECTION_ID
    } else {
        trimmed
    }
}

/// Normalizes a workspace profile name, collapsing empty/blank values to `None`.
pub(crate) fn normalized_profile(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[derive(Clone, Debug)]
struct ScopeCacheSlot {
    slot_id: u64,
    revision: u64,
    last_seq: u64,
    cache: PromptHistoryCache,
    pending_tokens: Option<(u64, u64)>,
}

impl ScopeCacheSlot {
    fn new(slot_id: u64, socket_id: u64, last_seq: u64) -> Self {
        let mut cache = PromptHistoryCache::new();
        let _ = cache.set_socket(Some(socket_id));
        Self {
            slot_id,
            revision: 0,
            last_seq,
            cache,
            pending_tokens: None,
        }
    }
}

#[derive(Clone, Debug)]
struct ConnectionCache {
    socket_id: u64,
    last_seq: u64,
    scopes: BTreeMap<String, ScopeCacheSlot>,
}

impl ConnectionCache {
    fn new(socket_id: u64, last_seq: u64) -> Self {
        Self {
            socket_id,
            last_seq,
            scopes: BTreeMap::new(),
        }
    }

    fn has_pending(&self) -> bool {
        self.scopes.values().any(|s| s.pending_tokens.is_some())
    }

    fn evict_scope_if_full(&mut self, cid: &str, incoming: &str) {
        if self.scopes.contains_key(incoming) {
            return;
        }
        while self.scopes.len() >= PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION {
            let Some(victim) = self
                .scopes
                .iter()
                .min_by_key(|(key, slot)| {
                    let prof = (!key.is_empty()).then_some(key.as_str());
                    let has_entries = !slot.cache.entries(Some(cid), prof).is_empty();
                    (slot.pending_tokens.is_some(), has_entries, slot.last_seq)
                })
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.scopes.remove(&victim);
        }
    }
}

#[derive(Clone, Debug)]
struct PendingListDispatch {
    token: u64,
    generation: u64,
    params: Value,
}

#[derive(Clone, Debug)]
struct PendingAddDispatch {
    generation: u64,
    socket_id: u64,
    scope: PromptHistoryScope,
    text: String,
    params: Value,
}

#[derive(Clone, Debug, Default)]
struct DispatchBatch {
    lists: Vec<PendingListDispatch>,
    adds: Vec<PendingAddDispatch>,
    cache_changed: bool,
}

impl DispatchBatch {
    fn is_empty_rpcs(&self) -> bool {
        self.lists.is_empty() && self.adds.is_empty()
    }
}

/// Owner-scoped `prompt.history.{list,add}` sync state and bounded local cache embedded in
/// `LiveState` (never global).
#[derive(Clone, Debug, Default)]
pub(crate) struct PromptHistoryState {
    sync: PromptHistorySync,
    caches: BTreeMap<String, ConnectionCache>,
    active_connection_id: Option<String>,
    epoch: Option<Instant>,
    generation: u64,
    next_socket_id: u64,
    next_slot_id: u64,
    next_seq: u64,
}

impl PromptHistoryState {
    fn alloc_socket_id(&mut self) -> u64 {
        self.next_socket_id = self.next_socket_id.wrapping_add(1).max(1);
        self.next_socket_id
    }

    fn alloc_slot_id(&mut self) -> u64 {
        self.next_slot_id = self.next_slot_id.wrapping_add(1).max(1);
        self.next_slot_id
    }

    fn alloc_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    fn now_ms(&mut self, now: Instant) -> u64 {
        let origin = *self.epoch.get_or_insert(now);
        u64::try_from(now.saturating_duration_since(origin).as_millis()).unwrap_or(u64::MAX)
    }

    fn evict_connection_if_full(&mut self, incoming: &str) {
        if self.caches.contains_key(incoming) {
            return;
        }
        while self.caches.len() >= PROMPT_HISTORY_MAX_CONNECTIONS {
            let Some(victim) = self
                .caches
                .iter()
                .min_by_key(|(_, conn)| {
                    (conn.has_pending(), !conn.scopes.is_empty(), conn.last_seq)
                })
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.caches.remove(&victim);
        }
    }

    fn ensure_connection_cache(&mut self, cid: &str) -> u64 {
        let seq = self.alloc_seq();
        if let Some(conn) = self.caches.get_mut(cid) {
            conn.last_seq = seq;
            return conn.socket_id;
        }
        self.evict_connection_if_full(cid);
        let socket_id = self.alloc_socket_id();
        self.caches
            .insert(cid.to_owned(), ConnectionCache::new(socket_id, seq));
        socket_id
    }

    fn ensure_scope_slot(&mut self, cid: &str, prof: Option<&str>) -> &mut ScopeCacheSlot {
        let socket_id = self.ensure_connection_cache(cid);
        let seq = self.alloc_seq();
        let key = prof.unwrap_or("");
        let has_slot = self
            .caches
            .get(cid)
            .is_some_and(|conn| conn.scopes.contains_key(key));
        let new_slot_id = (!has_slot).then(|| self.alloc_slot_id());
        let conn = self
            .caches
            .entry(cid.to_owned())
            .or_insert_with(|| ConnectionCache::new(socket_id, seq));
        conn.last_seq = seq;
        if let Some(slot_id) = new_slot_id {
            conn.evict_scope_if_full(cid, key);
            conn.scopes
                .entry(key.to_owned())
                .or_insert_with(|| ScopeCacheSlot::new(slot_id, conn.socket_id, seq))
        } else {
            let slot = conn
                .scopes
                .entry(key.to_owned())
                .or_insert_with(|| ScopeCacheSlot::new(0, conn.socket_id, seq));
            slot.last_seq = seq;
            slot
        }
    }

    fn arm_list_cache(&mut self, req: &PromptHistoryListRequest, now_ms: u64) {
        let cid = req.scope.connection_id.as_str();
        let prof = req.scope.profile.as_deref();
        let slot = self.ensure_scope_slot(cid, prof);
        let cache_token = slot.cache.begin_load(Some(cid), prof, now_ms).or_else(|| {
            slot.cache.reset();
            slot.cache.begin_load(Some(cid), prof, now_ms)
        });
        slot.pending_tokens = cache_token.map(|ct| (req.token, ct));
    }

    fn remember_cached(&mut self, cid: &str, prof: Option<&str>, text: &str) -> bool {
        let slot = self.ensure_scope_slot(cid, prof);
        let before = slot.cache.entries(Some(cid), prof).to_vec();
        let _ = slot.cache.remember(Some(cid), prof, text);
        let changed = before.as_slice() != slot.cache.entries(Some(cid), prof);
        if changed {
            slot.revision = slot.revision.wrapping_add(1);
        }
        changed
    }

    fn begin_list_inner(
        &mut self,
        cid: &str,
        prof: Option<&str>,
        now_ms: u64,
    ) -> Option<PendingListDispatch> {
        match self.sync.begin_list(cid, prof, now_ms) {
            PromptHistoryListDecision::Send(req) => {
                self.arm_list_cache(&req, now_ms);
                Some(PendingListDispatch {
                    token: req.token,
                    generation: self.generation,
                    params: req.params,
                })
            }
            PromptHistoryListDecision::Queued
            | PromptHistoryListDecision::AlreadyPending
            | PromptHistoryListDecision::Fresh
            | PromptHistoryListDecision::Disconnected => None,
        }
    }

    /// Clears all tracked connections, scopes, and cached entries while keeping monotonic tokens,
    /// slot IDs, socket IDs, and generation counters advancing so stale replies are ignored.
    pub(crate) fn reset(&mut self) {
        self.sync.reset();
        self.caches.clear();
        self.active_connection_id = None;
        self.generation = self.generation.wrapping_add(1);
        self.next_socket_id = self.next_socket_id.wrapping_add(1).max(1);
    }

    /// Returns a cleared offline state preserving monotonic counters so `reset_for_offline`
    /// fences off late async replies and prevents `SuggestionSyncCache` stamp collisions.
    pub(crate) fn for_offline(&self) -> Self {
        Self {
            generation: self.generation.wrapping_add(1),
            next_socket_id: self.next_socket_id.wrapping_add(1).max(1),
            next_slot_id: self.next_slot_id,
            next_seq: self.next_seq,
            ..Self::default()
        }
    }

    /// Disconnects `connection_id`, dropping its sync scopes, queued requests, and cached entries.
    pub(crate) fn disconnect(&mut self, connection_id: &str) {
        let cid = normalized_connection_id(connection_id);
        self.sync.disconnect(cid);
        self.caches.remove(cid);
        if self.active_connection_id.as_deref() == Some(cid) {
            self.active_connection_id = None;
        }
    }

    /// Returns the tracked connection phase for `connection_id`.
    pub(crate) fn connection_state(&self, connection_id: &str) -> PromptHistoryConnectionState {
        self.sync
            .connection_state(normalized_connection_id(connection_id))
    }

    /// Returns the cached shared entries (newest first) for `(connection_id, profile)`.
    pub(crate) fn entries(&self, connection_id: &str, profile: &str) -> &[String] {
        let cid = normalized_connection_id(connection_id);
        let prof = normalized_profile(profile);
        self.caches
            .get(cid)
            .and_then(|conn| conn.scopes.get(prof.unwrap_or("")))
            .map_or(&[], |slot| slot.cache.entries(Some(cid), prof))
    }

    /// Returns a lightweight change stamp `(slot_id, revision)` when `(connection_id, profile)`
    /// has non-empty cached entries, or `None` when empty/untracked.
    pub(crate) fn scope_stamp(&self, connection_id: &str, profile: &str) -> Option<(u64, u64)> {
        let cid = normalized_connection_id(connection_id);
        let prof = normalized_profile(profile);
        let slot = self.caches.get(cid)?.scopes.get(prof.unwrap_or(""))?;
        (!slot.cache.entries(Some(cid), prof).is_empty()).then_some((slot.slot_id, slot.revision))
    }

    fn on_phase_at(
        &mut self,
        connection_id: &str,
        profile: &str,
        phase: Phase,
        now: Instant,
    ) -> DispatchBatch {
        let cid = normalized_connection_id(connection_id).to_owned();
        let prof = normalized_profile(profile).map(str::to_owned);
        if let Some(prev) = self.active_connection_id.clone()
            && prev != cid
        {
            self.disconnect(&prev);
        }
        match phase {
            Phase::Setup | Phase::Lost => {
                self.disconnect(&cid);
                DispatchBatch::default()
            }
            Phase::Connecting => {
                let was_connecting =
                    self.sync.connection_state(&cid) == PromptHistoryConnectionState::Connecting;
                self.sync.set_connecting(&cid);
                if !was_connecting {
                    self.caches.remove(&cid);
                }
                self.active_connection_id = Some(cid.clone());
                let _ = self.ensure_connection_cache(&cid);
                let now_ms = self.now_ms(now);
                let _ = self.sync.begin_list(&cid, prof.as_deref(), now_ms);
                DispatchBatch::default()
            }
            Phase::Online => {
                self.active_connection_id = Some(cid.clone());
                let flush = self.sync.set_connected(&cid);
                let _ = self.ensure_connection_cache(&cid);
                let now_ms = self.now_ms(now);
                let mut batch = DispatchBatch::default();
                for req in flush.lists {
                    self.arm_list_cache(&req, now_ms);
                    batch.lists.push(PendingListDispatch {
                        token: req.token,
                        generation: self.generation,
                        params: req.params,
                    });
                }
                if let Some(req) = self.begin_list_inner(&cid, prof.as_deref(), now_ms) {
                    batch.lists.push(req);
                }
                // Re-record flushed adds after `arm_list_cache` so `PromptHistoryCache` keeps them
                // in `sent_during_read` when the initial `prompt.history.list` snapshot lands.
                for add in flush.adds {
                    let add_cid = add.scope.connection_id.clone();
                    let add_prof = add.scope.profile.clone();
                    let socket_id = self.ensure_connection_cache(&add_cid);
                    batch.cache_changed |=
                        self.remember_cached(&add_cid, add_prof.as_deref(), &add.text);
                    batch.adds.push(PendingAddDispatch {
                        generation: self.generation,
                        socket_id,
                        scope: add.scope,
                        text: add.text,
                        params: add.params,
                    });
                }
                batch
            }
        }
    }

    fn ensure_loaded_state(
        &mut self,
        connection_id: &str,
        profile: &str,
        now: Instant,
    ) -> DispatchBatch {
        let cid = normalized_connection_id(connection_id).to_owned();
        let prof = normalized_profile(profile).map(str::to_owned);
        let now_ms = self.now_ms(now);
        let mut batch = DispatchBatch::default();
        if let Some(req) = self.begin_list_inner(&cid, prof.as_deref(), now_ms) {
            batch.lists.push(req);
        }
        batch
    }

    fn record_add(&mut self, connection_id: &str, profile: &str, text: &str) -> DispatchBatch {
        let cid = normalized_connection_id(connection_id).to_owned();
        let prof = normalized_profile(profile).map(str::to_owned);
        match self.sync.request_add(&cid, prof.as_deref(), text) {
            PromptHistoryAddDecision::IgnoredEmpty | PromptHistoryAddDecision::Disconnected => {
                DispatchBatch::default()
            }
            PromptHistoryAddDecision::Queued => DispatchBatch {
                cache_changed: self.remember_cached(&cid, prof.as_deref(), text.trim()),
                ..DispatchBatch::default()
            },
            PromptHistoryAddDecision::Send(req) => {
                let add_cid = req.scope.connection_id.clone();
                let add_prof = req.scope.profile.clone();
                let socket_id = self.ensure_connection_cache(&add_cid);
                let cache_changed = self.remember_cached(&add_cid, add_prof.as_deref(), &req.text);
                DispatchBatch {
                    adds: vec![PendingAddDispatch {
                        generation: self.generation,
                        socket_id,
                        scope: req.scope,
                        text: req.text,
                        params: req.params,
                    }],
                    cache_changed,
                    ..DispatchBatch::default()
                }
            }
        }
    }

    fn complete_list_at(
        &mut self,
        token: u64,
        generation: u64,
        result: Result<Vec<String>, ()>,
        now: Instant,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        let now_ms = self.now_ms(now);
        match result {
            Ok(entries) => {
                let Some(scope) = self.sync.finish_list(token, now_ms) else {
                    return false;
                };
                let cid = scope.connection_id.as_str();
                let prof = scope.profile.as_deref();
                let key = prof.unwrap_or("");
                let seq = self.alloc_seq();
                if let Some(conn) = self.caches.get_mut(cid)
                    && let Some(slot) = conn.scopes.get_mut(key)
                    && let Some((sync_tok, cache_tok)) = slot.pending_tokens
                    && sync_tok == token
                {
                    let before = slot.cache.entries(Some(cid), prof).to_vec();
                    slot.pending_tokens = None;
                    let _ = slot.cache.finish_load(cache_tok, entries, now_ms);
                    slot.last_seq = seq;
                    conn.last_seq = seq;
                    let changed = before.as_slice() != slot.cache.entries(Some(cid), prof);
                    if changed {
                        slot.revision = slot.revision.wrapping_add(1);
                    }
                    return changed;
                }
                if entries.is_empty() {
                    return false;
                }
                let slot = self.ensure_scope_slot(cid, prof);
                slot.cache.reset();
                slot.pending_tokens = None;
                let Some(cache_tok) = slot.cache.begin_load(Some(cid), prof, now_ms) else {
                    return false;
                };
                let _ = slot.cache.finish_load(cache_tok, entries, now_ms);
                let changed = !slot.cache.entries(Some(cid), prof).is_empty();
                if changed {
                    slot.revision = slot.revision.wrapping_add(1);
                }
                changed
            }
            Err(()) => {
                let Some(scope) = self.sync.fail_list(token, now_ms) else {
                    return false;
                };
                let key = scope.profile.as_deref().unwrap_or("");
                if let Some(conn) = self.caches.get_mut(scope.connection_id.as_str())
                    && let Some(slot) = conn.scopes.get_mut(key)
                    && let Some((sync_tok, cache_tok)) = slot.pending_tokens
                    && sync_tok == token
                {
                    slot.pending_tokens = None;
                    let _ = slot.cache.fail_load(cache_tok, now_ms);
                }
                false
            }
        }
    }

    fn settle_add(
        &mut self,
        generation: u64,
        socket_id: u64,
        scope: &PromptHistoryScope,
        text: &str,
        kept: bool,
    ) -> bool {
        if kept || self.generation != generation {
            return false;
        }
        let cid = scope.connection_id.as_str();
        let prof = scope.profile.as_deref();
        let Some(conn) = self.caches.get_mut(cid) else {
            return false;
        };
        if conn.socket_id != socket_id {
            return false;
        }
        let Some(slot) = conn.scopes.get_mut(prof.unwrap_or("")) else {
            return false;
        };
        let removed = slot.cache.settle(Some(cid), prof, text, false);
        if removed {
            slot.revision = slot.revision.wrapping_add(1);
        }
        removed
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(crate) fn sync(&self) -> &PromptHistorySync {
        &self.sync
    }

    #[cfg(test)]
    pub(crate) fn tracked_connection_count(&self) -> usize {
        self.caches.len()
    }

    #[cfg(test)]
    pub(crate) fn tracked_scope_count(&self, connection_id: &str) -> usize {
        self.caches
            .get(normalized_connection_id(connection_id))
            .map_or(0, |conn| conn.scopes.len())
    }
}

fn is_test_isolated() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

fn is_offline_workspace(ws: &WingsWorkspace) -> bool {
    !ws.is_live_mode()
        || ws.options.fixture_mode
        || ws.options.state_preset.is_some()
        || ws.options.headless_smoke
}

fn dispatch_batch(
    ws: &mut WingsWorkspace,
    batch: DispatchBatch,
    cx: &mut Context<WingsWorkspace>,
) -> usize {
    if batch.cache_changed {
        crate::prompt_suggestion_glue::sync_composer_input_suggestion(ws, cx);
    }
    if batch.is_empty_rpcs() || !cx.has_global::<Pcg>() {
        return 0;
    }
    let conn_gen = ws.live.connection_generation;
    let (list_rxs, add_rxs) = cx.update_global::<Pcg, _>(|g, _| {
        if g.0.phase != Phase::Online {
            return (Vec::new(), Vec::new());
        }
        let lists = batch
            .lists
            .into_iter()
            .map(|req| {
                let rx = g.0.agent_rpc(None, PROMPT_HISTORY_LIST_METHOD, req.params);
                (req.token, req.generation, rx)
            })
            .collect::<Vec<_>>();
        let adds = batch
            .adds
            .into_iter()
            .map(|add| {
                let rx = g.0.agent_rpc(None, PROMPT_HISTORY_ADD_METHOD, add.params);
                (add.generation, add.socket_id, add.scope, add.text, rx)
            })
            .collect::<Vec<_>>();
        (lists, adds)
    });
    let sent = list_rxs.len() + add_rxs.len();
    for (token, state_gen, rx) in list_rxs {
        cx.spawn(async move |weak, cx| {
            let outcome = rx.recv().await;
            let _ = weak.update(cx, |this, cx| {
                if this.live.connection_generation != conn_gen
                    || this.live.prompt_history.generation != state_gen
                    || !this.is_live_mode()
                {
                    return;
                }
                let parsed = match outcome {
                    Ok(Ok(value)) => Ok(parse_list_response(&value)),
                    Ok(Err(_)) | Err(_) => Err(()),
                };
                if this.live.prompt_history.complete_list_at(
                    token,
                    state_gen,
                    parsed,
                    Instant::now(),
                ) {
                    crate::prompt_suggestion_glue::sync_composer_input_suggestion(this, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    for (state_gen, socket_id, scope, text, rx) in add_rxs {
        cx.spawn(async move |weak, cx| {
            let outcome = rx.recv().await;
            let _ = weak.update(cx, |this, cx| {
                if this.live.connection_generation != conn_gen
                    || this.live.prompt_history.generation != state_gen
                    || !this.is_live_mode()
                {
                    return;
                }
                let kept = matches!(outcome, Ok(Ok(ref value)) if parse_add_response(value));
                if this
                    .live
                    .prompt_history
                    .settle_add(state_gen, socket_id, &scope, &text, kept)
                {
                    crate::prompt_suggestion_glue::sync_composer_input_suggestion(this, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    sent
}

/// Applies `phase` for `ws`'s active `(connection_id, profile)` at monotonic time `now`, returning
/// the number of RPCs dispatched (0 when offline, disconnected, connecting, or fresh).
pub(crate) fn on_phase_change_at(
    ws: &mut WingsWorkspace,
    phase: Phase,
    now: Instant,
    cx: &mut Context<WingsWorkspace>,
) -> usize {
    if is_offline_workspace(ws) || !cx.has_global::<Pcg>() {
        ws.live.prompt_history.reset();
        return 0;
    }
    if phase == Phase::Online && cx.global::<Pcg>().0.phase != Phase::Online {
        return 0;
    }
    let cid = ws.workspace.connection_id.clone();
    let prof = ws.workspace.active_profile.clone();
    let batch = ws.live.prompt_history.on_phase_at(&cid, &prof, phase, now);
    dispatch_batch(ws, batch, cx)
}

/// Requests a `prompt.history.list` refresh for `ws`'s active scope at monotonic time `now` if
/// idle or stale, returning the number of RPCs dispatched.
pub(crate) fn ensure_loaded_at(
    ws: &mut WingsWorkspace,
    now: Instant,
    cx: &mut Context<WingsWorkspace>,
) -> usize {
    if is_offline_workspace(ws) || !cx.has_global::<Pcg>() {
        return 0;
    }
    let cid = ws.workspace.connection_id.clone();
    if ws.live.prompt_history.connection_state(&cid) == PromptHistoryConnectionState::Connected
        && cx.global::<Pcg>().0.phase != Phase::Online
    {
        return 0;
    }
    let prof = ws.workspace.active_profile.clone();
    let batch = ws.live.prompt_history.ensure_loaded_state(&cid, &prof, now);
    dispatch_batch(ws, batch, cx)
}

/// Synchronizes `prompt.history` lifecycle state with `phase`, respecting test isolation guards
/// for outbound RPCs while still clearing disconnected scopes immediately.
pub(crate) fn on_phase_change(
    ws: &mut WingsWorkspace,
    phase: Phase,
    cx: &mut Context<WingsWorkspace>,
) {
    if matches!(phase, Phase::Setup | Phase::Lost) {
        ws.live
            .prompt_history
            .disconnect(&ws.workspace.connection_id);
        return;
    }
    if is_test_isolated() {
        return;
    }
    let already_connected = phase == Phase::Online
        && ws
            .live
            .prompt_history
            .connection_state(&ws.workspace.connection_id)
            == PromptHistoryConnectionState::Connected;
    if already_connected {
        ensure_loaded(ws, cx);
    } else {
        let _ = on_phase_change_at(ws, phase, Instant::now(), cx);
    }
}

/// Ensures the active scope's prompt history is loaded when online and not test-isolated.
pub(crate) fn ensure_loaded(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if is_test_isolated() {
        return;
    }
    let _ = ensure_loaded_at(ws, Instant::now(), cx);
}

/// Records a submitted prompt for `ws`'s active scope: updates the local [`PromptHistoryCache`]
/// immediately (skipping blank and credential-shaped prompts), queues while connecting, or sends
/// [`PROMPT_HISTORY_ADD_METHOD`] when connected. Returns the number of RPCs dispatched.
pub(crate) fn record_submitted_unguarded(
    ws: &mut WingsWorkspace,
    text: &str,
    cx: &mut Context<WingsWorkspace>,
) -> usize {
    if is_offline_workspace(ws) || !cx.has_global::<Pcg>() {
        return 0;
    }
    let cid = ws.workspace.connection_id.clone();
    if ws.live.prompt_history.connection_state(&cid) == PromptHistoryConnectionState::Connected
        && cx.global::<Pcg>().0.phase != Phase::Online
    {
        return 0;
    }
    let prof = ws.workspace.active_profile.clone();
    let batch = ws.live.prompt_history.record_add(&cid, &prof, text);
    dispatch_batch(ws, batch, cx)
}

/// Records a submitted prompt when live and not suppressed by offline or test isolation guards.
pub(crate) fn record_submitted(
    ws: &mut WingsWorkspace,
    text: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    if is_test_isolated() {
        return;
    }
    let _ = record_submitted_unguarded(ws, text, cx);
}

#[cfg(test)]
#[path = "prompt_history_glue_tests.rs"]
mod tests;
