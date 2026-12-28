//! Authenticated upstream WebSocket tunnel helper for relaying embedded Portal
//! `/__wings_ws/*` connections through `tokio-tungstenite` without exposing
//! gateway credentials or sending a browser `Origin` header.
use crate::http_proxy::{
    ProxyError, auth_header, is_reserved_runtime_header, validate_api_path, validate_gateway_base,
};
use crate::{api::Connection, credentials::runtime_headers, net_proxy::DialError};
use futures_util::{SinkExt, StreamExt};
use std::sync::{Mutex, OnceLock, mpsc};
use std::{collections::VecDeque, fmt, time::Duration};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};
use tokio::{net::TcpStream, task::JoinHandle};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{
    HeaderName, HeaderValue, header::SEC_WEBSOCKET_PROTOCOL,
};
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, client_async_tls_with_config};
use url::Url;
/// Maximum message/frame payload accepted on an upstream WebSocket tunnel (16 MiB).
pub const MAX_WS_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const OUTBOUND_POLL: Duration = Duration::from_millis(200);
const WS_PING_INTERVAL: Duration = Duration::from_secs(25);
const WS_PONG_TIMEOUT: Duration = Duration::from_secs(50);
const MAX_CONTROL_PAYLOAD: usize = 125;
const MAX_PROTOCOLS: usize = 16;
const MAX_PROTOCOL_LEN: usize = 512;
const WS_CHANNEL_CAPACITY: usize = 64;
const INBOUND_RETRY_DELAY: Duration = Duration::from_millis(2);
type UpstreamSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;
/// Logical WebSocket frame exchanged with an upstream gateway socket.
#[derive(Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}
impl fmt::Debug for WsMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(s) => f.debug_tuple("Text").field(&s.len()).finish(),
            Self::Binary(b) => f.debug_tuple("Binary").field(&b.len()).finish(),
            Self::Ping(b) => f.debug_tuple("Ping").field(&b.len()).finish(),
            Self::Pong(b) => f.debug_tuple("Pong").field(&b.len()).finish(),
            Self::Close(info) => f
                .debug_tuple("Close")
                .field(&info.as_ref().map(|(c, _)| *c))
                .finish(),
        }
    }
}
/// Active upstream WebSocket tunnel exposed over bounded, thread-safe `mpsc` channels.
pub struct UpstreamWsStream {
    pub selected_protocol: Option<String>,
    pub outbound: mpsc::SyncSender<WsMessage>,
    pub inbound: mpsc::Receiver<Result<WsMessage, ProxyError>>,
}
impl fmt::Debug for UpstreamWsStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamWsStream")
            .field("selected_protocol", &self.selected_protocol)
            .finish()
    }
}
/// Maps a logical `/__wings_ws/<socket>` identifier to its upstream gateway path.
pub fn resolve_socket_path(socket: &str, plugin_path: Option<&str>) -> Result<String, ProxyError> {
    match socket {
        "display" if plugin_path.is_none() => Ok("/api/display/ws".to_owned()),
        "display" => Err(ProxyError::InvalidPath(
            "display socket forbids custom path",
        )),
        "gateway" => Ok("/api/ws".to_owned()),
        "host-terminal" => Ok("/api/host-terminal".to_owned()),
        "speak-stream" => Ok("/api/audio/speak-stream".to_owned()),
        "transcribe-stream" => Ok("/api/audio/transcribe-stream".to_owned()),
        "plugin" => {
            let raw = plugin_path
                .map(str::trim)
                .filter(|p| p.starts_with("/api/plugins/") && p.len() > "/api/plugins/".len())
                .ok_or(ProxyError::InvalidPath(
                    "plugin socket requires a path under /api/plugins/",
                ))?;
            validate_ws_path(raw)?;
            Ok(raw.to_owned())
        }
        "relay" => {
            let raw = plugin_path
                .map(str::trim)
                .filter(|p| is_valid_relay_plugin_path(p))
                .ok_or(ProxyError::InvalidPath(
                    "relay socket requires a path under /api/relay/<connection>/api/plugins/",
                ))?;
            validate_ws_path(raw)?;
            Ok(raw.to_owned())
        }
        _ => Err(ProxyError::InvalidPath("unsupported websocket socket kind")),
    }
}
fn is_valid_relay_plugin_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/relay/") else {
        return false;
    };
    let Some((cid, after_cid)) = rest.split_once('/') else {
        return false;
    };
    let Some(plugin_rest) = after_cid.strip_prefix("api/plugins/") else {
        return false;
    };
    if cid.is_empty()
        || cid.eq_ignore_ascii_case("local")
        || cid.len() > 128
        || plugin_rest.is_empty()
    {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") {
        return false;
    }
    path.split('/')
        .skip(1)
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}
/// Builds a same-origin `ws://` (loopback-only) or `wss://` upstream URL for `path`.
pub fn build_ws_url(conn: &Connection, path: &str, query: Option<&str>) -> Result<Url, ProxyError> {
    let raw_url = conn.url.trim();
    if raw_url.contains('\\') || raw_url.chars().any(char::is_control) {
        return Err(ProxyError::InvalidUrl("invalid gateway URL"));
    }
    validate_ws_path(path)?;
    let is_display = display::is_display_ws_path(path);
    if is_display {
        display::require_canonical_display_path(path)?;
    }
    let query = query.filter(|q| !q.is_empty());
    if let Some(q) = query {
        if q.contains(['#', '\\']) || q.chars().any(char::is_control) {
            return Err(ProxyError::InvalidRequest("query contains forbidden byte"));
        }
        let has_token = q.split('&').any(|pair| {
            let key = pair.split_once('=').map_or(pair, |(k, _)| k);
            decode_query_key_bytes(key).eq_ignore_ascii_case(b"token")
        });
        if has_token {
            return Err(ProxyError::InvalidRequest(
                "query must not supply credentials",
            ));
        }
    }
    if is_display && !query.is_some_and(display::is_valid_display_query) {
        return Err(ProxyError::InvalidRequest(
            "invalid display websocket query",
        ));
    }
    let (mut base, is_http) = validate_gateway_base(conn)?;
    let scheme = if is_http { "ws" } else { "wss" };
    base.set_scheme(scheme)
        .map_err(|_| ProxyError::InvalidUrl("invalid gateway URL scheme"))?;
    let mut target = base.clone();
    let prefix = base.path().trim_end_matches('/');
    target.set_path(&format!("{prefix}{path}"));
    target.set_query(query);
    let same_origin = target.scheme() == base.scheme()
        && target.host() == base.host()
        && target.port_or_known_default() == base.port_or_known_default()
        && target.username().is_empty()
        && target.password().is_none();
    if !same_origin {
        return Err(ProxyError::InvalidPath("target escaped gateway origin"));
    }
    Ok(target)
}
/// Validates and joins `Sec-WebSocket-Protocol` tokens (rejecting CRLF, NUL, and non-tokens).
pub fn format_protocols_header(protocols: &[String]) -> Result<Option<String>, ProxyError> {
    if protocols.is_empty() {
        return Ok(None);
    }
    if protocols.len() > MAX_PROTOCOLS {
        return Err(ProxyError::InvalidRequest("too many websocket protocols"));
    }
    let mut clean = Vec::with_capacity(protocols.len());
    for raw in protocols {
        if !is_http_token(raw) {
            return Err(ProxyError::InvalidRequest("invalid websocket protocol"));
        }
        clean.push(raw.as_str());
    }
    Ok(Some(clean.join(", ")))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum WsAuthMode {
    TicketOrHeader,
    TicketOnly,
    DisplayQueryTicket,
    DirectToken,
}
/// Synchronously opens an authenticated upstream WebSocket tunnel using the
/// shared background Tokio runtime.
pub fn open_upstream_ws(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
) -> Result<UpstreamWsStream, ProxyError> {
    open_upstream_ws_sync_inner(conn, path, query, protocols, WsAuthMode::TicketOrHeader)
}
/// Synchronously opens an upstream WebSocket tunnel using a ticket subprotocol
/// without attaching the long-lived session or bearer authorization header.
pub fn open_upstream_ws_with_ticket_only(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
) -> Result<UpstreamWsStream, ProxyError> {
    open_upstream_ws_sync_inner(conn, path, query, protocols, WsAuthMode::TicketOnly)
}
/// Synchronously opens a non-OAuth upstream WebSocket tunnel authenticated with
/// the connection's session token, stripping loopback-only ticket subprotocols
/// while preserving `Origin`-free, same-origin, and protocol-token validation.
pub fn open_upstream_ws_with_token(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
) -> Result<UpstreamWsStream, ProxyError> {
    open_upstream_ws_sync_inner(conn, path, query, protocols, WsAuthMode::DirectToken)
}
fn open_upstream_ws_sync_inner(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
    mode: WsAuthMode,
) -> Result<UpstreamWsStream, ProxyError> {
    let runtime = shared_runtime()?;
    let conn = conn.clone();
    let path = path.to_owned();
    let query = query.map(str::to_owned);
    let protocols = protocols.to_vec();
    let fut = async move {
        open_upstream_ws_inner(&conn, &path, query.as_deref(), &protocols, mode).await
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        let (tx, rx) = mpsc::sync_channel(1);
        runtime.spawn(async move {
            let _ = tx.send(fut.await);
        });
        rx.recv()
            .map_err(|_| ProxyError::Transport("websocket runtime worker exited"))?
    } else {
        runtime.block_on(fut)
    }
}
/// Asynchronously opens an authenticated upstream WebSocket tunnel on the
/// active Tokio runtime with no `Origin` header and strict TLS/loopback rules.
pub async fn open_upstream_ws_async(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
) -> Result<UpstreamWsStream, ProxyError> {
    open_upstream_ws_inner(conn, path, query, protocols, WsAuthMode::TicketOrHeader).await
}
/// Asynchronously opens an upstream WebSocket tunnel using a ticket subprotocol
/// without attaching `auth_header`.
pub async fn open_upstream_ws_async_with_ticket_only(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
) -> Result<UpstreamWsStream, ProxyError> {
    open_upstream_ws_inner(conn, path, query, protocols, WsAuthMode::TicketOnly).await
}
async fn open_upstream_ws_inner(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
    protocols: &[String],
    mode: WsAuthMode,
) -> Result<UpstreamWsStream, ProxyError> {
    let is_display = display::is_display_ws_path(path);
    display::check_auth_mode(is_display, mode, protocols)?;
    if mode == WsAuthMode::DirectToken && conn.oauth {
        return Err(ProxyError::InvalidRequest(
            "direct token websocket requires non-oauth connection",
        ));
    }
    let mut url = build_ws_url(conn, path, query)?;
    let _ = format_protocols_header(protocols)?;
    let stripped: Vec<String>;
    let keep = |drop: fn(&str) -> bool| -> Vec<String> {
        protocols.iter().filter(|p| !drop(p)).cloned().collect()
    };
    let direct = match mode {
        WsAuthMode::DirectToken => true,
        WsAuthMode::DisplayQueryTicket => false,
        _ => !has_ticket_protocol(protocols),
    };
    let signed = if direct {
        crate::gateway_auth::ws_auth(conn, &url).await
    } else {
        None
    };
    let (effective, attach_auth) = match mode {
        _ if let Some(signed) = signed => {
            stripped = signed.map_err(ProxyError::Transport)?.apply(&mut url);
            (stripped.as_slice(), false)
        }
        WsAuthMode::TicketOrHeader => (protocols, !has_ticket_protocol(protocols)),
        WsAuthMode::DisplayQueryTicket => (&[] as &[String], false),
        WsAuthMode::TicketOnly => {
            if !has_ticket_protocol(protocols) {
                return Err(ProxyError::InvalidRequest(
                    "websocket tunnel requires a ticket subprotocol",
                ));
            }
            stripped = keep(is_device_worker_ticket);
            (stripped.as_slice(), false)
        }
        WsAuthMode::DirectToken => {
            stripped = keep(is_any_ticket_protocol);
            if !conn.token.is_empty() {
                if !is_graphic_token(&conn.token) {
                    return Err(ProxyError::InvalidRequest("invalid authorization token"));
                }
                url.query_pairs_mut().append_pair("token", &conn.token);
            }
            (stripped.as_slice(), true)
        }
    };
    let proto_header = format_protocols_header(effective)?;
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| ProxyError::InvalidUrl("invalid upstream WebSocket URL"))?;
    request.headers_mut().insert(
        reqwest::header::USER_AGENT,
        HeaderValue::from_static(crate::http_proxy::WINGS_USER_AGENT),
    );
    for (k, v) in runtime_headers(&conn.url) {
        if is_reserved_ws_runtime_header(&k) {
            continue;
        }
        if let (Ok(name), Ok(mut val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            val.set_sensitive(true);
            request.headers_mut().insert(name, val);
        }
    }
    if attach_auth && let Some((name, mut req_val)) = auth_header(conn).await? {
        let token_bytes = if name == "authorization" {
            req_val.as_bytes().strip_prefix(b"Bearer ")
        } else {
            Some(req_val.as_bytes())
        };
        if !token_bytes.is_some_and(|t| !t.is_empty() && t.iter().all(u8::is_ascii_graphic)) {
            return Err(ProxyError::InvalidRequest("invalid authorization token"));
        }
        req_val.set_sensitive(true);
        let hdr = HeaderName::from_static(name);
        request.headers_mut().insert(hdr, req_val);
    }
    if let Some(joined) = proto_header {
        let mut val = HeaderValue::from_str(&joined)
            .map_err(|_| ProxyError::InvalidRequest("invalid websocket protocol"))?;
        val.set_sensitive(true);
        request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, val);
    }
    let (socket, response) = provider::dial(&url, request).await?;
    let selected_protocol = response
        .headers()
        .get(SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| {
            is_http_token(v) && !is_any_ticket_protocol(v) && effective.iter().any(|p| p == v)
        })
        .map(str::to_owned);
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    spawn_relay(socket, out_rx, in_tx);
    Ok(UpstreamWsStream {
        selected_protocol,
        outbound: out_tx,
        inbound: in_rx,
    })
}
fn spawn_relay(
    socket: UpstreamSocket,
    out_rx: mpsc::Receiver<WsMessage>,
    in_tx: mpsc::SyncSender<Result<WsMessage, ProxyError>>,
) {
    let _ = spawn_relay_with_timeouts(socket, out_rx, in_tx, WS_PING_INTERVAL, WS_PONG_TIMEOUT);
}
#[cfg(test)]
fn spawn_relay_with_ping(
    socket: UpstreamSocket,
    out_rx: mpsc::Receiver<WsMessage>,
    in_tx: mpsc::SyncSender<Result<WsMessage, ProxyError>>,
    ws_ping_interval: Duration,
) -> [JoinHandle<()>; 2] {
    spawn_relay_with_timeouts(socket, out_rx, in_tx, ws_ping_interval, WS_PONG_TIMEOUT)
}
fn spawn_relay_with_timeouts(
    mut socket: UpstreamSocket,
    out_rx: mpsc::Receiver<WsMessage>,
    in_tx: mpsc::SyncSender<Result<WsMessage, ProxyError>>,
    ws_ping_interval: Duration,
    ws_pong_timeout: Duration,
) -> [JoinHandle<()>; 2] {
    let (async_tx, mut async_rx) = tokio::sync::mpsc::channel::<WsMessage>(WS_CHANNEL_CAPACITY);
    let bridge = tokio::task::spawn_blocking(move || {
        loop {
            if async_tx.is_closed() {
                break;
            }
            match out_rx.recv_timeout(OUTBOUND_POLL) {
                Ok(msg) => {
                    let is_close = matches!(msg, WsMessage::Close(_));
                    if async_tx.blocking_send(msg).is_err() || is_close {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    let relay = tokio::spawn(async move {
        let mut ws_ping = interval_at(Instant::now() + ws_ping_interval, ws_ping_interval);
        ws_ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut pong_deadline: Option<Instant> = None;
        let mut pending_client_pings: VecDeque<Vec<u8>> = VecDeque::new();
        loop {
            let now = Instant::now();
            if pong_deadline.is_some_and(|d| now >= d) {
                async_rx.close();
                let err = ProxyError::Transport("upstream WebSocket pong timed out");
                let _ = forward_inbound_within(&in_tx, Err(err), CLOSE_TIMEOUT).await;
                let _ = timeout(CLOSE_TIMEOUT, socket.close(None)).await;
                break;
            }
            tokio::select! {
                _ = sleep_until(pong_deadline.unwrap_or(now)), if pong_deadline.is_some() => (),
                _ = ws_ping.tick() => {
                    if pong_deadline.is_some_and(|d| Instant::now() >= d) {
                        continue;
                    }
                    if let Err(err) = send_wire(&mut socket, Message::Ping(Default::default())).await {
                        async_rx.close();
                        let _ = forward_inbound_within(&in_tx, Err(err), CLOSE_TIMEOUT).await;
                        break;
                    }
                    pong_deadline.get_or_insert(Instant::now() + ws_pong_timeout);
                }
                outbound = async_rx.recv() => match outbound {
                    Some(WsMessage::Close(info)) => {
                        let frame = sanitize_close_frame(info);
                        let _ = timeout(CLOSE_TIMEOUT, socket.close(frame)).await;
                        break;
                    }
                    Some(msg) => {
                        if outbound_too_large(&msg) {
                            async_rx.close();
                            let err =
                                ProxyError::InvalidRequest("outbound WebSocket message too large");
                            let _ = forward_inbound_within(&in_tx, Err(err), CLOSE_TIMEOUT).await;
                            let _ = timeout(CLOSE_TIMEOUT, socket.close(None)).await;
                            break;
                        }
                        let client_ping = match &msg {
                            WsMessage::Ping(payload) => Some(payload.clone()),
                            _ => None,
                        };
                        if let Err(err) = send_wire(&mut socket, to_wire(msg)).await {
                            async_rx.close();
                            let _ = forward_inbound_within(&in_tx, Err(err), CLOSE_TIMEOUT).await;
                            break;
                        }
                        if let Some(payload) = client_ping {
                            if pending_client_pings.len() >= WS_CHANNEL_CAPACITY {
                                pending_client_pings.pop_front();
                            }
                            pending_client_pings.push_back(payload);
                        }
                    }
                    None => {
                        let _ = timeout(CLOSE_TIMEOUT, socket.close(None)).await;
                        break;
                    }
                },
                inbound = socket.next() => {
                    if matches!(inbound, Some(Ok(_))) {
                        pong_deadline = None;
                    }
                    match inbound {
                    Some(Ok(Message::Close(frame))) => {
                        let info = frame.map(|f| (u16::from(f.code), f.reason.to_string()));
                        async_rx.close();
                        let _ = forward_inbound_within(&in_tx, Ok(WsMessage::Close(info)), CLOSE_TIMEOUT).await;
                        // Flush tungstenite's auto-queued Close reply (`close(None)` fails with AlreadyClosed).
                        let _ = timeout(CLOSE_TIMEOUT, socket.flush()).await;
                        break;
                    }
                    Some(Ok(Message::Pong(payload))) => {
                        // Ignore replies to synthetic keepalive pings and unsolicited pongs;
                        // only forward pongs matching a caller-sent `WsMessage::Ping`.
                        if let Some(pos) = pending_client_pings
                            .iter()
                            .position(|expected| expected.as_slice() == payload.as_ref())
                        {
                            pending_client_pings.drain(..=pos);
                            if !forward_inbound(&in_tx, Ok(WsMessage::Pong(payload.to_vec()))).await {
                                async_rx.close();
                                let _ = timeout(CLOSE_TIMEOUT, socket.close(None)).await;
                                break;
                            }
                        }
                    }
                    Some(Ok(msg)) => {
                        if let Some(conv) = from_wire(msg) && !forward_inbound(&in_tx, Ok(conv)).await {
                            async_rx.close();
                            let _ = timeout(CLOSE_TIMEOUT, socket.close(None)).await;
                            break;
                        }
                    }
                    Some(Err(err)) => {
                        async_rx.close();
                        let _ = forward_inbound_within(&in_tx, Err(map_stream_error(err)), CLOSE_TIMEOUT).await;
                        break;
                    }
                    None => break,
                    }
                },
            }
        }
    });
    [bridge, relay]
}
async fn send_wire(socket: &mut UpstreamSocket, msg: Message) -> Result<(), ProxyError> {
    match timeout(SEND_TIMEOUT, socket.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(ProxyError::Transport("upstream WebSocket send failed")),
        Err(_) => Err(ProxyError::Transport("upstream WebSocket send timed out")),
    }
}
async fn forward_inbound(
    in_tx: &mpsc::SyncSender<Result<WsMessage, ProxyError>>,
    item: Result<WsMessage, ProxyError>,
) -> bool {
    forward_inbound_within(in_tx, item, SEND_TIMEOUT).await
}
async fn forward_inbound_within(
    in_tx: &mpsc::SyncSender<Result<WsMessage, ProxyError>>,
    mut item: Result<WsMessage, ProxyError>,
    budget: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        match in_tx.try_send(item) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(returned)) => {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                item = returned;
                tokio::time::sleep(INBOUND_RETRY_DELAY).await;
            }
        }
    }
}
fn sanitize_close_frame(info: Option<(u16, String)>) -> Option<CloseFrame> {
    let (code, reason) = info?;
    if !(1000..5000).contains(&code) || matches!(code, 1004..=1006 | 1015..=2999) {
        return None;
    }
    let mut end = reason.len().min(MAX_CONTROL_PAYLOAD - 2);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    Some(CloseFrame {
        code: code.into(),
        reason: reason[..end].to_owned().into(),
    })
}
fn is_device_worker_ticket(protocol: &str) -> bool {
    protocol.starts_with("hermes-device-worker-ticket.")
}
fn is_any_ticket_protocol(protocol: &str) -> bool {
    protocol.starts_with("hermes-gateway-ticket.")
        || protocol.starts_with("hermes-plugin-ticket.")
        || is_device_worker_ticket(protocol)
}
fn is_ticket_protocol(protocol: &str) -> bool {
    protocol
        .strip_prefix("hermes-gateway-ticket.")
        .or_else(|| protocol.strip_prefix("hermes-plugin-ticket."))
        .is_some_and(|tok| !tok.is_empty())
}
fn has_ticket_protocol(protocols: &[String]) -> bool {
    protocols.iter().any(|p| is_ticket_protocol(p))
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
                if let (Some(hi), Some(lo)) = (
                    display::hex_nibble(bytes[idx + 1]),
                    display::hex_nibble(bytes[idx + 2]),
                ) {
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
fn to_wire(msg: WsMessage) -> Message {
    match msg {
        WsMessage::Text(s) => Message::text(s),
        WsMessage::Binary(b) => Message::binary(b),
        WsMessage::Ping(b) => Message::Ping(b.into()),
        WsMessage::Pong(b) => Message::Pong(b.into()),
        WsMessage::Close(info) => Message::Close(sanitize_close_frame(info)),
    }
}
fn from_wire(msg: Message) -> Option<WsMessage> {
    match msg {
        Message::Text(s) => Some(WsMessage::Text(s.to_string())),
        Message::Binary(b) => Some(WsMessage::Binary(b.to_vec())),
        Message::Ping(b) => Some(WsMessage::Ping(b.to_vec())),
        // `Message::Pong` is filtered directly inside `spawn_relay_with_ping`.
        Message::Pong(_) | Message::Frame(_) => None,
        Message::Close(f) => Some(WsMessage::Close(
            f.map(|cf| (u16::from(cf.code), cf.reason.to_string())),
        )),
    }
}
fn map_ws_error(err: WsError) -> ProxyError {
    match err {
        WsError::Http(resp) if resp.status().is_redirection() && resp.status().as_u16() != 304 => {
            ProxyError::RedirectBlocked(resp.status().as_u16())
        }
        WsError::Http(resp) => ProxyError::HttpStatus(resp.status().as_u16()),
        WsError::Tls(_) => ProxyError::Transport("upstream TLS handshake failed"),
        WsError::Url(_) => ProxyError::InvalidUrl("invalid upstream WebSocket URL"),
        WsError::Io(_) => ProxyError::Transport("upstream WebSocket I/O failed"),
        _ => ProxyError::Transport("upstream WebSocket handshake failed"),
    }
}
fn map_stream_error(err: WsError) -> ProxyError {
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    match err {
        WsError::Capacity(_) => ProxyError::InvalidResponse("upstream WebSocket message too large"),
        WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => {
            ProxyError::Transport("upstream WebSocket closed without close frame")
        }
        _ => ProxyError::Transport("upstream WebSocket stream error"),
    }
}
fn is_graphic_token(v: &str) -> bool {
    !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic())
}
fn validate_ws_path(path: &str) -> Result<(), ProxyError> {
    if path.contains('\\') || path.chars().any(char::is_control) {
        return Err(ProxyError::InvalidPath("API path contains forbidden text"));
    }
    validate_api_path(path)
}
fn is_reserved_ws_runtime_header(name: &str) -> bool {
    is_reserved_runtime_header(name) || name.to_ascii_lowercase().starts_with("sec-websocket-")
}
fn outbound_too_large(msg: &WsMessage) -> bool {
    match msg {
        WsMessage::Text(s) => s.len() > MAX_WS_MESSAGE_BYTES,
        WsMessage::Binary(b) => b.len() > MAX_WS_MESSAGE_BYTES,
        WsMessage::Ping(b) | WsMessage::Pong(b) => b.len() > MAX_CONTROL_PAYLOAD,
        WsMessage::Close(_) => false,
    }
}
fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_PROTOCOL_LEN
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b))
}
fn shared_runtime() -> Result<&'static tokio::runtime::Runtime, ProxyError> {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    if let Some(rt) = RUNTIME.get() {
        return Ok(rt);
    }
    let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rt) = RUNTIME.get() {
        return Ok(rt);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("wings-ws-tunnel")
        .enable_all()
        .build()
        .map_err(|_| ProxyError::Transport("failed to start websocket runtime"))?;
    let _ = RUNTIME.set(rt);
    Ok(RUNTIME.get().expect("initialized above"))
}
#[path = "ws_tunnel_display.rs"]
mod display;
#[path = "ws_tunnel_provider.rs"]
mod provider;
pub use display::{
    open_upstream_ws_async_with_display_ticket, open_upstream_ws_with_display_ticket,
};
pub(crate) use provider::open_provider_ws;
#[cfg(test)]
#[path = "ws_tunnel_device_worker_tests.rs"]
mod device_worker_tests;
#[cfg(test)]
#[path = "ws_tunnel_keepalive_tests.rs"]
mod keepalive_tests;
#[cfg(test)]
#[path = "ws_tunnel_status_tests.rs"]
mod status_tests;
#[cfg(test)]
#[path = "ws_tunnel_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "ws_tunnel_ticket_tests.rs"]
mod ticket_tests;
