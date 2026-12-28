//! Transport-agnostic upstream contract for the embedded Portal bridge.
//!
//! `wings-webview` never dials remote gateways or imports HTTP/WebSocket client
//! crates directly. Instead, the host application implements [`PortalUpstream`]
//! using `wings-protocol` and supplies the implementation to handle proxied
//! bridge requests.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, mpsc};

use serde::{Deserialize, Serialize};

use super::plugin_source::PluginSourceTicketStore;
use super::tickets::{WsSocketKind, WsTicketTarget};
use crate::policy;

/// Proxied HTTP API request forwarded from the embedded Portal via the bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// HTTP API response returned from [`PortalUpstream::api_request`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl UpstreamResponse {
    /// Convenience constructor for a JSON response body.
    pub fn json(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body,
        }
    }
}

/// Same-origin WebSocket URL and subprotocol list minted for a single upgrade.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamWsTicket {
    pub ws_url: String,
    pub protocols: Vec<String>,
}

impl fmt::Debug for UpstreamWsTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_url = self.ws_url.split(['?', '#']).next().unwrap_or("");
        f.debug_struct("UpstreamWsTicket")
            .field("ws_url", &redacted_url)
            .field("protocol_count", &self.protocols.len())
            .finish()
    }
}

/// Request metadata passed to [`PortalUpstream::open_ws`] for `/__wings_ws/*`.
#[derive(Clone, PartialEq, Eq)]
pub struct WsUpstreamRequest {
    pub socket: WsSocketKind,
    pub query: Option<String>,
    pub protocols: Vec<String>,
}

impl fmt::Debug for WsUpstreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsUpstreamRequest")
            .field("socket", &self.socket)
            .field("has_query", &self.query.is_some())
            .field("protocol_count", &self.protocols.len())
            .finish()
    }
}

/// Logical RFC 6455 WebSocket frame relayed between loopback client and upstream.
#[derive(Clone, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

impl fmt::Debug for WsFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(s) => f.debug_tuple("Text").field(&s.len()).finish(),
            Self::Binary(b) => f.debug_tuple("Binary").field(&b.len()).finish(),
            Self::Ping(b) => f.debug_tuple("Ping").field(&b.len()).finish(),
            Self::Pong(b) => f.debug_tuple("Pong").field(&b.len()).finish(),
            Self::Close(info) => f
                .debug_tuple("Close")
                .field(&info.as_ref().map(|(code, _)| *code))
                .finish(),
        }
    }
}

/// Bidirectional channel handle backing an upgraded `/__wings_ws/*` tunnel.
pub struct WsTunnelHandle {
    pub selected_protocol: Option<String>,
    pub outbound: mpsc::SyncSender<WsFrame>,
    pub inbound: mpsc::Receiver<Result<WsFrame, UpstreamError>>,
}

impl fmt::Debug for WsTunnelHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsTunnelHandle")
            .field("selected_protocol", &self.selected_protocol)
            .finish()
    }
}

/// Errors returned by [`PortalUpstream`] implementations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpstreamError {
    /// Caller supplied a malformed path, header, method, or payload.
    InvalidRequest(String),
    /// Upstream gateway rejected the request as unauthenticated.
    Unauthorized(String),
    /// Policy or upstream gateway refused the request.
    Forbidden(String),
    /// Upstream gateway returned a non-2xx HTTP status (no body retained).
    HttpStatus(u16),
    /// Upstream transport failed.
    Transport(String),
    /// Operation is not implemented by the active upstream adapter.
    Unsupported(String),
}

impl UpstreamError {
    /// Maps a preserved upstream HTTP status to a safe `(status, code)` pair
    /// with a static generic error label; unrecognized codes collapse to
    /// `502 bad_gateway`.
    pub(crate) fn http_status_pair(code: u16) -> (u16, &'static str) {
        match code {
            400 => (400, "invalid_request"),
            401 => (401, "unauthorized"),
            403 => (403, "forbidden"),
            404 => (404, "not_found"),
            405 => (405, "method_not_allowed"),
            409 => (409, "conflict"),
            413 => (413, "payload_too_large"),
            422 => (422, "unprocessable_entity"),
            429 => (429, "too_many_requests"),
            501 => (501, "not_implemented"),
            503 => (503, "service_unavailable"),
            _ => (502, "bad_gateway"),
        }
    }
}

impl fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "invalid upstream request: {msg}"),
            Self::Unauthorized(msg) => write!(f, "upstream unauthorized: {msg}"),
            Self::Forbidden(msg) => write!(f, "upstream forbidden: {msg}"),
            Self::HttpStatus(code) => write!(f, "upstream gateway returned status {code}"),
            Self::Transport(msg) => write!(f, "upstream transport error: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported upstream operation: {msg}"),
        }
    }
}

impl std::error::Error for UpstreamError {}

/// Contract implemented by the host application (`wings-app` via
/// `wings-protocol`) to service Portal bridge API, WS-ticket, and external-URL
/// requests without giving `wings-webview` a network client.
pub trait PortalUpstream: Send + Sync {
    /// Executes an authenticated HTTP API call with no browser `Origin` header.
    fn api_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError>;

    /// Mints a single-use WebSocket ticket for `target` (never returned in the URL).
    fn mint_ws_ticket(&self, target: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError>;

    /// Opens an authenticated upstream WebSocket tunnel for `/__wings_ws/*`.
    ///
    /// Defaults to [`UpstreamError::Unsupported`] so host adapters remain
    /// backward-compatible without implementing WebSocket tunneling.
    fn open_ws(&self, _req: &WsUpstreamRequest) -> Result<WsTunnelHandle, UpstreamError> {
        Err(UpstreamError::Unsupported(
            "websocket tunnel unavailable".to_owned(),
        ))
    }

    /// Opens an admitted external URL in the user's OS browser.
    fn open_external(&self, url: &str) -> Result<(), UpstreamError>;

    /// Handles a blocking `guest.bridge` call off the UI thread.
    ///
    /// Called from [`crate::execute_deferred_bridge_op`] on a background
    /// executor for asynchronous bridge methods. Returns `Some(value)` to reply
    /// with `value`, or `None` to fall back to the built-in read-only
    /// `host_bridge` handler.
    fn bridge_call(&self, _method: &str, _args: &[serde_json::Value]) -> Option<serde_json::Value> {
        None
    }

    /// Returns the single-use ticket store used by `GET /__wings_plugin_source`,
    /// or `None` when the host does not expose local plugin source reads.
    fn plugin_source_tickets(&self) -> Option<&PluginSourceTicketStore> {
        None
    }

    /// Returns this window's routing token when attached to a shared
    /// [`super::PortalLoopbackServer`], or `None` on a dedicated server.
    fn window_scope_token(&self) -> Option<String> {
        None
    }

    /// Optional tunnel cancellation set fired when the active connection ends
    /// (sign out, suspend, or connection change) so open tunnels close at once.
    fn ws_tunnels(&self) -> Option<std::sync::Arc<super::scope::WsTunnelSet>> {
        None
    }
}

/// Validates an external URL against [`policy::admit_external_url`].
pub fn validate_external_url(url: &str) -> Result<(), UpstreamError> {
    if policy::admit_external_url(url) {
        Ok(())
    } else {
        Err(UpstreamError::Forbidden(
            "external URL rejected by policy".to_string(),
        ))
    }
}

/// Recorded invocation captured by [`RecordingUpstream`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedUpstreamCall {
    ApiRequest(UpstreamRequest),
    MintWsTicket(WsTicketTarget),
    OpenExternal(String),
}

struct RecordingState {
    calls: Vec<RecordedUpstreamCall>,
    api_responses: VecDeque<Result<UpstreamResponse, UpstreamError>>,
    default_api: Result<UpstreamResponse, UpstreamError>,
    ws_ticket: Result<UpstreamWsTicket, UpstreamError>,
}

/// Deterministic mock [`PortalUpstream`] for unit and integration tests.
pub struct RecordingUpstream {
    state: Mutex<RecordingState>,
    plugin_tickets: PluginSourceTicketStore,
}

impl Default for RecordingUpstream {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingUpstream {
    /// Creates a recording upstream returning HTTP 200 `{}` for API calls and
    /// `Unsupported` for WebSocket ticket minting until configured.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RecordingState {
                calls: Vec::new(),
                api_responses: VecDeque::new(),
                default_api: Ok(UpstreamResponse::json(200, b"{}".to_vec())),
                ws_ticket: Err(UpstreamError::Unsupported(
                    "ws ticket mock not configured".to_string(),
                )),
            }),
            plugin_tickets: PluginSourceTicketStore::new(),
        }
    }

    /// Sets the default API response returned when the queued response list is empty.
    pub fn with_default_api_response(self, response: UpstreamResponse) -> Self {
        if let Ok(mut guard) = self.state.lock() {
            guard.default_api = Ok(response);
        }
        self
    }

    /// Queues a single API response to be returned on the next [`Self::api_request`].
    pub fn push_api_response(&self, response: Result<UpstreamResponse, UpstreamError>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.api_responses.push_back(response);
    }

    /// Configures the result returned by [`Self::mint_ws_ticket`].
    pub fn set_ws_ticket_result(&self, result: Result<UpstreamWsTicket, UpstreamError>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.ws_ticket = result;
    }

    /// Returns a snapshot of all recorded calls in invocation order.
    pub fn calls(&self) -> Vec<RecordedUpstreamCall> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.calls.clone()
    }

    /// Clears recorded calls.
    pub fn clear(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.calls.clear();
    }

    /// Returns the single-use plugin source ticket store exposed by this mock.
    pub fn plugin_source_tickets(&self) -> &PluginSourceTicketStore {
        &self.plugin_tickets
    }
}

impl PortalUpstream for RecordingUpstream {
    fn api_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<UpstreamResponse, UpstreamError> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .calls
            .push(RecordedUpstreamCall::ApiRequest(UpstreamRequest {
                method: method.to_string(),
                path: path.to_string(),
                query: query.map(str::to_string),
                headers: headers.to_vec(),
                body: body.to_vec(),
            }));
        guard
            .api_responses
            .pop_front()
            .unwrap_or_else(|| guard.default_api.clone())
    }

    fn mint_ws_ticket(&self, target: &WsTicketTarget) -> Result<UpstreamWsTicket, UpstreamError> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .calls
            .push(RecordedUpstreamCall::MintWsTicket(target.clone()));
        guard.ws_ticket.clone()
    }

    fn open_external(&self, url: &str) -> Result<(), UpstreamError> {
        validate_external_url(url)?;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .calls
            .push(RecordedUpstreamCall::OpenExternal(url.to_string()));
        Ok(())
    }

    fn plugin_source_tickets(&self) -> Option<&PluginSourceTicketStore> {
        Some(&self.plugin_tickets)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn http_status_error_maps_known_codes_and_collapses_others_in_host_bridge() {
        use super::{RecordingUpstream, UpstreamError};
        use crate::bridge::PortalBridgeToWeb;
        use crate::host_bridge::{
            BridgeContext, WsTicketScope, execute_bridge_api_request, handle_mint_ws_ticket,
        };
        use serde_json::json;

        for (raw, want) in [
            (400, (400, "invalid_request")),
            (401, (401, "unauthorized")),
            (403, (403, "forbidden")),
            (404, (404, "not_found")),
            (405, (405, "method_not_allowed")),
            (409, (409, "conflict")),
            (413, (413, "payload_too_large")),
            (422, (422, "unprocessable_entity")),
            (429, (429, "too_many_requests")),
            (501, (501, "not_implemented")),
            (503, (503, "service_unavailable")),
            (500, (502, "bad_gateway")),
            (502, (502, "bad_gateway")),
            (504, (502, "bad_gateway")),
            (304, (502, "bad_gateway")),
            (200, (502, "bad_gateway")),
            (999, (502, "bad_gateway")),
        ] {
            assert_eq!(UpstreamError::http_status_pair(raw), want, "raw={raw}");
        }
        assert_eq!(
            UpstreamError::HttpStatus(404).to_string(),
            "upstream gateway returned status 404"
        );

        let up = RecordingUpstream::new();
        let ctx = BridgeContext {
            origin: "http://127.0.0.1:44100".into(),
            ..Default::default()
        };
        let scope = WsTicketScope {
            plugin_id: Some("kanban"),
            path: Some("/api/plugins/kanban/ws"),
            ..Default::default()
        };
        for (err, want_code, want_oauth, want_api_status) in [
            (
                UpstreamError::HttpStatus(400),
                "invalid_request",
                false,
                400,
            ),
            (UpstreamError::HttpStatus(404), "not_found", false, 404),
            (UpstreamError::HttpStatus(409), "conflict", false, 409),
            (
                UpstreamError::HttpStatus(429),
                "too_many_requests",
                false,
                429,
            ),
            (UpstreamError::HttpStatus(401), "unauthorized", true, 401),
            (UpstreamError::HttpStatus(500), "bad_gateway", false, 502),
            (
                UpstreamError::Unauthorized("s".into()),
                "unauthorized",
                true,
                401,
            ),
            (
                UpstreamError::Forbidden("s".into()),
                "forbidden",
                false,
                403,
            ),
            (
                UpstreamError::Transport("s".into()),
                "bad_gateway",
                false,
                502,
            ),
        ] {
            up.set_ws_ticket_result(Err(err.clone()));
            let reply = handle_mint_ws_ticket("t1", "plugin", &scope, &ctx, &up);
            let PortalBridgeToWeb::BridgeResponse {
                payload: Some(v), ..
            } = reply
            else {
                panic!("expected bridge response for {err:?}");
            };
            assert_eq!(v["ok"], false, "{err:?}");
            assert_eq!(v["error"], want_code, "{err:?}");
            assert_eq!(
                v.get("needsOauthLogin").and_then(|b| b.as_bool()) == Some(true),
                want_oauth,
                "{err:?}"
            );

            up.push_api_response(Err(err.clone()));
            let api = execute_bridge_api_request(
                "a1",
                &json!({ "method": "GET", "path": "/api/plugins/kanban/status" }),
                &up,
            );
            let PortalBridgeToWeb::ApiResponse {
                ok: false,
                error: Some(be),
                ..
            } = api
            else {
                panic!("expected api error for {err:?}");
            };
            assert_eq!(
                (be.code.as_str(), be.status),
                (want_code, Some(want_api_status))
            );
        }
    }
}
