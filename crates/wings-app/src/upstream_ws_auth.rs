//! Upstream WebSocket authentication dispatch and ticket lifecycle helpers for
//! [`GatewayPortalUpstream`].
//!
//! Keeps the loopback webview hop authenticated solely with single-use,
//! SHA-256-indexed 30-second tickets: raw gateway tokens are never returned to
//! the embedded webview or placed in loopback URLs/subprotocols. When a
//! non-OAuth gateway lacks WebSocket ticket support (`401`/`403`/`404`/`405`,
//! excluding missing-profile `404`), only `WsSocketKind::Gateway` mints a
//! local CSPRNG loopback ticket tagged [`UpstreamWsAuth::DirectSessionToken`]
//! and authenticates the proxy-to-upstream upgrade with the session token.

use super::{
    GatewayPortalUpstream, build_scoped_ticket_request, extract_plugin_path, map_proxy_error, pl,
    read_or, spawn_ws_bridge, strip_native_dial_query, validate_ws_ticket_target,
};
use std::sync::{RwLockReadGuard, atomic::Ordering};
use std::time::Instant;
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ScopedWsTicket};
use wings_protocol::ws_tunnel;
use wings_webview::embed::tickets::extract_display_ticket_from_query;
use wings_webview::embed::{
    UpstreamError, UpstreamWsTicket, WsSocketKind, WsTicketError, WsTicketTarget, WsTunnelHandle,
    WsUpstreamRequest,
};

/// Upstream authentication mode attached to a consumed loopback WS ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UpstreamWsAuth {
    /// Forward the upstream-minted ticket subprotocol only (never a session token).
    UpstreamTicket,
    /// Pass through a validated single-use `?display_ticket=` minted via
    /// `display.observe` RPC with no auth header or `Sec-WebSocket-Protocol`.
    DisplayQueryTicket,
    /// Strip loopback ticket subprotocols and authenticate with the non-OAuth session token.
    DirectSessionToken,
}

fn connection_unchanged(
    guard: &RwLockReadGuard<'_, Option<HttpProxyClient>>,
    up: &GatewayPortalUpstream,
    expected_epoch: u64,
    expected: &Connection,
) -> Result<(), UpstreamError> {
    fn key(c: &Connection) -> (&str, &str, bool, &str) {
        (&c.url, &c.token, c.oauth, &c.profile)
    }
    let same = |cur: &HttpProxyClient| key(cur.connection()) == key(expected);
    if up.connection_epoch.load(Ordering::Acquire) != expected_epoch
        || !guard.as_ref().is_some_and(same)
    {
        return Err(UpstreamError::Transport(
            "gateway connection changed while minting ticket".to_owned(),
        ));
    }
    Ok(())
}

/// Registers an externally minted upstream ticket after verifying the active
/// connection and epoch have not changed.
pub(super) fn register_upstream_ticket(
    up: &GatewayPortalUpstream,
    expected_epoch: u64,
    expected: &Connection,
    ticket: &str,
    target: WsTicketTarget,
) -> Result<(), UpstreamError> {
    let guard = read_or(&up.client);
    connection_unchanged(&guard, up, expected_epoch, expected)?;
    up.ws_tickets
        .register(ticket, target)
        .map_err(|err| UpstreamError::Transport(err.to_string()))
}

fn mint_direct_loopback_ticket(
    up: &GatewayPortalUpstream,
    expected_epoch: u64,
    expected: &Connection,
    target: WsTicketTarget,
) -> Result<String, UpstreamError> {
    let guard = read_or(&up.client);
    connection_unchanged(&guard, up, expected_epoch, expected)?;
    if expected.oauth || target.socket != WsSocketKind::Gateway {
        return Err(UpstreamError::Unauthorized(
            "direct websocket fallback requires a non-oauth gateway connection".to_owned(),
        ));
    }
    up.direct_ws_tickets
        .mint(target)
        .map(|minted| minted.token)
        .map_err(|err| UpstreamError::Transport(err.to_string()))
}

/// Consumes a single-use loopback ticket while holding the active client lock.
///
/// For [`WsSocketKind::Display`], the upstream ticket is minted via
/// `display.observe` RPC (not `/api/webapp/socket-ticket`) and passed through
/// as [`UpstreamWsAuth::DisplayQueryTicket`] after verifying an empty
/// `Sec-WebSocket-Protocol` list and a strict single `?display_ticket=` query
/// parameter (gated upstream of here by the embed server's strict loopback
/// `Origin` check); `direct_ws_tickets` and tickets bound to other sockets are
/// revoked and rejected.
pub(super) fn take_ws_session_with_auth(
    up: &GatewayPortalUpstream,
    req: &WsUpstreamRequest,
    on_locked: impl FnOnce(),
) -> Result<(HttpProxyClient, WsTicketTarget, UpstreamWsAuth), UpstreamError> {
    let guard = read_or(&up.client);
    let Some(client) = guard.clone() else {
        return Err(UpstreamError::Transport(
            "no active gateway connection".into(),
        ));
    };
    if req.socket == WsSocketKind::Display {
        if !req.protocols.is_empty() {
            return Err(UpstreamError::Forbidden(
                "display websocket forbids subprotocols".into(),
            ));
        }
        let ticket = match req.query.as_deref() {
            None | Some("") => {
                return Err(UpstreamError::Unauthorized(
                    "missing websocket ticket".into(),
                ));
            }
            Some(q) => extract_display_ticket_from_query(q).ok_or_else(|| {
                UpstreamError::InvalidRequest("invalid display websocket query".into())
            })?,
        };
        on_locked();
        let now = Instant::now();
        if !matches!(
            up.direct_ws_tickets.consume_at(ticket, now),
            Err(WsTicketError::InvalidOrReplayed)
        ) {
            return Err(UpstreamError::Unauthorized(
                "display websocket forbids direct session tickets".into(),
            ));
        }
        if up
            .ws_tickets
            .consume_at(ticket, now)
            .is_ok_and(|t| t.socket != WsSocketKind::Display)
        {
            return Err(UpstreamError::Unauthorized(
                "websocket ticket is bound to another socket".into(),
            ));
        }
        let target = WsTicketTarget {
            socket: WsSocketKind::Display,
            connection_id: String::new(),
            profile: String::new(),
            plugin_id: None,
            path: None,
        };
        return Ok((client, target, UpstreamWsAuth::DisplayQueryTicket));
    }
    let ticket = extract_ticket_protocol(req)
        .ok_or_else(|| UpstreamError::Unauthorized("missing websocket ticket".into()))?;
    on_locked();
    let now = Instant::now();
    if let Ok(target) = up.ws_tickets.consume_for(ticket, req.socket, now) {
        return Ok((client, target, UpstreamWsAuth::UpstreamTicket));
    }
    if let Ok(target) = up.direct_ws_tickets.consume_for(ticket, req.socket, now) {
        return Ok((client, target, UpstreamWsAuth::DirectSessionToken));
    }
    Err(UpstreamError::Unauthorized(
        "invalid or expired websocket ticket".into(),
    ))
}

/// Mints a scoped WebSocket ticket for `target`, falling back to a local CSPRNG
/// loopback ticket for non-OAuth gateway sockets when ticket minting returns a
/// fallback-eligible status (`401`/`403`/`404`/`405`, excluding missing-profile `404`).
///
/// Fails closed for [`WsSocketKind::Display`] (`6ecdb1f5:webapp.py:230-237` omits
/// `"display"`; tickets are obtained via the `display.observe` RPC).
pub(super) fn mint_ws_ticket(
    up: &GatewayPortalUpstream,
    target: &WsTicketTarget,
) -> Result<UpstreamWsTicket, UpstreamError> {
    if target.socket == WsSocketKind::Display {
        return Err(UpstreamError::InvalidRequest(
            "display websocket tickets must be obtained via display.observe RPC".to_owned(),
        ));
    }
    let fields = [
        Some(target.connection_id.as_str()),
        Some(target.profile.as_str()),
        target.plugin_id.as_deref(),
        target.path.as_deref(),
    ];
    if fields.into_iter().flatten().any(super::has_ctrl) {
        return Err(UpstreamError::InvalidRequest(
            "ticket target contains disallowed control characters".to_owned(),
        ));
    }
    if target.connection_id.trim().is_empty() || target.profile.trim().is_empty() {
        return Err(UpstreamError::InvalidRequest(
            "ticket target requires connection_id and profile".to_owned(),
        ));
    }
    let (client, epoch) = {
        let guard = read_or(&up.client);
        let Some(client) = guard.clone() else {
            return Err(UpstreamError::Transport(
                "no active gateway connection".to_owned(),
            ));
        };
        (client, up.connection_epoch.load(Ordering::Acquire))
    };
    let (norm, extra) = pl::normalize_plugin_ticket_target(target)?;
    let scoped = build_scoped_ticket_request(&norm);
    let ticket = match client
        .mint_scoped_ws_ticket_outcome(&scoped)
        .map_err(map_proxy_error)?
    {
        ScopedWsTicket::Issued(upstream_ticket) => {
            register_upstream_ticket(
                up,
                epoch,
                client.connection(),
                &upstream_ticket,
                norm.clone(),
            )?;
            upstream_ticket
        }
        ScopedWsTicket::Unavailable(_)
            if !client.connection().oauth && norm.socket == WsSocketKind::Gateway =>
        {
            mint_direct_loopback_ticket(up, epoch, client.connection(), norm.clone())?
        }
        ScopedWsTicket::Unavailable(code) => {
            return Err(map_proxy_error(ProxyError::HttpStatus(code)));
        }
    };
    let ws_url = pl::plugin_ticket_ws_url(&norm, extra.as_deref())
        .unwrap_or_else(|| format_ws_ticket_url(target.socket, &ticket));
    Ok(UpstreamWsTicket {
        ws_url,
        protocols: vec![
            target.socket.public_protocol().to_owned(),
            format!("{}{ticket}", target.socket.ticket_protocol_prefix()),
        ],
    })
}

/// Opens an upstream WebSocket tunnel for a previously minted loopback ticket.
pub(super) fn open_ws(
    up: &GatewayPortalUpstream,
    req: &WsUpstreamRequest,
) -> Result<WsTunnelHandle, UpstreamError> {
    let (client, target, auth) = take_ws_session_with_auth(up, req, || {})?;
    let is_pl = matches!(req.socket, WsSocketKind::Plugin | WsSocketKind::Relay);
    let fq = req.query.as_deref().and_then(strip_native_dial_query);
    let pp = if is_pl {
        extract_plugin_path(fq.as_deref())?
    } else {
        None
    };
    validate_ws_ticket_target(&target, fq.as_deref(), pp.as_deref())?;
    let path = ws_tunnel::resolve_socket_path(req.socket.as_str(), pp.as_deref())
        .map_err(|err| UpstreamError::InvalidRequest(err.to_string()))?;
    let uq = pl::upstream_plugin_query(is_pl, fq);
    let stream = match auth {
        UpstreamWsAuth::UpstreamTicket => ws_tunnel::open_upstream_ws_with_ticket_only(
            client.connection(),
            &path,
            uq.as_deref(),
            &req.protocols,
        )
        .map_err(map_proxy_error)?,
        UpstreamWsAuth::DisplayQueryTicket => {
            if req.socket != WsSocketKind::Display || !req.protocols.is_empty() {
                return Err(UpstreamError::Forbidden(
                    "display websocket requires display socket and no subprotocols".to_owned(),
                ));
            }
            ws_tunnel::open_upstream_ws_with_display_ticket(
                client.connection(),
                &path,
                uq.as_deref(),
            )
            .map_err(map_proxy_error)?
        }
        UpstreamWsAuth::DirectSessionToken => {
            if client.connection().oauth || req.socket != WsSocketKind::Gateway {
                return Err(UpstreamError::Unauthorized(
                    "direct websocket fallback requires a non-oauth gateway connection".to_owned(),
                ));
            }
            ws_tunnel::format_protocols_header(&req.protocols).map_err(map_proxy_error)?;
            // Token-mode `/api/ws` on `6ecdb1f5` (`web_server_chat.py`) never sets
            // `_hermes_ws_subprotocol` and omits `Sec-WebSocket-Protocol` on 101;
            // the WS client rejects an omitted header when one was offered, so
            // omit it upstream (matching `transport/connection.rs`) and reflect the
            // offered public protocol back to the loopback browser hop below.
            let mut s = ws_tunnel::open_upstream_ws_with_token(
                client.connection(),
                &path,
                uq.as_deref(),
                &[],
            )
            .map_err(map_proxy_error)?;
            let public = req.socket.public_protocol();
            if s.selected_protocol.is_none() && req.protocols.iter().any(|p| p == public) {
                s.selected_protocol = Some(public.to_owned());
            }
            s
        }
    };
    let (handle, _threads) = spawn_ws_bridge(stream)?;
    Ok(handle)
}

/// Extracts the single non-empty ticket token from `req.protocols`.
pub(super) fn extract_ticket_protocol(req: &WsUpstreamRequest) -> Option<&str> {
    if wings_webview::embed::tickets::has_device_worker_protocol(&req.protocols) {
        return None;
    }
    let prefix = req.socket.ticket_protocol_prefix();
    let mut matches = req.protocols.iter().filter_map(|p| p.strip_prefix(prefix));
    let first = matches.next().filter(|tok| !tok.trim().is_empty())?;
    matches.next().is_none().then_some(first)
}

/// Formats the loopback `/__wings_ws/<socket>` launch URL for a minted ticket.
pub(super) fn format_ws_ticket_url(socket: WsSocketKind, ticket: &str) -> String {
    match socket {
        WsSocketKind::Gateway => format!("/__wings_ws/gateway?native_dial=1&ticket={ticket}"),
        other => format!("/__wings_ws/{}", other.as_str()),
    }
}

#[cfg(test)]
mod w81_wire3_tests {
    use super::*;
    use crate::install_test_guards;
    use wings_protocol::http_proxy::{MAX_PROXY_BODY_BYTES, MAX_TRANSFER_PROXY_BODY_BYTES};
    use wings_webview::embed::PortalUpstream;

    #[test]
    fn upstream_api_request_returns_local_only_404_on_remote_experiments_evaluate() {
        install_test_guards();
        let up = GatewayPortalUpstream::offline();
        up.set_connection(Some(Connection {
            url: "https://remote.example:8443".into(),
            ..Default::default()
        }));
        let headers = vec![("X-Hermes-Connection-Id".into(), "local".into())];
        let resp = up
            .api_request(
                "POST",
                "/api/webapp/experiments/evaluate",
                None,
                &headers,
                b"{}",
            )
            .expect("local_only 404 without transport");
        assert_eq!(resp.status, 404);
        assert_eq!(resp.body, br#"{"code":"local_only"}"#);

        up.set_connection(Some(Connection {
            url: "http://127.0.0.1:1".into(),
            ..Default::default()
        }));
        let local_res = up.api_request(
            "POST",
            "/api/webapp/experiments/evaluate",
            None,
            &headers,
            b"{}",
        );
        assert!(matches!(local_res, Err(UpstreamError::Transport(_))));
    }

    #[test]
    fn upstream_exposes_plugin_source_tickets_and_transfer_body_cap() {
        install_test_guards();
        let up = GatewayPortalUpstream::offline();
        let store = up.plugin_source_tickets().expect("plugin source store");
        let ticket = store
            .mint(std::env::temp_dir().join("plugin.js"), 16)
            .expect("mint ticket");
        assert!(store.consume(&ticket).is_ok());

        let mid = vec![0u8; MAX_PROXY_BODY_BYTES + 1];
        assert!(matches!(
            up.api_request("POST", "/api/chat", None, &[], &mid),
            Err(UpstreamError::InvalidRequest(_))
        ));
        assert!(matches!(
            up.api_request("POST", "/api/ops/transfer/upload", None, &[], &mid),
            Err(UpstreamError::Transport(_))
        ));
        let over = vec![0u8; MAX_TRANSFER_PROXY_BODY_BYTES + 1];
        assert!(matches!(
            up.api_request("POST", "/api/ops/transfer/upload", None, &[], &over),
            Err(UpstreamError::InvalidRequest(_))
        ));
    }

    #[test]
    fn upstream_relay_open_ws_extracts_path_validates_scope_and_stays_ticket_only() {
        install_test_guards();
        let up = GatewayPortalUpstream::offline();
        up.set_connection(Some(Connection {
            url: "http://127.0.0.1:1".into(),
            ..Default::default()
        }));
        let target = WsTicketTarget {
            socket: WsSocketKind::Relay,
            connection_id: "remote-1".into(),
            profile: "atlas".into(),
            plugin_id: Some("kanban".into()),
            path: Some("/api/relay/remote-1/api/plugins/kanban/ws".into()),
        };
        let (norm, extra) = pl::normalize_plugin_ticket_target(&target).unwrap();
        let url = pl::plugin_ticket_ws_url(&norm, extra.as_deref()).unwrap();
        let query = url.split_once('?').unwrap().1.to_owned();

        up.ws_tickets
            .register("tkt-relay-ok", norm.clone())
            .unwrap();
        let ok_req = WsUpstreamRequest {
            socket: WsSocketKind::Relay,
            query: Some(query),
            protocols: vec![
                "hermes-plugin-v1".into(),
                "hermes-plugin-ticket.tkt-relay-ok".into(),
            ],
        };
        assert!(matches!(
            up.open_ws(&ok_req),
            Err(UpstreamError::Transport(_))
        ));

        up.ws_tickets
            .register("tkt-relay-bad", norm.clone())
            .unwrap();
        let bad_req = WsUpstreamRequest {
            socket: WsSocketKind::Relay,
            query: Some(
                "path=%2Fapi%2Frelay%2Fremote-1%2Fapi%2Fplugins%2Fother%2Fws&plugin_id=kanban&profile=atlas&connection_id=remote-1".into(),
            ),
            protocols: vec![
                "hermes-plugin-v1".into(),
                "hermes-plugin-ticket.tkt-relay-bad".into(),
            ],
        };
        assert!(matches!(
            up.open_ws(&bad_req),
            Err(UpstreamError::Forbidden(_))
        ));

        up.direct_ws_tickets.register("tkt-direct", norm).unwrap();
        let direct_req = WsUpstreamRequest {
            socket: WsSocketKind::Relay,
            query: Some(
                "path=%2Fapi%2Frelay%2Fremote-1%2Fapi%2Fplugins%2Fkanban%2Fws&plugin_id=kanban&profile=atlas&connection_id=remote-1".into(),
            ),
            protocols: vec![
                "hermes-plugin-v1".into(),
                "hermes-plugin-ticket.tkt-direct".into(),
            ],
        };
        assert!(matches!(
            up.open_ws(&direct_req),
            Err(UpstreamError::Unauthorized(_))
        ));
    }

    fn display_target(conn: &str, profile: &str) -> WsTicketTarget {
        WsTicketTarget {
            socket: WsSocketKind::Display,
            connection_id: conn.into(),
            profile: profile.into(),
            plugin_id: None,
            path: None,
        }
    }

    #[test]
    fn upstream_display_ws_validates_scope_and_uses_display_query_ticket() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        install_test_guards();
        let target = display_target("local", "atlas");
        let scoped = build_scoped_ticket_request(&target);
        assert_eq!(scoped.socket, "display");
        assert_eq!(scoped.profile.as_deref(), Some("atlas"));
        assert_eq!(scoped.connection_id, None);
        assert_eq!(scoped.plugin, None);
        assert_eq!(
            format_ws_ticket_url(WsSocketKind::Display, "secret-tkt"),
            "/__wings_ws/display"
        );

        // Fails closed even when offline (6ecdb1f5:webapp.py:230-237 omits "display").
        let up = GatewayPortalUpstream::offline();
        assert!(matches!(
            up.mint_ws_ticket(&target),
            Err(UpstreamError::InvalidRequest(_))
        ));
        let conn = Connection {
            url: "http://127.0.0.1:1".into(),
            token: "session-secret".into(),
            ..Default::default()
        };
        up.set_connection(Some(conn.clone()));
        assert!(matches!(
            up.mint_ws_ticket(&target),
            Err(UpstreamError::InvalidRequest(_))
        ));
        let epoch = up.connection_epoch.load(Ordering::Acquire);
        assert!(matches!(
            mint_direct_loopback_ticket(&up, epoch, &conn, target.clone()),
            Err(UpstreamError::Unauthorized(_))
        ));
        assert!(up.direct_ws_tickets.is_empty());

        let mk_req = |query: Option<&str>| WsUpstreamRequest {
            socket: WsSocketKind::Display,
            query: query.map(str::to_owned),
            protocols: Vec::new(),
        };
        for missing in [None, Some("")] {
            assert!(matches!(
                up.open_ws(&mk_req(missing)),
                Err(UpstreamError::Unauthorized(_))
            ));
        }
        for bad_protos in [
            vec!["hermes-gateway-v1".into()],
            vec![
                "hermes-gateway-v1".into(),
                "hermes-gateway-ticket.d-sub".into(),
            ],
        ] {
            assert!(matches!(
                up.open_ws(&WsUpstreamRequest {
                    socket: WsSocketKind::Display,
                    query: Some("display_ticket=rfb_ok-1".into()),
                    protocols: bad_protos,
                }),
                Err(UpstreamError::Forbidden(_))
            ));
        }
        let over = format!("display_ticket={}", "a".repeat(257));
        for bad_q in [
            "profile=other",
            "connection_id=other",
            "foo=bar",
            "display_ticket=",
            "display_ticket=a&display_ticket=b",
            "display_ticket=a&token=x",
            over.as_str(),
        ] {
            assert!(
                matches!(
                    up.open_ws(&mk_req(Some(bad_q))),
                    Err(UpstreamError::InvalidRequest(_))
                ),
                "bad_q={bad_q:?}"
            );
        }
        up.ws_tickets
            .register(
                "d-gw",
                WsTicketTarget {
                    socket: WsSocketKind::Gateway,
                    ..target.clone()
                },
            )
            .unwrap();
        assert!(matches!(
            up.open_ws(&mk_req(Some("display_ticket=d-gw"))),
            Err(UpstreamError::Unauthorized(_))
        ));
        up.direct_ws_tickets.register("d-direct", target).unwrap();
        assert!(matches!(
            up.open_ws(&mk_req(Some("display_ticket=d-direct"))),
            Err(UpstreamError::Unauthorized(_))
        ));
        assert!(up.ws_tickets.is_empty() && up.direct_ws_tickets.is_empty());

        // `display.observe` tickets are not in local `ws_tickets` and pass through as
        // `DisplayQueryTicket` with no Authorization, session token, or subprotocol.
        let (_, resolved, auth) =
            take_ws_session_with_auth(&up, &mk_req(Some("display_ticket=rfb_obs-1")), || {})
                .unwrap();
        assert_eq!(resolved.socket, WsSocketKind::Display);
        assert_eq!(auth, UpstreamWsAuth::DisplayQueryTicket);
        let max_q = format!("display_ticket={}", "a".repeat(256));
        assert!(matches!(
            up.open_ws(&mk_req(Some(&max_q))),
            Err(UpstreamError::Transport(_))
        ));

        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = ln.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let mut reqs = Vec::new();
            for _ in 0..2 {
                let (mut s, _) = ln.accept().unwrap();
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap();
                reqs.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
            }
            reqs
        });
        for oauth in [false, true] {
            up.set_connection(Some(Connection {
                url: format!("http://{addr}"),
                token: "never-leak-token".into(),
                oauth,
                ..Default::default()
            }));
            assert!(matches!(
                up.open_ws(&mk_req(Some("display_ticket=rfb_obs-1"))),
                Err(UpstreamError::Forbidden(_))
            ));
        }
        for raw in srv.join().unwrap() {
            assert!(
                raw.starts_with("GET /api/display/ws?display_ticket=rfb_obs-1 HTTP/1.1\r\n"),
                "raw={raw:?}"
            );
            let lower = raw.to_ascii_lowercase();
            for forbidden in [
                "authorization:",
                "x-hermes-session-token:",
                "sec-websocket-protocol:",
                "origin:",
                "never-leak-token",
            ] {
                assert!(!lower.contains(forbidden), "leaked {forbidden} in {raw:?}");
            }
        }
    }
}
