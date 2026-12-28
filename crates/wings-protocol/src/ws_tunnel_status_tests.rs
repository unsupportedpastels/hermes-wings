use super::*;
use tokio_tungstenite::tungstenite::http::Response;

fn http_err(code: u16) -> WsError {
    WsError::Http(Box::new(
        Response::builder().status(code).body(None).unwrap(),
    ))
}

#[test]
fn map_ws_error_classifies_304_as_http_status_and_302_as_redirect() {
    assert_eq!(map_ws_error(http_err(304)), ProxyError::HttpStatus(304));
    assert_eq!(
        map_ws_error(http_err(302)),
        ProxyError::RedirectBlocked(302)
    );
    assert_eq!(
        map_ws_error(http_err(307)),
        ProxyError::RedirectBlocked(307)
    );
    assert_eq!(map_ws_error(http_err(502)), ProxyError::HttpStatus(502));
}

#[tokio::test]
async fn ticket_only_and_oauth_ws_strip_stale_runtime_auth_headers() {
    use crate::credentials::{
        StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
    };
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response as WsResp};
    deny_os_keychain();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers: vec![
                ("CF-Access-Client-Id".into(), "cid-ws".into()),
                ("Authorization".into(), format!("{} stale-ws", "Bearer")),
                ("X-Hermes-Session-Token".into(), "stale-ws-sess".into()),
                ("Proxy-Connection".into(), "keep-alive".into()),
                ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
                ("Sec-Fetch-Site".into(), "same-origin".into()),
                ("X-Hermes-Profile".into(), "spoof".into()),
            ],
            ..Default::default()
        },
    );
    let srv = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..2 {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut captured = Vec::new();
            let mut ws = accept_hdr_async(tcp, |req: &Request, mut resp: WsResp| {
                for (k, v) in req.headers() {
                    captured.push((k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()));
                }
                resp.headers_mut().insert(
                    SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static("hermes-gateway-v1"),
                );
                Ok(resp)
            })
            .await
            .unwrap();
            seen.push(captured);
            let _ = ws.close(None).await;
        }
        seen
    });
    let ticket_conn = Connection {
        url: base.clone(),
        token: "unused-tok".into(),
        ..Default::default()
    };
    let _ = open_upstream_ws_async_with_ticket_only(
        &ticket_conn,
        "/api/ws",
        None,
        &[
            "hermes-gateway-v1".into(),
            "hermes-gateway-ticket.tkt1".into(),
        ],
    )
    .await
    .unwrap();
    let oauth_conn = Connection {
        url: base.clone(),
        token: "live-oauth-ws".into(),
        oauth: true,
        ..Default::default()
    };
    let _ = open_upstream_ws_async(&oauth_conn, "/api/ws", None, &["hermes-gateway-v1".into()])
        .await
        .unwrap();
    clear_runtime_record(&base);
    let seen = srv.await.unwrap();
    let has = |idx: usize, k: &str, v: &str| seen[idx].iter().any(|(hk, hv)| hk == k && hv == v);
    let has_key = |idx: usize, k: &str| seen[idx].iter().any(|(hk, _)| hk == k);
    assert!(has(0, "cf-access-client-id", "cid-ws"));
    assert!(!has_key(0, "authorization"));
    assert!(!has_key(0, "x-hermes-session-token"));
    assert!(!has_key(0, "proxy-connection"));
    assert!(!has_key(0, "proxy-authorization"));
    assert!(!has_key(0, "sec-fetch-site"));
    assert!(!has_key(0, "x-hermes-profile"));
    assert!(has(1, "cf-access-client-id", "cid-ws"));
    assert!(!has_key(1, "x-hermes-session-token"));
    assert!(has(
        1,
        "authorization",
        &format!("{} live-oauth-ws", "Bearer")
    ));
}

#[test]
fn display_socket_path_query_and_ticket_only_guards() {
    let dp = resolve_socket_path("display", None).unwrap();
    assert_eq!(dp, "/api/display/ws");
    for bad in ["", "/api/display/ws", "/api/ws", "/../etc/passwd"] {
        assert!(matches!(
            resolve_socket_path("display", Some(bad)),
            Err(ProxyError::InvalidPath(_))
        ));
    }
    for bad in ["/api/display/ws", "Display", "display/"] {
        assert!(matches!(
            resolve_socket_path(bad, None),
            Err(ProxyError::InvalidPath(_))
        ));
    }
    assert!(resolve_socket_path("plugin", Some(&dp)).is_err());
    assert!(resolve_socket_path("relay", Some("/api/relay/c1/api/display/ws")).is_err());
    for cid in ["local", "LOCAL", "Local", "lOcAl"] {
        assert!(
            matches!(
                resolve_socket_path("relay", Some(&format!("/api/relay/{cid}/api/plugins/k/ws"))),
                Err(ProxyError::InvalidPath(_))
            ),
            "cid={cid}"
        );
    }
    assert_eq!(
        resolve_socket_path("relay", Some("/api/relay/remote-1/api/plugins/k/ws")).unwrap(),
        "/api/relay/remote-1/api/plugins/k/ws"
    );

    let remote = Connection {
        url: "https://gateway.example/hermes/api/ws".into(),
        ..Default::default()
    };
    assert_eq!(
        build_ws_url(&remote, &dp, Some("display_ticket=ab_1-Z"))
            .unwrap()
            .as_str(),
        "wss://gateway.example/hermes/api/display/ws?display_ticket=ab_1-Z"
    );
    for q in [
        "profile=x",
        "connection_id=c",
        "token=s",
        "ticket=s",
        "relay_ticket=s",
        "display_ticket=",
        "display_ticket=a&b=1",
        "display_ticket=../x",
        "display_ticket=a\r\nb",
        "display_ticket=a\0b",
        "foo=bar",
    ] {
        assert!(
            matches!(
                build_ws_url(&remote, &dp, Some(q)),
                Err(ProxyError::InvalidRequest(_))
            ),
            "query={q:?}"
        );
    }

    let local = Connection {
        url: "http://127.0.0.1:1".into(),
        token: "session-tok".into(),
        ..Default::default()
    };
    assert!(matches!(
        build_ws_url(&remote, &dp, None),
        Err(ProxyError::InvalidRequest(_))
    ));
    assert!(matches!(
        build_ws_url(&remote, &dp, Some("")),
        Err(ProxyError::InvalidRequest(_))
    ));
    let max_q = format!("display_ticket={}", "a".repeat(256));
    assert!(build_ws_url(&remote, &dp, Some(&max_q)).is_ok());
    let over_q = format!("display_ticket={}", "a".repeat(257));
    assert!(matches!(
        build_ws_url(&remote, &dp, Some(&over_q)),
        Err(ProxyError::InvalidRequest(_))
    ));
    assert!(!display::is_display_ws_path("/api/ws?next=/api/display/ws"));
    assert!(!display::is_display_ws_path("/api/plugins/display/ws"));
    assert!(!display::is_display_ws_path("/api/display/ws2"));
    let aliases = [
        "/api/display/ws/",
        "/API/DISPLAY/WS",
        "/api/./display/ws",
        "/api//display/ws",
        "/api/display//ws",
        "/api/foo/../display/ws",
        "/api/display\\ws",
        "/api/display%2fws",
        "/api/display%2Fws",
        "/api/display%5cws",
        "/api/display%5Cws",
        "/api/%2e/display/ws",
        "/api/%2E/display/ws",
        "/api/display/%77s",
        "/api/%64isplay/ws",
        "/api/display%252fws",
        "/api/display/ws%00",
        "/api/display%00/ws",
        "/api/display/ws%3fx=1",
        "/api/display/ws%23frag",
        "/api/display/ws?x=1",
    ];
    for p in aliases {
        assert!(display::is_display_ws_path(p), "alias={p:?}");
        assert!(
            build_ws_url(&remote, p, Some("display_ticket=ok")).is_err(),
            "build_ws_url alias={p:?}"
        );
        assert!(
            matches!(
                open_upstream_ws_with_token(&local, p, Some("display_ticket=ok"), &[]),
                Err(ProxyError::InvalidRequest(_))
            ),
            "token alias={p:?}"
        );
        assert!(
            matches!(
                open_upstream_ws(&local, p, Some("display_ticket=ok"), &[]),
                Err(ProxyError::InvalidRequest(_))
            ),
            "ticket_or_header alias={p:?}"
        );
        assert!(
            matches!(
                open_upstream_ws_with_ticket_only(&local, p, Some("display_ticket=ok"), &[]),
                Err(ProxyError::InvalidRequest(_))
            ),
            "ticket_only alias={p:?}"
        );
        assert!(
            open_upstream_ws_with_display_ticket(&local, p, Some("display_ticket=ok")).is_err(),
            "display_ticket alias={p:?}"
        );
    }
    let deep = format!("/api/display%{}2fws", "25".repeat(9));
    assert!(display::is_display_ws_path(&deep));
    let tkt_protos = vec![
        "hermes-gateway-v1".into(),
        "hermes-gateway-ticket.dt1".into(),
    ];
    for protos in [vec![], tkt_protos.clone()] {
        assert!(matches!(
            open_upstream_ws_with_token(&local, &dp, Some("display_ticket=ok"), &protos),
            Err(ProxyError::InvalidRequest(_))
        ));
        assert!(matches!(
            open_upstream_ws(&local, &dp, Some("display_ticket=ok"), &protos),
            Err(ProxyError::InvalidRequest(_))
        ));
        assert!(matches!(
            open_upstream_ws_with_ticket_only(&local, &dp, Some("display_ticket=ok"), &protos),
            Err(ProxyError::InvalidRequest(_))
        ));
    }
    for non_display in [
        "/api/ws",
        "/api/plugins/k/ws",
        "/api/relay/c1/api/display/ws",
    ] {
        assert!(
            matches!(
                open_upstream_ws_with_display_ticket(
                    &local,
                    non_display,
                    Some("display_ticket=ok")
                ),
                Err(ProxyError::InvalidRequest(_))
            ),
            "non_display={non_display}"
        );
    }
    assert!(matches!(
        open_upstream_ws_with_display_ticket(&local, &dp, None),
        Err(ProxyError::InvalidRequest(_))
    ));
    assert!(matches!(
        open_upstream_ws_with_display_ticket(
            &local,
            &dp,
            Some("display_ticket=a&display_ticket=b")
        ),
        Err(ProxyError::InvalidRequest(_))
    ));
    for bad_proto in [
        vec![],
        vec!["hermes-gateway-v1".into()],
        vec!["hermes-gateway-ticket.".into()],
    ] {
        assert!(matches!(
            open_upstream_ws_with_ticket_only(&local, &dp, None, &bad_proto),
            Err(ProxyError::InvalidRequest(_))
        ));
        assert!(matches!(
            open_upstream_ws_with_ticket_only(&local, "/api/ws", None, &bad_proto),
            Err(ProxyError::InvalidRequest(_))
        ));
    }
}

#[tokio::test]
async fn display_query_ticket_omits_auth_subprotocol_and_propagates_close_codes() {
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response as WsResp};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let codes = [
        (4000u16, "control-taken"),
        (4001, "desktop-gone"),
        (4401, "bad-ticket"),
    ];
    let srv = tokio::spawn(async move {
        let mut seen = Vec::new();
        for (code, reason) in codes {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut info = (String::new(), Vec::new());
            // Matches `6ecdb1f5:display.py:86`: bare `ws.accept()` with no subprotocol header.
            let mut ws = accept_hdr_async(tcp, |req: &Request, resp: WsResp| {
                info.0 = req.uri().to_string();
                info.1 = req
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
                    .collect();
                Ok(resp)
            })
            .await
            .unwrap();
            let _ = ws
                .close(Some(CloseFrame {
                    code: code.into(),
                    reason: reason.into(),
                }))
                .await;
            let _ = ws.next().await;
            seen.push(info);
        }
        seen
    });
    let conn = Connection {
        url: base,
        token: "never-send-session".into(),
        ..Default::default()
    };
    assert!(matches!(
        open_upstream_ws_async(
            &conn,
            "/api/display/ws",
            Some("display_ticket=rfb_1-A"),
            &[]
        )
        .await,
        Err(ProxyError::InvalidRequest(_))
    ));
    assert!(matches!(
        open_upstream_ws_async_with_ticket_only(
            &conn,
            "/api/display/ws",
            Some("display_ticket=rfb_1-A"),
            &["hermes-gateway-ticket.dt1".into()],
        )
        .await,
        Err(ProxyError::InvalidRequest(_))
    ));
    assert!(matches!(
        open_upstream_ws_inner(
            &conn,
            "/api/display/ws",
            Some("display_ticket=rfb_1-A"),
            &["hermes-gateway-v1".into()],
            WsAuthMode::DisplayQueryTicket,
        )
        .await,
        Err(ProxyError::InvalidRequest(_))
    ));
    for (idx, (code, reason)) in codes.into_iter().enumerate() {
        let mut dial_conn = conn.clone();
        dial_conn.oauth = idx == 2;
        let stream = open_upstream_ws_async_with_display_ticket(
            &dial_conn,
            "/api/display/ws",
            Some("display_ticket=rfb_1-A"),
        )
        .await
        .unwrap();
        assert_eq!(stream.selected_protocol, None);
        let msg = tokio::task::spawn_blocking(move || {
            stream.inbound.recv_timeout(Duration::from_secs(2))
        })
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(msg, WsMessage::Close(Some((code, reason.to_owned()))));
    }
    let seen = srv.await.unwrap();
    assert_eq!(seen.len(), 3);
    for (uri, hdrs) in seen {
        assert_eq!(uri, "/api/display/ws?display_ticket=rfb_1-A");
        assert!(!uri.contains("never-send-session"));
        for forbidden in [
            "authorization",
            "x-hermes-session-token",
            "origin",
            "sec-websocket-protocol",
        ] {
            assert!(!hdrs.iter().any(|(k, _)| k == forbidden), "got {forbidden}");
        }
    }
}
