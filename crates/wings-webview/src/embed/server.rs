//! Lazy HTTP/1.1 loopback static server for the Portal bundle (`127.0.0.1:41937..=41944`,
//! fallback `127.0.0.1:0`). Enforces exact `Host`/`Origin`, optional `Sec-Fetch-Site`,
//! zero CORS, canonical path confinement, strict CSP, security headers, and clean shutdown.

use std::fmt;
use std::fs;
use std::io::{ErrorKind, Read};
// wings:loopback-only
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::http::{
    MAX_STATIC_FILE_BYTES, PathDecision, cache_control_for, is_reserved_segment, looks_like_asset,
    parse_body_length, parse_request_head, parse_safe_path, read_index_prepaint_hash,
    reason_phrase, resolve_confined_regular_file, split_target, validate_fetch_site, validate_host,
    validate_origin,
};
use super::scope::{DynamicContext, WindowScopeLease, WindowScopeRegistry, handle_dynamic_request};
use super::upstream::PortalUpstream;
use super::{EmbedError, PortalEmbedConfig};

pub use super::http::{
    build_csp_header, compute_inline_prepaint_hash, content_type_for_path, verify_webapp_markers,
};

#[path = "server_io.rs"]
mod io;
#[path = "youtube_embed_page.rs"]
pub mod youtube_embed_page;

pub(crate) use io::read_regular_capped;
pub(super) use io::{
    write_json_error, write_json_error_opt, write_resp, write_status, write_status_opt,
};

/// An empty page, to start the web process before the real page is wanted. The document-start
/// script knows this path and does nothing there.
pub const BLANK_PATH: &str = "/__wings_blank";

const WORKER_COUNT: usize = 8;
const QUEUE_CAPACITY: usize = 64;
const SHARED_WORKER_COUNT: usize = 16;
const SHARED_QUEUE_CAPACITY: usize = 256;
const MAX_HEADER_BYTES: usize = 16 * 1024;
pub(crate) const MAX_API_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum request body size permitted on `/api/ops/transfer/*` routes (8 MiB,
/// `6ecdb1f5:apps/desktop/src/lib/agent-transfer.ts:82`).
pub const MAX_TRANSFER_API_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Returns the request-body byte cap for `raw_path`: 8 MiB on `/api/ops/transfer/*`
/// and the strict 4 MiB default on all other routes.
pub fn max_api_body_bytes_for_path(raw_path: &str) -> usize {
    if super::http::is_transfer_api_path(raw_path) {
        MAX_TRANSFER_API_BODY_BYTES
    } else {
        MAX_API_BODY_BYTES
    }
}
const BODY_RESERVE_CAP: usize = 64 * 1024;
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(200);
const READ_HEAD_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const WAKE_TIMEOUT: Duration = Duration::from_millis(200);
const PREFERRED_PORT_START: u16 = 41_937;
const PREFERRED_PORT_END: u16 = 41_944;
pub(crate) static STOPPING_SERVERS: AtomicUsize = AtomicUsize::new(0);

/// Binds the first free loopback port in `127.0.0.1:41937..=41944` so `localStorage`
/// keeps a stable origin across restarts, falling back to `127.0.0.1:0` on `AddrInUse`.
fn try_bind_loopback_preferred() -> std::io::Result<TcpListener> {
    let deadline = Instant::now() + Duration::from_millis(30);
    while STOPPING_SERVERS.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
        // wings:loopback-only
        if let Ok(l) =
            TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, PREFERRED_PORT_START))
        {
            return Ok(l);
        }
        thread::sleep(Duration::from_millis(2));
    }
    try_bind_loopback_in(PREFERRED_PORT_START..=PREFERRED_PORT_END)
}

fn try_bind_loopback_in(ports: impl IntoIterator<Item = u16>) -> std::io::Result<TcpListener> {
    // wings:loopback-only
    for port in ports {
        match TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)) {
            Ok(listener) => return Ok(listener),
            Err(err) if err.kind() == ErrorKind::AddrInUse => continue,
            Err(err) => return Err(err),
        }
    }
    // wings:loopback-only
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) fn lock_preferred_port_range() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    lock_unpoisoned(&LOCK)
}

/// Alias matching lifecycle hook naming for the lazy Portal loopback server.
pub type PortalEmbedServer = PortalLoopbackServer;

struct ServerConfig {
    webapp_root: PathBuf,
    require_build_markers: bool,
    upstream: Option<Arc<dyn PortalUpstream>>,
    /// Serve only the plugin host document, on a port of its own.
    plugin_host: bool,
}

struct RunningServer {
    addr: SocketAddr,
    canonical_root: PathBuf,
    shutdown: Arc<AtomicBool>,
    accept_handle: Option<JoinHandle<()>>,
    worker_handles: Vec<JoinHandle<()>>,
}

struct SharedState {
    plugin_host: bool,
    root: PathBuf,
    port: u16,
    expected_host: String,
    expected_origin: String,
    default_csp: String,
    upstream: Option<Arc<dyn PortalUpstream>>,
    scopes: Option<Arc<WindowScopeRegistry>>,
    active_ws: Arc<AtomicUsize>,
}

struct ServerInner {
    config: ServerConfig,
    running: Mutex<Option<RunningServer>>,
    scopes: Option<Arc<WindowScopeRegistry>>,
}

/// Ref-counted handle to a running shared [`PortalLoopbackServer`] used transiently
/// to attach another window's isolated [`PortalUpstream`] scope on the same origin.
#[derive(Clone)]
pub struct SharedLoopbackServer(Arc<ServerInner>);

impl SharedLoopbackServer {
    /// Returns `true` while the shared listener is running.
    pub fn is_running(&self) -> bool {
        lock_unpoisoned(&self.0.running).is_some()
    }

    /// Registers a fresh 256-bit window scope for `upstream` on this shared server.
    pub fn attach_scope(
        &self,
        upstream: Arc<dyn PortalUpstream>,
    ) -> Result<PortalLoopbackServer, EmbedError> {
        let Some(scopes) = self.0.scopes.as_ref() else {
            return Err(EmbedError::Io(std::io::Error::other("not a shared server")));
        };
        if !self.is_running() {
            return Err(EmbedError::Io(std::io::Error::other("server not running")));
        }
        let lease = scopes.mint(upstream)?;
        Ok(PortalLoopbackServer {
            scope: Mutex::new(Some(lease)),
            inner: Arc::clone(&self.0),
        })
    }
}

/// Lazy loopback static HTTP server for `dist-webapp`.
///
/// Calling [`Self::new`] binds no socket and spawns no threads. Shared instances
/// created with [`Self::start_shared`] stay bound while any scoped handle lives
/// and shut down when the last handle drops (or [`Self::stop`] is called).
pub struct PortalLoopbackServer {
    // Declared first so dropping revokes this window's scope before `inner`.
    scope: Mutex<Option<WindowScopeLease>>,
    inner: Arc<ServerInner>,
}

impl fmt::Debug for PortalLoopbackServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortalLoopbackServer")
            .field("webapp_root", &self.inner.config.webapp_root)
            .field("addr", &self.addr())
            .field("scoped", &lock_unpoisoned(&self.scope).is_some())
            .finish()
    }
}

impl PortalLoopbackServer {
    fn build(config: ServerConfig, scopes: Option<Arc<WindowScopeRegistry>>) -> Self {
        Self {
            scope: Mutex::new(None),
            inner: Arc::new(ServerInner {
                config,
                running: Mutex::new(None),
                scopes,
            }),
        }
    }

    /// Creates an idle (not yet bound) loopback server targeting `webapp_root`.
    pub fn new(webapp_root: PathBuf) -> Self {
        Self::build(
            ServerConfig {
                webapp_root,
                require_build_markers: false,
                upstream: None,
                plugin_host: false,
            },
            None,
        )
    }

    /// Creates an idle server for [`super::plugin_host`], which has no web app folder.
    pub(super) fn for_plugin_host(upstream: Arc<dyn PortalUpstream>) -> Self {
        Self::build(
            ServerConfig {
                webapp_root: PathBuf::new(),
                require_build_markers: false,
                upstream: Some(upstream),
                plugin_host: true,
            },
            None,
        )
    }

    /// Creates an idle loopback server configured from [`PortalEmbedConfig`].
    pub fn from_config(config: &PortalEmbedConfig) -> Self {
        Self::build(
            ServerConfig {
                webapp_root: config.webapp_root.clone(),
                require_build_markers: config.require_build_markers,
                upstream: None,
                plugin_host: false,
            },
            None,
        )
    }

    /// Convenience constructor that immediately starts listening on loopback.
    pub fn start(webapp_root: PathBuf) -> Result<Self, EmbedError> {
        let server = Self::new(webapp_root);
        server.ensure_started()?;
        Ok(server)
    }

    /// Immediately starts listening for `config` with a dedicated single [`PortalUpstream`].
    pub fn start_with_upstream(
        config: &PortalEmbedConfig,
        upstream: Option<Arc<dyn PortalUpstream>>,
    ) -> Result<Self, EmbedError> {
        let server = Self::build(
            ServerConfig {
                webapp_root: config.webapp_root.clone(),
                require_build_markers: config.require_build_markers,
                upstream,
                plugin_host: false,
            },
            None,
        );
        server.ensure_started()?;
        Ok(server)
    }

    /// Starts a shared loopback server (no default upstream; callers attach per-window scopes).
    pub fn start_shared(config: &PortalEmbedConfig) -> Result<Self, EmbedError> {
        let server = Self::build(
            ServerConfig {
                webapp_root: config.webapp_root.clone(),
                require_build_markers: config.require_build_markers,
                upstream: None,
                plugin_host: false,
            },
            Some(Arc::new(WindowScopeRegistry::new())),
        );
        server.ensure_started()?;
        Ok(server)
    }

    /// Registers a per-window [`PortalUpstream`] scope on this shared server.
    pub fn attach_scope(
        &self,
        upstream: Arc<dyn PortalUpstream>,
    ) -> Result<PortalLoopbackServer, EmbedError> {
        SharedLoopbackServer(Arc::clone(&self.inner)).attach_scope(upstream)
    }

    /// Returns a transient handle when this is a running shared server for `(root, markers)`.
    pub fn shared_handle_if_matches(
        &self,
        canonical_root: &Path,
        require_build_markers: bool,
    ) -> Option<SharedLoopbackServer> {
        if self.inner.scopes.is_none()
            || self.inner.config.require_build_markers != require_build_markers
        {
            return None;
        }
        let guard = lock_unpoisoned(&self.inner.running);
        guard
            .as_ref()
            .is_some_and(|r| r.canonical_root == canonical_root)
            .then(|| SharedLoopbackServer(Arc::clone(&self.inner)))
    }

    /// Returns this handle's per-window routing token, if attached to a shared server.
    pub fn scope_token(&self) -> Option<String> {
        lock_unpoisoned(&self.scope)
            .as_ref()
            .map(|l| l.token().to_owned())
    }

    /// Immediately revokes this handle's window scope and pending plugin source tickets.
    pub(crate) fn revoke_scope(&self) {
        drop(lock_unpoisoned(&self.scope).take());
    }

    pub(crate) fn is_sole_owner(&self) -> bool {
        Arc::strong_count(&self.inner) == 1
    }

    /// Returns `true` if the loopback listener is currently active.
    pub fn is_running(&self) -> bool {
        lock_unpoisoned(&self.inner.running).is_some()
    }

    /// Bound loopback socket address, if started.
    pub fn addr(&self) -> Option<SocketAddr> {
        lock_unpoisoned(&self.inner.running)
            .as_ref()
            .map(|r| r.addr)
    }

    /// Bound ephemeral TCP port, if started.
    pub fn port(&self) -> Option<u16> {
        self.addr().map(|a| a.port())
    }

    /// Exact allowed origin (`http://127.0.0.1:<port>`), if started.
    pub fn origin(&self) -> Option<String> {
        self.port().map(|p| format!("http://127.0.0.1:{p}"))
    }

    /// Lazily binds `127.0.0.1` (preferring `41937..=41944`, falling back to
    /// `127.0.0.1:0`) and starts serving `webapp_root`.
    pub fn ensure_started(&self) -> Result<SocketAddr, EmbedError> {
        let mut guard = lock_unpoisoned(&self.inner.running);
        if let Some(running) = guard.as_ref() {
            return Ok(running.addr);
        }
        let cfg = &self.inner.config;
        let plugin_host = cfg.plugin_host;
        let canonical_root = if plugin_host {
            PathBuf::new()
        } else {
            fs::canonicalize(&cfg.webapp_root)
                .map_err(|_| EmbedError::InvalidWebappRoot(cfg.webapp_root.clone()))?
        };
        if !plugin_host
            && !fs::symlink_metadata(canonical_root.components().as_path())
                .is_ok_and(|m| m.is_dir())
        {
            return Err(EmbedError::InvalidWebappRoot(canonical_root));
        }
        if cfg.require_build_markers {
            verify_webapp_markers(&canonical_root)?;
        }
        // wings:loopback-only
        let listener = if plugin_host {
            try_bind_loopback_in([])?
        } else {
            try_bind_loopback_preferred()?
        };
        let addr = listener.local_addr()?;
        let port = addr.port();
        let initial_hash = read_index_prepaint_hash(&canonical_root);
        let shared = Arc::new(SharedState {
            plugin_host,
            root: canonical_root.clone(),
            port,
            expected_host: format!("127.0.0.1:{port}"),
            expected_origin: format!("http://127.0.0.1:{port}"),
            default_csp: build_csp_header(port, initial_hash.as_deref()),
            upstream: cfg.upstream.clone(),
            scopes: self.inner.scopes.clone(),
            active_ws: Arc::new(AtomicUsize::new(0)),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let (workers, qcap) = if self.inner.scopes.is_some() {
            (SHARED_WORKER_COUNT, SHARED_QUEUE_CAPACITY)
        } else {
            (WORKER_COUNT, QUEUE_CAPACITY)
        };
        // wings:loopback-only
        let (tx, rx) = mpsc::sync_channel::<TcpStream>(qcap);
        let shared_rx = Arc::new(Mutex::new(rx));
        let mut worker_handles = Vec::with_capacity(workers);
        for idx in 0..workers {
            let (rx_c, st_c, sd_c) = (
                Arc::clone(&shared_rx),
                Arc::clone(&shared),
                Arc::clone(&shutdown),
            );
            worker_handles.push(
                thread::Builder::new()
                    .name(format!("wings-embed-worker-{idx}"))
                    .spawn(move || worker_loop(rx_c, st_c, sd_c))?,
            );
        }
        let sd_acc = Arc::clone(&shutdown);
        let accept_handle = thread::Builder::new()
            .name("wings-embed-accept".to_string())
            .spawn(move || accept_loop(listener, tx, sd_acc))?;
        *guard = Some(RunningServer {
            addr,
            canonical_root,
            shutdown,
            accept_handle: Some(accept_handle),
            worker_handles,
        });
        Ok(addr)
    }

    /// Stops the listener, releases the TCP port, and joins all worker threads.
    pub fn stop(&self) {
        self.revoke_scope();
        self.inner.stop();
    }
}

impl ServerInner {
    fn stop(&self) {
        if let Some(scopes) = self.scopes.as_ref() {
            scopes.revoke_all();
        }
        if let Some(tickets) = self
            .config
            .upstream
            .as_deref()
            .filter(|_| !self.config.plugin_host)
            .and_then(PortalUpstream::plugin_source_tickets)
        {
            tickets.revoke_all();
        }
        if let Some(mut running) = lock_unpoisoned(&self.running).take() {
            running.shutdown.store(true, Ordering::Release);
            // Wake the blocking `accept()` call using a short loopback connect.
            // wings:loopback-only
            let _ = TcpStream::connect_timeout(&running.addr, WAKE_TIMEOUT);
            if let Some(handle) = running.accept_handle.take() {
                let _ = handle.join();
            }
            for handle in running.worker_handles.drain(..) {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for ServerInner {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    listener: TcpListener,
    // wings:loopback-only
    tx: mpsc::SyncSender<TcpStream>,
    shutdown: Arc<AtomicBool>,
) {
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shutdown.load(Ordering::Acquire) {
                    drop(stream);
                    break;
                }
                if let Err(mpsc::TrySendError::Full(mut rejected)) = tx.try_send(stream) {
                    let _ = rejected.set_write_timeout(Some(WAKE_TIMEOUT));
                    let _ = write_status(&mut rejected, 503, "Service Unavailable", None);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
    drop(listener);
    drop(tx);
}

fn worker_loop(
    // wings:loopback-only
    rx: Arc<Mutex<mpsc::Receiver<TcpStream>>>,
    state: Arc<SharedState>,
    shutdown: Arc<AtomicBool>,
) {
    loop {
        let Ok(stream) = lock_unpoisoned(&rx).recv() else {
            break;
        };
        if shutdown.load(Ordering::Acquire) {
            continue;
        }
        handle_connection(stream, &state, &shutdown);
    }
}

fn handle_connection(
    mut stream: TcpStream, // wings:loopback-only
    state: &SharedState,
    shutdown: &Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(READ_POLL_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));

    let (raw, initial_body) = match read_request_head(&mut stream, shutdown, READ_HEAD_TIMEOUT) {
        Ok(Some(parts)) => parts,
        Ok(None) => return,
        Err(status) => {
            let _ = write_status(&mut stream, status, reason_phrase(status), None);
            return;
        }
    };

    if has_bare_cr_or_lf(&raw) {
        let _ = write_status(&mut stream, 400, "Bad Request", None);
        return;
    }
    let Some(req) = parse_request_head(&raw) else {
        let _ = write_status(&mut stream, 400, "Bad Request", None);
        return;
    };
    let is_head = req.method == "HEAD";

    let (raw_path, raw_query) = split_target(&req.target);
    let is_youtube_get = matches!(req.method.as_str(), "GET" | "HEAD")
        && youtube_embed_page::is_youtube_embed_path(raw_path);
    let fetch_site_ok = if is_youtube_get {
        youtube_embed_page::validate_youtube_fetch_site(&req.headers)
    } else {
        validate_fetch_site(&req.headers)
    };
    if !validate_host(&req.headers, &state.expected_host)
        || !validate_origin(&req.headers, &state.expected_origin)
        || !fetch_site_ok
        || req.method == "OPTIONS"
    {
        let _ = write_status_opt(&mut stream, 403, "Forbidden", None, is_head);
        return;
    }
    let dyn_ctx = DynamicContext {
        expected_origin: &state.expected_origin,
        upstream: state.upstream.as_ref(),
        scopes: state.scopes.as_ref(),
        shutdown,
        active_ws: &state.active_ws,
    };
    let Some(mut stream) =
        handle_dynamic_request(stream, &req, raw_path, initial_body, is_head, dyn_ctx)
    else {
        return;
    };

    let content_length = match parse_framing_length(raw_path, &req.headers) {
        Ok(len) => len,
        Err(code) => {
            let _ = write_status_opt(&mut stream, code, reason_phrase(code), None, is_head);
            return;
        }
    };
    if !matches!(req.method.as_str(), "GET" | "HEAD") {
        let _ = write_status(
            &mut stream,
            405,
            "Method Not Allowed",
            Some("Allow: GET, HEAD"),
        );
        return;
    }
    if content_length > 0 {
        let _ = write_status_opt(&mut stream, 400, "Bad Request", None, is_head);
        return;
    }
    if state.plugin_host {
        let _ = match super::plugin_host::plugin_host_asset(raw_path) {
            Some((kind, body)) => {
                let csp = &state.default_csp;
                let extra =
                    format!("Cache-Control: no-store\r\nContent-Security-Policy: {csp}\r\n");
                write_resp(
                    &mut stream,
                    (200, "OK"),
                    kind,
                    &extra,
                    body.as_bytes(),
                    is_head,
                )
            }
            None => write_json_error_opt(&mut stream, 404, "not_found", is_head),
        };
        return;
    }
    if raw_path == BLANK_PATH {
        let csp = &state.default_csp;
        let extra = format!("Cache-Control: no-store\r\nContent-Security-Policy: {csp}\r\n");
        let (kind, body) = ("text/html; charset=utf-8", b"<!doctype html>");
        let _ = write_resp(&mut stream, (200, "OK"), kind, &extra, body, is_head);
        return;
    }
    if youtube_embed_page::is_youtube_embed_path(raw_path) {
        youtube_embed_page::handle_youtube_embed_request(&mut stream, raw_path, raw_query, is_head);
        return;
    }
    if super::bot_screen_page::is_bot_screen_path(raw_path) {
        super::bot_screen_page::handle_bot_screen_request(
            &mut stream,
            &state.root,
            state.port,
            raw_path,
            raw_query,
            is_head,
        );
        return;
    }
    serve_static(&mut stream, state, &req.target, is_head);
}

fn has_bare_cr_or_lf(raw: &[u8]) -> bool {
    raw.iter().enumerate().any(|(i, &b)| {
        (b == b'\r' && raw.get(i + 1) != Some(&b'\n'))
            || (b == b'\n' && (i == 0 || raw[i - 1] != b'\r'))
    })
}

pub(super) fn parse_framing_length(
    raw_path: &str,
    headers: &[(String, String)],
) -> Result<usize, u16> {
    if headers.iter().any(|(k, _)| k == "transfer-encoding") {
        return Err(400);
    }
    parse_body_length(headers, max_api_body_bytes_for_path(raw_path))
}

pub(super) fn parse_zero_body(headers: &[(String, String)]) -> Result<(), u16> {
    parse_framing_length("/", headers).and_then(|n| (n == 0).then_some(()).ok_or(400))
}

pub(super) fn framing_label(code: u16) -> &'static str {
    if code == 413 {
        "payload_too_large"
    } else {
        "bad_request"
    }
}

fn is_retryable(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

fn set_poll_timeout(
    stream: &TcpStream, // wings:loopback-only
    deadline: Instant,
) -> bool {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return false;
    }
    let poll = rem.min(READ_POLL_TIMEOUT).max(Duration::from_millis(1));
    let _ = stream.set_read_timeout(Some(poll));
    true
}

type RequestHead = (Vec<u8>, Vec<u8>);

fn read_request_head(
    stream: &mut TcpStream, // wings:loopback-only
    shutdown: &AtomicBool,
    timeout: Duration,
) -> Result<Option<RequestHead>, u16> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !shutdown.load(Ordering::Acquire) && set_poll_timeout(stream, deadline) {
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(n) => {
                if buf.len() + n > MAX_HEADER_BYTES + chunk.len() {
                    return Err(431);
                }
                let start = buf.len().saturating_sub(3);
                buf.extend_from_slice(&chunk[..n]);
                if let Some(rel) = buf[start..].windows(4).position(|w| w == b"\r\n\r\n") {
                    let end = start + rel;
                    if end + 2 > MAX_HEADER_BYTES {
                        return Err(431);
                    }
                    let rest = buf.split_off(end + 4);
                    buf.truncate(end + 2);
                    return Ok(Some((buf, rest)));
                }
                if buf.len() > MAX_HEADER_BYTES {
                    return Err(431);
                }
            }
            Err(e) if is_retryable(&e) => {}
            Err(_) => return Ok(None),
        }
    }
    Ok(None)
}

fn serve_static(
    stream: &mut TcpStream, // wings:loopback-only
    state: &SharedState,
    target: &str,
    is_head: bool,
) {
    let segments = match parse_safe_path(target) {
        PathDecision::Segments(segs) => segs,
        PathDecision::Forbidden => {
            return drop(write_status_opt(stream, 403, "Forbidden", None, is_head));
        }
        PathDecision::NotFound => {
            return drop(write_status_opt(stream, 404, "Not Found", None, is_head));
        }
    };
    if is_reserved_segment(&segments)
        || segments
            .first()
            .is_some_and(|s| s == "__wings" || s.starts_with("__wings_"))
    {
        return drop(write_json_error_opt(stream, 404, "not_found", is_head));
    }

    let mut is_index = segments.len() == 1 && segments[0] == "index.html";
    let resolved = match resolve_confined_regular_file(&state.root, &segments) {
        Ok(Some(path)) => path,
        Ok(None) if !looks_like_asset(&segments) => {
            is_index = true;
            match resolve_confined_regular_file(&state.root, &["index.html"]) {
                Ok(Some(path)) => path,
                Ok(None) => return drop(write_status_opt(stream, 404, "Not Found", None, is_head)),
                Err(c) => {
                    return drop(write_status_opt(stream, c, reason_phrase(c), None, is_head));
                }
            }
        }
        Ok(None) => return drop(write_status_opt(stream, 404, "Not Found", None, is_head)),
        Err(c) => return drop(write_status_opt(stream, c, reason_phrase(c), None, is_head)),
    };

    let body = match read_regular_capped(&resolved, MAX_STATIC_FILE_BYTES) {
        Ok(body) => body,
        Err(c) => return drop(write_status_opt(stream, c, reason_phrase(c), None, is_head)),
    };

    let content_type = content_type_for_path(&resolved);
    let cache_control = cache_control_for(&segments, is_index);
    let csp = if is_index {
        let hash = std::str::from_utf8(&body)
            .ok()
            .and_then(compute_inline_prepaint_hash);
        build_csp_header(state.port, hash.as_deref())
    } else {
        state.default_csp.clone()
    };

    let extra = format!("Cache-Control: {cache_control}\r\nContent-Security-Policy: {csp}\r\n");
    let _ = write_resp(stream, (200, "OK"), content_type, &extra, &body, is_head);
}

#[cfg(test)]
#[path = "server_port_tests.rs"]
mod port_tests;
