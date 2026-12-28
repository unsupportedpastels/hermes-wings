//! WebSocket ticket minting helpers extracted from [`super`] to keep module size bounded.

use url::form_urlencoded;

use crate::api::Connection;

use super::{
    MAX_PROXY_BODY_BYTES, ProxyError, ProxyRequest, ProxyResponse, ScopedWsTicket,
    ScopedWsTicketRequest, WEBAPP_SOCKET_TICKET_PATH, WS_TICKET_PATH, headers, send_request_cached,
};

pub(super) async fn mint_ticket(conn: &Connection) -> Result<String, ProxyError> {
    let mut req = ProxyRequest::default();
    (req.method, req.path) = ("POST".into(), WS_TICKET_PATH.into());
    let resp = send_request_cached(conn, &req, MAX_PROXY_BODY_BYTES).await?;
    if !(200..=299).contains(&resp.status) {
        return Err(ProxyError::HttpStatus(resp.status));
    }
    parse_ticket_json(&resp.body).map(|(ticket, _)| ticket)
}

pub(super) async fn mint_scoped_ticket(
    conn: &Connection,
    request: &ScopedWsTicketRequest,
) -> Result<ScopedWsTicket, ProxyError> {
    let socket = request.socket.trim();
    if !matches!(
        socket,
        "gateway" | "host-terminal" | "speak-stream" | "transcribe-stream" | "relay" | "plugin"
    ) {
        return Err(ProxyError::InvalidRequest(
            "unsupported websocket socket kind",
        ));
    }
    headers::validate_scope_header(request.profile.as_deref(), "invalid profile scope")?;
    headers::validate_scope_header(request.connection_id.as_deref(), "invalid connection id")?;
    let profile = trim_non_empty(request.profile.as_deref());
    let plugin = trim_non_empty(request.plugin.as_deref());
    let connection_id = trim_non_empty(request.connection_id.as_deref());

    if socket == "plugin" || (socket == "relay" && plugin.is_some()) {
        if !plugin.is_some_and(is_valid_plugin_id) {
            return Err(ProxyError::InvalidRequest("invalid plugin id"));
        }
    } else if plugin.is_some() {
        return Err(ProxyError::InvalidRequest(
            "plugin scope is only valid for plugin and relay tickets",
        ));
    }

    if socket == "relay" && plugin.is_some() {
        let Some(cid) = connection_id else {
            return Err(ProxyError::InvalidRequest("invalid connection id"));
        };
        if cid.eq_ignore_ascii_case("local")
            || cid.len() > 128
            || cid.bytes().any(|b| b < 0x20 || b == 0x7f)
            || cid.chars().any(char::is_control)
            || cid.chars().any(|c| matches!(c, '/' | '\\' | '?' | '#'))
        {
            return Err(ProxyError::InvalidRequest("invalid connection id"));
        }
    } else if connection_id.is_some() {
        return Err(ProxyError::InvalidRequest(
            "connection_id is only valid for relayed plugin tickets",
        ));
    }

    let query = {
        let mut ser = form_urlencoded::Serializer::new(String::new());
        ser.append_pair("socket", socket);
        if let Some(p) = profile {
            ser.append_pair("profile", p);
        }
        if let Some(pl) = plugin {
            ser.append_pair("plugin", pl);
        }
        if let Some(cid) = connection_id {
            ser.append_pair("connection_id", cid);
        }
        ser.finish()
    };
    let req = ProxyRequest {
        method: "POST".to_string(),
        path: WEBAPP_SOCKET_TICKET_PATH.to_string(),
        query: Some(query),
        ..Default::default()
    };
    let resp = send_request_cached(conn, &req, MAX_PROXY_BODY_BYTES).await?;
    if socket == "gateway" && is_webapp_ticket_unavailable(&resp) {
        return match mint_ticket(conn).await {
            Ok(t) => Ok(ScopedWsTicket::Issued(t)),
            Err(ProxyError::HttpStatus(c @ (401 | 403 | 404 | 405))) => {
                Ok(ScopedWsTicket::Unavailable(c))
            }
            Err(err) => Err(err),
        };
    }
    if !(200..=299).contains(&resp.status) {
        if socket == "gateway" && matches!(resp.status, 401 | 403) {
            return Ok(ScopedWsTicket::Unavailable(resp.status));
        }
        return Err(ProxyError::HttpStatus(resp.status));
    }
    let (ticket, json) = parse_ticket_json(&resp.body)?;
    if socket == "relay"
        && let (Some(expected_plugin), Some(expected_conn)) = (plugin, connection_id)
        && (json["plugin"].as_str() != Some(expected_plugin)
            || json["connection_id"].as_str() != Some(expected_conn))
    {
        return Err(ProxyError::InvalidResponse(
            "relay ticket missing expected scope echo",
        ));
    }
    if socket == "plugin"
        && let Some(expected_plugin) = plugin
        && let Some(echoed) = json["plugin"].as_str()
        && echoed != expected_plugin
    {
        return Err(ProxyError::InvalidResponse("plugin ticket scope mismatch"));
    }
    Ok(ScopedWsTicket::Issued(ticket))
}

pub(super) fn require_ticket(outcome: ScopedWsTicket) -> Result<String, ProxyError> {
    match outcome {
        ScopedWsTicket::Issued(ticket) => Ok(ticket),
        ScopedWsTicket::Unavailable(code) => Err(ProxyError::HttpStatus(code)),
    }
}

fn trim_non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn is_valid_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !id.contains("..")
}

fn is_webapp_ticket_unavailable(resp: &ProxyResponse) -> bool {
    if resp.status == 405 {
        return true;
    }
    if resp.status != 404 {
        return false;
    }
    let detail = serde_json::from_slice::<serde_json::Value>(&resp.body)
        .ok()
        .and_then(|v| v["detail"].as_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    !detail.contains("profile")
}

fn parse_ticket_json(body: &[u8]) -> Result<(String, serde_json::Value), ProxyError> {
    let json: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| ProxyError::InvalidResponse("invalid ticket JSON"))?;
    let ticket = json["ticket"]
        .as_str()
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 256
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
        .map(str::to_owned)
        .ok_or(ProxyError::InvalidResponse("missing or invalid ticket"))?;
    Ok((ticket, json))
}
