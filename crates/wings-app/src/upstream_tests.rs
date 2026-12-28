use super::*;
use crate::install_test_guards;

const PATIENCE: Duration = Duration::from_secs(15);
#[test]
fn offline_open_ws_returns_transport_error_without_network() {
    install_test_guards();
    let upstream = GatewayPortalUpstream::offline();
    let req = WsUpstreamRequest {
        socket: WsSocketKind::Gateway,
        query: None,
        protocols: vec!["hermes-gateway-v1".to_owned()],
    };
    assert!(matches!(
        upstream.open_ws(&req),
        Err(UpstreamError::Transport(_))
    ));
    let dyn_upstream: Arc<dyn PortalUpstream> = Arc::new(upstream);
    assert!(matches!(
        dyn_upstream.open_ws(&req),
        Err(UpstreamError::Transport(_))
    ));
}
#[test]
fn frame_conversion_round_trips_all_variants() {
    install_test_guards();
    let cases = [
        WsFrame::Text("hello".to_owned()),
        WsFrame::Binary(vec![0, 1, 2, 255]),
        WsFrame::Ping(vec![9, 8]),
        WsFrame::Pong(vec![7, 6]),
        WsFrame::Close(Some((1000, "bye".to_owned()))),
        WsFrame::Close(None),
    ];
    for frame in cases {
        let round_tripped = ws_message_to_frame(frame_to_ws_message(frame.clone()));
        assert_eq!(round_tripped, frame);
    }
}
#[test]
fn resolve_socket_path_maps_gateway_and_rejects_traversal() {
    install_test_guards();
    assert_eq!(
        ws_tunnel::resolve_socket_path("gateway", None).unwrap(),
        "/api/ws"
    );
    assert_eq!(
        ws_tunnel::resolve_socket_path("plugin", Some("/api/plugins/kanban/ws")).unwrap(),
        "/api/plugins/kanban/ws"
    );
    assert!(ws_tunnel::resolve_socket_path("plugin", Some("/../etc/passwd")).is_err());
    assert!(ws_tunnel::resolve_socket_path("plugin", Some("/api/plugins/../etc/passwd")).is_err());
    assert!(ws_tunnel::resolve_socket_path("/../etc/passwd", None).is_err());
    assert_eq!(
        extract_plugin_path(Some("foo=1&path=%2Fapi%2Fplugins%2Fkanban%2Fws")).unwrap(),
        Some("/api/plugins/kanban/ws".to_owned())
    );
    let decoded_traversal = extract_plugin_path(Some("path=%2F..%2Fetc%2Fpasswd"))
        .unwrap()
        .unwrap();
    assert!(ws_tunnel::resolve_socket_path("plugin", Some(&decoded_traversal)).is_err());
    let double_encoded = extract_plugin_path(Some("path=%2Fapi%2Fplugins%2F%252e%252e%2Fws"))
        .unwrap()
        .unwrap();
    assert!(ws_tunnel::resolve_socket_path("plugin", Some(&double_encoded)).is_err());
    assert!(matches!(
        extract_plugin_path(Some("path=%ZZ")),
        Err(UpstreamError::InvalidRequest(_))
    ));
    assert!(matches!(
        extract_plugin_path(Some("path=/api/plugins/a&path=/api/plugins/b")),
        Err(UpstreamError::InvalidRequest(_))
    ));
    let upstream = GatewayPortalUpstream::offline();
    upstream.set_connection(Some(test_conn(1)));
    upstream
        .ws_tickets
        .register("tok-bad-plugin", test_target(WsSocketKind::Plugin))
        .unwrap();
    let bad_plugin = test_req(
        WsSocketKind::Plugin,
        Some("path=/../etc/passwd"),
        &["hermes-plugin-v1", "hermes-plugin-ticket.tok-bad-plugin"],
    );
    assert!(matches!(
        upstream.open_ws(&bad_plugin),
        Err(UpstreamError::InvalidRequest(_))
    ));
    // Replaying the exact same ticket is rejected as Unauthorized before path validation.
    assert!(matches!(
        upstream.open_ws(&bad_plugin),
        Err(UpstreamError::Unauthorized(_))
    ));
}
#[test]
fn ws_bridge_relays_frames_and_exits_cleanly_on_close_or_drop() {
    install_test_guards();
    let (up_out_tx, up_out_rx) = mpsc::sync_channel(WS_BRIDGE_CAPACITY);
    let (up_in_tx, up_in_rx) = mpsc::sync_channel(WS_BRIDGE_CAPACITY);
    let stream = UpstreamWsStream {
        selected_protocol: Some("hermes-gateway-v1".to_owned()),
        outbound: up_out_tx,
        inbound: up_in_rx,
    };
    let (handle, [out_thread, in_thread]) = spawn_ws_bridge(stream).unwrap();
    let protocol = handle.selected_protocol.as_deref();
    assert_eq!(protocol, Some("hermes-gateway-v1"));
    handle
        .outbound
        .send(WsFrame::Text("ping".to_owned()))
        .unwrap();
    assert_eq!(
        up_out_rx.recv_timeout(PATIENCE).unwrap(),
        WsMessage::Text("ping".to_owned())
    );
    up_in_tx.send(Ok(WsMessage::Binary(vec![1, 2, 3]))).unwrap();
    assert_eq!(
        handle.inbound.recv_timeout(PATIENCE).unwrap(),
        Ok(WsFrame::Binary(vec![1, 2, 3]))
    );
    handle
        .outbound
        .send(WsFrame::Close(Some((1000, "bye".to_owned()))))
        .unwrap();
    assert_eq!(
        up_out_rx.recv_timeout(PATIENCE).unwrap(),
        WsMessage::Close(Some((1000, "bye".to_owned())))
    );
    out_thread.join().unwrap();
    in_thread.join().unwrap();
    let (up_out_tx, _up_out_rx) = mpsc::sync_channel(WS_BRIDGE_CAPACITY);
    let (up_in_tx, up_in_rx) = mpsc::sync_channel(WS_BRIDGE_CAPACITY);
    let stream = UpstreamWsStream {
        selected_protocol: None,
        outbound: up_out_tx,
        inbound: up_in_rx,
    };
    let (handle, [out_thread, in_thread]) = spawn_ws_bridge(stream).unwrap();
    up_in_tx.send(Err(ProxyError::HttpStatus(401))).unwrap();
    assert!(matches!(
        handle.inbound.recv_timeout(PATIENCE).unwrap(),
        Err(UpstreamError::Unauthorized(_))
    ));
    out_thread.join().unwrap();
    in_thread.join().unwrap();
    drop(handle);
}
#[test]
fn strip_native_dial_query_and_ticket_url_formatting() {
    install_test_guards();
    assert_eq!(
        format_ws_ticket_url(WsSocketKind::Gateway, "once-ticket-1"),
        "/__wings_ws/gateway?native_dial=1&ticket=once-ticket-1"
    );
    assert_eq!(
        format_ws_ticket_url(WsSocketKind::Plugin, "once-ticket-1"),
        "/__wings_ws/plugin"
    );
    assert_eq!(
        format_ws_ticket_url(WsSocketKind::HostTerminal, "once-ticket-1"),
        "/__wings_ws/host-terminal"
    );
    assert_eq!(
        format_ws_ticket_url(WsSocketKind::SpeakStream, "once-ticket-1"),
        "/__wings_ws/speak-stream"
    );
    assert_eq!(
        format_ws_ticket_url(WsSocketKind::TranscribeStream, "once-ticket-1"),
        "/__wings_ws/transcribe-stream"
    );
    for (q, want) in [
        ("native_dial=1&profile=atlas", Some("profile=atlas")),
        ("native_dial=1", None),
        ("native_dial", None),
        (
            "native_dial=1&ticket=once-ticket-1&profile=atlas",
            Some("profile=atlas"),
        ),
        ("ticket=once-ticket-1", None),
        ("NATIVE_DIAL=1&TICKET=abc&a=1&b=2", Some("a=1&b=2")),
        ("", None),
        ("profile=atlas", Some("profile=atlas")),
        (
            "%74icket=x&%6eative_dial=1&profile=atlas",
            Some("profile=atlas"),
        ),
        ("%54ICKET=x&%4EATIVE_DIAL=1&t%69cket=y", None),
        ("ticket_id=1&a+b=2", Some("ticket_id=1&a+b=2")),
    ] {
        assert_eq!(strip_native_dial_query(q).as_deref(), want, "q={q}");
    }
}
fn test_conn(port: u16) -> Connection {
    Connection {
        url: format!("http://127.0.0.1:{port}"),
        ..Default::default()
    }
}
fn test_target(socket: WsSocketKind) -> WsTicketTarget {
    WsTicketTarget {
        socket,
        connection_id: "local".into(),
        profile: "default".into(),
        plugin_id: None,
        path: None,
    }
}
fn test_req(socket: WsSocketKind, q: Option<&str>, protos: &[&str]) -> WsUpstreamRequest {
    WsUpstreamRequest {
        socket,
        query: q.map(str::to_owned),
        protocols: protos.iter().map(|s| (*s).to_owned()).collect(),
    }
}
#[test]
fn open_ws_enforces_single_use_tickets_and_external_url_trims() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    let cloned = up.clone();
    up.set_connection(Some(test_conn(1)));
    let gw = WsSocketKind::Gateway;
    let is_unauth =
        |r: Result<WsTunnelHandle, UpstreamError>| matches!(r, Err(UpstreamError::Unauthorized(_)));
    for bad in [
        &[][..],
        &["hermes-gateway-ticket.forged"],
        &["hermes-gateway-ticket."],
    ] {
        assert!(is_unauth(up.open_ws(&test_req(gw, None, bad))));
    }
    up.ws_tickets.register("tok-gw", test_target(gw)).unwrap();
    let t = &["hermes-gateway-ticket.tok-gw"];
    assert!(is_unauth(cloned.open_ws(&test_req(
        WsSocketKind::HostTerminal,
        None,
        t
    ))));
    assert!(is_unauth(up.open_ws(&test_req(gw, None, t))));
    up.ws_tickets.register("tok-rot", test_target(gw)).unwrap();
    up.set_connection(Some(test_conn(2)));
    assert!(is_unauth(up.open_ws(&test_req(
        gw,
        None,
        &["hermes-gateway-ticket.tok-rot"]
    ))));
    assert!(open_external_url("  https://example.test/docs  ").is_ok());
    for bad in ["   ", " javascript:alert(1) "] {
        assert!(matches!(
            open_external_url(bad),
            Err(UpstreamError::Forbidden(_))
        ));
    }
    let ((outbound, _r), (_t, inbound)) = (mpsc::sync_channel(1), mpsc::sync_channel(1));
    let (handle, _) = spawn_ws_bridge(UpstreamWsStream {
        selected_protocol: None,
        outbound,
        inbound,
    })
    .unwrap();
    let full = (0..WS_BRIDGE_CAPACITY + 8).any(|_| {
        matches!(
            handle.outbound.try_send(WsFrame::Ping(vec![])),
            Err(mpsc::TrySendError::Full(_))
        )
    });
    assert!(full);
}
#[test]
fn build_proxy_request_forwards_only_allowlisted_headers_case_insensitively() {
    install_test_guards();
    let headers = vec![
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("x-hermes-profile".to_owned(), "research".to_owned()),
        ("X-HERMES-CONNECTION-ID".to_owned(), "remote-42".to_owned()),
        ("X-Evil".to_owned(), "nope".to_owned()),
        ("Cookie".to_owned(), "sid=secret".to_owned()),
        ("Authorization".to_owned(), "Bearer leaked".to_owned()),
    ];
    let req = build_proxy_request("post", "/api/items", Some("a=1"), &headers, b"{}");
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/api/items");
    assert_eq!(req.query.as_deref(), Some("a=1"));
    assert_eq!(req.content_type.as_deref(), Some("application/json"));
    assert_eq!(req.profile.as_deref(), Some("research"));
    assert_eq!(req.connection_id.as_deref(), Some("remote-42"));
    assert!(req.extra_headers.is_empty());
    assert_eq!(req.body, b"{}");
    let bad_headers = vec![
        (
            "X-Hermes-Profile".to_owned(),
            "bad\r\nX-Injected: 1".to_owned(),
        ),
        ("X-Hermes-Connection-Id".to_owned(), "x".repeat(257)),
    ];
    let bad_req = build_proxy_request("GET", "/api/items", None, &bad_headers, &[]);
    assert_eq!(bad_req.profile, None);
    assert_eq!(bad_req.connection_id, None);
}
#[test]
fn open_ws_pins_consumed_ticket_target_path_plugin_profile_and_connection() {
    install_test_guards();
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(test_conn(1)));
    let plugin_target = WsTicketTarget {
        socket: WsSocketKind::Plugin,
        connection_id: "conn-a".into(),
        profile: "atlas".into(),
        plugin_id: Some("alpha".into()),
        path: Some("/api/plugins/a/ws".into()),
    };
    let pl_protos = |tok: &str| {
        vec![
            "hermes-plugin-v1".into(),
            format!("hermes-plugin-ticket.{tok}"),
        ]
    };
    // Matching plugin path (including encoded path & native_dial) passes validation and reaches transport.
    up.ws_tickets
        .register("pl-ok", plugin_target.clone())
        .unwrap();
    let ok_req = WsUpstreamRequest {
        socket: WsSocketKind::Plugin,
        query: Some("native_dial=1&ticket=pl-ok&path=%2Fapi%2Fplugins%2Fa%2Fws&plugin_id=alpha&profile=atlas&connection_id=conn-a".into()),
        protocols: pl_protos("pl-ok"),
    };
    assert!(matches!(
        up.open_ws(&ok_req),
        Err(UpstreamError::Transport(_))
    ));
    // Differing path, missing path, case/encoded path key, and mismatched plugin_id return Forbidden.
    for (idx, q) in [
        Some("path=/api/plugins/b/ws"),
        Some("PATH=%2Fapi%2Fplugins%2Fb%2Fws"),
        Some("%70ath=/api/plugins/b/ws"),
        None,
        Some("plugin_id=alpha"),
        Some("path=/api/plugins/a/ws&plugin_id=beta"),
        Some("path=/api/plugins/a/ws&PLUGIN_ID=beta"),
        Some("path=/api/plugins/a/ws&%70lugin_id=%62eta"),
    ]
    .into_iter()
    .enumerate()
    {
        let tok = format!("pl-bad-{idx}");
        up.ws_tickets.register(&tok, plugin_target.clone()).unwrap();
        let req = WsUpstreamRequest {
            socket: WsSocketKind::Plugin,
            query: q.map(str::to_owned),
            protocols: pl_protos(&tok),
        };
        assert!(
            matches!(up.open_ws(&req), Err(UpstreamError::Forbidden(_))),
            "expected Forbidden for plugin query={q:?}"
        );
        // Failed target match consumes the ticket so replay cannot probe another path.
        let retry = WsUpstreamRequest {
            socket: WsSocketKind::Plugin,
            query: Some("path=/api/plugins/a/ws".into()),
            protocols: pl_protos(&tok),
        };
        assert!(matches!(
            up.open_ws(&retry),
            Err(UpstreamError::Unauthorized(_))
        ));
    }
    // Plugin ticket without a bound plugin_id rejects caller-supplied plugin_id.
    let no_pid_target = WsTicketTarget {
        plugin_id: None,
        ..plugin_target.clone()
    };
    up.ws_tickets.register("pl-nopid", no_pid_target).unwrap();
    assert!(matches!(
        up.open_ws(&test_req(
            WsSocketKind::Plugin,
            Some("path=/api/plugins/a/ws&plugin_id=alpha"),
            &["hermes-plugin-v1", "hermes-plugin-ticket.pl-nopid"],
        )),
        Err(UpstreamError::Forbidden(_))
    ));
    // Gateway ticket minted for profile=atlas & connection_id=conn-a enforces both on dial.
    let gw_target = WsTicketTarget {
        socket: WsSocketKind::Gateway,
        connection_id: "conn-a".into(),
        profile: "atlas".into(),
        plugin_id: None,
        path: None,
    };
    for (idx, q) in [
        Some("profile=hermes"),
        Some("PROFILE=hermes"),
        Some("%70rofile=hermes"),
        Some("profile=%68ermes"),
        Some("profile="),
        Some("connection_id=conn-b"),
        Some("CONNECTION_ID=conn-b"),
        Some("%63onnection_id=%63onn-b"),
        Some("profile=atlas&connection_id=conn-b"),
    ]
    .into_iter()
    .enumerate()
    {
        let tok = format!("gw-bad-{idx}");
        up.ws_tickets.register(&tok, gw_target.clone()).unwrap();
        let req = WsUpstreamRequest {
            socket: WsSocketKind::Gateway,
            query: q.map(str::to_owned),
            protocols: vec![
                "hermes-gateway-v1".into(),
                format!("hermes-gateway-ticket.{tok}"),
            ],
        };
        assert!(
            matches!(up.open_ws(&req), Err(UpstreamError::Forbidden(_))),
            "expected Forbidden for gateway query={q:?}"
        );
    }
    // Duplicate or malformed scope parameters fail closed as InvalidRequest.
    for (idx, q) in [
        "profile=atlas&profile=hermes",
        "profile=atlas&PROFILE=atlas",
        "connection_id=conn-a&CONNECTION_ID=conn-b",
        "profile=%ZZ",
        "connection_id=%ZZ",
    ]
    .into_iter()
    .enumerate()
    {
        let tok = format!("gw-inv-{idx}");
        up.ws_tickets.register(&tok, gw_target.clone()).unwrap();
        let req = WsUpstreamRequest {
            socket: WsSocketKind::Gateway,
            query: Some(q.to_owned()),
            protocols: vec![
                "hermes-gateway-v1".into(),
                format!("hermes-gateway-ticket.{tok}"),
            ],
        };
        assert!(
            matches!(up.open_ws(&req), Err(UpstreamError::InvalidRequest(_))),
            "expected InvalidRequest for gateway query={q}"
        );
    }
    // Matching profile/connection_id (or omitted query) succeeds past validation.
    for (idx, q) in [
        None,
        Some("profile=atlas"),
        Some("PROFILE=%61tlas&CONNECTION_ID=conn-a"),
    ]
    .into_iter()
    .enumerate()
    {
        let tok = format!("gw-ok-{idx}");
        up.ws_tickets.register(&tok, gw_target.clone()).unwrap();
        let req = WsUpstreamRequest {
            socket: WsSocketKind::Gateway,
            query: q.map(str::to_owned),
            protocols: vec![
                "hermes-gateway-v1".into(),
                format!("hermes-gateway-ticket.{tok}"),
            ],
        };
        assert!(
            matches!(up.open_ws(&req), Err(UpstreamError::Transport(_))),
            "expected Transport past validation for gateway query={q:?}"
        );
    }
}
#[test]
fn build_scoped_ticket_request_maps_all_sockets_and_scopes() {
    install_test_guards();
    for (socket, want_socket) in [
        (WsSocketKind::Gateway, "gateway"),
        (WsSocketKind::HostTerminal, "host-terminal"),
        (WsSocketKind::SpeakStream, "speak-stream"),
        (WsSocketKind::TranscribeStream, "transcribe-stream"),
    ] {
        let req = build_scoped_ticket_request(&WsTicketTarget {
            socket,
            connection_id: "remote-1".into(),
            profile: "  atlas  ".into(),
            plugin_id: Some("   ".into()),
            path: None,
        });
        assert_eq!(
            req,
            ScopedWsTicketRequest {
                socket: want_socket.into(),
                profile: Some("atlas".into()),
                plugin: None,
                connection_id: None,
            }
        );
    }
    for conn_id in ["local", "remote-1"] {
        let plugin_req = build_scoped_ticket_request(&WsTicketTarget {
            socket: WsSocketKind::Plugin,
            connection_id: conn_id.into(),
            profile: "research".into(),
            plugin_id: Some(" kanban ".into()),
            path: Some("/api/plugins/kanban/ws".into()),
        });
        assert_eq!(
            plugin_req,
            ScopedWsTicketRequest {
                socket: "plugin".into(),
                profile: Some("research".into()),
                plugin: Some("kanban".into()),
                connection_id: None,
            },
            "conn_id={conn_id}"
        );
    }
    let stray_plugin = build_scoped_ticket_request(&WsTicketTarget {
        socket: WsSocketKind::Gateway,
        connection_id: "local".into(),
        profile: "   ".into(),
        plugin_id: Some("kanban".into()),
        path: None,
    });
    assert_eq!(
        stray_plugin,
        ScopedWsTicketRequest {
            socket: "gateway".into(),
            profile: None,
            plugin: Some("kanban".into()),
            connection_id: None,
        }
    );
}
#[test]
fn mint_ws_ticket_delegates_to_scoped_validation_before_transport() {
    install_test_guards();
    let offline = GatewayPortalUpstream::offline();
    assert!(matches!(
        offline.mint_ws_ticket(&test_target(WsSocketKind::Gateway)),
        Err(UpstreamError::Transport(_))
    ));
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(test_conn(1)));
    let invalid_targets = [
        WsTicketTarget {
            connection_id: "   ".into(),
            ..test_target(WsSocketKind::Gateway)
        },
        WsTicketTarget {
            profile: "   ".into(),
            ..test_target(WsSocketKind::Gateway)
        },
        WsTicketTarget {
            plugin_id: None,
            ..test_target(WsSocketKind::Plugin)
        },
        WsTicketTarget {
            plugin_id: Some("   ".into()),
            ..test_target(WsSocketKind::Plugin)
        },
        WsTicketTarget {
            plugin_id: Some("../escape".into()),
            ..test_target(WsSocketKind::Plugin)
        },
        WsTicketTarget {
            plugin_id: Some("kanban".into()),
            ..test_target(WsSocketKind::Gateway)
        },
        WsTicketTarget {
            profile: "bad\r\n".into(),
            ..test_target(WsSocketKind::Gateway)
        },
    ];
    for target in invalid_targets {
        assert!(
            matches!(
                up.mint_ws_ticket(&target),
                Err(UpstreamError::InvalidRequest(_))
            ),
            "expected InvalidRequest for target={target:?}"
        );
    }
    let valid_targets = [
        test_target(WsSocketKind::Gateway),
        test_target(WsSocketKind::HostTerminal),
        test_target(WsSocketKind::SpeakStream),
        test_target(WsSocketKind::TranscribeStream),
        WsTicketTarget {
            socket: WsSocketKind::Plugin,
            connection_id: "remote-1".into(),
            profile: "atlas".into(),
            plugin_id: Some("kanban".into()),
            path: Some("/api/plugins/kanban/ws".into()),
        },
    ];
    for target in valid_targets {
        assert!(
            matches!(up.mint_ws_ticket(&target), Err(UpstreamError::Transport(_))),
            "expected Transport past scoped validation for target={target:?}"
        );
    }
    assert!(up.ws_tickets.is_empty());
}
#[test]
fn register_minted_ticket_rejects_rotated_cleared_or_replaced_connection() {
    install_test_guards();
    let shared: SharedHttpProxy = Arc::new(RwLock::new(None));
    let up = GatewayPortalUpstream::from_shared(Arc::clone(&shared));
    let conn1 = test_conn(11);
    up.set_connection(Some(conn1.clone()));
    let epoch1 = up.connection_epoch.load(Ordering::Acquire);
    let gw = WsSocketKind::Gateway;
    let reg = |ep, c: &Connection, tok| up.register_minted_ticket(ep, c, tok, test_target(gw));
    let is_tr = |r: Result<(), UpstreamError>| matches!(r, Err(UpstreamError::Transport(_)));
    assert!(reg(epoch1, &conn1, "tok-fresh").is_ok() && up.ws_tickets.len() == 1);
    up.set_connection(Some(test_conn(12)));
    assert!(is_tr(reg(epoch1, &conn1, "tok-stale-rot")) && up.ws_tickets.is_empty());
    let (epoch2, conn2) = (up.connection_epoch.load(Ordering::Acquire), test_conn(12));
    *shared.write().unwrap() = Some(HttpProxyClient::new(test_conn(13)).unwrap());
    assert!(is_tr(reg(epoch2, &conn2, "tok-stale-ext")) && up.ws_tickets.is_empty());
    up.set_connection(None);
    assert!(is_tr(reg(epoch2, &conn2, "tok-stale-clr")) && up.ws_tickets.is_empty());
    // `take_ws_session` keeps offline-first errors and holds `client.read()` across `consume_for`.
    let no_tok = test_req(gw, None, &["hermes-gateway-v1"]);
    assert!(matches!(
        up.take_ws_session(&no_tok, || panic!("offline")),
        Err(UpstreamError::Transport(_))
    ));
    up.set_connection(Some(conn1.clone()));
    assert!(matches!(
        up.take_ws_session(&no_tok, || panic!("no ticket")),
        Err(UpstreamError::Unauthorized(_))
    ));
    up.ws_tickets.register("tok-lock", test_target(gw)).unwrap();
    let req = test_req(gw, None, &["hermes-gateway-ticket.tok-lock"]);
    let (cli, _) = up
        .take_ws_session(&req, || {
            assert!(matches!(
                shared.try_write(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert_eq!(up.ws_tickets.len(), 1);
        })
        .unwrap();
    assert!(cli.connection().url == conn1.url && up.ws_tickets.is_empty());
    assert!(shared.try_write().is_ok());
}
#[test]
fn api_request_forwards_extra_headers_for_304_and_206_and_strips_disallowed() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    install_test_guards();
    let hdrs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs.iter().map(|&(k, v)| (k.into(), v.into())).collect()
    };
    let req = build_proxy_request(
        "GET",
        "/api/blob",
        None,
        &hdrs(&[
            ("Content-Type", "application/json"),
            ("Accept", "application/octet-stream"),
            ("Accept-Language", "en-US"),
            ("Cache-Control", "no-cache"),
            ("If-None-Match", "\"v1\""),
            ("If-Modified-Since", "Wed, 21 Oct 2015 07:28:00 GMT"),
            ("Range", "bytes=0-3"),
            ("X-Requested-With", "fetch"),
            ("Cookie", "sid=drop"),
            ("Authorization", "Basic drop"),
            ("Host", "evil.example"),
            ("X-Forwarded-For", "203.0.113.9"),
            ("Accept", "bad\r\nX-Inj: 1"),
        ]),
        &[],
    );
    assert_eq!(req.content_type.as_deref(), Some("application/json"));
    assert_eq!(
        req.extra_headers,
        hdrs(&[
            ("accept", "application/octet-stream"),
            ("accept-language", "en-US"),
            ("cache-control", "no-cache"),
            ("if-none-match", "\"v1\""),
            ("if-modified-since", "Wed, 21 Oct 2015 07:28:00 GMT"),
            ("range", "bytes=0-3"),
            ("x-requested-with", "fetch"),
        ])
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_bg = Arc::clone(&seen);
    let replies: [&[u8]; 2] = [
        b"HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nCache-Control: max-age=60\r\nSet-Cookie: x=1\r\nConnection: close\r\n\r\n",
        b"HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes 0-3/10\r\nAccept-Ranges: bytes\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd",
    ];
    let srv = thread::spawn(move || {
        for raw in replies {
            let (mut s, _) = listener.accept().unwrap();
            let (mut buf, mut tmp) = (Vec::new(), [0u8; 2048]);
            while let Ok(n) = s.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            seen_bg
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf).to_ascii_lowercase());
            s.write_all(raw).unwrap();
        }
    });
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(test_conn(port)));
    let get = |k, v| {
        up.api_request("GET", "/api/blob", None, &hdrs(&[(k, v)]), &[])
            .unwrap()
    };
    let has = |r: &UpstreamResponse, k: &str, v: &str| r.headers.contains(&(k.into(), v.into()));
    let r304 = get("If-None-Match", "\"v1\"");
    assert_eq!((r304.status, r304.body.is_empty()), (304, true));
    assert!(has(&r304, "etag", "\"v1\"") && has(&r304, "cache-control", "max-age=60"));
    assert!(!r304.headers.iter().any(|(k, _)| k == "set-cookie"));
    let r206 = get("Range", "bytes=0-3");
    assert_eq!((r206.status, r206.body.as_slice()), (206, &b"abcd"[..]));
    assert!(has(&r206, "content-range", "bytes 0-3/10") && has(&r206, "accept-ranges", "bytes"));
    srv.join().unwrap();
    let got = seen.lock().unwrap();
    assert!(got[0].contains("if-none-match: \"v1\"\r\n"));
    assert!(got[1].contains("range: bytes=0-3\r\n"));
}
#[test]
fn audit_controls_backslashes_caps_and_error_redaction() {
    install_test_guards();
    let bad_u = "\nhttps://e.t|https://e.t\r\n|\thttps://e.t|https://e.t\u{0085}|https://e.t/\0a|https://e.t/\x7f|https://evil.t\\@e.t|https://\\e.t|https://e.t\\a|https:///e.t|mailto:a@e.t";
    for u in bad_u.split('|') {
        assert!(
            matches!(open_external_url(u), Err(UpstreamError::Forbidden(_))),
            "{u:?}"
        );
    }
    let up = GatewayPortalUpstream::offline();
    let mut c = test_conn(1);
    c.token = "tok-up-secret-99".into();
    up.set_connection(Some(c));
    let red = up.redact_error("err tok-up-secret-99 Bearer hdr-val https://u:pw@gw.t?t=1");
    assert!(!red.contains("tok-up-secret-99") && !red.contains("hdr-val") && !red.contains("pw"));
    let inv = |r: Result<UpstreamResponse, UpstreamError>| {
        matches!(r, Err(UpstreamError::InvalidRequest(_)))
    };
    let reqs = [
        ("GET\r\n", "/api/x", None),
        ("GET", "/api/x\n", None),
        ("GET", "/api/x", Some("a=1\x07")),
    ];
    assert!(
        reqs.into_iter()
            .all(|(m, p, q)| inv(up.api_request(m, p, q, &[], &[])))
    );
    assert!(inv(up.api_request(
        "POST",
        "/api/x",
        None,
        &[],
        &vec![0u8; MAX_PROXY_BODY_BYTES + 1]
    )));
    let h = |k: &str, v: &str| vec![(k.to_owned(), v.to_owned())];
    for ct in [
        "application/json\r\n",
        "application/json\x7f",
        &"a".repeat(1025),
    ] {
        assert_eq!(extract_header(&h("Content-Type", ct), "content-type"), None);
    }
    let pad = format!("{}a", " ".repeat(260));
    assert_eq!(
        extract_scope_header(&h("X-Hermes-Profile", &pad), "x-hermes-profile"),
        None
    );
    let (gw, pl) = (WsSocketKind::Gateway, WsSocketKind::Plugin);
    let mk = |s, cid: &str, pid: Option<&str>, path: Option<&str>| WsTicketTarget {
        socket: s,
        connection_id: cid.into(),
        profile: "default".into(),
        plugin_id: pid.map(str::to_owned),
        path: path.map(str::to_owned),
    };
    for t in [
        mk(gw, "local\r\n", None, None),
        mk(gw, "local", Some("\r\n"), None),
        mk(pl, "local", Some("kanban\r\n"), None),
        mk(pl, "local", Some("kanban"), Some("/api/plugins/a/ws\n")),
    ] {
        assert!(
            matches!(up.mint_ws_ticket(&t), Err(UpstreamError::InvalidRequest(_))),
            "{t:?}"
        );
    }
}
