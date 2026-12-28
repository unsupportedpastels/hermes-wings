//! Pure-Rust RPC payload builders, response parsers, and deterministic sync state machine for
//! `prompt.history.list` and `prompt.history.add`.
//!
//! Mirrors Hermes Desktop `6ecdb1f5:apps/desktop/src/app/chat/composer/prompt-history.ts`
//! (and `prompt-history-connecting.test.ts`). This module is transport-free and does not store
//! displayable history caches; callers combine it with a redacted client-side cache (such as
//! `wings_composer::history_ghost::PromptHistoryCache`).

use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

/// JSON-RPC method name for fetching the owner's shared prompt history (`prompt-history.ts:112`).
pub const PROMPT_HISTORY_LIST_METHOD: &str = "prompt.history.list";

/// JSON-RPC method name for appending a sent prompt to shared history (`prompt-history.ts:197`).
pub const PROMPT_HISTORY_ADD_METHOD: &str = "prompt.history.add";

/// Minimum interval in milliseconds between `prompt.history.list` refreshes per scope
/// (`REFRESH_MS` in `prompt-history.ts:21`).
pub const PROMPT_HISTORY_REFRESH_MS: u64 = 60_000;

/// Maximum number of deduplicated prompt-history entries retained per scope or queued while
/// connecting (`MAX_ENTRIES` in `prompt-history.ts:22`).
pub const PROMPT_HISTORY_MAX_ENTRIES: usize = 1_000;

/// Maximum number of tracked connections retained by [`PromptHistorySync`].
pub const PROMPT_HISTORY_MAX_CONNECTIONS: usize = 64;

/// Maximum number of tracked profile scopes retained per connection in [`PromptHistorySync`].
pub const PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION: usize = 64;

fn normalize_profile(profile: Option<&str>) -> Option<&str> {
    profile.filter(|p| !p.is_empty())
}

fn params_map(profile: Option<&str>) -> Map<String, Value> {
    let mut map = Map::new();
    if let Some(name) = normalize_profile(profile) {
        map.insert("profile".to_owned(), Value::String(name.to_owned()));
    }
    map
}

/// Builds JSON-RPC params for [`PROMPT_HISTORY_LIST_METHOD`], matching `params(profile)` in
/// `prompt-history.ts:66-68` (`profile ? { profile } : {}`).
///
/// Omits `"profile"` when `profile` is `None` or empty (`Some("")`). Non-empty values, including
/// `Some("default")`, are emitted verbatim.
pub fn build_list_params(profile: Option<&str>) -> Value {
    Value::Object(params_map(profile))
}

/// Builds JSON-RPC params for [`PROMPT_HISTORY_ADD_METHOD`], matching `rememberPrompt` in
/// `prompt-history.ts:173-200`.
///
/// Returns `None` when `text` is empty or whitespace-only after trimming. Matches Desktop verbatim
/// by not applying a length limit or dropping credential-shaped prompts before transmission: the
/// gateway is authoritative for rejecting credentials (returning `remembered: false`), while
/// callers must keep credential-shaped prompts out of their local suggestion cache.
pub fn build_add_params(profile: Option<&str>, text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut map = params_map(profile);
    map.insert("text".to_owned(), Value::String(trimmed.to_owned()));
    Some(Value::Object(map))
}

/// Parses a [`PROMPT_HISTORY_LIST_METHOD`] result into deduplicated, newest-first entries capped
/// at [`PROMPT_HISTORY_MAX_ENTRIES`], matching `prompt-history.ts:126` and `dedupe`
/// (`prompt-history.ts:242-244`).
///
/// Tolerates missing, null, or malformed `entries` values without panicking, filters non-strings
/// and empty/whitespace-only entries, preserves the first occurrence of each distinct string, and
/// does not trim non-empty entries.
pub fn parse_list_response(val: &Value) -> Vec<String> {
    let Some(items) = val.get("entries").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen: HashSet<&str> =
        HashSet::with_capacity(items.len().min(PROMPT_HISTORY_MAX_ENTRIES));
    let mut out = Vec::new();
    for item in items {
        if out.len() >= PROMPT_HISTORY_MAX_ENTRIES {
            break;
        }
        let Some(text) = item.as_str() else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        if seen.insert(text) {
            out.push(text.to_owned());
        }
    }
    out
}

/// Parses a [`PROMPT_HISTORY_ADD_METHOD`] result, returning `true` when the gateway kept the
/// prompt (`result?.remembered !== false` in `prompt-history.ts:201`).
///
/// Returns `false` only when `"remembered"` is explicitly boolean `false`. Transport and JSON-RPC
/// errors should be treated as `false` by the caller without calling this helper.
pub fn parse_add_response(val: &Value) -> bool {
    val.get("remembered").and_then(Value::as_bool) != Some(false)
}

/// Connection lifecycle phase tracked by [`PromptHistorySync`] for one `connection_id`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromptHistoryConnectionState {
    /// No active socket or in-progress dial.
    #[default]
    Disconnected,
    /// Socket dial is in progress; list/add requests queue and coalesce until connected.
    Connecting,
    /// Socket is open and ready to carry RPCs immediately.
    Connected,
}

/// Fetch status tracked per `(connection_id, profile)` scope by [`PromptHistorySync`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromptHistoryStatus {
    /// No fetch has been queued or completed on the active connection lifecycle.
    #[default]
    Idle,
    /// A fetch is queued while connecting or currently in flight.
    Pending,
    /// The most recent fetch succeeded.
    Loaded,
    /// The most recent fetch failed or was rejected by the gateway.
    Failed,
}

/// Canonical `(connection_id, profile)` scope key matching `cacheKey` in `prompt-history.ts:62-64`.
///
/// Empty profile strings (`Some("")`) normalize to `None`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PromptHistoryScope {
    /// Gateway connection identifier (for example `"local"` or a remote connection id).
    pub connection_id: String,
    /// Optional non-empty profile slug (`None` when omitted/ambient).
    pub profile: Option<String>,
}

impl PromptHistoryScope {
    /// Creates a normalized scope key from `connection_id` and `profile`.
    pub fn new(connection_id: impl Into<String>, profile: Option<&str>) -> Self {
        Self {
            connection_id: connection_id.into(),
            profile: normalize_profile(profile).map(str::to_owned),
        }
    }
}

/// Outbound [`PROMPT_HISTORY_LIST_METHOD`] RPC emitted by [`PromptHistorySync`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptHistoryListRequest {
    /// Monotonic non-zero token to pass back to [`PromptHistorySync::finish_list`] or
    /// [`PromptHistorySync::fail_list`].
    pub token: u64,
    /// Normalized target `(connection_id, profile)` scope.
    pub scope: PromptHistoryScope,
    /// Serialized JSON-RPC params payload built by [`build_list_params`].
    pub params: Value,
}

/// Outbound [`PROMPT_HISTORY_ADD_METHOD`] RPC emitted by [`PromptHistorySync`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptHistoryAddRequest {
    /// Normalized target `(connection_id, profile)` scope.
    pub scope: PromptHistoryScope,
    /// Trimmed non-empty prompt text submitted to the gateway.
    pub text: String,
    /// Serialized JSON-RPC params payload built by [`build_add_params`].
    pub params: Value,
}

/// Decision returned by [`PromptHistorySync::begin_list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptHistoryListDecision {
    /// Connection is open and the scope is idle or stale; send this RPC now.
    Send(PromptHistoryListRequest),
    /// Connection is currently connecting; the fetch is queued and will flush on connect.
    Queued,
    /// A fetch is already queued (while connecting) or in flight for this scope.
    AlreadyPending,
    /// The most recent fetch completed within [`PROMPT_HISTORY_REFRESH_MS`].
    Fresh,
    /// Connection is disconnected; nothing was sent or queued.
    Disconnected,
}

/// Decision returned by [`PromptHistorySync::request_add`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptHistoryAddDecision {
    /// Connection is open; send this RPC now.
    Send(PromptHistoryAddRequest),
    /// Connection is currently connecting; the trimmed prompt was queued (deduped to newest).
    Queued,
    /// Prompt was empty or whitespace-only and was skipped.
    IgnoredEmpty,
    /// Connection is disconnected; nothing was sent or queued.
    Disconnected,
}

/// Queued RPCs drained deterministically when a connecting connection transitions to connected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptHistoryFlush {
    /// Queued list fetches promoted to in-flight, sorted by normalized profile.
    pub lists: Vec<PromptHistoryListRequest>,
    /// Queued, deduplicated add writes in oldest-to-newest order per normalized profile.
    pub adds: Vec<PromptHistoryAddRequest>,
}

impl PromptHistoryFlush {
    /// Returns `true` when there are neither queued list nor queued add requests to send.
    pub fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.adds.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ScopeState {
    status: PromptHistoryStatus,
    loaded_at_ms: Option<u64>,
    pending_token: Option<u64>,
    list_queued: bool,
    queued_adds: Vec<String>,
    last_seq: u64,
}

impl ScopeState {
    fn is_empty_idle(&self) -> bool {
        self.status == PromptHistoryStatus::Idle
            && self.pending_token.is_none()
            && !self.list_queued
            && self.queued_adds.is_empty()
            && self.loaded_at_ms.is_none()
    }

    fn is_active(&self) -> bool {
        self.pending_token.is_some() || self.list_queued || !self.queued_adds.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConnectionState {
    phase: PromptHistoryConnectionState,
    scopes: BTreeMap<Option<String>, ScopeState>,
    last_seq: u64,
}

impl ConnectionState {
    fn new(phase: PromptHistoryConnectionState, last_seq: u64) -> Self {
        Self {
            phase,
            scopes: BTreeMap::new(),
            last_seq,
        }
    }

    fn is_active(&self) -> bool {
        self.scopes.values().any(ScopeState::is_active)
    }

    fn has_pending_token(&self) -> bool {
        self.scopes.values().any(|s| s.pending_token.is_some())
    }

    fn evict_scope_if_full(&mut self, incoming: &Option<String>) -> bool {
        if self.scopes.contains_key(incoming) {
            return false;
        }
        let mut evicted_pending = false;
        while self.scopes.len() >= PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION {
            let Some(victim) = self
                .scopes
                .iter()
                .min_by_key(|(_, s)| (s.is_active(), !s.is_empty_idle(), s.last_seq))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.scopes.remove(&victim)
                && removed.pending_token.is_some()
            {
                evicted_pending = true;
            }
        }
        evicted_pending
    }
}

/// Pure deterministic RPC sync state machine for `prompt.history.{list,add}`.
///
/// Tracks per-`(connection_id, profile)` fetch status (`Idle`, `Pending`, `Loaded`, `Failed`),
/// coalesces list reads and queues/dedupes add writes while a connection is connecting (matching
/// `prompt-history-connecting.test.ts`), and resets all scope state for a connection on disconnect
/// while keeping request tokens monotonic so late pre-disconnect replies are ignored.
///
/// Tracked connections are bounded by [`PROMPT_HISTORY_MAX_CONNECTIONS`] and per-connection scopes
/// by [`PROMPT_HISTORY_MAX_SCOPES_PER_CONNECTION`]. Eviction is deterministic (least recently used,
/// preferring idle/non-pending entries first and breaking ties by key order) and advances the
/// monotonic token sequence whenever an in-flight entry is evicted so stale replies are rejected.
#[derive(Clone, Debug)]
pub struct PromptHistorySync {
    connections: BTreeMap<String, ConnectionState>,
    next_token: u64,
    next_seq: u64,
}

impl Default for PromptHistorySync {
    fn default() -> Self {
        Self::new()
    }
}

impl PromptHistorySync {
    /// Creates an empty sync state machine with all connections initially disconnected.
    pub fn new() -> Self {
        Self {
            connections: BTreeMap::new(),
            next_token: 1,
            next_seq: 1,
        }
    }

    fn alloc_token(&mut self) -> u64 {
        let token = self.next_token.max(1);
        self.next_token = token.wrapping_add(1).max(1);
        token
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = seq.saturating_add(1);
        seq
    }

    fn evict_connection_if_full(&mut self) {
        let mut evicted_pending = false;
        while self.connections.len() >= PROMPT_HISTORY_MAX_CONNECTIONS {
            let Some(victim) = self
                .connections
                .iter()
                .min_by_key(|(_, c)| (c.is_active(), !c.scopes.is_empty(), c.last_seq))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.connections.remove(&victim)
                && removed.has_pending_token()
            {
                evicted_pending = true;
            }
        }
        if evicted_pending {
            let _ = self.alloc_token();
        }
    }

    fn prepare_scope_insert(&mut self, connection_id: &str, key: &Option<String>) {
        let evicted_pending = self
            .connections
            .get_mut(connection_id)
            .is_some_and(|conn| conn.evict_scope_if_full(key));
        if evicted_pending {
            let _ = self.alloc_token();
        }
    }

    fn scope_ref(&self, connection_id: &str, profile: Option<&str>) -> Option<&ScopeState> {
        let key = normalize_profile(profile).map(str::to_owned);
        self.connections.get(connection_id)?.scopes.get(&key)
    }

    /// Returns the tracked connection phase for `connection_id`.
    pub fn connection_state(&self, connection_id: &str) -> PromptHistoryConnectionState {
        self.connections
            .get(connection_id)
            .map_or(PromptHistoryConnectionState::Disconnected, |c| c.phase)
    }

    /// Returns the fetch status for `(connection_id, profile)`.
    pub fn status(&self, connection_id: &str, profile: Option<&str>) -> PromptHistoryStatus {
        self.scope_ref(connection_id, profile)
            .map_or(PromptHistoryStatus::Idle, |s| s.status)
    }

    /// Returns the active in-flight `prompt.history.list` token for `(connection_id, profile)`, if
    /// any. Returns `None` while a read is only queued awaiting connection completion.
    pub fn pending_token(&self, connection_id: &str, profile: Option<&str>) -> Option<u64> {
        self.scope_ref(connection_id, profile)
            .and_then(|s| s.pending_token)
    }

    /// Returns whether a `prompt.history.list` read is currently queued waiting for
    /// `connection_id` to finish connecting.
    pub fn is_list_queued(&self, connection_id: &str, profile: Option<&str>) -> bool {
        self.scope_ref(connection_id, profile)
            .is_some_and(|s| s.list_queued)
    }

    /// Returns the monotonic timestamp (ms) of the last completed (loaded or failed) fetch for
    /// `(connection_id, profile)`, if any.
    pub fn loaded_at_ms(&self, connection_id: &str, profile: Option<&str>) -> Option<u64> {
        self.scope_ref(connection_id, profile)
            .and_then(|s| s.loaded_at_ms)
    }

    /// Returns queued, deduplicated `prompt.history.add` texts (oldest to newest) buffered while
    /// `connection_id` is connecting.
    pub fn queued_adds(&self, connection_id: &str, profile: Option<&str>) -> &[String] {
        self.scope_ref(connection_id, profile)
            .map_or(&[], |s| s.queued_adds.as_slice())
    }

    /// Marks `connection_id` as connecting.
    ///
    /// Calling this while already `Connecting` preserves queued list and add requests (coalescing
    /// repeated picks of a connecting pool). Calling this while `Connected` clears the prior
    /// socket's scope state so stale pre-redial replies are ignored.
    pub fn set_connecting(&mut self, connection_id: &str) {
        let seq = self.alloc_seq();
        if let Some(conn) = self.connections.get_mut(connection_id)
            && conn.phase == PromptHistoryConnectionState::Connecting
        {
            conn.last_seq = seq;
            return;
        }
        if let Some(prev) = self.connections.remove(connection_id)
            && prev.has_pending_token()
        {
            let _ = self.alloc_token();
        }
        self.evict_connection_if_full();
        self.connections.insert(
            connection_id.to_owned(),
            ConnectionState::new(PromptHistoryConnectionState::Connecting, seq),
        );
    }

    /// Marks `connection_id` as connected and drains any list/add requests queued while
    /// connecting, pruning scopes that become empty and idle once drained.
    ///
    /// Calling this when already `Connected` is a no-op returning an empty [`PromptHistoryFlush`].
    pub fn set_connected(&mut self, connection_id: &str) -> PromptHistoryFlush {
        let seq = self.alloc_seq();
        if let Some(conn) = self.connections.get_mut(connection_id)
            && conn.phase == PromptHistoryConnectionState::Connected
        {
            conn.last_seq = seq;
            return PromptHistoryFlush::default();
        }
        let mut conn = self
            .connections
            .remove(connection_id)
            .unwrap_or_else(|| ConnectionState::new(PromptHistoryConnectionState::Connected, seq));
        conn.phase = PromptHistoryConnectionState::Connected;
        conn.last_seq = seq;

        let mut flush = PromptHistoryFlush::default();
        for (profile, scope_state) in &mut conn.scopes {
            let scope = PromptHistoryScope {
                connection_id: connection_id.to_owned(),
                profile: profile.clone(),
            };
            if scope_state.list_queued {
                scope_state.list_queued = false;
                let token = self.alloc_token();
                scope_state.pending_token = Some(token);
                scope_state.status = PromptHistoryStatus::Pending;
                flush.lists.push(PromptHistoryListRequest {
                    token,
                    params: build_list_params(profile.as_deref()),
                    scope: scope.clone(),
                });
            }
            for text in std::mem::take(&mut scope_state.queued_adds) {
                let Some(params) = build_add_params(profile.as_deref(), &text) else {
                    continue;
                };
                flush.adds.push(PromptHistoryAddRequest {
                    scope: scope.clone(),
                    text,
                    params,
                });
            }
        }
        conn.scopes.retain(|_, state| !state.is_empty_idle());
        self.evict_connection_if_full();
        self.connections.insert(connection_id.to_owned(), conn);
        flush
    }

    /// Resets `connection_id` back to disconnected, clearing all per-profile fetch statuses,
    /// in-flight tokens, and queued writes for that connection only, and removing its entry.
    ///
    /// The internal token counter stays monotonic so late replies from the closed socket are
    /// ignored.
    pub fn disconnect(&mut self, connection_id: &str) {
        if let Some(prev) = self.connections.remove(connection_id)
            && prev.has_pending_token()
        {
            let _ = self.alloc_token();
        }
    }

    /// Clears all tracked connections and scopes while keeping the internal token counter
    /// monotonic.
    pub fn reset(&mut self) {
        self.connections.clear();
    }

    /// Evaluates whether `(connection_id, profile)` should send, queue, or skip a
    /// [`PROMPT_HISTORY_LIST_METHOD`] fetch at monotonic time `now_ms`.
    pub fn begin_list(
        &mut self,
        connection_id: &str,
        profile: Option<&str>,
        now_ms: u64,
    ) -> PromptHistoryListDecision {
        let phase = self.connection_state(connection_id);
        if phase == PromptHistoryConnectionState::Disconnected {
            return PromptHistoryListDecision::Disconnected;
        }
        let seq = self.alloc_seq();
        let norm = normalize_profile(profile);
        let key = norm.map(str::to_owned);
        if let Some(conn) = self.connections.get_mut(connection_id)
            && let Some(existing) = conn.scopes.get_mut(&key)
        {
            if existing.list_queued || existing.pending_token.is_some() {
                conn.last_seq = seq;
                existing.last_seq = seq;
                return PromptHistoryListDecision::AlreadyPending;
            }
            if let Some(loaded) = existing.loaded_at_ms
                && now_ms.saturating_sub(loaded) < PROMPT_HISTORY_REFRESH_MS
            {
                conn.last_seq = seq;
                existing.last_seq = seq;
                return PromptHistoryListDecision::Fresh;
            }
        }
        self.prepare_scope_insert(connection_id, &key);
        if phase == PromptHistoryConnectionState::Connecting {
            if let Some(conn) = self.connections.get_mut(connection_id) {
                conn.last_seq = seq;
                let state = conn.scopes.entry(key).or_default();
                state.list_queued = true;
                state.status = PromptHistoryStatus::Pending;
                state.last_seq = seq;
            }
            return PromptHistoryListDecision::Queued;
        }
        let token = self.alloc_token();
        if let Some(conn) = self.connections.get_mut(connection_id) {
            conn.last_seq = seq;
            let state = conn.scopes.entry(key.clone()).or_default();
            state.pending_token = Some(token);
            state.status = PromptHistoryStatus::Pending;
            state.last_seq = seq;
        }
        PromptHistoryListDecision::Send(PromptHistoryListRequest {
            token,
            scope: PromptHistoryScope {
                connection_id: connection_id.to_owned(),
                profile: key,
            },
            params: build_list_params(norm),
        })
    }

    /// Marks the in-flight `prompt.history.list` identified by `token` as [`PromptHistoryStatus::Loaded`]
    /// at monotonic time `now_ms`.
    ///
    /// Returns the matching [`PromptHistoryScope`], or `None` when `token` is stale, unknown, or
    /// belongs to a disconnected/reset connection.
    pub fn finish_list(&mut self, token: u64, now_ms: u64) -> Option<PromptHistoryScope> {
        self.complete_list(token, PromptHistoryStatus::Loaded, now_ms)
    }

    /// Marks the in-flight `prompt.history.list` identified by `token` as [`PromptHistoryStatus::Failed`]
    /// at monotonic time `now_ms`, updating `loaded_at_ms` so callers wait out
    /// [`PROMPT_HISTORY_REFRESH_MS`] before retrying (matching `prompt-history.ts:138-140`).
    ///
    /// Returns the matching [`PromptHistoryScope`], or `None` when `token` is stale, unknown, or
    /// belongs to a disconnected/reset connection.
    pub fn fail_list(&mut self, token: u64, now_ms: u64) -> Option<PromptHistoryScope> {
        self.complete_list(token, PromptHistoryStatus::Failed, now_ms)
    }

    fn complete_list(
        &mut self,
        token: u64,
        next_status: PromptHistoryStatus,
        now_ms: u64,
    ) -> Option<PromptHistoryScope> {
        if token == 0 {
            return None;
        }
        let seq = self.next_seq;
        let mut matched = None;
        for (connection_id, conn) in &mut self.connections {
            if conn.phase != PromptHistoryConnectionState::Connected {
                continue;
            }
            for (profile, state) in &mut conn.scopes {
                if state.pending_token == Some(token) {
                    state.pending_token = None;
                    state.status = next_status;
                    state.loaded_at_ms = Some(now_ms);
                    state.last_seq = seq;
                    conn.last_seq = seq;
                    matched = Some(PromptHistoryScope {
                        connection_id: connection_id.clone(),
                        profile: profile.clone(),
                    });
                    break;
                }
            }
            if matched.is_some() {
                break;
            }
        }
        if matched.is_some() {
            self.next_seq = seq.saturating_add(1);
        }
        matched
    }

    /// Evaluates a [`PROMPT_HISTORY_ADD_METHOD`] write for `(connection_id, profile)`.
    ///
    /// Rejects empty/whitespace-only text, sends immediately when connected, ignores when
    /// disconnected, and queues while connecting. Queued prompts are deduplicated by trimmed text
    /// (moving a repeat to the newest/back position) and capped at [`PROMPT_HISTORY_MAX_ENTRIES`]
    /// by dropping the oldest queued entry.
    pub fn request_add(
        &mut self,
        connection_id: &str,
        profile: Option<&str>,
        text: &str,
    ) -> PromptHistoryAddDecision {
        let Some(params) = build_add_params(profile, text) else {
            return PromptHistoryAddDecision::IgnoredEmpty;
        };
        let trimmed = text.trim().to_owned();
        let norm = normalize_profile(profile).map(str::to_owned);
        match self.connection_state(connection_id) {
            PromptHistoryConnectionState::Disconnected => PromptHistoryAddDecision::Disconnected,
            PromptHistoryConnectionState::Connecting => {
                let seq = self.alloc_seq();
                self.prepare_scope_insert(connection_id, &norm);
                if let Some(conn) = self.connections.get_mut(connection_id) {
                    conn.last_seq = seq;
                    let state = conn.scopes.entry(norm).or_default();
                    state.last_seq = seq;
                    let queue = &mut state.queued_adds;
                    if let Some(pos) = queue.iter().position(|item| item == &trimmed) {
                        queue.remove(pos);
                    } else if queue.len() >= PROMPT_HISTORY_MAX_ENTRIES {
                        queue.remove(0);
                    }
                    queue.push(trimmed);
                }
                PromptHistoryAddDecision::Queued
            }
            PromptHistoryConnectionState::Connected => {
                let seq = self.alloc_seq();
                if let Some(conn) = self.connections.get_mut(connection_id) {
                    conn.last_seq = seq;
                    if let Some(state) = conn.scopes.get_mut(&norm) {
                        state.last_seq = seq;
                    }
                }
                PromptHistoryAddDecision::Send(PromptHistoryAddRequest {
                    scope: PromptHistoryScope {
                        connection_id: connection_id.to_owned(),
                        profile: norm,
                    },
                    text: trimmed,
                    params,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "prompt_history_tests.rs"]
mod tests;
