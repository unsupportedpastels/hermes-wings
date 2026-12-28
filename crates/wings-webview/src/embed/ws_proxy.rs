//! Minimal, strict RFC 6455 same-origin WebSocket upgrade and bidirectional
//! relay for `/__wings_ws/<socket>` inside [`super::PortalLoopbackServer`].
//!
//! Operates strictly on accepted `127.0.0.1` loopback streams and delegates all
//! upstream dialing to [`PortalUpstream::open_ws`].

use std::io::{ErrorKind, Read, Write};
// wings:loopback-only
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use super::encode_base64_std;
use super::http::{ParsedRequest, split_target};
use super::scope::{ActiveWsGuard, WsLimits, WsTunnelGuard, acquire_ws_slot};
use super::server::{write_json_error, write_json_error_opt, write_status_opt};
use super::tickets::{GATEWAY_TICKET_PROTOCOL_PREFIX, PLUGIN_TICKET_PROTOCOL_PREFIX, WsSocketKind};
use super::upstream::{PortalUpstream, UpstreamError, WsFrame, WsTunnelHandle, WsUpstreamRequest};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const FRAME_READ_CHUNK: usize = 64 * 1024;
const MAX_PROTOCOLS: usize = 16;
const MAX_PROTOCOL_LEN: usize = 512;
const POLL: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

struct SharedWriter {
    // Pairs the loopback stream with `close_sent` so no frame can follow Close.
    // wings:loopback-only
    stream: Mutex<(TcpStream, bool)>,
    closed: AtomicBool,
    out_disconnected: AtomicBool,
    shutdown: Arc<AtomicBool>,
    tunnel_shutdown: Arc<AtomicBool>,
    _cancel_guards: Vec<WsTunnelGuard>,
}

fn write_raw_frame(
    stream: &mut TcpStream, // wings:loopback-only
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut hdr = [0u8; 10];
    hdr[0] = 0x80 | (opcode & 0x0f);
    let hlen = if payload.len() < 126 {
        hdr[1] = payload.len() as u8;
        2
    } else if payload.len() <= u16::MAX as usize {
        hdr[1] = 126;
        hdr[2..4].copy_from_slice(&(payload.len() as u16).to_be_bytes());
        4
    } else {
        hdr[1] = 127;
        hdr[2..10].copy_from_slice(&(payload.len() as u64).to_be_bytes());
        10
    };
    stream.write_all(&hdr[..hlen])?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    stream.flush()
}

impl SharedWriter {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self.shutdown.load(Ordering::Acquire)
            || self.tunnel_shutdown.load(Ordering::Acquire)
    }

    fn write_frame(&self, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
        let mut guard = self.stream.lock().unwrap_or_else(|p| p.into_inner());
        if guard.1 {
            return Err(std::io::Error::from(ErrorKind::BrokenPipe));
        }
        write_raw_frame(&mut guard.0, opcode, payload)
    }

    fn send_close(&self, info: Option<(u16, String)>) {
        self.closed.store(true, Ordering::Release);
        let mut guard = self.stream.lock().unwrap_or_else(|p| p.into_inner());
        if !guard.1 {
            guard.1 = true;
            let mut buf = Vec::new();
            if let Some((code, reason)) = info
                && is_valid_close_code(code)
            {
                buf.extend_from_slice(&code.to_be_bytes());
                let mut end = reason.len().min(123);
                while !reason.is_char_boundary(end) {
                    end -= 1;
                }
                buf.extend_from_slice(&reason.as_bytes()[..end]);
            }
            let _ = write_raw_frame(&mut guard.0, 0x8, &buf);
            let _ = guard.0.shutdown(Shutdown::Write);
        }
    }

    fn close_code(&self, code: u16) {
        self.send_close(Some((code, String::new())));
    }
}

struct PrefixedReader {
    prefix: Vec<u8>,
    pos: usize,
    // wings:loopback-only
    stream: TcpStream,
}

impl PrefixedReader {
    fn read_exact(&mut self, mut dst: &mut [u8], ctl: &SharedWriter) -> Result<(), ()> {
        while !dst.is_empty() {
            if self.pos < self.prefix.len() {
                let take = (self.prefix.len() - self.pos).min(dst.len());
                dst[..take].copy_from_slice(&self.prefix[self.pos..self.pos + take]);
                self.pos += take;
                if self.pos == self.prefix.len() {
                    self.prefix = Vec::new();
                    self.pos = 0;
                }
                dst = &mut dst[take..];
                continue;
            }
            if ctl.is_closed() {
                return Err(());
            }
            match self.stream.read(dst) {
                Ok(0) => return Err(()),
                Ok(n) => dst = &mut dst[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(()),
            }
        }
        Ok(())
    }
}

pub(super) fn handle_ws_upgrade(
    mut stream: TcpStream, // wings:loopback-only
    upstream: Arc<dyn PortalUpstream>,
    req: &ParsedRequest,
    initial_body: Vec<u8>,
    expected_origin: &str,
    shutdown: Arc<AtomicBool>,
    limits: WsLimits,
) {
    let (raw_path, raw_query) = split_target(&req.target);
    let is_head = req.method == "HEAD";
    let (socket, key, protocols) = match validate_upgrade(req, raw_path, raw_query, expected_origin)
    {
        Ok(parts) => parts,
        Err((code, label, Some(hdr))) => {
            let _ = write_status_opt(&mut stream, code, label, Some(hdr), is_head);
            return;
        }
        Err((code, label, None)) => {
            let _ = write_json_error_opt(&mut stream, code, label, is_head);
            return;
        }
    };
    let pending_cancel = limits.snapshot_cancel();
    let (Some(slot), Ok(mut err_stream)) = (acquire_ws_slot(&limits), stream.try_clone()) else {
        let _ = write_json_error(&mut stream, 503, "service_unavailable");
        return;
    };
    drop(limits);
    let ws_req = WsUpstreamRequest {
        socket,
        query: raw_query.map(str::to_owned),
        protocols,
    };
    let accept = compute_ws_accept(key);
    let spawned = thread::Builder::new().name("wings-ws-dial".into()).spawn(move || {
        let fail = |s: &mut TcpStream, c, l| { // wings:loopback-only
            let _ = write_json_error(s, c, l);
        };
        if shutdown.load(Ordering::Acquire) || pending_cancel.is_cancelled() {
            return fail(&mut stream, 503, "service_unavailable");
        }
        let tunnel = match upstream.open_ws(&ws_req) {
            Ok(t) => t,
            Err(err) => {
                let (c, l) = match err {
                    UpstreamError::InvalidRequest(_) => (400, "invalid_request"),
                    UpstreamError::Unauthorized(_) => (401, "unauthorized"),
                    UpstreamError::Forbidden(_) => (403, "forbidden"),
                    UpstreamError::HttpStatus(code) => UpstreamError::http_status_pair(code),
                    UpstreamError::Transport(_) => (502, "bad_gateway"),
                    UpstreamError::Unsupported(_) => (503, "service_unavailable"),
                };
                return fail(&mut stream, c, l);
            }
        };
        if shutdown.load(Ordering::Acquire) || pending_cancel.is_cancelled() {
            return fail(&mut stream, 503, "service_unavailable");
        }
        if tunnel.selected_protocol.as_deref().is_some_and(|p| !is_http_token(p)) {
            return fail(&mut stream, 502, "bad_gateway");
        }
        let (Ok(write_stream), Ok(cancel_stream)) = (stream.try_clone(), stream.try_clone()) else {
            return fail(&mut stream, 503, "service_unavailable");
        };
        let tunnel_shutdown = Arc::new(AtomicBool::new(false));
        let ts = Arc::clone(&tunnel_shutdown);
        let cancel_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            ts.store(true, Ordering::Release);
            let _ = cancel_stream.shutdown(Shutdown::Both);
        });
        let Some(guards) = pending_cancel.register(&cancel_fn) else {
            return fail(&mut stream, 503, "service_unavailable");
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(POLL));
        let _ = write_stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let proto_line = tunnel
            .selected_protocol
            .as_deref()
            .filter(|p| {
                ws_req.protocols.iter().any(|r| r == p)
                    && !p.contains("-ticket.")
                    && !p.starts_with(socket.ticket_protocol_prefix())
            })
            .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
            .unwrap_or_default();
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{proto_line}\r\n"
        );
        if stream.write_all(resp.as_bytes()).is_ok() && stream.flush().is_ok() {
            spawn_relay(
                stream,
                write_stream,
                initial_body,
                tunnel,
                (shutdown, tunnel_shutdown, guards),
                slot,
            );
        }
    });
    if spawned.is_err() {
        let _ = write_json_error(&mut err_stream, 503, "service_unavailable");
    }
}

#[path = "ws_proxy_display.rs"]
mod display;
pub(super) use display::is_display_upgrade_alias;

type UpgradeErr = (u16, &'static str, Option<&'static str>);

fn validate_upgrade<'a>(
    req: &'a ParsedRequest,
    raw_path: &str,
    raw_query: Option<&str>,
    expected_origin: &str,
) -> Result<(WsSocketKind, &'a str, Vec<String>), UpgradeErr> {
    if single_header(&req.headers, "origin") != Some(expected_origin) {
        return Err((403, "forbidden", None));
    }
    if req.method != "GET" {
        return Err((405, "Method Not Allowed", Some("Allow: GET")));
    }
    let socket = display::resolve_socket(raw_path).ok_or((404, "not_found", None))?;
    if raw_query.is_some_and(|q| {
        q.bytes()
            .any(|b| matches!(b, 0 | b'\r' | b'\n' | b'\\' | b'#'))
    }) {
        return Err((400, "invalid_query", None));
    }
    if !display::has_valid_query(socket, raw_query, validate_plugin_ws_query) {
        return Err((400, "invalid_query", None));
    }
    if !has_upgrade_connection(&req.headers)
        || single_header(&req.headers, "upgrade")
            .is_none_or(|v| !v.eq_ignore_ascii_case("websocket"))
    {
        return Err((400, "bad_upgrade", None));
    }
    match single_header(&req.headers, "sec-websocket-version") {
        Some("13") => {}
        Some(_) => {
            return Err((426, "Upgrade Required", Some("Sec-WebSocket-Version: 13")));
        }
        None => return Err((400, "missing_version", None)),
    }
    let key = single_header(&req.headers, "sec-websocket-key")
        .filter(|k| is_valid_ws_key(k))
        .ok_or((400, "invalid_key", None))?;
    let protocols = parse_protocols(&req.headers).map_err(|_| (400, "invalid_protocol", None))?;
    if socket == WsSocketKind::Display {
        return display::finish_upgrade(key, protocols);
    }
    let prefix = socket.ticket_protocol_prefix();
    let other_prefix = if prefix == GATEWAY_TICKET_PROTOCOL_PREFIX {
        PLUGIN_TICKET_PROTOCOL_PREFIX
    } else {
        GATEWAY_TICKET_PROTOCOL_PREFIX
    };
    let mut tickets = protocols.iter().filter_map(|p| p.strip_prefix(prefix));
    if !tickets.next().is_some_and(|t| !t.is_empty())
        || tickets.next().is_some()
        || protocols.iter().any(|p| p.starts_with(other_prefix))
        || super::tickets::has_device_worker_protocol(&protocols)
    {
        return Err((403, "forbidden", None));
    }
    Ok((socket, key, protocols))
}

fn spawn_relay(
    read_stream: TcpStream,  // wings:loopback-only
    write_stream: TcpStream, // wings:loopback-only
    initial_body: Vec<u8>,
    tunnel: WsTunnelHandle,
    cancel: (Arc<AtomicBool>, Arc<AtomicBool>, Vec<WsTunnelGuard>),
    slot: Arc<ActiveWsGuard>,
) {
    let (shutdown, tunnel_shutdown, _cancel_guards) = cancel;
    let ctl = Arc::new(SharedWriter {
        stream: Mutex::new((write_stream, false)),
        closed: AtomicBool::new(false),
        out_disconnected: AtomicBool::new(false),
        shutdown,
        tunnel_shutdown,
        _cancel_guards,
    });
    let r_ctl = Arc::clone(&ctl);
    let r_slot = Arc::clone(&slot);
    let outbound = tunnel.outbound;
    if thread::Builder::new()
        .name("wings-ws-read".to_owned())
        .spawn(move || {
            let _guard = r_slot;
            let mut reader = PrefixedReader {
                prefix: initial_body,
                pos: 0,
                stream: read_stream,
            };
            let drain_inbound = read_loop(&mut reader, &r_ctl, &outbound);
            drop(outbound);
            if drain_inbound {
                r_ctl.out_disconnected.store(true, Ordering::Release);
            } else {
                r_ctl.closed.store(true, Ordering::Release);
            }
        })
        .is_err()
    {
        ctl.close_code(1011);
        return;
    }
    let w_ctl = Arc::clone(&ctl);
    if thread::Builder::new()
        .name("wings-ws-write".to_owned())
        .spawn(move || {
            let _guard = slot;
            write_loop(&w_ctl, &tunnel.inbound);
            w_ctl.closed.store(true, Ordering::Release);
        })
        .is_err()
    {
        ctl.close_code(1011);
    }
}

enum OutboundSend {
    Sent,
    Closed,
    Disconnected,
    TimedOut,
}

fn read_loop(
    reader: &mut PrefixedReader,
    ctl: &SharedWriter,
    outbound: &mpsc::SyncSender<WsFrame>,
) -> bool {
    let mut frag: Option<(u8, Vec<u8>)> = None;
    loop {
        let (fin, opcode, payload) = match read_client_frame(reader, ctl) {
            Ok(f) => f,
            Err(Some(code)) => {
                ctl.close_code(code);
                return false;
            }
            Err(None) => return false,
        };
        let frame = match opcode {
            0x8 => match parse_close_payload(&payload) {
                Ok(info) => {
                    let _ = send_outbound_within(
                        outbound,
                        WsFrame::Close(info.clone()),
                        ctl,
                        CLOSE_TIMEOUT,
                    );
                    ctl.send_close(info);
                    return false;
                }
                Err(code) => {
                    ctl.close_code(code);
                    return false;
                }
            },
            0x9 => WsFrame::Ping(payload),
            0xA => WsFrame::Pong(payload),
            0x1 | 0x2 if frag.is_none() => {
                if !fin {
                    frag = Some((opcode, payload));
                    continue;
                }
                match to_data_frame(opcode, payload) {
                    Ok(f) => f,
                    Err(code) => {
                        ctl.close_code(code);
                        return false;
                    }
                }
            }
            0x0 => {
                let Some((op, mut buf)) = frag.take() else {
                    ctl.close_code(1002);
                    return false;
                };
                if buf.len().saturating_add(payload.len()) > MAX_PAYLOAD {
                    ctl.close_code(1009);
                    return false;
                }
                buf.extend_from_slice(&payload);
                if !fin {
                    frag = Some((op, buf));
                    continue;
                }
                match to_data_frame(op, buf) {
                    Ok(f) => f,
                    Err(code) => {
                        ctl.close_code(code);
                        return false;
                    }
                }
            }
            _ => {
                ctl.close_code(1002);
                return false;
            }
        };
        match send_outbound_within(outbound, frame, ctl, WRITE_TIMEOUT) {
            OutboundSend::Sent => {}
            OutboundSend::Disconnected => return true,
            OutboundSend::Closed => {
                if ctl.shutdown.load(Ordering::Acquire) {
                    ctl.close_code(1001);
                }
                return false;
            }
            OutboundSend::TimedOut => {
                ctl.close_code(1001);
                return false;
            }
        }
    }
}

fn send_outbound_within(
    outbound: &mpsc::SyncSender<WsFrame>,
    mut frame: WsFrame,
    ctl: &SharedWriter,
    budget: Duration,
) -> OutboundSend {
    let deadline = Instant::now() + budget;
    loop {
        if ctl.is_closed() {
            return OutboundSend::Closed;
        }
        match outbound.try_send(frame) {
            Ok(()) => return OutboundSend::Sent,
            Err(mpsc::TrySendError::Disconnected(_)) => return OutboundSend::Disconnected,
            Err(mpsc::TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    return OutboundSend::TimedOut;
                }
                frame = returned;
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn to_data_frame(opcode: u8, payload: Vec<u8>) -> Result<WsFrame, u16> {
    if opcode == 0x1 {
        String::from_utf8(payload)
            .map(WsFrame::Text)
            .map_err(|_| 1007)
    } else {
        Ok(WsFrame::Binary(payload))
    }
}

fn write_loop(ctl: &SharedWriter, inbound: &mpsc::Receiver<Result<WsFrame, UpstreamError>>) {
    let mut drain_deadline: Option<Instant> = None;
    loop {
        if ctl.shutdown.load(Ordering::Acquire) {
            return ctl.close_code(1001);
        }
        if ctl.closed.load(Ordering::Acquire) || ctl.tunnel_shutdown.load(Ordering::Acquire) {
            return;
        }
        if drain_deadline.is_none() && ctl.out_disconnected.load(Ordering::Acquire) {
            drain_deadline = Some(Instant::now() + CLOSE_TIMEOUT);
        }
        let wait = drain_deadline.map_or(POLL, |d| {
            d.saturating_duration_since(Instant::now()).min(POLL)
        });
        match inbound.recv_timeout(wait) {
            Ok(Ok(WsFrame::Close(info))) => return ctl.send_close(info),
            Ok(Ok(frame)) => {
                let (op, bytes): (u8, &[u8]) = match &frame {
                    WsFrame::Text(s) => (0x1, s.as_bytes()),
                    WsFrame::Binary(b) => (0x2, b),
                    WsFrame::Ping(b) => (0x9, &b[..b.len().min(125)]),
                    WsFrame::Pong(b) => (0xA, &b[..b.len().min(125)]),
                    WsFrame::Close(_) => unreachable!(),
                };
                if matches!(op, 0x1 | 0x2) && bytes.len() > MAX_PAYLOAD {
                    return ctl.close_code(1009);
                }
                if ctl.write_frame(op, bytes).is_err() {
                    return;
                }
            }
            Ok(Err(_)) => return ctl.close_code(1011),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if drain_deadline.is_some_and(|d| Instant::now() >= d) {
                    return ctl.close_code(1001);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return ctl.close_code(1001),
        }
    }
}

fn read_client_frame(
    reader: &mut PrefixedReader,
    ctl: &SharedWriter,
) -> Result<(bool, u8, Vec<u8>), Option<u16>> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head, ctl).map_err(|_| None)?;
    let (fin, opcode) = ((head[0] & 0x80) != 0, head[0] & 0x0f);
    if (head[0] & 0x70) != 0
        || (head[1] & 0x80) == 0
        || !matches!(opcode, 0x0 | 0x1 | 0x2 | 0x8 | 0x9 | 0xA)
    {
        return Err(Some(1002));
    }
    let len: u64 = match head[1] & 0x7f {
        n @ 0..=125 => u64::from(n),
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext, ctl).map_err(|_| None)?;
            let v = u16::from_be_bytes(ext);
            if v < 126 {
                return Err(Some(1002));
            }
            u64::from(v)
        }
        _ => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext, ctl).map_err(|_| None)?;
            let v = u64::from_be_bytes(ext);
            if (v >> 63) != 0 || v < 65_536 {
                return Err(Some(1002));
            }
            v
        }
    };
    if opcode >= 0x8 && (!fin || len > 125) {
        return Err(Some(1002));
    }
    if len > MAX_PAYLOAD as u64 {
        return Err(Some(1009));
    }
    let mut mask = [0u8; 4];
    reader.read_exact(&mut mask, ctl).map_err(|_| None)?;
    let total = len as usize;
    let mut payload = Vec::with_capacity(total.min(FRAME_READ_CHUNK));
    while payload.len() < total {
        let start = payload.len();
        let next = (start + FRAME_READ_CHUNK).min(total);
        payload.resize(next, 0);
        reader
            .read_exact(&mut payload[start..next], ctl)
            .map_err(|_| None)?;
        for (i, b) in payload[start..next].iter_mut().enumerate() {
            *b ^= mask[(start + i) & 3];
        }
    }
    Ok((fin, opcode, payload))
}

fn is_valid_close_code(code: u16) -> bool {
    (1000..5000).contains(&code) && !matches!(code, 1004..=1006 | 1015..=2999)
}

fn parse_close_payload(payload: &[u8]) -> Result<Option<(u16, String)>, u16> {
    if payload.is_empty() {
        return Ok(None);
    }
    if payload.len() == 1 {
        return Err(1002);
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    if !is_valid_close_code(code) {
        return Err(1002);
    }
    let reason = std::str::from_utf8(&payload[2..]).map_err(|_| 1007u16)?;
    Ok(Some((code, reason.to_owned())))
}

pub(super) fn single_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut iter = headers
        .iter()
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v.as_str());
    let first = iter.next()?;
    iter.next().is_none().then_some(first)
}

fn decode_query_part(raw: &str) -> Option<String> {
    let spaced = raw.replace('+', " ");
    percent_encoding::percent_decode_str(&spaced)
        .decode_utf8()
        .ok()
        .map(std::borrow::Cow::into_owned)
}

fn validate_plugin_ws_query(socket: WsSocketKind, query: &str) -> bool {
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
        let Some(key) = decode_query_part(raw_key) else {
            return false;
        };
        if key.eq_ignore_ascii_case("token")
            || key.eq_ignore_ascii_case("ticket")
            || key.eq_ignore_ascii_case("relay_ticket")
        {
            return false;
        }
        if key.eq_ignore_ascii_case("path") {
            let Some(val) = decode_query_part(raw_val) else {
                return false;
            };
            let ok_prefix = match socket {
                WsSocketKind::Plugin => val.starts_with("/api/plugins/"),
                WsSocketKind::Relay => {
                    val.starts_with("/api/plugins/") || val.starts_with("/api/relay/")
                }
                _ => false,
            };
            if !ok_prefix
                || val.contains("..")
                || val.contains(['\\', '\0'])
                || super::http::has_ctl(&val)
                || val.split('/').any(|seg| seg == ".")
            {
                return false;
            }
        }
    }
    true
}

fn has_upgrade_connection(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .filter(|(k, _)| k == "connection")
        .flat_map(|(_, v)| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
}
fn is_valid_ws_key(key: &str) -> bool {
    let b = key.as_bytes();
    b.len() == 24
        && b[22..24] == *b"=="
        && b[..22]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/'))
}
fn is_http_token(s: &str) -> bool {
    s.len() <= MAX_PROTOCOL_LEN && super::http::is_http_token(s)
}
fn parse_protocols(headers: &[(String, String)]) -> Result<Vec<String>, ()> {
    let mut out = Vec::new();
    for tok in headers
        .iter()
        .filter(|(k, _)| k == "sec-websocket-protocol")
        .flat_map(|(_, v)| v.split(','))
    {
        let tok = tok.trim();
        if !is_http_token(tok) || out.len() >= MAX_PROTOCOLS {
            return Err(());
        }
        out.push(tok.to_owned());
    }
    Ok(out)
}
fn compute_ws_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    encode_base64_std(&sha1(&input))
}
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = [
        0x67452301u32,
        0xEFCDAB89,
        0x98BADCFE,
        0x10325476,
        0xC3D2E1F0,
    ];
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_be_bytes());
    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, slot) in w[..16].iter_mut().enumerate() {
            *slot = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e);
            (a, b, c, d, e) = (
                t.wrapping_add(k).wrapping_add(wi),
                a,
                b.rotate_left(30),
                c,
                d,
            );
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handshake_helpers_and_close_code_validation() {
        assert_eq!(
            compute_ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert!(is_valid_ws_key("dGhlIHNhbXBsZSBub25jZQ=="));
        assert!(!is_valid_ws_key("short==") && !is_http_token("a\r\nb"));
        for ok in [1000, 1001, 1008, 1011, 1012, 1013, 3000, 4401, 4403, 4999] {
            assert!(is_valid_close_code(ok), "code={ok}");
        }
        for bad in [0, 999, 1004, 1005, 1006, 1015, 1016, 2000, 2999, 5000] {
            assert!(!is_valid_close_code(bad), "code={bad}");
            assert_eq!(parse_close_payload(&bad.to_be_bytes()), Err(1002));
        }
        assert_eq!(parse_close_payload(&[]), Ok(None));
        assert_eq!(parse_close_payload(&[0x03]), Err(1002));
        assert_eq!(parse_close_payload(&[0x03, 0xe8, 0xff]), Err(1007));
    }
}
