//! Bridge message dispatch helpers for [`crate::WebViewHost`].
//!
//! Answers embedded Portal `guest.api`, `guest.bridge`, `guest.mintWsTicket`,
//! `guest.openExternal`, `guest.clipboard`, `guest.dialog`, and `guest.notify`
//! requests synchronously with structured replies so no guest call ever hangs
//! waiting for an unhandled IPC channel.

use std::borrow::Cow;

use serde_json::{Value, json};

use crate::bridge::{BridgeError, PortalBridgeToWeb};
use crate::embed::http::{
    MAX_PROXY_REQUEST_HEADERS, canonical_proxy_request_header, has_ctl, is_api_proxy_path,
    is_experiments_evaluate_path, is_http_token, is_safe_api_target, is_safe_header_field_value,
    split_target,
};
use crate::embed::scope::apply_scope_to_ws_url;
use crate::embed::server::max_api_body_bytes_for_path;
use crate::embed::{
    PortalUpstream, UpstreamError, WsSocketKind, WsTicketTarget, validate_external_url,
};

#[path = "host_bridge_plugins.rs"]
pub(crate) mod plugins;
pub use plugins::is_settings_async_method;

const MAX_SCOPE_HEADER_BYTES: usize = 256;

/// Non-secret host context used to answer embedded Portal `guest.bridge` and
/// `guest.mintWsTicket` requests in [`crate::WebViewHost::dispatch_bridge_message_with_context`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BridgeContext {
    pub origin: String,
    pub profile: String,
    pub connection_id: String,
    pub app_version: String,
    pub mode: String,
    pub skin: String,
}

/// Blocking upstream bridge operation deferred off the GPUI UI thread.
#[derive(Clone, Debug, PartialEq)]
pub enum DeferredBridgeOp {
    Api {
        id: String,
        request: Value,
    },
    MintWsTicket {
        id: String,
        socket: String,
        connection_id: Option<String>,
        profile: Option<String>,
        plugin_id: Option<String>,
        path: Option<String>,
    },
    BridgeCall {
        id: String,
        method: String,
        args: Vec<Value>,
        fallback_origin: Option<String>,
    },
}

/// Returns `true` for `guest.bridge` methods that may block on host I/O and
/// must be deferred onto a background executor rather than executed inline.
pub(crate) fn is_async_bridge_method(method: &str) -> bool {
    matches!(
        method,
        "probeConnectionConfig"
            | "testConnectionConfig"
            | "saveConnectionConfig"
            | "applyConnectionConfig"
            | "oauthLoginConnectionConfig"
            | "oauthLogoutConnectionConfig"
            | "getConnectionConfig"
            | "getAgentRoster"
            | "getVersion"
            | "getRecentLogs"
            | "revealLogs"
            | "connections.list"
            | "connections.save"
            | "connections.remove"
            | "connections.setPrimary"
            | "connections.setLastUsed"
            | "connections.updateManaged"
            | "connections.test"
            | "sshResolveHost"
            | "sshConfigHosts"
            | "settings.getDefaultProjectDir"
            | "settings.setDefaultProjectDir"
            | "settings.pickDefaultProjectDir"
            | "getSecretStorageEncryption"
            | "setSecretStorageEncryption"
            | "mcpOauth.listen"
            | "mcpOauth.wait"
            | "mcpOauth.cancel"
            | "themes.searchMarketplace"
            | "themes.fetchMarketplace"
            | "spellcheckDictionary"
            | "sanitizeWorkspaceCwd"
            | "trashPath"
            | "renamePath"
            | "writeTextFile"
            | "saveImageBuffer"
            | "savePastedText"
            | "workerSidecar.status"
            | "workerSidecar.enable"
            | "workerSidecar.disable"
    ) || is_settings_async_method(method)
        || plugins::is_plugin_async_method(method)
}

/// Executes a deferred blocking bridge operation against `upstream`.
pub fn execute_deferred_bridge_op(
    op: &DeferredBridgeOp,
    ctx: &BridgeContext,
    upstream: &dyn PortalUpstream,
) -> PortalBridgeToWeb {
    match op {
        DeferredBridgeOp::Api { id, request } => {
            execute_bridge_api_request_with_context(id, request, ctx, upstream)
        }
        DeferredBridgeOp::MintWsTicket {
            id,
            socket,
            connection_id,
            profile,
            plugin_id,
            path,
        } => handle_mint_ws_ticket(
            id,
            socket,
            &WsTicketScope {
                connection_id: connection_id.as_deref(),
                profile: profile.as_deref(),
                plugin_id: plugin_id.as_deref(),
                path: path.as_deref(),
            },
            ctx,
            upstream,
        ),
        DeferredBridgeOp::BridgeCall {
            id,
            method,
            args,
            fallback_origin,
        } => match upstream.bridge_call(method, args) {
            Some(val) => bridge_ok(id, plugins::finish_bridge_call(method, val, upstream)),
            None => handle_bridge_call(id, method, args, ctx, fallback_origin.as_deref()),
        },
    }
}

impl BridgeContext {
    fn resolved_origin<'a>(&'a self, fallback: Option<&'a str>) -> &'a str {
        let trimmed = self.origin.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            trimmed
        } else {
            fallback
                .map(|s| s.trim().trim_end_matches('/'))
                .unwrap_or("")
        }
    }

    fn resolved_profile(&self) -> &str {
        non_empty(&self.profile).unwrap_or("default")
    }

    fn resolved_connection_id(&self) -> &str {
        non_empty(&self.connection_id).unwrap_or("local")
    }

    fn resolved_mode(&self) -> &'static str {
        if self.mode.trim().eq_ignore_ascii_case("remote") {
            "remote"
        } else {
            "local"
        }
    }

    fn resolved_skin(&self) -> &str {
        match non_empty(&self.skin) {
            Some(s) if !s.eq_ignore_ascii_case("default") => s,
            _ => "portal",
        }
    }
}

pub(crate) fn handle_bridge_call(
    id: &str,
    method: &str,
    args: &[Value],
    ctx: &BridgeContext,
    fallback_origin: Option<&str>,
) -> PortalBridgeToWeb {
    let payload = match method {
        "getConnection" => {
            let requested_profile = args.first().and_then(Value::as_str).and_then(non_empty);
            connection_descriptor(ctx, fallback_origin, None, requested_profile)
        }
        "getConnectionFor" => {
            let target = args.first();
            let requested_conn = target
                .and_then(|v| v.get("connectionId"))
                .and_then(Value::as_str)
                .and_then(non_empty);
            let requested_profile = target
                .and_then(|v| v.get("profile"))
                .and_then(Value::as_str)
                .and_then(non_empty);
            let mut desc =
                connection_descriptor(ctx, fallback_origin, requested_conn, requested_profile);
            if let Some(obj) = desc.as_object_mut() {
                obj.insert("registryScoped".to_string(), Value::Bool(true));
            }
            desc
        }
        "getProfileRoutes" => json!([]),
        "connections.list" => connections_registry(ctx, fallback_origin),
        "getConnectionConfig" => {
            let requested_profile = args.first().and_then(Value::as_str).and_then(non_empty);
            connection_config(ctx, requested_profile)
        }
        "getAgentRoster" => {
            let conn_id = ctx.resolved_connection_id();
            let kind = ctx.resolved_mode();
            let label = connection_label(kind, ctx.resolved_origin(fallback_origin));
            json!({
                "agents": [],
                "primaryConnectionId": conn_id,
                "sources": [{
                    "connectionId": conn_id,
                    "label": label,
                    "kind": kind,
                    "reachable": true,
                }],
            })
        }
        "uiPreferences.write" | "zoom.setPercent" => json!({ "ok": true }),
        "uiPreferences.read" => {
            // `BridgeContext` carries connection mode and `skin` only; omit `hermes-desktop-mode-v1`, `portalAccent.v1`,
            // `composerAutopredict.v1`, `hideThreadTimeline`, `alwaysExternalLinks.v1`,
            // and `portalSidebarStyle.v1` so `normalizeSnapshot` keeps seeded/persisted values.
            json!({
                "exists": true,
                "revision": 1,
                "values": {
                    "hermes.desktop.agentShell.v1": "true",
                    "hermes-desktop-theme-v2": ctx.resolved_skin(),
                    "hermes.desktop.guidance.v1": r#"{"firstTimeSplash":"seen","renameSplash":"not_applicable"}"#,
                },
            })
        }
        "settings.getDefaultProjectDir" => json!({
            "defaultLabel": "",
            "dir": Value::Null,
            "resolvedCwd": "",
        }),
        "readFileDataUrl" => {
            let path = args.first().and_then(Value::as_str).unwrap_or("");
            json!({
                "ok": false,
                "error": "unsupported",
                "message": "Unavailable in embedded mode",
                "path": path,
            })
        }
        "profile.getDefault" => json!({
            "connectionId": ctx.resolved_connection_id(),
            "profile": ctx.resolved_profile(),
        }),
        "profile.setDefault" => {
            let arg = args.first();
            let conn_id = arg
                .and_then(|v| v.get("connectionId"))
                .and_then(Value::as_str)
                .and_then(non_empty)
                .unwrap_or_else(|| ctx.resolved_connection_id());
            let profile = arg
                .and_then(|v| v.get("profile"))
                .and_then(Value::as_str)
                .and_then(non_empty)
                .unwrap_or_else(|| ctx.resolved_profile());
            json!({
                "connectionId": conn_id,
                "profile": profile,
            })
        }
        "host.openWorkspace" | "host.revealPane" => json!({ "ok": false, "unsupported": true }),
        _ => plugins::fallback_plugin_call(method)
            .unwrap_or_else(|| json!({ "ok": false, "error": "unsupported_in_native_embed" })),
    };

    bridge_ok(id, payload)
}

#[derive(Default)]
pub(crate) struct WsTicketScope<'a> {
    pub(crate) connection_id: Option<&'a str>,
    pub(crate) profile: Option<&'a str>,
    pub(crate) plugin_id: Option<&'a str>,
    pub(crate) path: Option<&'a str>,
}

pub(crate) fn handle_mint_ws_ticket(
    id: &str,
    socket: &str,
    scope: &WsTicketScope<'_>,
    ctx: &BridgeContext,
    upstream: &dyn PortalUpstream,
) -> PortalBridgeToWeb {
    let Some(kind) = parse_socket_kind(socket) else {
        return bridge_ok(id, json!({ "ok": false, "error": "invalid_socket" }));
    };
    if [
        scope.connection_id,
        scope.profile,
        scope.plugin_id,
        scope.path,
    ]
    .into_iter()
    .flatten()
    .any(has_ctl)
    {
        return bridge_ok(id, json!({ "ok": false, "error": "invalid_request" }));
    }

    let target = WsTicketTarget {
        socket: kind,
        connection_id: scope
            .connection_id
            .and_then(non_empty)
            .unwrap_or_else(|| ctx.resolved_connection_id())
            .to_string(),
        profile: scope
            .profile
            .and_then(non_empty)
            .unwrap_or_else(|| ctx.resolved_profile())
            .to_string(),
        plugin_id: scope.plugin_id.and_then(non_empty).map(str::to_string),
        path: scope.path.and_then(non_empty).map(str::to_string),
    };

    let payload = match upstream.mint_ws_ticket(&target) {
        Ok(ticket) => match apply_scope_to_ws_url(
            resolve_ws_url(&ticket.ws_url, ctx.resolved_origin(None)),
            upstream,
        ) {
            Some(ws_url) if ticket.protocols.is_empty() => json!({
                "ok": true,
                "wsUrl": ws_url,
            }),
            Some(ws_url) => json!({
                "ok": true,
                "wsUrl": ws_url,
                "protocols": ticket.protocols,
            }),
            None => json!({
                "ok": false,
                "error": "forbidden",
            }),
        },
        Err(UpstreamError::Unauthorized(_) | UpstreamError::HttpStatus(401)) => json!({
            "ok": false,
            "error": "unauthorized",
            "needsOauthLogin": true,
        }),
        Err(err) => {
            let code = match err {
                UpstreamError::InvalidRequest(_) => "invalid_request",
                UpstreamError::Forbidden(_) => "forbidden",
                UpstreamError::HttpStatus(status) => UpstreamError::http_status_pair(status).1,
                UpstreamError::Unsupported(_) => "unsupported",
                UpstreamError::Transport(_) => "bad_gateway",
                UpstreamError::Unauthorized(_) => "unauthorized",
            };
            json!({ "ok": false, "error": code })
        }
    };

    bridge_ok(id, payload)
}

pub(crate) fn handle_open_external(
    id: &str,
    url: &str,
    upstream: &dyn PortalUpstream,
) -> PortalBridgeToWeb {
    match validate_external_url(url).and_then(|()| upstream.open_external(url.trim())) {
        Ok(()) => PortalBridgeToWeb::BridgeResponse {
            id: id.to_string(),
            ok: true,
            payload: None,
            error: None,
        },
        Err(_) => PortalBridgeToWeb::BridgeResponse {
            id: id.to_string(),
            ok: false,
            payload: None,
            error: Some(BridgeError {
                code: "forbidden".to_string(),
                message: "external URL rejected".to_string(),
                status: Some(403),
                body: None,
            }),
        },
    }
}

pub(crate) fn unsupported_host_op(id: &str) -> PortalBridgeToWeb {
    bridge_ok(id, json!({ "ok": false, "unsupported": true }))
}

#[cfg(test)]
pub(crate) fn execute_bridge_api_request(
    id: &str,
    request: &Value,
    upstream: &dyn PortalUpstream,
) -> PortalBridgeToWeb {
    execute_bridge_api_request_with_context(id, request, &BridgeContext::default(), upstream)
}

fn execute_bridge_api_request_with_context(
    id: &str,
    request: &Value,
    ctx: &BridgeContext,
    upstream: &dyn PortalUpstream,
) -> PortalBridgeToWeb {
    let raw_method = request.get("method").and_then(Value::as_str);
    if raw_method.is_some_and(has_ctl) {
        return api_error_response(id, "invalid_request", "invalid HTTP method", 400);
    }
    let method = raw_method
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or("GET")
        .to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return api_error_response(id, "invalid_request", "HTTP method is not allowed", 400);
    }
    let raw_target_untrimmed = request
        .get("path")
        .or_else(|| request.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if has_ctl(raw_target_untrimmed) {
        return api_error_response(id, "invalid_request", "invalid API path", 400);
    }
    let (path, inline_query) = split_target(raw_target_untrimmed.trim());
    if !path.starts_with('/') {
        return api_error_response(id, "invalid_request", "API path must start with '/'", 400);
    }
    let raw_query = request.get("query").and_then(Value::as_str);
    if raw_query.is_some_and(|q| has_ctl(q) || q.contains(['\\', '#'])) {
        return api_error_response(id, "invalid_request", "invalid API query", 400);
    }
    let query = match (inline_query, raw_query.filter(|q| !q.is_empty())) {
        (Some(inline), Some(top)) => Some(Cow::Owned(format!("{inline}&{top}"))),
        (Some(inline), None) => Some(Cow::Borrowed(inline)),
        (None, Some(top)) => Some(Cow::Borrowed(top)),
        (None, None) => None,
    };
    if !is_api_proxy_path(path) || !is_safe_api_target(path, query.as_deref()) {
        return api_error_response(id, "invalid_request", "API path is not allowed", 400);
    }

    let mut headers = Vec::new();
    if let Some(map) = request.get("headers").and_then(Value::as_object) {
        for (k, v) in map {
            if headers.len() >= MAX_PROXY_REQUEST_HEADERS {
                break;
            }
            let Some(canon) = is_http_token(k)
                .then(|| canonical_proxy_request_header(k))
                .flatten()
            else {
                continue;
            };
            if let Some(val) = v.as_str()
                && is_safe_header_field_value(val)
            {
                let trimmed = val.trim_matches([' ', '\t']);
                if !trimmed.is_empty() {
                    headers.push((canon.to_string(), trimmed.to_string()));
                }
            }
        }
    }

    for (field, header, label) in [
        ("profile", "X-Hermes-Profile", "invalid API profile"),
        (
            "connectionId",
            "X-Hermes-Connection-Id",
            "invalid API connectionId",
        ),
    ] {
        if let Some(raw) = request.get(field).and_then(Value::as_str) {
            if raw.len() > MAX_SCOPE_HEADER_BYTES || !is_safe_header_field_value(raw) {
                return api_error_response(id, "invalid_request", label, 400);
            }
            if let Some(val) = non_empty(raw) {
                set_header(&mut headers, header, val);
            }
        }
    }

    if is_experiments_evaluate_path(path)
        && (!ctx.resolved_connection_id().eq_ignore_ascii_case("local")
            || ctx.resolved_mode() == "remote")
        && request_targets_local_connection(request, &headers)
    {
        return PortalBridgeToWeb::ApiResponse {
            id: id.to_string(),
            ok: false,
            body: None,
            error: Some(BridgeError {
                code: "local_only".to_string(),
                message: "local connection required".to_string(),
                status: Some(404),
                body: Some(r#"{"code":"local_only"}"#.to_string()),
            }),
        };
    }

    let mut body = match request.get("body") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => text.as_bytes().to_vec(),
        Some(other) => {
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                headers.push(("content-type".to_string(), "application/json".to_string()));
            }
            serde_json::to_vec(other).unwrap_or_default()
        }
    };
    if body.len() > max_api_body_bytes_for_path(path) {
        return api_error_response(id, "payload_too_large", "request body too large", 413);
    }

    let sent = upstream.api_request(&method, path, query.as_deref(), &headers, &body);
    wings_protocol::secret::wipe_body(path, &mut body);
    match sent {
        Ok(resp) if (200..=299).contains(&resp.status) => {
            let parsed = if resp.body.is_empty() {
                None
            } else {
                Some(
                    serde_json::from_slice::<Value>(&resp.body).unwrap_or_else(|_| {
                        Value::String(String::from_utf8_lossy(&resp.body).into_owned())
                    }),
                )
            };
            PortalBridgeToWeb::ApiResponse {
                id: id.to_string(),
                ok: true,
                body: parsed,
                error: None,
            }
        }
        Ok(resp) => PortalBridgeToWeb::ApiResponse {
            id: id.to_string(),
            ok: false,
            body: None,
            error: Some(BridgeError {
                code: format!("http_{}", resp.status),
                message: format!("upstream returned HTTP {}", resp.status),
                status: Some(resp.status),
                body: (!resp.body.is_empty())
                    .then(|| String::from_utf8_lossy(&resp.body).into_owned()),
            }),
        },
        Err(err) => {
            let (code, message, status) = match err {
                UpstreamError::InvalidRequest(_) => {
                    ("invalid_request", "invalid upstream request", 400)
                }
                UpstreamError::Unauthorized(_) => ("unauthorized", "upstream unauthorized", 401),
                UpstreamError::Forbidden(_) => ("forbidden", "upstream forbidden", 403),
                UpstreamError::HttpStatus(status) => {
                    let (status, code) = UpstreamError::http_status_pair(status);
                    (code, "upstream HTTP error", status)
                }
                UpstreamError::Unsupported(_) => ("unsupported", "unsupported operation", 501),
                UpstreamError::Transport(_) => ("bad_gateway", "upstream transport error", 502),
            };
            api_error_response(id, code, message, status)
        }
    }
}

fn connection_descriptor(
    ctx: &BridgeContext,
    fallback_origin: Option<&str>,
    connection_id: Option<&str>,
    profile: Option<&str>,
) -> Value {
    let base_url = ctx.resolved_origin(fallback_origin);
    let ws_url = loopback_ws_url(base_url);
    let resolved_conn = connection_id.unwrap_or_else(|| ctx.resolved_connection_id());
    let resolved_profile = profile.unwrap_or_else(|| ctx.resolved_profile());
    // One gateway serves all its agents, so another agent's requests ride the page's own socket.
    let shared =
        resolved_conn == ctx.resolved_connection_id() && resolved_profile != ctx.resolved_profile();
    json!({
        "sharedPrimary": shared,
        "baseUrl": base_url,
        "isFullscreen": false,
        "logs": [],
        "nativeOverlayWidth": 0,
        "token": "",
        "wsUrl": ws_url,
        "windowButtonPosition": Value::Null,
        "mode": ctx.resolved_mode(),
        "authMode": "native",
        "profile": resolved_profile,
        "connectionId": resolved_conn,
    })
}

fn connections_registry(ctx: &BridgeContext, fallback_origin: Option<&str>) -> Value {
    let conn_id = ctx.resolved_connection_id();
    let kind = ctx.resolved_mode();
    let origin = ctx.resolved_origin(fallback_origin);
    let label = connection_label(kind, origin);
    json!({
        "version": 2,
        "primary": conn_id,
        "launchMode": "primary",
        "secureTokenStorage": false,
        "connections": [{
            "id": conn_id,
            "kind": kind,
            "label": label,
            "tokenSet": false,
            "tokenPreview": Value::Null,
        }],
    })
}

fn connection_config(ctx: &BridgeContext, profile: Option<&str>) -> Value {
    json!({
        "envOverride": false,
        "mode": ctx.resolved_mode(),
        "profile": profile,
        "remoteAuthMode": "token",
        "remoteOauthConnected": false,
        "remoteTokenPreview": Value::Null,
        "remoteTokenSet": false,
        "secureTokenStorage": false,
        "remoteTokenPlainText": false,
        "remoteUrl": "",
        "cloudOrg": "",
        "sshHost": "",
        "sshUser": "",
        "sshPort": Value::Null,
        "sshKeyPath": "",
        "sshRemoteHermesPath": "",
        "sshRemoteProfile": "",
        "launcher": Value::Null,
    })
}

fn connection_label<'a>(kind: &str, origin: &'a str) -> &'a str {
    if kind == "local" {
        "This device"
    } else if !origin.is_empty() {
        origin
    } else {
        "Remote gateway"
    }
}

fn http_origin_to_ws(base_url: &str) -> String {
    if let Some(rest) = base_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base_url.to_string()
    }
}

fn loopback_ws_url(base_url: &str) -> String {
    if base_url.is_empty() {
        return String::new();
    }
    format!("{}/__wings_ws/gateway", http_origin_to_ws(base_url))
}

fn resolve_ws_url(raw: &str, origin: &str) -> Option<String> {
    if has_ctl(raw) || raw.contains('\\') {
        return None;
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let base = origin.trim().trim_end_matches('/');
    let ws_base = http_origin_to_ws(base);
    let expected = url::Url::parse(&ws_base).ok()?;
    if !matches!(expected.scheme(), "ws" | "wss")
        || !expected.username().is_empty()
        || expected.password().is_some()
    {
        return None;
    }
    let candidate = if raw.starts_with("/__wings_ws/") {
        format!("{ws_base}{raw}")
    } else {
        raw.to_string()
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    let same_origin = parsed.scheme() == expected.scheme()
        && parsed.host() == expected.host()
        && parsed.port_or_known_default() == expected.port_or_known_default()
        && parsed.username().is_empty()
        && parsed.password().is_none();
    (same_origin && parsed.fragment().is_none() && parsed.path().starts_with("/__wings_ws/"))
        .then(|| parsed.into())
}

fn parse_socket_kind(raw: &str) -> Option<WsSocketKind> {
    match raw {
        "gateway" => Some(WsSocketKind::Gateway),
        "host-terminal" => Some(WsSocketKind::HostTerminal),
        "plugin" => Some(WsSocketKind::Plugin),
        "relay" => Some(WsSocketKind::Relay),
        "speak-stream" => Some(WsSocketKind::SpeakStream),
        "transcribe-stream" => Some(WsSocketKind::TranscribeStream),
        _ => None,
    }
}

fn request_targets_local_connection(request: &Value, headers: &[(String, String)]) -> bool {
    if let Some((_, val)) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-hermes-connection-id"))
    {
        return val.eq_ignore_ascii_case("local");
    }
    request
        .get("headers")
        .and_then(Value::as_object)
        .is_some_and(|map| {
            map.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("x-hermes-connection-id")
                    && v.as_str()
                        .and_then(non_empty)
                        .is_some_and(|s| s.eq_ignore_ascii_case("local"))
            })
        })
}

fn non_empty(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}
fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    headers.push((name.to_string(), value.to_string()));
}
/// Builds a successful `host.bridgeResponse` envelope carrying `payload`.
pub fn bridge_ok_response(id: &str, payload: Value) -> PortalBridgeToWeb {
    bridge_ok(id, payload)
}
fn bridge_ok(id: &str, payload: Value) -> PortalBridgeToWeb {
    PortalBridgeToWeb::BridgeResponse {
        id: id.to_string(),
        ok: true,
        payload: Some(payload),
        error: None,
    }
}
fn api_error_response(id: &str, code: &str, message: &str, status: u16) -> PortalBridgeToWeb {
    PortalBridgeToWeb::ApiResponse {
        id: id.to_string(),
        ok: false,
        body: None,
        error: Some(BridgeError {
            code: code.to_string(),
            message: message.to_string(),
            status: Some(status),
            body: None,
        }),
    }
}
#[cfg(test)]
#[path = "host_bridge_api_tests.rs"]
mod api_guard_tests;
#[cfg(test)]
#[path = "host_bridge_open_tests.rs"]
mod open_external_tests;
#[cfg(test)]
#[path = "host_bridge_tests.rs"]
mod tests;
