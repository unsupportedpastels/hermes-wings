//! Display WebSocket (`/api/display/ws`) path and query validation helpers.
//!
//! Upstream `display.py` authenticates solely via a single-use `?display_ticket=`
//! query parameter and calls bare `ws.accept()` with no `Sec-WebSocket-Protocol`.
//! These helpers catch encoded or non-canonical path aliases before `?`/`#` so
//! callers cannot bypass ticket-only enforcement on `/api/display/ws`.

use crate::api::Connection;
use crate::http_proxy::ProxyError;

use super::{UpstreamWsStream, WsAuthMode};

const CANONICAL_DISPLAY_WS_PATH: &str = "/api/display/ws";
const MAX_DISPLAY_TICKET_LEN: usize = 256;
const MAX_DECODE_ROUNDS: usize = 8;

/// Synchronously opens an upstream `/api/display/ws` tunnel authenticated
/// solely by a validated `?display_ticket=` query parameter, omitting all
/// authorization headers and `Sec-WebSocket-Protocol`.
pub fn open_upstream_ws_with_display_ticket(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
) -> Result<UpstreamWsStream, ProxyError> {
    super::open_upstream_ws_sync_inner(conn, path, query, &[], WsAuthMode::DisplayQueryTicket)
}

/// Asynchronously opens an upstream `/api/display/ws` tunnel authenticated
/// solely by a validated `?display_ticket=` query parameter, omitting all
/// authorization headers and `Sec-WebSocket-Protocol`.
pub async fn open_upstream_ws_async_with_display_ticket(
    conn: &Connection,
    path: &str,
    query: Option<&str>,
) -> Result<UpstreamWsStream, ProxyError> {
    super::open_upstream_ws_inner(conn, path, query, &[], WsAuthMode::DisplayQueryTicket).await
}

/// Enforces the bidirectional binding between `/api/display/ws` and
/// [`WsAuthMode::DisplayQueryTicket`] and rejects any offered subprotocols.
pub(super) fn check_auth_mode(
    is_display: bool,
    mode: WsAuthMode,
    protocols: &[String],
) -> Result<(), ProxyError> {
    if is_display && mode != WsAuthMode::DisplayQueryTicket {
        return Err(ProxyError::InvalidRequest(
            "display websocket requires display query ticket authentication",
        ));
    }
    if !is_display && mode == WsAuthMode::DisplayQueryTicket {
        return Err(ProxyError::InvalidRequest(
            "display query ticket authentication is only valid for /api/display/ws",
        ));
    }
    if mode == WsAuthMode::DisplayQueryTicket && !protocols.is_empty() {
        return Err(ProxyError::InvalidRequest(
            "display websocket forbids subprotocols",
        ));
    }
    Ok(())
}

/// Returns `true` when `path` (before `?`/`#`) resolves to `/api/display/ws`
/// after ASCII case folding, iterative percent-decoding (including `%2f`,
/// `%5c`, `%2e`, `%3f`, `%23`, `%00`, and `%25`), backslash-to-slash folding,
/// NUL checks, and `.`/`..`/`//` normalization.
pub(super) fn is_display_ws_path(path: &str) -> bool {
    let raw = path.trim().split(['?', '#']).next().unwrap_or("");
    let (decoded, exhausted) = decode_repeated(raw.as_bytes(), MAX_DECODE_ROUNDS);
    let before_sep = decoded
        .split(|&b| matches!(b, 0 | b'?' | b'#'))
        .next()
        .unwrap_or(&[]);
    if is_display_segments(before_sep) {
        return true;
    }
    if decoded.contains(&0) {
        let stripped: Vec<u8> = decoded
            .iter()
            .copied()
            .filter(|&b| b != 0)
            .take_while(|&b| !matches!(b, b'?' | b'#'))
            .collect();
        if is_display_segments(&stripped) {
            return true;
        }
    }
    exhausted
}

/// Rejects any non-canonical `/api/display/ws` alias (`.`, `..`, `//`, trailing
/// slash, wrong case, whitespace, or percent-encoding).
pub(super) fn require_canonical_display_path(path: &str) -> Result<(), ProxyError> {
    if path != CANONICAL_DISPLAY_WS_PATH {
        return Err(ProxyError::InvalidPath(
            "non-canonical display websocket path",
        ));
    }
    Ok(())
}

/// Returns `true` when `query` is strictly `display_ticket=[A-Za-z0-9_-]{1,256}`.
pub(super) fn is_valid_display_query(query: &str) -> bool {
    query.strip_prefix("display_ticket=").is_some_and(|v| {
        !v.is_empty()
            && v.len() <= MAX_DISPLAY_TICKET_LEN
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

pub(super) fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_display_segments(bytes: &[u8]) -> bool {
    let mut segs: Vec<&[u8]> = Vec::new();
    for seg in bytes.split(|&b| b == b'/' || b == b'\\') {
        if seg.is_empty() || seg == b"." {
            continue;
        }
        if seg == b".." {
            segs.pop();
        } else {
            segs.push(seg);
        }
    }
    segs.len() == 3
        && segs[0].eq_ignore_ascii_case(b"api")
        && segs[1].eq_ignore_ascii_case(b"display")
        && segs[2].eq_ignore_ascii_case(b"ws")
}

fn decode_once(bytes: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(bytes.len());
    let mut changed = false;
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2]))
        {
            out.push((hi << 4) | lo);
            changed = true;
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    (out, changed)
}

fn decode_repeated(input: &[u8], max_rounds: usize) -> (Vec<u8>, bool) {
    let mut cur = input.to_vec();
    for _ in 0..max_rounds {
        let (next, changed) = decode_once(&cur);
        cur = next;
        if !changed {
            return (cur, false);
        }
    }
    (cur, true)
}
