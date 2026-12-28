// wings:loopback-only
//! End-to-end loopback TCP integration tests for `PortalLoopbackServer`:
//! static CSP headers, closed `/api/*` 404 responses, and
//! `/__wings_ws/{gateway,plugin}` RFC 6455 upgrade, single-use tickets, and relay.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
// wings:loopback-only
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::Duration;

use wings_webview::embed::{
    GATEWAY_TICKET_PROTOCOL_PREFIX, PLUGIN_TICKET_PROTOCOL_PREFIX, PortalEmbedConfig,
    PortalLoopbackServer, PortalUpstream, UpstreamError, UpstreamResponse, UpstreamWsTicket,
    WsFrame, WsSocketKind, WsTicketTarget, WsTunnelHandle, WsUpstreamRequest,
};

// wings:loopback-only
type LoopbackStream = TcpStream;

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const GW_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const GW_ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";
const PL_KEY: &str = "AQIDBAUGBwgJCgsMDQ4PEA==";
const PL_ACCEPT: &str = "C/0nmHhBztSRGR1CwL6Tf4ZjwpY=";
const GW_PATH: &str = "/__wings_ws/gateway";
const PL_PATH: &str = "/__wings_ws/plugin";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct MockState {
    tickets: HashSet<(WsSocketKind, String)>,
    api_calls: Vec<(String, String)>,
    ws_requests: usize,
    ws_errors: VecDeque<UpstreamError>,
    frames: Vec<WsFrame>,
}

struct MockUpstream {
    state: Arc<Mutex<MockState>>,
    done_tx: mpsc::Sender<()>,
    done_rx: Mutex<mpsc::Receiver<()>>,
}

impl MockUpstream {
    fn new(tickets: &[(WsSocketKind, &str)]) -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        let state = MockState {
            tickets: tickets.iter().map(|(k, t)| (*k, (*t).to_owned())).collect(),
            ..Default::default()
        };
        Self {
            state: Arc::new(Mutex::new(state)),
            done_tx,
            done_rx: Mutex::new(done_rx),
        }
    }

    fn wait_relay_done(&self) {
        lock(&self.done_rx)
            .recv_timeout(IO_TIMEOUT)
            .expect("mock relay thread exits cleanly");
    }
}

impl PortalUpstream for MockUpstream {
    fn api_request(
        &self,
        method: &str,
        path: &str,
        _: Option<&str>,
        _: &[(String, String)],
        _: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        let mut st = lock(&self.state);
        st.api_calls.push((method.to_owned(), path.to_owned()));
        Ok(UpstreamResponse::json(200, br#"{"ok":true}"#.to_vec()))
    }

    fn mint_ws_ticket(&self, _: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        Err(UpstreamError::Unsupported("unused".to_owned()))
    }

    fn open_ws(&self, req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        let mut st = lock(&self.state);
        st.ws_requests += 1;
        if let Some(err) = st.ws_errors.pop_front() {
            return Err(err);
        }
        let mut toks = req
            .protocols
            .iter()
            .filter_map(|p| p.strip_prefix(req.socket.ticket_protocol_prefix()));
        let Some(token) = toks.next().filter(|t| !t.is_empty()) else {
            return Err(UpstreamError::Unauthorized("missing ticket".to_owned()));
        };
        if toks.next().is_some() || !st.tickets.remove(&(req.socket, token.to_owned())) {
            return Err(UpstreamError::Unauthorized("invalid ticket".to_owned()));
        }
        drop(st);

        let selected_protocol = req
            .protocols
            .iter()
            .find(|p| p.as_str() == req.socket.public_protocol())
            .cloned();
        let (out_tx, out_rx) = mpsc::sync_channel::<WsFrame>(16);
        let (in_tx, in_rx) = mpsc::sync_channel::<Result<WsFrame, UpstreamError>>(16);
        let (state, done) = (Arc::clone(&self.state), self.done_tx.clone());
        thread::spawn(move || {
            while let Ok(frame) = out_rx.recv() {
                lock(&state).frames.push(frame.clone());
                let reply = match frame {
                    WsFrame::Text(s) => WsFrame::Text(format!("echo:{s}")),
                    WsFrame::Ping(b) => WsFrame::Pong(b),
                    WsFrame::Close(c) => {
                        let _ = in_tx.send(Ok(WsFrame::Close(c)));
                        break;
                    }
                    other => other,
                };
                if in_tx.send(Ok(reply)).is_err() {
                    break;
                }
            }
            let _ = done.send(());
        });
        Ok(WsTunnelHandle {
            selected_protocol,
            outbound: out_tx,
            inbound: in_rx,
        })
    }

    fn open_external(&self, _: &str) -> Result<(), UpstreamError> {
        Ok(())
    }
}

struct HttpHead {
    status: u16,
    status_line: String,
    headers: Vec<(String, String)>,
    raw: String,
}

impl HttpHead {
    fn parse(bytes: &[u8]) -> Self {
        let raw = std::str::from_utf8(bytes).expect("UTF-8 head").to_owned();
        let mut lines = raw.split("\r\n");
        let status_line = lines.next().expect("status line").to_owned();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .expect("HTTP status code");
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        Self {
            status,
            status_line,
            headers,
            raw,
        }
    }

    fn values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn first(&self, name: &str) -> Option<&str> {
        self.values(name).into_iter().next()
    }
}

struct Fixture {
    _server: PortalLoopbackServer,
    _dir: TempDir,
    upstream: Arc<MockUpstream>,
    addr: SocketAddr,
    origin: String,
}

fn spawn(tag: &str, tickets: &[(WsSocketKind, &str)]) -> Fixture {
    let id = uuid::Uuid::new_v4();
    let dir = std::env::temp_dir().join(format!("wings-wse2e-{tag}-{id}"));
    fs::create_dir_all(&dir).expect("create temp dir");
    let dir_guard = TempDir(dir.clone());
    fs::write(dir.join("index.html"), b"<!doctype html><html>ok</html>").expect("write index");
    let upstream = Arc::new(MockUpstream::new(tickets));
    let cfg = PortalEmbedConfig::new(dir);
    let server = PortalLoopbackServer::start_with_upstream(&cfg, Some(Arc::clone(&upstream) as _))
        .expect("start loopback server");
    let addr = server.addr().expect("bound addr");
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    let origin = server.origin().expect("server origin");
    Fixture {
        _server: server,
        _dir: dir_guard,
        upstream,
        addr,
        origin,
    }
}

fn send_req(addr: SocketAddr, req: &str) -> (LoopbackStream, HttpHead) {
    // wings:loopback-only
    let mut s = TcpStream::connect_timeout(&addr, IO_TIMEOUT).expect("connect loopback");
    s.set_read_timeout(Some(IO_TIMEOUT)).expect("read timeout");
    s.set_write_timeout(Some(IO_TIMEOUT)).expect("wt timeout");
    s.write_all(req.as_bytes()).expect("write request");
    let (mut buf, mut byte) = (Vec::new(), [0u8; 1]);
    while !buf.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut byte).expect("read head byte"), 1, "EOF in head");
        buf.push(byte[0]);
        assert!(buf.len() <= 16 * 1024, "response head exceeded 16 KiB");
    }
    let head = HttpHead::parse(&buf[..buf.len() - 4]);
    (s, head)
}

fn send_http(addr: SocketAddr, method: &str, path: &str, extra: &[(&str, &str)]) -> HttpHead {
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\n");
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    send_req(addr, &req).1
}

fn dial_ws(
    addr: SocketAddr,
    path: &str,
    origin: Option<&str>,
    key: &str,
    proto: Option<&str>,
) -> (LoopbackStream, HttpHead) {
    let mut req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
    );
    if let Some(v) = origin {
        req.push_str(&format!("Origin: {v}\r\n"));
    }
    if let Some(v) = proto {
        req.push_str(&format!("Sec-WebSocket-Protocol: {v}\r\n"));
    }
    req.push_str("\r\n");
    send_req(addr, &req)
}

fn send_masked(s: &mut LoopbackStream, opcode: u8, payload: &[u8]) {
    let mut buf = vec![0x80 | (opcode & 0x0f)];
    if payload.len() < 126 {
        buf.push(0x80 | payload.len() as u8);
    } else {
        buf.push(0x80 | 126);
        let len = u16::try_from(payload.len()).expect("len <= u16");
        buf.extend_from_slice(&len.to_be_bytes());
    }
    let mask = [0x37, 0xfa, 0x21, 0x3d];
    buf.extend_from_slice(&mask);
    buf.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    s.write_all(&buf).expect("write WS frame");
}

fn recv_unmasked(s: &mut LoopbackStream) -> (u8, Vec<u8>) {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).expect("read WS frame header");
    assert_eq!(h[0] & 0xf0, 0x80, "expected FIN=1, RSV=0 from server");
    assert_eq!(h[1] & 0x80, 0, "server WS frames must be unmasked");
    let len = match h[1] & 0x7f {
        126 => {
            let mut ext = [0u8; 2];
            s.read_exact(&mut ext).expect("read 16-bit WS len");
            u16::from_be_bytes(ext) as usize
        }
        127 => panic!("unexpected 64-bit WS frame length"),
        n => n as usize,
    };
    let mut payload = vec![0u8; len];
    s.read_exact(&mut payload).expect("read WS payload");
    (h[0] & 0x0f, payload)
}

fn assert_101(head: &HttpHead, accept: &str, proto: &str, ticket_token: &str) {
    assert_eq!(head.status, 101, "{}", head.raw);
    assert_eq!(head.status_line, "HTTP/1.1 101 Switching Protocols");
    assert_eq!(head.first("upgrade"), Some("websocket"));
    assert_eq!(head.first("connection"), Some("Upgrade"));
    assert_eq!(head.first("sec-websocket-accept"), Some(accept));
    assert_eq!(head.values("sec-websocket-protocol"), vec![proto]);
    assert!(
        !head.raw.contains(ticket_token),
        "ticket leaked: {}",
        head.raw
    );
}

fn close_and_expect_eof(s: &mut LoopbackStream, code: u16) {
    let bytes = code.to_be_bytes();
    send_masked(s, 0x8, &bytes);
    assert_eq!(recv_unmasked(s), (0x8, bytes.to_vec()));
    assert_eq!(s.read(&mut [0u8; 1]).expect("read EOF after close"), 0);
}

#[test]
fn static_csp_and_api_origin_gates() {
    let fx = spawn("csp-api", &[]);
    let port = fx.addr.port();
    let index = send_http(fx.addr, "GET", "/index.html", &[]);
    assert_eq!(index.status, 200);
    let csp = index.first("content-security-policy").expect("CSP header");
    let want_conn = format!(
        "connect-src 'self' ws://127.0.0.1:{port} data: blob: \
         https://nousresearch.github.io https://hermes-agent.nousresearch.com"
    );
    assert!(
        csp.split(';').map(str::trim).any(|d| d == want_conn),
        "{csp}"
    );
    assert!(!csp.contains('*'), "CSP contains wildcard: {csp}");
    // Only `img-src` and `media-src` permit scheme-wide `https:`; `connect-src`
    // permits only the two exact catalog HTTPS origins above.
    for dir in csp.split(';').map(str::trim).filter(|d| !d.is_empty()) {
        if dir.starts_with("img-src ") || dir.starts_with("media-src ") {
            continue;
        }
        if let Some(rest) = dir.strip_prefix("connect-src ") {
            for tok in rest.split_whitespace().filter(|t| t.contains("https:")) {
                assert!(
                    matches!(
                        tok,
                        "https://nousresearch.github.io" | "https://hermes-agent.nousresearch.com"
                    ),
                    "unexpected https: token `{tok}` in `{dir}`"
                );
            }
        } else {
            assert!(!dir.contains("https:"), "unexpected https: in `{dir}`");
        }
    }
    let required = [
        "default-src 'none'",
        "object-src 'none'",
        "frame-ancestors 'none'",
    ];
    for item in required {
        assert!(csp.contains(item), "missing `{item}` in `{csp}`");
    }
    let hdrs = [
        ("x-content-type-options", Some("nosniff")),
        ("referrer-policy", Some("no-referrer")),
        ("cross-origin-resource-policy", Some("same-origin")),
        ("x-frame-options", Some("DENY")),
        ("access-control-allow-origin", None),
    ];
    for (name, want) in hdrs {
        assert_eq!(index.first(name), want, "header {name}");
    }

    let same = fx.origin.as_str();
    let sfs = [("Sec-Fetch-Site", "same-origin")];
    let post_sfs = [("Sec-Fetch-Site", "same-origin"), ("Content-Length", "0")];
    let post_ok = [("Origin", same), ("Content-Length", "0")];
    let evil = [("Origin", "https://evil.example")];
    type ApiCase<'a> = (&'a str, &'a [(&'a str, &'a str)], u16);
    let api_cases: [ApiCase<'_>; 5] = [
        ("GET", &[], 404),
        ("GET", &evil, 403),
        ("GET", &sfs, 404),
        ("POST", &post_sfs, 404),
        ("POST", &post_ok, 404),
    ];
    for (method, req_hdrs, want) in api_cases {
        assert_eq!(
            send_http(fx.addr, method, "/api/health", req_hdrs).status,
            want
        );
    }
    assert!(lock(&fx.upstream.state).api_calls.is_empty());
}

#[test]
fn ws_upgrade_enforces_origin_and_single_ticket_protocol() {
    let fx = spawn("ws-gates", &[(WsSocketKind::Gateway, "tok1")]);
    let (o, bad_o) = (Some(fx.origin.as_str()), Some("https://evil.example"));
    let gp = GATEWAY_TICKET_PROTOCOL_PREFIX;
    let pp = PLUGIN_TICKET_PROTOCOL_PREFIX;
    let ok = format!("hermes-gateway-v1, {gp}tok1");
    let (dup_gw, dup_pl) = (format!("{gp}a, {gp}b"), format!("{pp}a, {pp}b"));
    let (pl_tok, gw_tok) = (format!("{pp}abc"), format!("{gp}abc"));
    let cases = [
        (GW_PATH, None, Some(ok.as_str()), 403),
        (GW_PATH, bad_o, Some(ok.as_str()), 403),
        (GW_PATH, o, None, 403),
        (GW_PATH, o, Some("hermes-gateway-v1"), 403),
        (GW_PATH, o, Some(gp), 403),
        (GW_PATH, o, Some(dup_gw.as_str()), 403),
        (GW_PATH, o, Some(pl_tok.as_str()), 403),
        (PL_PATH, o, Some(dup_pl.as_str()), 403),
        (PL_PATH, o, Some(gw_tok.as_str()), 403),
        ("/__wings_ws/nonexistent", o, Some(ok.as_str()), 404),
    ];
    for (path, origin, proto, want) in cases {
        let (_, head) = dial_ws(fx.addr, path, origin, GW_KEY, proto);
        assert_eq!(head.status, want, "{path} {origin:?} {proto:?}");
    }
    assert_eq!(lock(&fx.upstream.state).ws_requests, 0);
}

#[test]
fn ws_upgrade_relays_text_ping_pong_close_and_rejects_replay() {
    let fx = spawn("ws-relay", &[(WsSocketKind::Gateway, "tok1")]);
    let proto = format!("hermes-gateway-v1, {GATEWAY_TICKET_PROTOCOL_PREFIX}tok1");
    let (mut s, head) = dial_ws(fx.addr, GW_PATH, Some(&fx.origin), GW_KEY, Some(&proto));
    assert_101(&head, GW_ACCEPT, "hermes-gateway-v1", "tok1");
    assert!(!head.raw.contains(GATEWAY_TICKET_PROTOCOL_PREFIX));

    send_masked(&mut s, 0x1, b"hello");
    assert_eq!(recv_unmasked(&mut s), (0x1, b"echo:hello".to_vec()));
    send_masked(&mut s, 0x9, b"ping-1");
    assert_eq!(recv_unmasked(&mut s), (0xA, b"ping-1".to_vec()));
    close_and_expect_eof(&mut s, 1000);

    fx.upstream.wait_relay_done();
    assert_eq!(
        lock(&fx.upstream.state).frames,
        vec![
            WsFrame::Text("hello".into()),
            WsFrame::Ping(b"ping-1".to_vec()),
            WsFrame::Close(Some((1000, String::new()))),
        ]
    );
    let (_, replay) = dial_ws(fx.addr, GW_PATH, Some(&fx.origin), GW_KEY, Some(&proto));
    assert_eq!(replay.status, 401, "{}", replay.raw);
}

#[test]
fn plugin_ws_upgrade_uses_plugin_protocol_and_rejects_replay() {
    let fx = spawn("ws-plugin", &[(WsSocketKind::Plugin, "ptok1")]);
    let proto = format!("hermes-plugin-v1, {PLUGIN_TICKET_PROTOCOL_PREFIX}ptok1");
    let (mut s, head) = dial_ws(fx.addr, PL_PATH, Some(&fx.origin), PL_KEY, Some(&proto));
    assert_101(&head, PL_ACCEPT, "hermes-plugin-v1", "ptok1");
    assert!(!head.raw.contains(PLUGIN_TICKET_PROTOCOL_PREFIX));

    let payload = "p".repeat(200);
    let expected = format!("echo:{payload}").into_bytes();
    send_masked(&mut s, 0x1, payload.as_bytes());
    assert_eq!(recv_unmasked(&mut s), (0x1, expected));
    close_and_expect_eof(&mut s, 1000);
    fx.upstream.wait_relay_done();

    let (_, replay) = dial_ws(fx.addr, PL_PATH, Some(&fx.origin), PL_KEY, Some(&proto));
    assert_eq!(replay.status, 401, "{}", replay.raw);
}

fn send_masked_raw(s: &mut LoopbackStream, fin: bool, opcode: u8, payload: &[u8]) {
    let mut buf = vec![
        (if fin { 0x80 } else { 0 }) | (opcode & 0x0f),
        0x80 | payload.len() as u8,
    ];
    let mask = [0x11, 0x22, 0x33, 0x44];
    buf.extend_from_slice(&mask);
    buf.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    s.write_all(&buf).expect("write raw WS frame");
}

#[test]
fn transcribe_stream_relays_binary_fragmented_text_and_4001_close() {
    let fx = spawn("ws-transcribe", &[(WsSocketKind::TranscribeStream, "tr1")]);
    let proto = format!("hermes-gateway-v1, {GATEWAY_TICKET_PROTOCOL_PREFIX}tr1");
    let (mut s, head) = dial_ws(
        fx.addr,
        "/__wings_ws/transcribe-stream",
        Some(&fx.origin),
        GW_KEY,
        Some(&proto),
    );
    assert_101(&head, GW_ACCEPT, "hermes-gateway-v1", "tr1");

    let pcm = [0xff, 0x00, 0xfe, 0x80, 0x01];
    send_masked(&mut s, 0x2, &pcm);
    assert_eq!(recv_unmasked(&mut s), (0x2, pcm.to_vec()));

    send_masked_raw(&mut s, false, 0x2, &[1, 2]);
    send_masked_raw(&mut s, false, 0x0, &[3, 4]);
    send_masked_raw(&mut s, true, 0x0, &[5]);
    assert_eq!(recv_unmasked(&mut s), (0x2, vec![1, 2, 3, 4, 5]));

    send_masked(&mut s, 0x1, br#"{"type":"commit"}"#);
    assert_eq!(
        recv_unmasked(&mut s),
        (0x1, br#"echo:{"type":"commit"}"#.to_vec())
    );

    let mut close_body = 4001u16.to_be_bytes().to_vec();
    close_body.extend_from_slice(b"auth_expired");
    send_masked(&mut s, 0x8, &close_body);
    assert_eq!(recv_unmasked(&mut s), (0x8, close_body));
    assert_eq!(s.read(&mut [0u8; 1]).expect("EOF"), 0);
    fx.upstream.wait_relay_done();
    assert_eq!(
        lock(&fx.upstream.state).frames.last(),
        Some(&WsFrame::Close(Some((4001, "auth_expired".into()))))
    );
}

#[test]
fn ws_rejects_oversized_invalid_utf8_and_reserved_client_close_codes() {
    let tickets = [
        (WsSocketKind::Gateway, "b1"),
        (WsSocketKind::Gateway, "b2"),
        (WsSocketKind::Gateway, "b3"),
        (WsSocketKind::Gateway, "b4"),
    ];
    let fx = spawn("ws-bad-frames", &tickets);
    let open = |tok: &str| {
        let proto = format!("hermes-gateway-v1, {GATEWAY_TICKET_PROTOCOL_PREFIX}{tok}");
        let (s, h) = dial_ws(fx.addr, GW_PATH, Some(&fx.origin), GW_KEY, Some(&proto));
        assert_eq!(h.status, 101);
        s
    };

    let mut s_big = open("b1");
    let mut hdr = vec![0x82, 0x80 | 127];
    hdr.extend_from_slice(&(16u64 * 1024 * 1024 + 1).to_be_bytes());
    s_big.write_all(&hdr).expect("write oversized header");
    assert_eq!(
        recv_unmasked(&mut s_big),
        (0x8, 1009u16.to_be_bytes().to_vec())
    );

    let mut s_utf8 = open("b2");
    send_masked(&mut s_utf8, 0x1, &[0xff, 0xfe]);
    assert_eq!(
        recv_unmasked(&mut s_utf8),
        (0x8, 1007u16.to_be_bytes().to_vec())
    );

    for (tok, code) in [("b3", 1005u16), ("b4", 1015u16)] {
        let mut sc = open(tok);
        send_masked(&mut sc, 0x8, &code.to_be_bytes());
        assert_eq!(
            recv_unmasked(&mut sc),
            (0x8, 1002u16.to_be_bytes().to_vec())
        );
    }
}

fn read_body(s: &mut LoopbackStream, head: &HttpHead) -> String {
    let len: usize = head
        .first("content-length")
        .expect("content-length header")
        .parse()
        .expect("numeric content-length");
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).expect("read response body");
    String::from_utf8(body).expect("UTF-8 body")
}

#[test]
fn ws_upgrade_and_api_proxy_preserve_http_status_without_leaking_details() {
    let fx = spawn("ws-status", &[]);
    let proto = format!("hermes-plugin-v1, {PLUGIN_TICKET_PROTOCOL_PREFIX}ptok");
    let path = "/__wings_ws/plugin?path=/api/plugins/kanban/ws";
    let cases = [
        (UpstreamError::HttpStatus(400), 400, "invalid_request", None),
        (UpstreamError::HttpStatus(404), 404, "not_found", None),
        (UpstreamError::HttpStatus(409), 409, "conflict", None),
        (
            UpstreamError::HttpStatus(429),
            429,
            "too_many_requests",
            None,
        ),
        (
            UpstreamError::HttpStatus(503),
            503,
            "service_unavailable",
            None,
        ),
        (UpstreamError::HttpStatus(500), 502, "bad_gateway", None),
        (UpstreamError::HttpStatus(304), 502, "bad_gateway", None),
        (UpstreamError::HttpStatus(200), 502, "bad_gateway", None),
        (
            UpstreamError::InvalidRequest("secret-400".into()),
            400,
            "invalid_request",
            Some("secret-400"),
        ),
        (
            UpstreamError::Unauthorized("secret-401".into()),
            401,
            "unauthorized",
            Some("secret-401"),
        ),
        (
            UpstreamError::Forbidden("secret-403".into()),
            403,
            "forbidden",
            Some("secret-403"),
        ),
        (
            UpstreamError::Transport("secret-502".into()),
            502,
            "bad_gateway",
            Some("secret-502"),
        ),
        (
            UpstreamError::Unsupported("secret-503".into()),
            503,
            "service_unavailable",
            Some("secret-503"),
        ),
    ];
    for (err, want_status, want_code, secret) in cases {
        lock(&fx.upstream.state).ws_errors.push_back(err.clone());
        let (mut s, head) = dial_ws(fx.addr, path, Some(&fx.origin), PL_KEY, Some(&proto));
        let body = read_body(&mut s, &head);
        assert_eq!(head.status, want_status, "{err:?}: {}", head.raw);
        assert_eq!(head.first("cache-control"), Some("no-store"));
        assert_eq!(
            head.first("content-type"),
            Some("application/json; charset=utf-8")
        );
        assert_eq!(body, format!(r#"{{"error":"{want_code}"}}"#), "{err:?}");
        if let Some(leak) = secret {
            assert!(!body.contains(leak) && !head.raw.contains(leak));
        }
    }

    let req = format!(
        "GET /api/plugins/kanban/ws HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\n\r\n",
        fx.addr, fx.origin
    );
    let (mut s, head) = send_req(fx.addr, &req);
    let body = read_body(&mut s, &head);
    assert_eq!(head.status, 404, "{}", head.raw);
    assert_eq!(body, r#"{"error":"not_found"}"#);
    assert!(lock(&fx.upstream.state).api_calls.is_empty());
}
