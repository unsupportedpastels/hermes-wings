//! [`PortalUpstream`] adapter for the embedded secondary-surface bridge.
//! Delegates authenticated `/api/*`, WS ticket minting, and `/__wings_ws/*`
//! tunneling to `wings-protocol` so `wings-app` never opens raw sockets.

use crate::runtime::{gateway_bridge_mode, sanitize_error_message};
use bridge_ops::{plugins as pl, themes::has_ctrl};
use connection_store::{ConnectionStore, PendingConnectionApply, SavedConnection};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wings_protocol::api::{self, Connection};
#[cfg(test)]
use wings_protocol::http_proxy::MAX_PROXY_BODY_BYTES;
use wings_protocol::http_proxy::{
    HttpProxyClient, ProxyError, ProxyRequest, ScopedWsTicketRequest, max_request_body_bytes,
};
#[cfg(test)]
use wings_protocol::ws_tunnel;
use wings_protocol::ws_tunnel::{UpstreamWsStream, WsMessage};
use wings_webview::embed::{
    PluginSourceTicketStore, PortalUpstream, UpstreamError, UpstreamResponse, UpstreamWsTicket,
    WsFrame, WsSocketKind, WsTicketStore, WsTicketTarget, WsTunnelHandle, WsTunnelSet,
    WsUpstreamRequest, is_experiments_evaluate_path, validate_external_url,
};
use wings_webview::guards::real_web_view_denied;
#[path = "bridge_ops.rs"]
pub mod bridge_ops;
#[path = "upstream_connection.rs"]
mod connection;
#[path = "connection_store.rs"]
pub mod connection_store;
#[path = "upstream_defaults.rs"]
mod defaults;
#[path = "library_index.rs"]
pub mod library_index;
#[path = "upstream_ws_auth.rs"]
mod ws_auth;
#[cfg(test)]
use ws_auth::format_ws_ticket_url;
const MAX_CONTENT_TYPE_LEN: usize = 1024;
const WS_BRIDGE_POLL: Duration = Duration::from_millis(100);
const WS_BRIDGE_CAPACITY: usize = 64;
type Pca = PendingConnectionApply;
type PendingSlot = (u64, u64, Option<(u64, bool, Pca)>);
static PENDING_APPLY_SEQ: AtomicU64 = AtomicU64::new(1);
thread_local! {
    static ACTIVE_PENDING_TAG: Cell<u64> = const { Cell::new(0) };
}
pub(crate) fn next_pending_apply_tag() -> u64 {
    PENDING_APPLY_SEQ.fetch_add(1, Ordering::Relaxed)
}
pub(crate) fn current_pending_apply_tag() -> u64 {
    ACTIVE_PENDING_TAG.with(Cell::get)
}
pub(crate) fn with_pending_apply_tag<R>(tag: u64, f: impl FnOnce() -> R) -> R {
    struct Guard(u64);
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE_PENDING_TAG.with(|c| c.set(self.0));
        }
    }
    let _g = Guard(ACTIVE_PENDING_TAG.with(|c| c.replace(tag)));
    f()
}
/// Shared handle to the active authenticated [`HttpProxyClient`], if any.
pub type SharedHttpProxy = Arc<RwLock<Option<HttpProxyClient>>>;
/// Host-side [`PortalUpstream`] implementation bridging `wings-webview` to the
/// active `wings-protocol` [`HttpProxyClient`] without introducing socket code.
#[derive(Clone)]
pub struct GatewayPortalUpstream {
    client: SharedHttpProxy,
    /// Whose replies are still stored while the network is gone.
    suspended: Arc<Mutex<Option<Connection>>>,
    connection_epoch: Arc<AtomicU64>,
    ws_tickets: Arc<WsTicketStore>,
    direct_ws_tickets: Arc<WsTicketStore>,
    ws_tunnels: Arc<WsTunnelSet>,
    plugin_source_tickets: Arc<PluginSourceTicketStore>,
    window_scope: Arc<RwLock<Option<String>>>,
    last_open_external_error: Arc<Mutex<Option<String>>>,
    connection_store: Arc<Mutex<ConnectionStore>>,
    pending_connection_apply: Arc<Mutex<PendingSlot>>,
    roster_snapshot: Arc<Mutex<Option<(Value, Value)>>>,
    oauth_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    window_closed: Arc<AtomicBool>,
    defaults: Arc<defaults::KeptDefaults>,
    pub(crate) library_index: library_index::LibraryIndexHandle,
}
impl Default for GatewayPortalUpstream {
    fn default() -> Self {
        Self::offline()
    }
}
fn lock_or<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
fn read_or<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|p| p.into_inner())
}
impl GatewayPortalUpstream {
    /// Creates an upstream adapter in offline/fixture mode with no gateway.
    pub fn offline() -> Self {
        Self::from_shared(Arc::new(RwLock::new(None)))
    }
    /// Creates an upstream adapter backed by an existing shared proxy handle so
    /// a running loopback server immediately observes live connection updates.
    pub fn from_shared(client: SharedHttpProxy) -> Self {
        Self {
            client,
            suspended: Arc::new(Mutex::new(None)),
            connection_epoch: Arc::new(AtomicU64::new(0)),
            ws_tickets: Arc::new(WsTicketStore::new()),
            direct_ws_tickets: Arc::new(WsTicketStore::new()),
            ws_tunnels: Arc::new(WsTunnelSet::new()),
            plugin_source_tickets: Arc::new(PluginSourceTicketStore::new()),
            window_scope: Arc::new(RwLock::new(None)),
            last_open_external_error: Arc::new(Mutex::new(None)),
            connection_store: Arc::new(Mutex::new(ConnectionStore::open_default())),
            pending_connection_apply: Arc::new(Mutex::new((0, 0, None))),
            roster_snapshot: Arc::new(Mutex::new(None)),
            oauth_cancel: Arc::new(Mutex::new(None)),
            window_closed: Arc::default(),
            defaults: Arc::default(),
            library_index: library_index::LibraryIndexHandle::default(),
        }
    }
    /// Dispatches a host-side `window.hermesDesktop.*` bridge call.
    /// Returns `None` to fall back to `wings-webview`'s default responder.
    pub fn handle_bridge_call(&self, method: &str, args: &[Value]) -> Option<Value> {
        bridge_ops::handle_bridge_call(self, method, args)
    }
    /// Records or clears this window's routing token on the shared loopback server.
    pub(crate) fn set_window_scope(&self, scope: Option<String>) {
        *self
            .window_scope
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = scope;
    }

    /// Overrides the directory backing `connections.json` (used by isolated tests).
    pub fn set_connection_store_dir(&self, dir: PathBuf) {
        *lock_or(&self.connection_store) = ConnectionStore::with_dir(dir);
    }
    /// Overrides the directory backing the persisted Library item index (used by isolated tests).
    pub fn set_library_index_dir(&self, dir: PathBuf) {
        self.library_index.set_store_dir(dir);
    }
    pub(crate) fn with_store<R>(&self, f: impl FnOnce(&mut ConnectionStore) -> R) -> R {
        f(&mut lock_or(&self.connection_store))
    }
    pub(crate) fn with_cached_connections<R>(&self, f: impl FnOnce(&[SavedConnection]) -> R) -> R {
        let mut s = lock_or(&self.connection_store);
        if !s.loaded {
            let _ = s.list();
        }
        f(&s.data.entries)
    }
    pub(crate) fn queue_connection_apply(&self, apply: Pca) {
        let cur = current_pending_apply_tag();
        let (tag, direct) = match cur {
            0 => (next_pending_apply_tag(), true),
            t => (t, false),
        };
        let mut s = lock_or(&self.pending_connection_apply);
        let floor = if direct { s.0 } else { s.0.max(s.1) };
        if tag > floor && s.2.as_ref().is_none_or(|(t, _, _)| tag >= *t) {
            s.2 = Some((tag, direct, apply));
        }
    }
    pub(crate) fn reserve_deferred_apply(&self, tag: u64) {
        let mut s = lock_or(&self.pending_connection_apply);
        s.1 = s.1.max(tag.saturating_sub(1));
        if s.2.as_ref().is_some_and(|(t, d, _)| !*d && *t < tag) {
            s.2 = None;
        }
    }
    pub(crate) fn take_pending_connection_apply_for(&self, tag: u64, direct: bool) -> Option<Pca> {
        let mut s = lock_or(&self.pending_connection_apply);
        let m = |&(t, d, _): &_| t == tag || (direct && d && t < tag);
        let hit = tag > s.0.max(s.1) && s.2.as_ref().is_some_and(m);
        hit.then(|| s.2.take().map(|e| e.2)).flatten()
    }
    /// Drains the most recent queued connection change produced by bridge calls.
    pub fn take_pending_connection_apply(&self) -> Option<Pca> {
        let mut s = lock_or(&self.pending_connection_apply);
        s.2.take().map(|e| e.2)
    }
    /// Replaces the cached live agent roster returned by `getAgentRoster`.
    pub fn set_roster_snapshot(&self, agents: Value, sources: Value) {
        let non_empty = agents.as_array().is_some_and(|a| !a.is_empty())
            || sources.as_array().is_some_and(|s| !s.is_empty());
        *lock_or(&self.roster_snapshot) = non_empty.then_some((agents, sources));
    }
    /// Returns the cached `DesktopAgentRoster` JSON when non-empty.
    pub fn get_roster_snapshot(&self) -> Option<Value> {
        let (agents, sources) = lock_or(&self.roster_snapshot).clone()?;
        let primary = self.with_store(ConnectionStore::primary_id);
        Some(json!({ "agents": agents, "primaryConnectionId": primary, "sources": sources }))
    }
    pub(crate) fn begin_oauth_attempt(&self) -> Arc<AtomicBool> {
        let mut current = lock_or(&self.oauth_cancel);
        let stop = Arc::new(AtomicBool::new(self.window_closed.load(Ordering::Acquire)));
        if let Some(prev) = current.replace(Arc::clone(&stop)) {
            prev.store(true, Ordering::Release);
        }
        stop
    }
    pub(crate) fn finish_oauth_attempt(&self, stop: &Arc<AtomicBool>) {
        let mut guard = lock_or(&self.oauth_cancel);
        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, stop)) {
            *guard = None;
        }
    }
    /// Cancels any in-flight `oauthLoginConnectionConfig` attempt.
    pub fn cancel_oauth_login(&self) {
        let _ = self.cancel_active_oauth_login();
    }
    pub(crate) fn cancel_pending_connect(&self) {
        self.cancel_oauth_login();
        bridge_ops::bridge_ops_oauth::cancel_mcp_oauth(self);
        let mut slot = lock_or(&self.pending_connection_apply);
        slot.0 = slot.0.max(next_pending_apply_tag());
        slot.2 = None;
    }
    pub(crate) fn cancel_active_oauth_login(&self) -> bool {
        if let Some(prev) = lock_or(&self.oauth_cancel).take() {
            prev.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
    pub(crate) fn active_connection(&self) -> Option<Connection> {
        self.http_client().map(|c| c.connection().clone())
    }
    fn redact_error(&self, raw: &str) -> String {
        let s = self
            .active_connection()
            .map_or_else(String::new, |c| c.token);
        sanitize_error_message(raw, &[s.as_str()])
    }
    /// Drains the most recent error reported by [`PortalUpstream::open_external`].
    pub fn take_last_open_external_error(&self) -> Option<String> {
        lock_or(&self.last_open_external_error).take()
    }
    /// Creates an upstream adapter bound to `connection`.
    pub fn connected(connection: Connection, _commands: api::Tx) -> Self {
        let upstream = Self::offline();
        upstream.set_connection(Some(connection));
        upstream
    }
    /// Returns the underlying shared [`HttpProxyClient`] slot.
    pub fn shared_client(&self) -> SharedHttpProxy {
        Arc::clone(&self.client)
    }
    /// Returns a cloned handle to the currently bound [`HttpProxyClient`], if any.
    pub fn http_client(&self) -> Option<HttpProxyClient> {
        read_or(&self.client).clone()
    }
    #[cfg(test)]
    fn register_minted_ticket(
        &self,
        expected_epoch: u64,
        expected: &Connection,
        ticket: &str,
        target: WsTicketTarget,
    ) -> Result<(), UpstreamError> {
        ws_auth::register_upstream_ticket(self, expected_epoch, expected, ticket, target)
    }
    /// Returns `true` when an authenticated proxy client is currently bound.
    pub fn is_connected(&self) -> bool {
        read_or(&self.client).is_some()
    }
    #[cfg(test)]
    fn take_ws_session(
        &self,
        req: &WsUpstreamRequest,
        on_locked: impl FnOnce(),
    ) -> Result<(HttpProxyClient, WsTicketTarget), UpstreamError> {
        ws_auth::take_ws_session_with_auth(self, req, on_locked).map(|(c, t, _)| (c, t))
    }
}

fn map_proxy_error(err: ProxyError) -> UpstreamError {
    match err {
        ProxyError::InvalidUrl(_)
        | ProxyError::InvalidPath(_)
        | ProxyError::InvalidMethod(_)
        | ProxyError::InvalidRequest(_) => UpstreamError::InvalidRequest(err.to_string()),
        ProxyError::HttpStatus(401) => UpstreamError::Unauthorized(err.to_string()),
        ProxyError::HttpStatus(403) => UpstreamError::Forbidden(err.to_string()),
        ProxyError::HttpStatus(code) => UpstreamError::HttpStatus(code),
        ProxyError::RedirectBlocked(_)
        | ProxyError::InvalidResponse(_)
        | ProxyError::Transport(_) => UpstreamError::Transport(err.to_string()),
    }
}
fn has_header_ctrl(value: &str) -> bool {
    value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
        || value.chars().any(|c| c != '\t' && c.is_control())
}
fn extract_header(headers: &[(String, String)], target: &str) -> Option<String> {
    headers.iter().find_map(|(name, value)| {
        if !name.eq_ignore_ascii_case(target)
            || value.len() > MAX_CONTENT_TYPE_LEN
            || has_header_ctrl(value)
        {
            return None;
        }
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}
fn extract_scope_header(headers: &[(String, String)], target: &str) -> Option<String> {
    headers.iter().find_map(|(name, value)| {
        if !name.eq_ignore_ascii_case(target) || value.len() > 256 || has_ctrl(value) {
            return None;
        }
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}
fn normalize_scope_value(raw: Option<&str>) -> Option<String> {
    let value = raw?;
    // Preserve control characters so callers see them before trimming.
    if has_ctrl(value) {
        return Some(value.to_owned());
    }
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn build_scoped_ticket_request(target: &WsTicketTarget) -> ScopedWsTicketRequest {
    let socket = match target.socket {
        WsSocketKind::Display
        | WsSocketKind::Gateway
        | WsSocketKind::HostTerminal
        | WsSocketKind::Plugin
        | WsSocketKind::Relay
        | WsSocketKind::SpeakStream
        | WsSocketKind::TranscribeStream => target.socket.as_str().to_owned(),
    };
    // `HttpProxyClient::mint_scoped_ws_ticket` and `519585b`
    // (`hermes_cli/web_routers/webapp.py:295-320`) accept `connection_id` only for
    // `socket=relay` paired with a `plugin` scope (rejecting it on `plugin` and all
    // other sockets with `InvalidRequest` / HTTP 400). Forward `connection_id` only
    // in that `WsSocketKind::Relay` + `plugin` case; `target.connection_id` also
    // stays pinned locally in `WsTicketStore` via `validate_ws_ticket_target`.
    let plugin = normalize_scope_value(target.plugin_id.as_deref());
    ScopedWsTicketRequest {
        socket,
        profile: normalize_scope_value(Some(&target.profile)),
        connection_id: (target.socket == WsSocketKind::Relay && plugin.is_some())
            .then(|| normalize_scope_value(Some(&target.connection_id)))
            .flatten(),
        plugin,
    }
}

fn build_proxy_request(
    method: &str,
    path: &str,
    query: Option<&str>,
    headers: &[(String, String)],
    body: &[u8],
) -> ProxyRequest {
    ProxyRequest {
        method: method.trim().to_ascii_uppercase(),
        path: path.to_owned(),
        query: query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_owned),
        content_type: extract_header(headers, "content-type"),
        profile: extract_scope_header(headers, "x-hermes-profile"),
        connection_id: extract_scope_header(headers, "x-hermes-connection-id"),
        extra_headers: wings_protocol::http_proxy::filter_request_extra_headers(headers),
        body: body.to_vec(),
    }
}

impl PortalUpstream for GatewayPortalUpstream {
    fn api_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        if has_ctrl(method) || has_ctrl(path) || query.is_some_and(has_ctrl) {
            return Err(UpstreamError::InvalidRequest(
                "API request contains disallowed control characters".to_owned(),
            ));
        }
        let trimmed_path = path.trim();
        if trimmed_path.is_empty() || !trimmed_path.starts_with('/') {
            return Err(UpstreamError::InvalidRequest(
                "API path must start with '/'".to_owned(),
            ));
        }
        if body.len() > max_request_body_bytes(trimmed_path) {
            return Err(UpstreamError::InvalidRequest(
                "request body too large".to_owned(),
            ));
        }

        let Some(client) = self.http_client() else {
            return Err(UpstreamError::Transport(
                "no active gateway connection".to_owned(),
            ));
        };

        let mut request = build_proxy_request(method, trimmed_path, query, headers, body);
        let cloud = bridge_ops::cloud::client_for(self, request.connection_id.as_deref());
        request.connection_id = request.connection_id.filter(|_| cloud.is_none());
        let own = cloud.is_none();
        let client = cloud.unwrap_or(client);
        if is_experiments_evaluate_path(trimmed_path)
            && request
                .connection_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case("local"))
            && gateway_bridge_mode(Some(&client.connection().url)) == "remote"
        {
            return Ok(UpstreamResponse {
                status: 404,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: br#"{"code":"local_only"}"#.to_vec(),
            });
        }
        let (kept, slot) = if own {
            self.defaults.find(&request)
        } else {
            Default::default()
        };
        if let Some(kept) = kept {
            return Ok(kept);
        }
        // A gateway passes a request for one of its own connections on to that machine.
        let owner = match request.connection_id.as_deref() {
            None => Some(client.connection().url.clone()),
            Some(id) => self.with_store(|store| store.get(id)).map(|c| c.url),
        };
        let response = client.forward_passthrough(&request);
        let (method, owner) = (request.method.as_str(), owner.as_deref());
        crate::device_consent::after_answer(method, trimmed_path, owner, &response);
        wings_protocol::secret::wipe_body(trimmed_path, &mut request.body);
        let response = response.map_err(map_proxy_error)?;
        let mut resp_headers = vec![("content-type".to_owned(), response.content_type)];
        resp_headers.extend(response.extra_headers);
        let reply = UpstreamResponse {
            status: response.status,
            headers: resp_headers,
            body: response.body,
        };
        self.defaults.keep(slot, &reply);
        Ok(reply)
    }

    fn mint_ws_ticket(&self, target: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        ws_auth::mint_ws_ticket(self, target)
    }

    fn open_ws(&self, req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        ws_auth::open_ws(self, req)
    }

    fn open_external(&self, url: &str) -> Result<(), UpstreamError> {
        let result = open_external_url(url);
        let err = result
            .as_ref()
            .err()
            .map(|e| self.redact_error(&e.to_string()));
        *lock_or(&self.last_open_external_error) = err;
        result
    }

    fn bridge_call(&self, method: &str, args: &[Value]) -> Option<Value> {
        self.handle_bridge_call(method, args)
    }

    fn plugin_source_tickets(&self) -> Option<&PluginSourceTicketStore> {
        Some(&self.plugin_source_tickets)
    }

    fn window_scope_token(&self) -> Option<String> {
        read_or(&self.window_scope).clone()
    }
    fn ws_tunnels(&self) -> Option<Arc<WsTunnelSet>> {
        Some(Arc::clone(&self.ws_tunnels))
    }
}
/// Validates and opens `url` via [`wings_platform::open_url_safely`], acting as
/// a validated no-op when `real_web_view_denied()` is active during tests or
/// headless checks.
pub fn open_external_url(url: &str) -> Result<(), UpstreamError> {
    if has_ctrl(url) {
        let msg = "external URL contains disallowed control characters";
        return Err(UpstreamError::Forbidden(msg.to_owned()));
    }
    let trimmed = url.trim();
    validate_external_url(trimmed)?;
    let bad_auth = |(_, rest): (&str, &str)| {
        rest.split(['/', '?', '#'])
            .next()
            .is_some_and(|a| a.is_empty() || a.contains('\\'))
    };
    if trimmed.split_once("://").is_some_and(bad_auth) {
        return Err(UpstreamError::Forbidden(
            "external URL contains invalid authority".to_owned(),
        ));
    }
    let (wv_denied, pl_denied) = (
        real_web_view_denied(),
        wings_platform::real_web_view_denied(),
    );
    if wv_denied && !pl_denied {
        return Ok(());
    }
    match wings_platform::open_url_safely(trimmed) {
        Ok(()) => Ok(()),
        Err(err) if err == "external open disabled in test" && (wv_denied || pl_denied) => Ok(()),
        Err(err) if err.starts_with("external URL") => Err(UpstreamError::Forbidden(err)),
        Err(err) if err.starts_with("external open unsupported") => {
            Err(UpstreamError::Unsupported(err))
        }
        Err(err) => Err(UpstreamError::Transport(err)),
    }
}
fn strip_native_dial_query(query: &str) -> Option<String> {
    let kept: Vec<&str> = query
        .split('&')
        .filter(|segment| !segment.is_empty())
        .filter(|pair| {
            let key = pair.split_once('=').map_or(*pair, |(k, _)| k);
            let decoded = decode_query_key_bytes(key);
            !decoded.eq_ignore_ascii_case(b"native_dial")
                && !decoded.eq_ignore_ascii_case(b"ticket")
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("&"))
}
fn decode_query_key_bytes(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => {
                out.push(b' ');
                idx += 1;
            }
            b'%' if idx + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) =
                    (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2]))
                {
                    out.push((hi << 4) | lo);
                    idx += 3;
                } else {
                    out.push(b'%');
                    idx += 1;
                }
            }
            b => {
                out.push(b);
                idx += 1;
            }
        }
    }
    out
}
fn extract_plugin_path(query: Option<&str>) -> Result<Option<String>, UpstreamError> {
    extract_query_param(query, "path")
}
fn extract_query_param(query: Option<&str>, name: &str) -> Result<Option<String>, UpstreamError> {
    let Some(query) = query else {
        return Ok(None);
    };
    let mut found = None;
    for pair in query.split('&').filter(|segment| !segment.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_query_key_bytes(key).eq_ignore_ascii_case(name.as_bytes()) {
            if found.is_some() {
                return Err(UpstreamError::InvalidRequest(format!(
                    "duplicate {name} parameter"
                )));
            }
            let decoded = percent_decode_utf8(value).ok_or_else(|| {
                UpstreamError::InvalidRequest(format!("invalid percent-encoding in {name}"))
            })?;
            found = Some(decoded);
        }
    }
    Ok(found)
}
fn validate_ws_ticket_target(
    target: &WsTicketTarget,
    query: Option<&str>,
    plugin_path: Option<&str>,
) -> Result<(), UpstreamError> {
    if let Some(profile) = extract_query_param(query, "profile")?
        && profile != target.profile.trim()
    {
        return Err(UpstreamError::Forbidden(
            "websocket ticket profile mismatch".to_owned(),
        ));
    }
    if let Some(connection_id) = extract_query_param(query, "connection_id")?
        && connection_id != target.connection_id.trim()
    {
        return Err(UpstreamError::Forbidden(
            "websocket ticket connection_id mismatch".to_owned(),
        ));
    }
    if matches!(target.socket, WsSocketKind::Plugin | WsSocketKind::Relay) {
        if let Some(exp) = target
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !pl::ticket_path_matches(target, exp, plugin_path) {
                return Err(UpstreamError::Forbidden(
                    "websocket ticket plugin path mismatch".to_owned(),
                ));
            }
        } else if target.socket == WsSocketKind::Relay
            && target.plugin_id.is_some()
            && !pl::relay_plugin_path_matches_scope(target, plugin_path)
        {
            return Err(UpstreamError::Forbidden(
                "websocket ticket plugin path mismatch".to_owned(),
            ));
        }
        if let Some(plugin_id) = extract_query_param(query, "plugin_id")?
            && target.plugin_id.as_deref().map(str::trim) != Some(plugin_id.as_str())
        {
            return Err(UpstreamError::Forbidden(
                "websocket ticket plugin_id mismatch".to_owned(),
            ));
        }
    }
    Ok(())
}
pub(crate) fn percent_decode_utf8(raw: &str) -> Option<String> {
    if !raw.contains('%') {
        return Some(raw.to_owned());
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            let hi = hex_nibble(*bytes.get(idx + 1)?)?;
            let lo = hex_nibble(*bytes.get(idx + 2)?)?;
            out.push((hi << 4) | lo);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8(out).ok()
}
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
fn frame_to_ws_message(frame: WsFrame) -> WsMessage {
    match frame {
        WsFrame::Text(t) => WsMessage::Text(t),
        WsFrame::Binary(b) => WsMessage::Binary(b),
        WsFrame::Ping(b) => WsMessage::Ping(b),
        WsFrame::Pong(b) => WsMessage::Pong(b),
        WsFrame::Close(i) => WsMessage::Close(i),
    }
}
fn ws_message_to_frame(msg: WsMessage) -> WsFrame {
    match msg {
        WsMessage::Text(t) => WsFrame::Text(t),
        WsMessage::Binary(b) => WsFrame::Binary(b),
        WsMessage::Ping(b) => WsFrame::Ping(b),
        WsMessage::Pong(b) => WsFrame::Pong(b),
        WsMessage::Close(i) => WsFrame::Close(i),
    }
}
fn spawn_ws_bridge(
    stream: UpstreamWsStream,
) -> Result<(WsTunnelHandle, [JoinHandle<()>; 2]), UpstreamError> {
    let UpstreamWsStream {
        selected_protocol,
        outbound: upstream_out,
        inbound: upstream_in,
    } = stream;
    let (client_out_tx, client_out_rx) = mpsc::sync_channel::<WsFrame>(WS_BRIDGE_CAPACITY);
    let (client_in_tx, client_in_rx) =
        mpsc::sync_channel::<Result<WsFrame, UpstreamError>>(WS_BRIDGE_CAPACITY);
    let closed = Arc::new(AtomicBool::new(false));

    let out_closed = Arc::clone(&closed);
    let out_thread = thread::Builder::new()
        .name("wings-ws-bridge-out".to_owned())
        .spawn(move || {
            loop {
                match client_out_rx.recv_timeout(WS_BRIDGE_POLL) {
                    Ok(frame) => {
                        let is_close = matches!(frame, WsFrame::Close(_));
                        if upstream_out.send(frame_to_ws_message(frame)).is_err() || is_close {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if out_closed.load(Ordering::Acquire) {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            out_closed.store(true, Ordering::Release);
        })
        .map_err(|err| {
            UpstreamError::Transport(format!("failed to spawn websocket outbound bridge: {err}"))
        })?;

    let in_closed = Arc::clone(&closed);
    let in_thread = match thread::Builder::new()
        .name("wings-ws-bridge-in".to_owned())
        .spawn(move || {
            loop {
                match upstream_in.recv_timeout(WS_BRIDGE_POLL) {
                    Ok(Ok(msg)) => {
                        let is_close = matches!(msg, WsMessage::Close(_));
                        if client_in_tx.send(Ok(ws_message_to_frame(msg))).is_err() || is_close {
                            break;
                        }
                    }
                    Ok(Err(err)) => {
                        let _ = client_in_tx.send(Err(map_proxy_error(err)));
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if in_closed.load(Ordering::Acquire) {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            in_closed.store(true, Ordering::Release);
        }) {
        Ok(handle) => handle,
        Err(err) => {
            closed.store(true, Ordering::Release);
            drop(client_out_tx);
            let _ = out_thread.join();
            return Err(UpstreamError::Transport(format!(
                "failed to spawn websocket inbound bridge: {err}"
            )));
        }
    };

    Ok((
        WsTunnelHandle {
            selected_protocol,
            outbound: client_out_tx,
            inbound: client_in_rx,
        },
        [out_thread, in_thread],
    ))
}

#[cfg(test)]
#[path = "bridge_ops_tests.rs"]
mod bridge_ops_tests;
#[cfg(test)]
#[path = "upstream_g9_tests.rs"]
mod g9_tests;
#[cfg(test)]
#[path = "upstream_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "upstream_ws_auth_tests.rs"]
mod ws_auth_tests;

#[cfg(test)]
#[path = "upstream_wire3_tests.rs"]
mod wire3_fix_tests;
