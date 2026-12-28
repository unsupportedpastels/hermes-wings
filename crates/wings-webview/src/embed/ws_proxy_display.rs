//! Display WebSocket (`/api/display/ws`) upgrade helpers for the loopback WS proxy.
//!
//! Real display clients open `new WebSocket(url)` with no `Sec-WebSocket-Protocol`
//! header and a single-use `?display_ticket=` obtained via `display.observe` RPC.

use super::super::tickets::{WsSocketKind, extract_display_ticket_from_query};
use super::UpgradeErr;

/// Canonical loopback alias path mirroring upstream `/api/display/ws`.
const DISPLAY_WS_ALIAS_PATH: &str = "/api/display/ws";

/// Returns `true` for a `GET /api/display/ws` WebSocket upgrade request so
/// `6ecdb1f5` display clients can dial the canonical loopback alias while
/// plain HTTP `/api/*` requests continue returning `404`.
pub(crate) fn is_display_upgrade_alias(
    method: &str,
    raw_path: &str,
    headers: &[(String, String)],
) -> bool {
    method == "GET"
        && raw_path == DISPLAY_WS_ALIAS_PATH
        && super::single_header(headers, "upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

/// Resolves a loopback WS proxy path to its [`WsSocketKind`].
pub(super) fn resolve_socket(raw_path: &str) -> Option<WsSocketKind> {
    if raw_path == DISPLAY_WS_ALIAS_PATH {
        return Some(WsSocketKind::Display);
    }
    match raw_path.strip_prefix("/__wings_ws/")? {
        "display" => Some(WsSocketKind::Display),
        "gateway" => Some(WsSocketKind::Gateway),
        "host-terminal" => Some(WsSocketKind::HostTerminal),
        "plugin" => Some(WsSocketKind::Plugin),
        "relay" => Some(WsSocketKind::Relay),
        "speak-stream" => Some(WsSocketKind::SpeakStream),
        "transcribe-stream" => Some(WsSocketKind::TranscribeStream),
        _ => None,
    }
}

/// Validates the raw query for `socket`, requiring a strict single-use
/// `display_ticket=[A-Za-z0-9_-]{1,256}` on [`WsSocketKind::Display`].
pub(super) fn has_valid_query(
    socket: WsSocketKind,
    raw_query: Option<&str>,
    validate_plugin: fn(WsSocketKind, &str) -> bool,
) -> bool {
    match socket {
        WsSocketKind::Display => {
            raw_query.is_some_and(|q| extract_display_ticket_from_query(q).is_some())
        }
        WsSocketKind::Plugin | WsSocketKind::Relay => {
            raw_query.is_none_or(|q| validate_plugin(socket, q))
        }
        _ => true,
    }
}

/// Finishes [`WsSocketKind::Display`] upgrade validation, requiring an empty
/// `Sec-WebSocket-Protocol` list so upstream `ws.accept()` never mismatches.
pub(super) fn finish_upgrade(
    key: &str,
    protocols: Vec<String>,
) -> Result<(WsSocketKind, &str, Vec<String>), UpgradeErr> {
    protocols
        .is_empty()
        .then_some((WsSocketKind::Display, key, protocols))
        .ok_or((403, "forbidden", None))
}
