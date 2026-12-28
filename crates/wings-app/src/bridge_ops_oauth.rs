//! Host-side `mcpOauth.{listen,wait,cancel}` and secret-storage encryption
//! bridge handlers for [`super::handle_bridge_call`].
//! Contracts match `519585b:apps/desktop/src/global.d.ts`,
//! `electron/mcp-oauth-callback-ipc.ts`, and `electron/secret-storage-policy.ts`.
#[path = "bridge_ops_secret.rs"]
pub(super) mod secret;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use std::{collections::HashMap, fmt, io::ErrorKind, io::Read, io::Write, thread};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;
const MAX_PENDING_LISTENERS: usize = 8;
const DEFAULT_WAIT_TIMEOUT_MS: u64 = 5 * 60 * 1_000;
const MIN_WAIT_TIMEOUT_MS: u64 = 1_000;
const MAX_WAIT_TIMEOUT_MS: u64 = 15 * 60 * 1_000;
const SETTLED_RETENTION: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(15);
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const CLOSE_JOIN_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_PARAM_LEN: usize = 4096;
const CALLBACK_PATH: &str = "/callback";
const DONE_HTML: &str = "<!doctype html><meta charset=\"utf-8\"><title>Authorization received</title><body style=\"font:15px system-ui;margin:3rem;text-align:center\"><h2>&#10003; Authorization received</h2><p>You can close this window and return to Hermes.</p><script>setTimeout(()=>window.close(),800)</script>";
const DONE_HEADERS: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\nConnection: close";
const BAD_HEADERS: &str = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close";
const DENIED_OAUTH_MSG: &str =
    "MCP OAuth callback listener is disabled while OS keychain or webview access is unavailable.";
/// Dispatches `mcpOauth.*` and secret-storage encryption bridge calls.
pub(super) fn try_handle_window(up: &super::Up, method: &str, args: &[Value]) -> Option<Value> {
    Some(match method {
        "mcpOauth.listen" => handle_listen(up),
        "mcpOauth.wait" => handle_wait(args),
        "mcpOauth.cancel" => handle_cancel(args),
        _ => return try_handle(super::store_dir(up).as_deref(), method, args),
    })
}
fn try_handle(store_dir: Option<&Path>, method: &str, args: &[Value]) -> Option<Value> {
    Some(match method {
        "getSecretStorageEncryption" => {
            json!({ "on": secret::read_secret_storage_encryption(store_dir) })
        }
        "setSecretStorageEncryption" => {
            secret::handle_set_secret_storage_encryption(store_dir, args)
        }
        _ => return None,
    })
}
pub(super) fn oauth_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}
fn global_registry() -> &'static McpOauthRegistry {
    static REGISTRY: OnceLock<McpOauthRegistry> = OnceLock::new();
    REGISTRY.get_or_init(McpOauthRegistry::default)
}
pub(in crate::upstream) fn cancel_mcp_oauth(up: &super::Up) {
    #[cfg(test)]
    let _g = tests::guard_cancel_all();
    global_registry().cancel_for(Some(&up.window_closed));
}
fn handle_listen(up: &super::Up) -> Value {
    if oauth_denied() {
        return json!({ "ok": false, "error": DENIED_OAUTH_MSG });
    }
    listen_after_check(up)
}
fn listen_after_check(up: &super::Up) -> Value {
    match global_registry().listen_for(Some(Arc::clone(&up.window_closed))) {
        Ok((id, redirect_uri)) => json!({ "id": id, "redirectUri": redirect_uri }),
        Err(msg) => json!({ "ok": false, "error": msg }),
    }
}
type Rx = async_channel::Receiver<Value>;
pub(super) fn ready_rx(v: Value) -> Rx {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(v);
    rx
}
pub(super) fn spawn_wait(args: &[Value]) -> Rx {
    let id = args.first().and_then(Value::as_str).unwrap_or("");
    let err = oauth_denied()
        .then_some("MCP OAuth callback listener is disabled.")
        .or_else(|| id.is_empty().then_some("listener not found"));
    if let Some(m) = err {
        return ready_rx(CallbackResult::err(m).to_json());
    }
    global_registry().spawn_wait(id, parse_wait_timeout(args.get(1)))
}
fn handle_wait(args: &[Value]) -> Value {
    let fb = || CallbackResult::err("OAuth callback waiter failed").to_json();
    spawn_wait(args).recv_blocking().unwrap_or_else(|_| fb())
}
fn handle_cancel(args: &[Value]) -> Value {
    json!(
        !oauth_denied() && {
            global_registry().cancel(args.first().and_then(Value::as_str).unwrap_or(""));
            true
        }
    )
}
#[derive(Clone, Default, Eq, PartialEq)]
struct CallbackResult {
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
    state: Option<String>,
}
impl fmt::Debug for CallbackResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallbackResult")
            .field("has_code", &self.code.is_some())
            .field("has_error", &self.error.is_some())
            .field("has_iss", &self.iss.is_some())
            .field("has_state", &self.state.is_some())
            .finish()
    }
}
impl CallbackResult {
    fn err(msg: &str) -> Self {
        Self {
            error: Some(msg.to_owned()),
            ..Self::default()
        }
    }
    fn to_json(&self) -> Value {
        json!({ "code": self.code, "error": self.error, "iss": self.iss, "state": self.state })
    }
}
#[derive(Default)]
struct PendingState {
    cancelled: bool,
    closed: bool,
    timed_out: bool,
    closed_at: Option<Instant>,
    result: Option<CallbackResult>,
}
#[derive(Default)]
struct PendingEntry {
    owner: Option<Arc<AtomicBool>>,
    state: Mutex<PendingState>,
    ready: Condvar,
}
impl PendingEntry {
    fn is_evictable(&self, now: Instant, retention: Duration) -> bool {
        let st = lock(&self.state);
        let old = st
            .closed_at
            .is_some_and(|t| now.saturating_duration_since(t) >= retention);
        st.closed && (st.timed_out || st.cancelled || old)
    }
    fn wait_while<'a>(
        &'a self,
        mut st: MutexGuard<'a, PendingState>,
        timeout: Duration,
        pred: impl Fn(&PendingState) -> bool,
    ) -> MutexGuard<'a, PendingState> {
        let deadline = Instant::now() + timeout;
        while pred(&st) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (next, res) = self
                .ready
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = next;
            if res.timed_out() {
                break;
            }
        }
        st
    }
    fn wait_until_closed(&self, st: MutexGuard<'_, PendingState>) {
        drop(self.wait_while(st, CLOSE_JOIN_TIMEOUT, |s| !s.closed));
    }
    fn cancel_and_wait(&self) {
        let mut st = lock(&self.state);
        st.cancelled = true;
        self.ready.notify_all();
        self.wait_until_closed(st);
    }
    fn wait_for_result(&self, timeout: Duration) -> CallbackResult {
        let st = lock(&self.state);
        let mut st = self.wait_while(st, timeout, |s| {
            s.result.is_none() && !s.cancelled && !s.closed
        });
        if let Some(res) = st.result.clone() {
            self.wait_until_closed(st);
            return res;
        }
        if st.cancelled {
            self.wait_until_closed(st);
            return CallbackResult::err("cancelled");
        }
        st.cancelled = true;
        st.timed_out = true;
        self.ready.notify_all();
        self.wait_until_closed(st);
        CallbackResult::err("timeout waiting for OAuth callback")
    }
}
struct RegistryInner {
    next_id: u64,
    active_waiters: usize,
    entries: HashMap<String, Arc<PendingEntry>>,
}
impl Default for RegistryInner {
    fn default() -> Self {
        Self {
            next_id: 1,
            active_waiters: 0,
            entries: HashMap::new(),
        }
    }
}
#[derive(Default)]
struct McpOauthRegistry {
    inner: Arc<Mutex<RegistryInner>>,
}
struct WaiterGuard(Arc<Mutex<RegistryInner>>);
impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut g = lock(&self.0);
        g.active_waiters = g.active_waiters.saturating_sub(1);
    }
}
fn evict_entries(inner: &mut RegistryInner, now: Instant, retention: Duration) {
    inner.entries.retain(|_, e| !e.is_evictable(now, retention));
}
impl McpOauthRegistry {
    #[cfg(test)]
    fn listen(&self) -> Result<(String, String), &'static str> {
        self.listen_for(None)
    }
    fn listen_for(&self, owner: Option<Arc<AtomicBool>>) -> Result<(String, String), &'static str> {
        let mut guard = lock(&self.inner);
        // Check under the same lock as removal, including for a late worker.
        if owner
            .as_ref()
            .is_some_and(|closed| closed.load(Ordering::Acquire))
        {
            return Err("cancelled");
        }
        evict_entries(&mut guard, Instant::now(), SETTLED_RETENTION);
        if guard.entries.len() >= MAX_PENDING_LISTENERS {
            return Err("Too many MCP OAuth listeners are already pending.");
        }
        // wings:loopback-only
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|_| "Cannot open a loopback port for MCP OAuth callback.")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "Cannot configure the MCP OAuth callback listener.")?;
        let host = listener
            .local_addr()
            .map_err(|_| "Cannot determine the MCP OAuth callback port.")?
            .to_string();
        let redirect_uri = format!("http://{host}{CALLBACK_PATH}");
        let entry = Arc::new(PendingEntry {
            owner,
            ..Default::default()
        });
        let worker_entry = Arc::clone(&entry);
        let idle_deadline = Instant::now() + Duration::from_millis(MAX_WAIT_TIMEOUT_MS);
        thread::Builder::new()
            .name("wings-mcp-oauth".into())
            .spawn(move || accept_loop(listener, &host, idle_deadline, worker_entry))
            .map_err(|_| "Cannot start the MCP OAuth callback listener.")?;
        let id = guard.next_id.to_string();
        guard.next_id = guard.next_id.wrapping_add(1);
        guard.entries.insert(id.clone(), entry);
        Ok((id, redirect_uri))
    }
    fn spawn_wait(&self, id: &str, timeout: Duration) -> async_channel::Receiver<Value> {
        let ms = |m: &str| CallbackResult::err(m).to_json();
        let entry = {
            let mut g = lock(&self.inner);
            let Some(e) = g.entries.get(id).cloned() else {
                return ready_rx(ms("listener not found"));
            };
            if g.active_waiters >= MAX_PENDING_LISTENERS {
                return ready_rx(ms("Too many MCP OAuth waits are already pending."));
            }
            g.active_waiters += 1;
            e
        };
        let (tx, rx) = async_channel::bounded(1);
        let (inner, id, tx_err) = (Arc::clone(&self.inner), id.to_owned(), tx.clone());
        let b = thread::Builder::new().name("mcp-oauth-wait".into());
        let ok = b.spawn(move || {
            let guard = WaiterGuard(Arc::clone(&inner));
            let res = entry.wait_for_result(timeout).to_json();
            let mut g = lock(&inner);
            if g.entries.get(&id).is_some_and(|c| Arc::ptr_eq(c, &entry)) {
                g.entries.remove(&id);
            }
            drop(g);
            drop(guard);
            let _ = tx.send_blocking(res);
        });
        if ok.is_err() {
            let mut g = lock(&self.inner);
            g.active_waiters = g.active_waiters.saturating_sub(1);
            let _ = tx_err.try_send(ms("Cannot start the MCP OAuth callback waiter."));
        }
        rx
    }
    #[cfg(test)]
    fn wait(&self, id: &str, timeout: Duration) -> Value {
        let fb = |_| CallbackResult::err("OAuth callback waiter failed").to_json();
        self.spawn_wait(id, timeout)
            .recv_blocking()
            .unwrap_or_else(fb)
    }
    fn cancel(&self, id: &str) -> bool {
        let Some(entry) = lock(&self.inner).entries.remove(id) else {
            return false;
        };
        entry.cancel_and_wait();
        true
    }
    #[cfg(test)]
    fn cancel_all(&self) -> usize {
        self.cancel_for(None)
    }
    fn cancel_for(&self, owner: Option<&Arc<AtomicBool>>) -> usize {
        // Signal without blocking (up to 4s); listeners use ephemeral port 0.
        let entries: Vec<_> = lock(&self.inner)
            .entries
            .extract_if(|_, entry| {
                owner
                    .zip(entry.owner.as_ref())
                    .is_none_or(|(a, b)| Arc::ptr_eq(a, b))
            })
            .map(|(_, e)| e)
            .collect();
        for e in &entries {
            lock(&e.state).cancelled = true;
            e.ready.notify_all();
        }
        entries.len()
    }
}
fn accept_loop(ln: TcpListener, host: &str, idle: Instant, entry: Arc<PendingEntry>) {
    let (mut final_result, mut timed_out) = (None, false);
    loop {
        if lock(&entry.state).cancelled {
            break;
        }
        if Instant::now() >= idle {
            timed_out = true;
            break;
        }
        let mut conn = match ln.accept() {
            Ok((conn, _)) => conn,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(POLL_INTERVAL);
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                final_result = Some(CallbackResult::err("OAuth callback listener failed"));
                break;
            }
        };
        if conn.set_nonblocking(false).is_err() {
            continue;
        }
        let _ = conn.set_write_timeout(Some(WRITE_TIMEOUT));
        let read_deadline = idle.min(Instant::now() + READ_TIMEOUT);
        let (mut buf, mut n, mut hdr_end) = ([0u8; MAX_HEADER_BYTES], 0usize, None);
        while n < buf.len() {
            if lock(&entry.state).cancelled {
                break;
            }
            let Some(rem) = read_deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if conn.set_read_timeout(Some(rem.min(POLL_INTERVAL))).is_err() {
                break;
            }
            let start = n.saturating_sub(3);
            const RETRY: [ErrorKind; 3] = [
                ErrorKind::Interrupted,
                ErrorKind::WouldBlock,
                ErrorKind::TimedOut,
            ];
            match conn.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(r) => n += r,
                Err(e) if RETRY.contains(&e.kind()) => continue,
                Err(_) => break,
            }
            if let Some(pos) = buf[start..n].windows(4).position(|w| w == b"\r\n\r\n") {
                hdr_end = Some(start + pos + 4);
                break;
            }
        }
        let outcome = if let Some(end) = hdr_end {
            process_http_request(&buf[..end], host, &mut conn)
        } else if lock(&entry.state).cancelled {
            None
        } else {
            write_reply(&mut conn, BAD_HEADERS, "Bad request");
            None
        };
        drop(conn);
        if let Some(res) = outcome {
            final_result = Some(res);
            break;
        }
    }
    // Close the listening socket before waking any waiter or cancel caller.
    drop(ln);
    let mut st = lock(&entry.state);
    if st.result.is_none() {
        if let Some(res) = final_result {
            st.result = Some(res);
        } else if timed_out {
            st.timed_out = true;
            st.result = Some(CallbackResult::err("timeout waiting for OAuth callback"));
        }
    }
    st.closed = true;
    st.closed_at = Some(Instant::now());
    entry.ready.notify_all();
}
fn process_http_request(raw: &[u8], host: &str, out: &mut impl Write) -> Option<CallbackResult> {
    let Some(target) = parse_request_target(raw, host) else {
        write_reply(out, BAD_HEADERS, "Bad request");
        return None;
    };
    write_reply(out, DONE_HEADERS, DONE_HTML);
    let (path, query) = target.split_once('?')?;
    (path == CALLBACK_PATH)
        .then(|| parse_callback_query(query))
        .flatten()
}
fn parse_request_target<'a>(raw: &'a [u8], expected_host: &str) -> Option<&'a str> {
    let mut lines = std::str::from_utf8(raw).ok()?.split("\r\n");
    let mut req = lines.next()?.split(' ');
    if req.next()? != "GET" {
        return None;
    }
    let (target, version) = (req.next()?, req.next()?);
    if req.next().is_some()
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || !target.starts_with('/')
        || target.contains('#')
    {
        return None;
    }
    let mut hosts = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .filter(|(k, _)| k.eq_ignore_ascii_case("host"));
    (hosts.next()?.1.trim() == expected_host && hosts.next().is_none()).then_some(target)
}
fn parse_callback_query(query: &str) -> Option<CallbackResult> {
    let (mut saw_key, mut invalid, mut out) = (false, false, CallbackResult::default());
    for (raw_k, raw_v) in query.split('&').filter_map(|p| p.split_once('=')) {
        let slot = match raw_k {
            "code" => &mut out.code,
            "error" => &mut out.error,
            "state" => &mut out.state,
            "iss" => &mut out.iss,
            _ => continue,
        };
        saw_key |= matches!(raw_k, "code" | "error");
        let Some(val) = percent_decode(raw_v)
            .filter(|v| v.len() <= MAX_PARAM_LEN && !v.bytes().any(|b| b < 0x20 || b == 0x7f))
        else {
            invalid = true;
            continue;
        };
        if slot.is_none() {
            *slot = Some(val);
        }
    }
    if !saw_key {
        None
    } else if invalid {
        Some(CallbackResult::err("unparseable callback URL"))
    } else {
        Some(out)
    }
}
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hi = (*bytes.get(i + 1)? as char).to_digit(16)? as u8;
                let lo = (*bytes.get(i + 2)? as char).to_digit(16)? as u8;
                out.push((hi << 4) | lo);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}
fn write_reply(out: &mut impl Write, h: &str, b: &str) {
    let n = b.len();
    let _ = write!(out, "{h}\r\nContent-Length: {n}\r\n\r\n{b}").and_then(|()| out.flush());
}
fn parse_wait_timeout(arg: Option<&Value>) -> Duration {
    let ms = arg
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(DEFAULT_WAIT_TIMEOUT_MS, |v| {
            v.clamp(MIN_WAIT_TIMEOUT_MS as f64, MAX_WAIT_TIMEOUT_MS as f64) as u64
        });
    Duration::from_millis(ms)
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
#[cfg(test)]
#[path = "bridge_ops_enc_tests.rs"]
mod enc_tests;
#[cfg(test)]
#[path = "window_signin_tests.rs"]
mod signin;
#[cfg(test)]
pub(crate) use tests::{test_has_mcp_listener, test_lock_mcp, test_open_mcp_listener};
#[cfg(test)]
mod tests {
    use super::secret::{MAX_POLICY_BYTES, read_secret_storage_encryption_in};
    use super::{super::GatewayPortalUpstream as Up, *};
    use crate::install_test_guards;
    use std::{cell::Cell, fs, net::SocketAddr, path::PathBuf};
    use wings_protocol::credentials::POLICY_FILE;
    static MCP_LOCK: Mutex<()> = Mutex::new(());
    thread_local! {
        static IN_MCP: Cell<bool> = const { Cell::new(false) };
    }
    pub(crate) struct McpTestGuard {
        _g: MutexGuard<'static, ()>,
    }
    impl Drop for McpTestGuard {
        fn drop(&mut self) {
            let _ = global_registry().cancel_all();
            IN_MCP.with(|c| c.set(false));
        }
    }
    pub(crate) fn test_lock_mcp() -> McpTestGuard {
        let _g = lock(&MCP_LOCK);
        IN_MCP.with(|c| c.set(true));
        McpTestGuard { _g }
    }
    pub(super) fn guard_cancel_all() -> Option<MutexGuard<'static, ()>> {
        (!IN_MCP.with(Cell::get)).then(|| lock(&MCP_LOCK))
    }
    pub(crate) fn test_open_mcp_listener() -> String {
        global_registry().listen().unwrap().0
    }
    pub(crate) fn test_has_mcp_listener(id: &str) -> bool {
        lock(&global_registry().inner).entries.contains_key(id)
    }
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn send_http(port: u16, raw_req: &str) -> Result<String, String> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let to = Duration::from_secs(5);
        let bytes: Vec<u8> = raw_req.chars().map(|c| u8::try_from(c).unwrap()).collect();
        let (io, mut out) = (|e: std::io::Error| e.to_string(), Vec::new());
        // wings:loopback-only
        let mut s = ::std::net::TcpStream::connect_timeout(&addr, to).map_err(io)?;
        s.set_read_timeout(Some(to)).map_err(io)?;
        s.set_write_timeout(Some(to)).map_err(io)?;
        s.write_all(&bytes).map_err(io)?;
        s.read_to_end(&mut out).map_err(io)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
    fn get_req(port: u16, target: &str) -> Result<String, String> {
        let req = format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        send_http(port, &req)
    }
    fn closed(uri: &str) -> bool {
        get_req(port_of(uri), "/callback?code=x").is_err()
    }
    fn port_of(uri: &str) -> u16 {
        let s = uri.strip_prefix("http://127.0.0.1:").unwrap();
        s.strip_suffix("/callback").unwrap().parse().unwrap()
    }
    fn run_raw(raw: &[u8]) -> (Option<CallbackResult>, String) {
        let mut sink = Vec::new();
        let res = process_http_request(raw, "127.0.0.1:9999", &mut sink);
        (res, String::from_utf8_lossy(&sink).into_owned())
    }
    #[test]
    fn mcp_oauth_listen_callback_wait_and_closes_listener() {
        let reg = Arc::new(McpOauthRegistry::default());
        let (id, uri) = reg.listen().expect("listen");
        let port = port_of(&uri);
        assert!(id == "1" && port != 0);
        let (wreg, wid) = (Arc::clone(&reg), id.clone());
        let waiter = thread::spawn(move || wreg.wait(&wid, Duration::from_secs(10)));
        let bh = "GET /callback?code=evil HTTP/1.1\r\nHost: evil.example\r\n\r\n";
        let r0 = send_http(port, bh);
        let post = format!("POST /callback?code=evil HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let r1 = send_http(port, &post);
        let fav = get_req(port, "/favicon.ico").unwrap();
        let bad = |r: Result<String, String>| r.unwrap().starts_with("HTTP/1.1 400");
        assert!(fav.starts_with("HTTP/1.1 200 OK") && bad(r0) && bad(r1));
        let cb = format!(
            "GET /callback?code=auth%2Bval&state=st-42&iss=https%3A%2F%2Fmcp.example.test HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n\u{00ff}"
        );
        let ok = send_http(port, &cb).expect("cb");
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n") && ok.contains("Cache-Control: no-store"));
        assert!(ok.contains("You can close this window and return to Hermes."));
        assert!(!ok.contains("auth+val") && !ok.contains("st-42"));
        let want = json!({ "code": "auth+val", "error": null, "iss": "https://mcp.example.test", "state": "st-42" });
        assert_eq!(waiter.join().unwrap(), want);
        assert!(get_req(port, "/callback?code=second").is_err());
        assert!(reg.wait(&id, Duration::from_secs(1))["error"] == "listener not found");
    }
    #[test]
    fn mcp_oauth_cancel_and_timeout_close_listener() {
        let reg = Arc::new(McpOauthRegistry::default());
        let (id, uri) = reg.listen().expect("listen");
        assert!(reg.cancel(&id) && !reg.cancel(&id) && closed(&uri));
        assert!(reg.wait(&id, Duration::from_millis(50))["error"] == "listener not found");
        let (cid, curi) = reg.listen().expect("listen live cancel");
        let (wreg, wid) = (Arc::clone(&reg), cid.clone());
        let waiter = thread::spawn(move || wreg.wait(&wid, Duration::from_secs(10)));
        assert!(reg.cancel(&cid));
        let we = waiter.join().expect("join")["error"].clone();
        assert!((we == "cancelled" || we == "listener not found") && closed(&curi));
        let (tid, turi) = reg.listen().expect("listen timeout");
        let want = json!({ "code": null, "error": "timeout waiting for OAuth callback", "iss": null, "state": null });
        assert_eq!(reg.wait(&tid, Duration::from_millis(35)), want);
        assert!(get_req(port_of(&turi), "/callback?code=late").is_err());
    }
    #[test]
    fn mcp_oauth_caps_concurrent_listeners_at_eight() {
        let (reg, sec) = (McpOauthRegistry::default(), Duration::from_secs);
        let open = || reg.listen().unwrap().0;
        let mut ids: Vec<_> = (0..MAX_PENDING_LISTENERS).map(|_| open()).collect();
        assert!(reg.listen().unwrap_err().contains("Too many") && reg.cancel(&ids.remove(0)));
        let (sid, suri) = reg.listen().unwrap();
        let r = get_req(port_of(&suri), "/callback?code=c&state=s").unwrap();
        let e = lock(&reg.inner).entries.get(&sid).cloned().unwrap();
        let st = e.wait_while(lock(&e.state), sec(5), |s| !s.closed);
        assert!(r.starts_with("HTTP/1.1 200") && st.closed_at.is_some());
        drop(st);
        evict_entries(&mut lock(&reg.inner), Instant::now(), SETTLED_RETENTION);
        assert!(reg.listen().is_err());
        evict_entries(&mut lock(&reg.inner), Instant::now(), Duration::ZERO);
        ids.push(open());
        assert!(ids.iter().all(|id| reg.cancel(id)));
    }
    #[test]
    fn callback_parser_handles_errors_encoding_timeouts_and_redacts_debug() {
        let rq = |t| format!("GET {t} HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\r\n").into_bytes();
        let (err, rep) = run_raw(&rq("/callback?error=access_denied&state=s1"));
        let want = json!({ "code": null, "error": "access_denied", "iss": null, "state": "s1" });
        assert!(rep.starts_with("HTTP/1.1 200") && err.unwrap().to_json() == want);
        let bad = run_raw(&rq("/callback?code=%ZZ&state=s1")).0.unwrap();
        assert_eq!(bad.error.as_deref(), Some("unparseable callback URL"));
        let (frag, frep) = run_raw(&rq("/callback?code=a&state=b#frag"));
        assert!(frag.is_none() && frep.starts_with("HTTP/1.1 400"));
        assert!(run_raw(&rq("/callback?foo=bar")).0.is_none());
        let (s, mut sec) = (|v: &str| Some(v.into()), CallbackResult::default());
        (sec.code, sec.error) = (s("demo-code-9876"), s("demo-err-5432"));
        (sec.iss, sec.state) = (s("https://demo-iss.example.test"), s("demo-state-1234"));
        let dbg = format!("{sec:?}");
        let leaks = "demo-code-9876|demo-err-5432|demo-iss|demo-state-1234";
        assert!(leaks.split('|').all(|s| !dbg.contains(s)), "leaked: {dbg}");
        let (pt, ms) = (parse_wait_timeout, Duration::from_millis);
        let chk = |a, m| pt(Some(&json!(a))) == ms(m);
        assert!(pt(None) == ms(DEFAULT_WAIT_TIMEOUT_MS) && chk(0, DEFAULT_WAIT_TIMEOUT_MS));
        assert!(chk(50, MIN_WAIT_TIMEOUT_MS) && chk(9_999_999, MAX_WAIT_TIMEOUT_MS));
    }
    #[test]
    fn secret_storage_reads_policy_strictly() {
        let d = std::env::temp_dir().join(format!("wings-oauth-policy-{}", std::process::id()));
        let _ = (fs::remove_dir_all(&d), fs::create_dir_all(&d).unwrap());
        let (dir, rd) = (TempDir(d), read_secret_storage_encryption_in);
        let policy = dir.0.join(POLICY_FILE);
        assert!(!rd(&dir.0));
        fs::write(&policy, br#"{"on":true,"migrated":true}"#).unwrap();
        assert!(rd(&dir.0));
        for raw in [r#"{"on":false,"migrated":true}"#, r#"{"on":1}"#, "{bad"] {
            fs::write(&policy, raw).unwrap();
            assert!(!rd(&dir.0));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink as sl;
            let (target, ldir, real) = (dir.0.join("t.json"), dir.0.join("ld"), dir.0.join("r"));
            let _ = (
                fs::write(&target, br#"{"on":true}"#).unwrap(),
                fs::remove_file(&policy).unwrap(),
                sl(&target, &policy).unwrap(),
            );
            assert!(!rd(&dir.0));
            let (wr, cr) = (fs::write, fs::create_dir);
            let _ = (
                cr(&real).unwrap(),
                wr(real.join(POLICY_FILE), br#"{"on":true}"#).unwrap(),
            );
            sl(&real, &ldir).unwrap();
            assert!(!rd(&ldir));
        }
        assert!(!rd(Path::new("rel/dir")));
        let _ = fs::remove_file(&policy);
        let pad = "x".repeat(MAX_POLICY_BYTES as usize);
        fs::write(&policy, format!(r#"{{"on":true,"pad":"{pad}"}}"#)).unwrap();
        assert!(!rd(&dir.0));
    }
    #[test]
    fn bridge_handlers_refuse_when_test_guards_deny_os_access() {
        install_test_guards();
        assert!(oauth_denied());
        let up = Arc::new(super::super::GatewayPortalUpstream::offline());
        let h = |m, a: &[Value]| super::super::handle_bridge_call(&up, m, a);
        let has_err = |v: &Value| v["error"].as_str().is_some_and(|s| !s.is_empty());
        let listen = h("mcpOauth.listen", &[]).unwrap();
        assert!(listen["ok"] == false && has_err(&listen));
        let w = h("mcpOauth.wait", &[json!("1")]).unwrap();
        assert!(w["code"].is_null() && w["state"].is_null() && w["iss"].is_null() && has_err(&w));
        assert_eq!(h("mcpOauth.cancel", &[json!("1")]), Some(json!(false)));
        assert!(h("getSecretStorageEncryption", &[]) == Some(json!({ "on": false })));
        let bad = h("setSecretStorageEncryption", &[json!("yes")]).unwrap();
        let tru = h("setSecretStorageEncryption", &[json!(true)]).unwrap();
        assert!(bad["ok"] == false && tru["ok"] == false && h("mcpOauth.unknown", &[]).is_none());
        let sp = super::super::try_spawn_blocking_bridge_call;
        let wr = sp(&up, "mcpOauth.wait", &[json!("1")]).unwrap();
        let url = [json!("https://gw.example")];
        let lr = sp(&up, "oauthLoginConnectionConfig", &url).unwrap();
        let wv = wr.recv_blocking().unwrap();
        assert!(has_err(&wv) && lr.recv_blocking().unwrap()["ok"] == false);
        let none = ["mcpOauth.cancel", "getVersion"];
        assert!(none.iter().all(|m| sp(&up, m, &[]).is_none()));
    }
    #[test]
    fn mcp_oauth_spawn_wait_is_nonblocking_and_bounded() {
        let (reg, sec) = (McpOauthRegistry::default(), Duration::from_secs);
        let miss = reg.spawn_wait("missing", sec(1)).try_recv().unwrap();
        assert!(miss["error"] == "listener not found");
        let open = || reg.listen().unwrap().0;
        let ids: Vec<_> = (0..MAX_PENDING_LISTENERS).map(|_| open()).collect();
        let rxs: Vec<_> = ids.iter().map(|id| reg.spawn_wait(id, sec(60))).collect();
        assert_eq!(lock(&reg.inner).active_waiters, MAX_PENDING_LISTENERS);
        let extra = reg.spawn_wait(&ids[0], sec(60)).try_recv().unwrap();
        assert!(extra["error"].as_str().unwrap().contains("Too many"));
        let can = |r: Rx| r.recv_blocking().unwrap()["error"] == "cancelled";
        assert!(ids.iter().all(|id| reg.cancel(id)) && rxs.into_iter().all(can));
        assert!(lock(&reg.inner).active_waiters == 0 && reg.cancel(&open()));
    }
    #[test]
    fn mcp_oauth_cancel_all_wakes_waiters_and_closes_listeners() {
        let (reg, sec) = (McpOauthRegistry::default(), Duration::from_secs);
        let can = |r: Rx| r.recv_blocking().unwrap()["error"] == "cancelled";
        let ((a, au), (b, bu)) = (reg.listen().unwrap(), reg.listen().unwrap());
        let rxs = [reg.spawn_wait(&a, sec(5)), reg.spawn_wait(&b, sec(5))];
        assert_eq!((reg.cancel_all(), reg.cancel_all()), (2, 0));
        assert!(rxs.into_iter().all(can) && closed(&au) && closed(&bu));
        assert!(lock(&reg.inner).entries.is_empty() && lock(&reg.inner).active_waiters == 0);
        let (_lk, up, gr) = (test_lock_mcp(), Up::offline(), global_registry());
        let (gid, guri) = gr.listen().unwrap();
        let grx = gr.spawn_wait(&gid, sec(5));
        let sentinel = "__wings_internal.mcpOauth.cancelAll";
        let none = up.handle_bridge_call(sentinel, &[]).is_none()
            && super::super::handle_bridge_call(&up, sentinel, &[]).is_none();
        up.set_connection(None);
        assert!(test_has_mcp_listener(&gid) && grx.try_recv().is_err());
        up.cancel_pending_connect();
        let ge = grx.recv_blocking().unwrap()["error"].clone();
        assert!(none && (ge == "cancelled" || ge == "listener not found") && closed(&guri));
        let (t0, z) = (Instant::now(), Arc::new(PendingEntry::default()));
        lock(&reg.inner).entries.insert("z".into(), Arc::clone(&z));
        let ok = !test_has_mcp_listener(&gid) && reg.cancel_all() == 1 && lock(&z.state).cancelled;
        assert!(ok && t0.elapsed() < CLOSE_JOIN_TIMEOUT / 2);
    }
}
