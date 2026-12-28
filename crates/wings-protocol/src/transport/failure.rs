//! Classification and plain-English user copy for gateway transport failures.
//!
//! Mirrors Hermes Desktop `28e866ada7` (`apps/shared/src/gateway-failure.ts`,
//! `apps/desktop/src/store/notifications.ts`, and
//! `apps/desktop/src/i18n/en.ts:465-470`). Wire and disconnect strings stay
//! unchanged for logs, `retryable_disconnect`, and existing callers; UI
//! surfaces translate recognized failures via [`gateway_failure_kind`].

use super::{
    ABRUPT, DIAL_TIMEOUT, Error, HEARTBEAT_TIMEOUT, INIT_TIMEOUT, INTERRUPTED, INVALID_UTF8, RESET,
    RUNTIME_DRAINING, UNAVAILABLE, UNREACHABLE, WRITE_TIMEOUT,
};

pub(super) fn transient_io(kind: std::io::ErrorKind) -> Option<&'static str> {
    use std::io::ErrorKind as Io;
    match kind {
        Io::UnexpectedEof => Some(ABRUPT),
        Io::ConnectionReset => Some(RESET),
        Io::ConnectionRefused | Io::NetworkUnreachable | Io::HostUnreachable => Some(UNREACHABLE),
        Io::BrokenPipe
        | Io::NotConnected
        | Io::ConnectionAborted
        | Io::TimedOut
        | Io::NetworkDown => Some(INTERRUPTED),
        _ => None,
    }
}

pub(super) fn socket_error(error: Error) -> &'static str {
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    match error {
        Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => ABRUPT,
        Error::Protocol(_) => "Gateway WebSocket protocol error",
        Error::Io(e) => transient_io(e.kind()).unwrap_or("Gateway socket I/O error"),
        Error::Tls(_) => "Gateway TLS error",
        Error::Utf8(_) => INVALID_UTF8,
        Error::Capacity(_) => "Gateway frame exceeds the size limit",
        Error::ConnectionClosed | Error::AlreadyClosed => "Gateway closed the connection",
        Error::WriteBufferFull(_) => "Gateway write buffer full",
        _ => "Gateway WebSocket error",
    }
}

/// Suffix appended to an RPC error string when `error.data.reason == "runtime_draining"`
/// (e.g. `code: 4009`, matching `6ecdb1f` `pending-stops.ts:42-50`). Placed before
/// [`crate::api::ADMITTED_NOTHING`] when both appear so existing `ends_with` checks hold.
pub const REASON_RUNTIME_DRAINING: &str = "\u{1}reason:runtime_draining";

/// Strips trailing transport-appended [`REASON_RUNTIME_DRAINING`] markers and reports
/// whether at least one was present.
pub fn strip_runtime_draining(message: &str) -> (&str, bool) {
    let mut text = message;
    let mut draining = false;
    while let Some(rest) = text.strip_suffix(REASON_RUNTIME_DRAINING) {
        text = rest;
        draining = true;
    }
    (text, draining)
}

/// Returns `true` when an RPC error carries the structured `runtime_draining` marker
/// (with or without a trailing [`crate::api::ADMITTED_NOTHING`] suffix).
pub fn is_runtime_draining_error(message: &str) -> bool {
    let mut text = message;
    while let Some(rest) = text.strip_suffix(crate::api::ADMITTED_NOTHING) {
        text = rest;
    }
    strip_runtime_draining(text).1
}

/// Refusals of `prompt.submit` that the error card explains in its own words.
const SUBMIT_REFUSALS: &[(&str, &str)] = &[
    (
        "SESSION_OWNER_UNCONFIRMED",
        "\u{1}reason:SESSION_OWNER_UNCONFIRMED",
    ),
    ("SESSION_NOT_OWNED", "\u{1}reason:SESSION_NOT_OWNED"),
    ("SESSION_OWNER_BUSY", "\u{1}reason:SESSION_OWNER_BUSY"),
    ("session_read_only", "\u{1}reason:session_read_only"),
];

pub(crate) fn push_submit_refusal(text: &mut String, reason: &serde_json::Value) {
    if let Some((_, marker)) = SUBMIT_REFUSALS.iter().find(|(code, _)| reason == code) {
        text.push_str(marker);
    }
}

/// Splits the refusal code [`push_submit_refusal`] appended off `message`.
pub fn strip_submit_refusal(message: &str) -> (&str, Option<&'static str>) {
    SUBMIT_REFUSALS
        .iter()
        .find_map(|(code, marker)| Some((message.strip_suffix(marker)?, Some(*code))))
        .unwrap_or((message, None))
}

/// Group chat requests whose refusal the group explains in its own words.
pub(crate) fn says_group_refusal(method: &str) -> bool {
    matches!(method, "groups.discard" | "groups.retry") || method.starts_with("groups.peer.")
}

const GROUP_REFUSAL: &str = "\u{1}group:";
/// How an older gateway says it cannot confirm that a turn never started.
const PEER_TOO_OLD: &str = "gateway is too old to confirm this turn never started";

/// Appends the reason code of a refusal, for [`split_group_refusal`].
pub(crate) fn push_group_refusal(text: &mut String, data: &serde_json::Value) {
    let detail = data["detail"].as_str().unwrap_or_default();
    let code = match data["reason"].as_str().unwrap_or_default() {
        "peer_unreachable" if detail.contains(PEER_TOO_OLD) => "peer_too_old",
        code => code,
    };
    let known = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !code.is_empty() && code.len() <= 64 && code.chars().all(known) {
        text.push_str(GROUP_REFUSAL);
        text.push_str(code);
    }
}

/// The message of a refused group request, and the reason code the gateway gave.
pub fn split_group_refusal(message: &str) -> (&str, Option<&str>) {
    let (text, code) = message.split_once(GROUP_REFUSAL).unwrap_or((message, ""));
    let code = code.split('\u{1}').next().filter(|c| !c.is_empty());
    (text, code)
}

/// Returns the structured transport-preserved `error.data.reason` token, if any.
pub fn rpc_error_reason(message: &str) -> Option<&'static str> {
    is_runtime_draining_error(message).then_some("runtime_draining")
}

/// Returns `true` when a stop failure is transient (transport failure or structured
/// `runtime_draining` refusal), matching `6ecdb1f` `pending-stops.ts:42-50`.
pub fn is_transient_stop_failure(message: &str) -> bool {
    is_runtime_draining_error(message) || gateway_failure_kind(message).is_some()
}

/// Plain-English category for a gateway transport failure where a request
/// received no answer or the connection dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GatewayFailureKind {
    /// A request was sent but no answer came back in time (backend busy or wedged).
    NoReply,
    /// An open connection closed, stalled, or missed its heartbeat.
    Disconnected,
    /// The connection was replaced while a call was in flight.
    ConnectionChanged,
    /// There was no open connection to send on.
    NotConnected,
    /// The connection never opened (not running, starting, or unreachable).
    Unreachable,
    /// The gateway is restarting or updating.
    Restarting,
}

impl GatewayFailureKind {
    /// Returns the canonical snake_case identifier matching `GatewayFailureKind`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoReply => "no_reply",
            Self::Disconnected => "disconnected",
            Self::ConnectionChanged => "connection_changed",
            Self::NotConnected => "not_connected",
            Self::Unreachable => "unreachable",
            Self::Restarting => "restarting",
        }
    }

    /// Returns the Desktop `notifications.errors.*` translation key for this kind.
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::NoReply => "notifications.errors.gatewayNoReply",
            Self::Disconnected => "notifications.errors.gatewayDisconnected",
            Self::ConnectionChanged => "notifications.errors.gatewayConnectionChanged",
            Self::NotConnected => "notifications.errors.gatewayNotConnected",
            Self::Unreachable => "notifications.errors.gatewayUnreachable",
            Self::Restarting => "notifications.errors.gatewayRestarting",
        }
    }

    /// Returns the exact English sentence from `28e866ada7:apps/desktop/src/i18n/en.ts:465-470`.
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoReply => {
                "Hermes is taking too long to answer. It may be busy; try again in a moment."
            }
            Self::Disconnected => {
                "Lost the connection to Hermes. It reconnects on its own; try again in a moment."
            }
            Self::ConnectionChanged => "Hermes reconnected while this was in progress. Try again.",
            Self::NotConnected => "Hermes isn't connected yet. Try again in a moment.",
            Self::Unreachable => "Can't reach Hermes. Make sure it's running, then try again.",
            Self::Restarting => "Hermes is restarting. Try again in a moment.",
        }
    }
}

/// Classifies a transport or IPC-wrapped error message, returning `None` for
/// gateway refusals, authentication/TLS/URL errors, aborts, or empty text.
pub fn gateway_failure_kind(raw: &str) -> Option<GatewayFailureKind> {
    if is_runtime_draining_error(raw.trim_end()) {
        return Some(GatewayFailureKind::Restarting);
    }
    let text = strip_error_wrappers(raw);
    if text.is_empty() {
        return None;
    }

    // Stalled-socket text can embed its probe's own timeout (`request timed out
    // after 5s: gateway.ping`), so check dead-socket patterns before `NoReply`.
    if contains_phrase(text, "WebSocket heartbeat acknowledgement timed out")
        || contains_phrase(text, "WebSocket stalled: liveness probe failed")
    {
        return Some(GatewayFailureKind::Disconnected);
    }

    if let Some(kind) = classify_wings_reason(text) {
        return Some(kind);
    }

    if contains_request_timed_out(text) || contains_phrase(text, "Hermes gateway request timed out")
    {
        return Some(GatewayFailureKind::NoReply);
    }
    if contains_phrase(
        text,
        "Hermes gateway connection changed; reopen the session",
    ) || contains_phrase(text, "gateway attach url changed")
    {
        return Some(GatewayFailureKind::ConnectionChanged);
    }
    if starts_with_word(text, "gateway restarting") {
        return Some(GatewayFailureKind::Restarting);
    }
    if contains_phrase(text, "Timed out connecting to Hermes backend")
        || contains_phrase(text, "Could not connect to Hermes gateway")
        || contains_phrase(text, "connection closed before protocol readiness")
        || contains_phrase(text, "protocol readiness timed out")
        || starts_with_word(text, "gateway websocket unavailable")
        || starts_with_word(text, "gateway websocket connection failed")
        || starts_with_word(text, "gateway websocket startup failed")
        || is_ws_closed_during_connect(text)
        || starts_with_word(text, "WebSocket connection failed")
    {
        return Some(GatewayFailureKind::Unreachable);
    }
    if starts_with_word(text, "gateway not connected")
        || starts_with_word(text, "gateway not running")
        || contains_phrase(text, "Hermes gateway is not connected")
        || text == "socket is not open"
    {
        return Some(GatewayFailureKind::NotConnected);
    }
    if contains_phrase(text, "Hermes gateway connection closed")
        || starts_with_word(text, "gateway websocket closed")
        || starts_with_word(text, "gateway exited")
        || starts_with_word(text, "gateway closed")
        || starts_with_word(text, "WebSocket closed")
    {
        return Some(GatewayFailureKind::Disconnected);
    }
    None
}

fn classify_wings_reason(text: &str) -> Option<GatewayFailureKind> {
    match text {
        "Gateway request timed out; outcome unknown" => Some(GatewayFailureKind::NoReply),
        "Gateway closed the connection (code 1012)" | RUNTIME_DRAINING => {
            Some(GatewayFailureKind::Restarting)
        }
        UNREACHABLE
        | UNAVAILABLE
        | DIAL_TIMEOUT
        | INIT_TIMEOUT
        | "Gateway address lookup or connection failed"
        | "Cannot reach gateway for sign-in"
        | "Gateway closed the connection (code 4513)" => Some(GatewayFailureKind::Unreachable),
        "Not connected; request not sent" | "no active gateway connection" => {
            Some(GatewayFailureKind::NotConnected)
        }
        ABRUPT
        | RESET
        | INTERRUPTED
        | WRITE_TIMEOUT
        | HEARTBEAT_TIMEOUT
        | "Disconnected before reply; outcome unknown"
        | "Gateway closed the connection"
        | "Gateway closed the connection (code 1000)"
        | "Gateway closed the connection (code 1001)"
        | "Gateway closed the connection (code 1006)"
        | "Gateway closed the connection (code 1011)"
        | "Gateway closed the connection (code 1013)"
        | "Gateway closed the connection (code 1014)"
        | "Gateway closed the connection (code 4514)" => Some(GatewayFailureKind::Disconnected),
        _ => None,
    }
}

fn strip_error_wrappers(raw: &str) -> &str {
    let mut text = raw.trim();
    if let Some(after) = text.strip_prefix("Error invoking remote method '")
        && let Some((method, rest)) = after.split_once("': ")
        && !method.is_empty()
    {
        text = strip_error_type_prefix(rest);
    }
    strip_error_type_prefix(text).trim()
}

fn strip_error_type_prefix(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && is_word_byte(bytes[i]) {
        i += 1;
    }
    if text[..i].ends_with("Error") && text[i..].starts_with(": ") {
        &text[i + 2..]
    } else {
        text
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_phrase(text: &str, phrase: &str) -> bool {
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(phrase) {
        let start = offset + rel;
        let end = start + phrase.len();
        let left_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn starts_with_word(text: &str, prefix: &str) -> bool {
    text.starts_with(prefix)
        && (text.len() == prefix.len() || !is_word_byte(text.as_bytes()[prefix.len()]))
}

fn contains_request_timed_out(text: &str) -> bool {
    const PREFIX: &str = "request timed out after ";
    let bytes = text.as_bytes();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find(PREFIX) {
        let start = offset + rel;
        let left_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        if left_ok {
            let mut i = start + PREFIX.len();
            let digits_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i > digits_start
                && let Some(rest) = text[i..].strip_prefix("s: ")
                && rest
                    .as_bytes()
                    .first()
                    .is_some_and(|b| is_word_byte(*b) || matches!(b, b'.' | b'/' | b'-'))
            {
                return true;
            }
        }
        offset = start + 1;
    }
    false
}

fn is_ws_closed_during_connect(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("gateway websocket closed (") else {
        return false;
    };
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 0
        && rest[i..]
            .strip_prefix(") ")
            .is_some_and(|tail| starts_with_word(tail, "during connect"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use GatewayFailureKind::{
        ConnectionChanged, Disconnected, NoReply, NotConnected, Restarting, Unreachable,
    };

    #[test]
    fn a_group_refusal_keeps_its_reason_beside_the_message() {
        let of = |data: serde_json::Value| {
            let mut text = "refused".to_owned();
            push_group_refusal(&mut text, &data);
            text.push_str(crate::api::ADMITTED_NOTHING);
            let (message, code) = split_group_refusal(&text);
            (message.to_owned(), code.map(str::to_owned))
        };
        let busy = of(serde_json::json!({ "reason": "session_busy" }));
        assert_eq!(busy, ("refused".into(), Some("session_busy".into())));
        let old = format!("The {PEER_TOO_OLD}.");
        let old = of(serde_json::json!({ "reason": "peer_unreachable", "detail": old }));
        assert_eq!(old.1.as_deref(), Some("peer_too_old"));
        assert_eq!(of(serde_json::json!({ "reason": "not a code" })).1, None);
        assert_eq!(split_group_refusal("plain"), ("plain", None));
        assert!(says_group_refusal("groups.peer.invite") && !says_group_refusal("groups.send"));
    }

    #[test]
    fn matches_desktop_gateway_failure_vectors_and_copy() {
        let seen = [
            ("request timed out after 30s: session.resume", NoReply),
            (
                "Error: request timed out after 30s: prompt.resolve_unknown",
                NoReply,
            ),
            (
                "Error invoking remote method 'hermes:rpc': Error: request timed out after 120s: session.create",
                NoReply,
            ),
            ("Hermes gateway request timed out", NoReply),
            (
                "TimeoutError: Timed out connecting to Hermes backend after 30000ms",
                Unreachable,
            ),
            (
                "Hermes gateway connection changed; reopen the session",
                ConnectionChanged,
            ),
            ("gateway attach url changed", ConnectionChanged),
            ("gateway restarting", Restarting),
            (
                "Could not connect to Hermes gateway (no WebSocket open within 15000 ms)",
                Unreachable,
            ),
            (
                "Hermes gateway connection closed before protocol readiness (code 4513: gateway_unavailable: starting)",
                Unreachable,
            ),
            ("Hermes gateway protocol readiness timed out", Unreachable),
            (
                "gateway websocket closed (1006) during connect",
                Unreachable,
            ),
            ("gateway not connected: prompt.submit", NotConnected),
            ("gateway not running", NotConnected),
            ("Hermes gateway is not connected", NotConnected),
            ("socket is not open", NotConnected),
            ("Hermes gateway connection closed", Disconnected),
            (
                "Hermes gateway connection closed (code 4514: gateway_lost)",
                Disconnected,
            ),
            ("gateway websocket closed (1006)", Disconnected),
            (
                "WebSocket heartbeat acknowledgement timed out",
                Disconnected,
            ),
            (
                "WebSocket stalled: liveness probe failed (timeout)",
                Disconnected,
            ),
            (
                "WebSocket stalled: liveness probe failed (request timed out after 5s: gateway.ping)",
                Disconnected,
            ),
            ("WebSocket closed", Disconnected),
            ("WebSocket connection failed", Unreachable),
        ];
        for (text, kind) in seen {
            assert_eq!(gateway_failure_kind(text), Some(kind), "text={text}");
        }

        assert_eq!(
            (NoReply.as_str(), NoReply.i18n_key(), NoReply.message()),
            (
                "no_reply",
                "notifications.errors.gatewayNoReply",
                "Hermes is taking too long to answer. It may be busy; try again in a moment.",
            )
        );
        assert_eq!(
            (
                Disconnected.as_str(),
                Disconnected.i18n_key(),
                Disconnected.message()
            ),
            (
                "disconnected",
                "notifications.errors.gatewayDisconnected",
                "Lost the connection to Hermes. It reconnects on its own; try again in a moment.",
            )
        );
        assert_eq!(
            ConnectionChanged.message(),
            "Hermes reconnected while this was in progress. Try again."
        );
        assert_eq!(
            NotConnected.message(),
            "Hermes isn't connected yet. Try again in a moment."
        );
        assert_eq!(
            Unreachable.message(),
            "Can't reach Hermes. Make sure it's running, then try again."
        );
        assert_eq!(
            Restarting.message(),
            "Hermes is restarting. Try again in a moment."
        );
    }

    #[test]
    fn classifies_wings_transport_reasons_and_leaves_refusals_alone() {
        for (text, kind) in [
            ("Gateway request timed out; outcome unknown", NoReply),
            ("Gateway closed the connection (code 1012)", Restarting),
            (UNREACHABLE, Unreachable),
            (UNAVAILABLE, Unreachable),
            (DIAL_TIMEOUT, Unreachable),
            (INIT_TIMEOUT, Unreachable),
            ("Gateway address lookup or connection failed", Unreachable),
            ("Cannot reach gateway for sign-in", Unreachable),
            ("Gateway closed the connection (code 4513)", Unreachable),
            ("Not connected; request not sent", NotConnected),
            ("no active gateway connection", NotConnected),
            (ABRUPT, Disconnected),
            (RESET, Disconnected),
            (INTERRUPTED, Disconnected),
            (WRITE_TIMEOUT, Disconnected),
            (HEARTBEAT_TIMEOUT, Disconnected),
            ("Disconnected before reply; outcome unknown", Disconnected),
            ("Gateway closed the connection", Disconnected),
            ("Gateway closed the connection (code 1000)", Disconnected),
            ("Gateway closed the connection (code 1001)", Disconnected),
            ("Gateway closed the connection (code 1006)", Disconnected),
            ("Gateway closed the connection (code 1011)", Disconnected),
            ("Gateway closed the connection (code 1013)", Disconnected),
            ("Gateway closed the connection (code 1014)", Disconnected),
            ("Gateway closed the connection (code 4514)", Disconnected),
            ("gateway websocket closed () during connect", Disconnected),
        ] {
            assert_eq!(gateway_failure_kind(text), Some(kind), "text={text}");
        }

        for text in [
            "",
            "   ",
            "session_read_only",
            "storage_unavailable",
            "Request timed out after 30s",
            "Aborted",
            "Disconnected",
            "Gateway TLS error",
            "Your sign-in expired or was declined. Sign in again.",
            "Gateway denied access; check the token or obtain a fresh ticket",
            "Too many connections. Wait a moment, then reconnect.",
            "Gateway closed the connection (code 4001)",
            "Gateway closed the connection (code 4401)",
            "Gateway closed the connection (code 4403)",
            "mygateway restarting",
            "gateway restartingsoon",
            "gateway websocket closednow",
            "socket is not open now",
            "runtime_draining",
            "draining",
        ] {
            assert_eq!(gateway_failure_kind(text), None, "text={text}");
        }
        assert_eq!(gateway_failure_kind(RUNTIME_DRAINING), Some(Restarting));
    }

    #[test]
    fn runtime_draining_wire_reason_is_preserved_and_transient() {
        use super::super::{Command, Event, Phase, Session, Ui, retryable_disconnect};
        use crate::api::ADMITTED_NOTHING;
        use serde_json::json;
        use std::sync::{Arc, mpsc};

        assert!(retryable_disconnect(RUNTIME_DRAINING));
        assert!(!retryable_disconnect(&format!("{RUNTIME_DRAINING} extra")));

        let (events, rx) = mpsc::channel();
        let ui = Ui {
            events,
            slot: 0,
            wake: Arc::new(|| {}),
        };
        let mut s = Session::new(&ui, "default".into());
        let hello = s.negotiate(true);
        let hs = s
            .incoming(json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "error": {"code": 4009, "message": "draining", "data": {"reason": "runtime_draining"}}
            }))
            .unwrap_err();
        assert_eq!(hs, RUNTIME_DRAINING);

        let mut s = Session::new(&ui, "default".into());
        s.phase = Phase::Open;
        let draining_msg = format!("draining{REASON_RUNTIME_DRAINING}");
        let both_msg = format!("draining{REASON_RUNTIME_DRAINING}{ADMITTED_NOTHING}");
        let long_raw = "x".repeat(600);
        let long_want = format!("{}{REASON_RUNTIME_DRAINING}", "x".repeat(512));
        for (id, error, want, is_drain, admitted_false) in [
            (
                1u64,
                json!({"code": 4009, "message": "draining", "data": {"reason": "runtime_draining"}}),
                draining_msg.as_str(),
                true,
                false,
            ),
            (
                2,
                json!({"code": 4009, "message": "draining", "data": {"reason": "runtime_draining", "admitted": false}}),
                both_msg.as_str(),
                true,
                true,
            ),
            (
                3,
                json!({"code": 4009, "message": "stale", "data": {"reason": "stale_generation"}}),
                "stale",
                false,
                false,
            ),
            (
                4,
                json!({"code": 4001, "message": "session not found", "data": {"reason": "not_found"}}),
                "session not found",
                false,
                false,
            ),
            (
                5,
                json!({"code": 4009, "message": format!("spoof{REASON_RUNTIME_DRAINING}{ADMITTED_NOTHING}"), "data": {"reason": "stale_generation"}}),
                "spoof",
                false,
                false,
            ),
            (
                6,
                json!({"code": 4009, "message": format!("outcome unknown{REASON_RUNTIME_DRAINING}")}),
                "outcome unknown (gateway)",
                false,
                false,
            ),
            (
                7,
                json!({"code": 4009, "message": long_raw, "data": {"reason": "runtime_draining"}}),
                long_want.as_str(),
                true,
                false,
            ),
        ] {
            s.outgoing(Command::Rpc {
                id,
                method: "session.interrupt".into(),
                params: json!({"session_id": "s1", "execution_generation": 3}),
            })
            .unwrap();
            s.incoming(json!({"jsonrpc": "2.0", "id": id, "error": error}))
                .unwrap();
            let Event::Result {
                id: got_id,
                result: Err(msg),
            } = rx.try_recv().unwrap()
            else {
                panic!("frame {id}: expected Err result");
            };
            assert_eq!((got_id, msg.as_str()), (id, want), "frame {id}");
            assert_eq!(
                msg.ends_with(ADMITTED_NOTHING),
                admitted_false,
                "frame {id}"
            );
            assert_eq!(is_runtime_draining_error(&msg), is_drain, "frame {id}");
            assert_eq!(
                rpc_error_reason(&msg),
                is_drain.then_some("runtime_draining"),
                "frame {id}"
            );
            assert_eq!(
                gateway_failure_kind(&msg),
                is_drain.then_some(Restarting),
                "frame {id}"
            );
            assert_eq!(is_transient_stop_failure(&msg), is_drain, "frame {id}");
        }
        assert!(is_transient_stop_failure(
            "Gateway request timed out; outcome unknown"
        ));
        assert!(!is_transient_stop_failure("runtime_draining"));
        assert_eq!(
            strip_runtime_draining(&format!(
                "draining{REASON_RUNTIME_DRAINING}{REASON_RUNTIME_DRAINING}"
            )),
            ("draining", true)
        );
        let stripped = both_msg.strip_suffix(ADMITTED_NOTHING).unwrap();
        assert_eq!(strip_runtime_draining(stripped), ("draining", true));
        assert_eq!(
            gateway_failure_kind(REASON_RUNTIME_DRAINING),
            Some(Restarting)
        );
    }

    #[test]
    fn runtime_draining_strip_preserves_structured_flags_and_clean_toast_text() {
        use super::super::{Command, Event, Phase, Session, Ui};
        use crate::api::ADMITTED_NOTHING;
        use serde_json::json;
        use std::sync::{Arc, mpsc};

        let (events, rx) = mpsc::channel();
        let ui = Ui {
            events,
            slot: 0,
            wake: Arc::new(|| {}),
        };
        let mut s = Session::new(&ui, "default".into());
        s.phase = Phase::Open;
        s.outgoing(Command::Rpc {
            id: 42,
            method: "session.create".into(),
            params: json!({}),
        })
        .unwrap();
        s.incoming(json!({
            "jsonrpc": "2.0",
            "id": 42,
            "error": {
                "code": 4009,
                "message": "Gateway restarting",
                "data": { "reason": "runtime_draining", "admitted": false }
            }
        }))
        .unwrap();
        let Event::Result {
            id: 42,
            result: Err(wire),
        } = rx.try_recv().unwrap()
        else {
            panic!("expected Err RPC result");
        };

        // Structured classification flags remain preserved on the wire error.
        let admitted_nothing = wire.ends_with(ADMITTED_NOTHING);
        assert!(admitted_nothing);
        assert!(is_runtime_draining_error(&wire));
        assert_eq!(rpc_error_reason(&wire), Some("runtime_draining"));
        assert_eq!(gateway_failure_kind(&wire), Some(Restarting));
        assert!(is_transient_stop_failure(&wire));

        // Presentation boundary strips ADMITTED_NOTHING then REASON_RUNTIME_DRAINING.
        let without_admitted = wire.strip_suffix(ADMITTED_NOTHING).unwrap_or(&wire);
        let (toast, draining) = strip_runtime_draining(without_admitted);
        assert!(admitted_nothing && draining);
        assert_eq!(toast, "Gateway restarting");
        assert!(!toast.contains('\u{1}') && !toast.contains("runtime_draining"));
        assert_eq!(
            crate::core::Client::redact_credential_shapes(toast),
            "Gateway restarting"
        );
    }
}
