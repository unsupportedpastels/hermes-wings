//! Per-window scope isolation for a shared [`super::PortalLoopbackServer`].
//!
//! Multiple secondary-page windows share one loopback origin (`127.0.0.1:41937`
//! when free) so `localStorage` and normal `storage` events match Hermes Desktop
//! and preserve existing data under `41937`. Static bundle files are stateless;
//! every dynamic endpoint that touches a [`PortalUpstream`] (`/__wings_ws/*`,
//! `/api/display/ws`, and `/__wings_plugin_source`) requires that window's
//! 256-bit CSPRNG scope token (stored here only as a SHA-256 [`TicketDigest`]).

use std::collections::HashMap;
use std::fmt;
// wings:loopback-only
use std::net::TcpStream as LoopbackStream;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rand::TryRngCore;
use rand::rngs::OsRng;

use super::http::{
    ParsedRequest, is_no_spa_fallback_path, is_plugin_source_path, is_ws_proxy_path, split_target,
};
use super::server::{framing_label, parse_zero_body, write_json_error_opt};
use super::tickets::{TICKET_BYTE_LEN, TicketDigest, ticket_digest};
use super::upstream::PortalUpstream;
use super::ws_proxy::{handle_ws_upgrade, is_display_upgrade_alias, single_header};
use super::{EmbedError, encode_base64_url_nopad};

/// Reserved path prefix routing a WebSocket upgrade to one window's upstream.
pub const WINDOW_SCOPE_PREFIX: &str = "/__wings_w/";

/// Request header routing `GET /__wings_plugin_source` to one window's upstream
/// without placing the scope token in an HTTP fetch URL.
pub const WINDOW_SCOPE_HEADER: &str = "x-wings-window-scope";

const MAX_WINDOW_SCOPES: usize = 256;
const MAX_SCOPE_TOKEN_LEN: usize = 128;
/// Tunnel cap for a dedicated (unscoped) loopback server (e.g. `bot_screen`).
const MAX_ACTIVE_TUNNELS_DEDICATED: usize = 32;
/// Per-window tunnel cap on a shared loopback server (prevents one window starving peers).
pub(super) const MAX_ACTIVE_TUNNELS_PER_SCOPE: usize = 16;
/// Global tunnel ceiling across all windows on a shared loopback server (8 windows × 16).
pub(super) const MAX_ACTIVE_TUNNELS_GLOBAL: usize = 128;

type CancelFn = Arc<dyn Fn() + Send + Sync>;

/// Tracks active loopback WebSocket tunnels so a window or upstream connection
/// can terminate its own tunnels immediately (even when a page hangs) without
/// touching peer windows.
#[derive(Default)]
pub struct WsTunnelSet {
    next_id: AtomicU64,
    epoch: AtomicU64,
    entries: Mutex<HashMap<u64, CancelFn>>,
}

pub(super) struct WsTunnelGuard {
    set: Arc<WsTunnelSet>,
    id: u64,
}

impl Drop for WsTunnelGuard {
    fn drop(&mut self) {
        let _ = self
            .set
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

impl WsTunnelSet {
    /// Creates an empty tunnel cancellation registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the monotonically increasing cancellation epoch (incremented on each `cancel_all`).
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub(super) fn is_current(&self, expected: u64) -> bool {
        self.epoch.load(Ordering::Acquire) == expected
    }

    pub(super) fn insert_if_epoch(
        self: &Arc<Self>,
        expected: u64,
        cancel: CancelFn,
    ) -> Option<WsTunnelGuard> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.epoch.load(Ordering::Acquire) != expected {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        guard.insert(id, cancel);
        Some(WsTunnelGuard {
            set: Arc::clone(self),
            id,
        })
    }

    /// Advances the epoch and invokes every registered cancel callback without
    /// holding the internal mutex.
    pub fn cancel_all(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let callbacks: Vec<CancelFn> = guard.drain().map(|(_, f)| f).collect();
        drop(guard);
        for cb in callbacks {
            cb();
        }
    }
}

pub(super) struct PendingWsCancel {
    sets: Vec<(Arc<WsTunnelSet>, u64)>,
}

impl PendingWsCancel {
    pub(super) fn is_cancelled(&self) -> bool {
        self.sets.iter().any(|(set, ep)| !set.is_current(*ep))
    }

    pub(super) fn register(&self, cancel: &CancelFn) -> Option<Vec<WsTunnelGuard>> {
        let mut guards = Vec::with_capacity(self.sets.len());
        for (set, ep) in &self.sets {
            guards.push(set.insert_if_epoch(*ep, Arc::clone(cancel))?);
        }
        Some(guards)
    }
}

pub(super) struct WsLimits {
    pub(super) global: Arc<AtomicUsize>,
    pub(super) scope: Option<Arc<AtomicUsize>>,
    pub(super) scope_tunnels: Option<Arc<WsTunnelSet>>,
    pub(super) upstream_tunnels: Option<Arc<WsTunnelSet>>,
}

impl WsLimits {
    pub(super) fn snapshot_cancel(&self) -> PendingWsCancel {
        let mut sets = Vec::with_capacity(2);
        if let Some(s) = &self.scope_tunnels {
            sets.push((Arc::clone(s), s.epoch()));
        }
        if let Some(u) = &self.upstream_tunnels {
            sets.push((Arc::clone(u), u.epoch()));
        }
        PendingWsCancel { sets }
    }
}

pub(super) struct ActiveWsGuard(Arc<AtomicUsize>, Option<Arc<AtomicUsize>>);

impl Drop for ActiveWsGuard {
    fn drop(&mut self) {
        if let Some(s) = &self.1 {
            s.fetch_sub(1, Ordering::AcqRel);
        }
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_inc(counter: &AtomicUsize, limit: usize) -> bool {
    let mut cur = counter.load(Ordering::Acquire);
    while cur < limit {
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
    false
}

pub(super) fn acquire_ws_slot(limits: &WsLimits) -> Option<Arc<ActiveWsGuard>> {
    let ok = match &limits.scope {
        Some(sc) => {
            try_inc(sc, MAX_ACTIVE_TUNNELS_PER_SCOPE)
                && (try_inc(&limits.global, MAX_ACTIVE_TUNNELS_GLOBAL) || {
                    sc.fetch_sub(1, Ordering::AcqRel);
                    false
                })
        }
        None => try_inc(&limits.global, MAX_ACTIVE_TUNNELS_DEDICATED),
    };
    ok.then(|| {
        Arc::new(ActiveWsGuard(
            Arc::clone(&limits.global),
            limits.scope.clone(),
        ))
    })
}

/// Per-window state stored under a scope digest.
pub(crate) struct ScopeEntry {
    pub(crate) upstream: Arc<dyn PortalUpstream>,
    pub(crate) active_ws: Arc<AtomicUsize>,
    pub(crate) tunnels: Arc<WsTunnelSet>,
}

/// Thread-safe registry mapping SHA-256 digests of active per-window tokens to
/// their owning [`PortalUpstream`] and per-window tunnel counter.
#[derive(Default)]
pub(crate) struct WindowScopeRegistry {
    entries: Mutex<HashMap<TicketDigest, Arc<ScopeEntry>>>,
}

impl WindowScopeRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn mint(
        self: &Arc<Self>,
        upstream: Arc<dyn PortalUpstream>,
    ) -> Result<WindowScopeLease, EmbedError> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_WINDOW_SCOPES {
            return Err(EmbedError::Io(std::io::Error::other(
                "too many active embedded window scopes",
            )));
        }
        let mut raw = [0u8; TICKET_BYTE_LEN];
        OsRng
            .try_fill_bytes(&mut raw)
            .map_err(|err| EmbedError::Io(std::io::Error::other(err.to_string())))?;
        let token = encode_base64_url_nopad(&raw);
        let digest = ticket_digest(&token);
        let tunnels = Arc::new(WsTunnelSet::new());
        guard.insert(
            digest,
            Arc::new(ScopeEntry {
                upstream: Arc::clone(&upstream),
                active_ws: Arc::new(AtomicUsize::new(0)),
                tunnels: Arc::clone(&tunnels),
            }),
        );
        Ok(WindowScopeLease {
            token,
            registry: Arc::clone(self),
            digest,
            upstream,
            tunnels,
        })
    }

    pub(crate) fn resolve_entry(&self, token: &str) -> Option<Arc<ScopeEntry>> {
        if !is_valid_scope_token(token) {
            return None;
        }
        let digest = ticket_digest(token);
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&digest)
            .cloned()
    }

    pub(crate) fn resolve(&self, token: &str) -> Option<Arc<dyn PortalUpstream>> {
        self.resolve_entry(token).map(|e| Arc::clone(&e.upstream))
    }

    pub(crate) fn revoke_all(&self) {
        let removed: Vec<Arc<ScopeEntry>> = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in removed {
            entry.tunnels.cancel_all();
            if let Some(tickets) = entry.upstream.plugin_source_tickets() {
                tickets.revoke_all();
            }
        }
    }
}

/// Owned lease for one window's routing token on a shared loopback server.
/// Dropping removes the scope, closes its open WebSocket tunnels immediately,
/// and revokes any pending plugin source tickets.
pub(crate) struct WindowScopeLease {
    token: String,
    registry: Arc<WindowScopeRegistry>,
    digest: TicketDigest,
    upstream: Arc<dyn PortalUpstream>,
    tunnels: Arc<WsTunnelSet>,
}

impl WindowScopeLease {
    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for WindowScopeLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowScopeLease")
            .field("token", &"<redacted>")
            .finish()
    }
}

impl Drop for WindowScopeLease {
    fn drop(&mut self) {
        let _ = self
            .registry
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.digest);
        self.tunnels.cancel_all();
        if let Some(tickets) = self.upstream.plugin_source_tickets() {
            tickets.revoke_all();
        }
    }
}

pub(crate) fn is_valid_scope_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_SCOPE_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Splits `/__wings_w/<token>/<rest>` into `(<token>, "/<rest>")` when valid.
pub(crate) fn strip_window_scope_prefix(raw_path: &str) -> Option<(&str, &str)> {
    let after = raw_path.strip_prefix(WINDOW_SCOPE_PREFIX)?;
    let slash = after.find('/')?;
    let (token, rest) = after.split_at(slash);
    (is_valid_scope_token(token) && rest.starts_with('/')).then_some((token, rest))
}

/// Prefixes a validated `/__wings_ws/*` WebSocket URL with `upstream`'s scope if any.
pub(crate) fn apply_scope_to_ws_url(
    ws_url: Option<String>,
    upstream: &dyn PortalUpstream,
) -> Option<String> {
    let url = ws_url?;
    match upstream.window_scope_token() {
        Some(scope) => scoped_ws_url(&url, &scope),
        None => Some(url),
    }
}

/// Prefixes a validated `/__wings_ws/*` WebSocket URL with `/__wings_w/<scope>`.
pub(crate) fn scoped_ws_url(ws_url: &str, scope: &str) -> Option<String> {
    if !is_valid_scope_token(scope) {
        return None;
    }
    let mut parsed = url::Url::parse(ws_url).ok()?;
    let path = parsed.path().to_owned();
    if !is_ws_proxy_path(&path) {
        return None;
    }
    parsed.set_path(&format!("{WINDOW_SCOPE_PREFIX}{scope}{path}"));
    Some(parsed.into())
}

/// Context passed from `server::handle_connection` into dynamic request routing.
pub(super) struct DynamicContext<'a> {
    pub(super) expected_origin: &'a str,
    pub(super) upstream: Option<&'a Arc<dyn PortalUpstream>>,
    pub(super) scopes: Option<&'a Arc<WindowScopeRegistry>>,
    pub(super) shutdown: &'a Arc<AtomicBool>,
    pub(super) active_ws: &'a Arc<AtomicUsize>,
}

/// Handles a dynamic/reserved route and returns `None`, or returns `Some(stream)`
/// when `raw_path` should fall through to static file serving.
pub(super) fn handle_dynamic_request(
    stream: LoopbackStream,
    req: &ParsedRequest,
    raw_path: &str,
    initial_body: Vec<u8>,
    is_head: bool,
    ctx: DynamicContext<'_>,
) -> Option<LoopbackStream> {
    let is_scoped_path = raw_path.eq_ignore_ascii_case("/__wings_w")
        || raw_path
            .get(..WINDOW_SCOPE_PREFIX.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(WINDOW_SCOPE_PREFIX));
    if !is_scoped_path && !is_no_spa_fallback_path(raw_path) {
        return Some(stream);
    }
    let Some(registry) = ctx.scopes else {
        if is_scoped_path {
            let mut s = stream;
            let _ = write_json_error_opt(&mut s, 404, "not_found", is_head);
            return None;
        }
        dispatch_unscoped(
            stream,
            req,
            raw_path,
            initial_body,
            is_head,
            ctx.upstream,
            &ctx,
        );
        return None;
    };
    if is_scoped_path {
        let mut s = stream;
        let Some((token, inner_path)) = strip_window_scope_prefix(raw_path) else {
            let _ = write_json_error_opt(&mut s, 403, "forbidden", is_head);
            return None;
        };
        let Some(entry) = registry.resolve_entry(token) else {
            let _ = write_json_error_opt(&mut s, 403, "forbidden", is_head);
            return None;
        };
        if !(is_ws_proxy_path(inner_path)
            || is_display_upgrade_alias(&req.method, inner_path, &req.headers))
        {
            let _ = write_json_error_opt(&mut s, 404, "not_found", is_head);
            return None;
        }
        let (_, raw_query) = split_target(&req.target);
        let target = match raw_query {
            Some(q) => format!("{inner_path}?{q}"),
            None => inner_path.to_owned(),
        };
        let inner_req = ParsedRequest {
            method: req.method.clone(),
            target,
            headers: req.headers.clone(),
        };
        upgrade_ws(
            s,
            Arc::clone(&entry.upstream),
            Some((Arc::clone(&entry.active_ws), Arc::clone(&entry.tunnels))),
            &inner_req,
            initial_body,
            is_head,
            &ctx,
        );
        return None;
    }
    if is_plugin_source_path(raw_path) {
        let mut s = stream;
        let upstream =
            single_header(&req.headers, WINDOW_SCOPE_HEADER).and_then(|tok| registry.resolve(tok));
        match upstream
            .as_deref()
            .and_then(PortalUpstream::plugin_source_tickets)
        {
            Some(tickets) => {
                super::plugin_source::handle_plugin_source(&mut s, req, tickets, is_head)
            }
            None => {
                let _ = write_json_error_opt(&mut s, 403, "forbidden", is_head);
            }
        }
        return None;
    }
    let mut s = stream;
    if is_ws_proxy_path(raw_path) || is_display_upgrade_alias(&req.method, raw_path, &req.headers) {
        let _ = write_json_error_opt(&mut s, 403, "forbidden", is_head);
    } else {
        let _ = write_json_error_opt(&mut s, 404, "not_found", is_head);
    }
    None
}

fn dispatch_unscoped(
    mut stream: LoopbackStream,
    req: &ParsedRequest,
    raw_path: &str,
    initial_body: Vec<u8>,
    is_head: bool,
    upstream: Option<&Arc<dyn PortalUpstream>>,
    ctx: &DynamicContext<'_>,
) {
    if (is_ws_proxy_path(raw_path) || is_display_upgrade_alias(&req.method, raw_path, &req.headers))
        && let Some(up) = upstream.map(Arc::clone)
    {
        upgrade_ws(stream, up, None, req, initial_body, is_head, ctx);
    } else if is_plugin_source_path(raw_path)
        && let Some(tickets) = upstream
            .map(Arc::as_ref)
            .and_then(PortalUpstream::plugin_source_tickets)
    {
        super::plugin_source::handle_plugin_source(&mut stream, req, tickets, is_head);
    } else {
        let _ = write_json_error_opt(&mut stream, 404, "not_found", is_head);
    }
}

fn upgrade_ws(
    mut stream: LoopbackStream,
    upstream: Arc<dyn PortalUpstream>,
    scope: Option<(Arc<AtomicUsize>, Arc<WsTunnelSet>)>,
    req: &ParsedRequest,
    initial_body: Vec<u8>,
    is_head: bool,
    ctx: &DynamicContext<'_>,
) {
    if let Err(code) = parse_zero_body(&req.headers) {
        let _ = write_json_error_opt(&mut stream, code, framing_label(code), is_head);
        return;
    }
    let upstream_tunnels = upstream.ws_tunnels();
    let (scope_active_ws, scope_tunnels) = match scope {
        Some((a, t)) => (Some(a), Some(t)),
        None => (None, None),
    };
    handle_ws_upgrade(
        stream,
        upstream,
        req,
        initial_body,
        ctx.expected_origin,
        Arc::clone(ctx.shutdown),
        WsLimits {
            global: Arc::clone(ctx.active_ws),
            scope: scope_active_ws,
            scope_tunnels,
            upstream_tunnels,
        },
    );
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod tests;
