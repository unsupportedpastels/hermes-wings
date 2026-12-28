use super::*;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::{accept_async, accept_hdr_async};

#[test]
fn resolves_socket_paths_and_builds_urls_safely() {
    assert_eq!(resolve_socket_path("gateway", None).unwrap(), "/api/ws");
    assert_eq!(
        resolve_socket_path("host-terminal", None).unwrap(),
        "/api/host-terminal"
    );
    assert_eq!(
        resolve_socket_path("speak-stream", None).unwrap(),
        "/api/audio/speak-stream"
    );
    assert_eq!(
        resolve_socket_path("transcribe-stream", None).unwrap(),
        "/api/audio/transcribe-stream"
    );
    assert_eq!(
        resolve_socket_path("plugin", Some("/api/plugins/kanban/events")).unwrap(),
        "/api/plugins/kanban/events"
    );
    assert!(resolve_socket_path("plugin", None).is_err());
    assert!(resolve_socket_path("plugin", Some("/api/plugins/../ws")).is_err());
    assert!(resolve_socket_path("plugin", Some("/api/other")).is_err());
    assert!(resolve_socket_path("unknown", None).is_err());

    let local = Connection {
        url: "http://127.0.0.1:8642/sub/api/ws".into(),
        token: "secret-session-value".into(),
        ..Default::default()
    };
    let built = build_ws_url(&local, "/api/ws", Some("profile=default")).unwrap();
    assert_eq!(
        built.as_str(),
        "ws://127.0.0.1:8642/sub/api/ws?profile=default"
    );

    let remote = Connection {
        url: "https://gateway.example/api/ws".into(),
        ..Default::default()
    };
    assert_eq!(
        build_ws_url(&remote, "/api/host-terminal", None)
            .unwrap()
            .as_str(),
        "wss://gateway.example/api/host-terminal"
    );

    let insecure = Connection {
        url: "http://gateway.example".into(),
        ..Default::default()
    };
    assert!(build_ws_url(&insecure, "/api/ws", None).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("token=leak")).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("TOKEN=leak")).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("%74oken=leak")).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("%54OKEN=leak")).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("a=1&to%6ben=leak")).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("%74%6f%6b%65%6e=leak")).is_err());
    assert!(build_ws_url(&local, "/api/ws", Some("token_id=1")).is_ok());
    assert!(build_ws_url(&local, "/api/ws", Some("foo+bar=1")).is_ok());
    assert!(build_ws_url(&local, "/api/ws", Some("a=1\r\nb=2")).is_err());
    assert!(build_ws_url(&local, "/../etc/passwd", None).is_err());
}

#[test]
fn resolves_audio_and_terminal_paths_and_rejects_legacy_routes() {
    let speak = resolve_socket_path("speak-stream", None).unwrap();
    let transcribe = resolve_socket_path("transcribe-stream", None).unwrap();
    let term = resolve_socket_path("host-terminal", None).unwrap();
    assert_eq!(speak, "/api/audio/speak-stream");
    assert_ne!(speak, "/api/tts/stream");
    assert_eq!(transcribe, "/api/audio/transcribe-stream");
    assert_eq!(term, "/api/host-terminal");
    assert_ne!(term, "/api/host-terminal/ws");

    for legacy in [
        "tts-stream",
        "/api/tts/stream",
        "/api/audio/speak-stream",
        "/api/host-terminal/ws",
    ] {
        assert!(
            matches!(
                resolve_socket_path(legacy, None),
                Err(ProxyError::InvalidPath(_))
            ),
            "expected rejection for socket {legacy:?}"
        );
    }
    assert!(resolve_socket_path("plugin", Some("/api/tts/stream")).is_err());
    assert!(resolve_socket_path("plugin", Some("/api/host-terminal/ws")).is_err());

    let mut remote = Connection {
        url: "https://gateway.example/hermes/api/ws".into(),
        ..Default::default()
    };
    assert_eq!(
        build_ws_url(&remote, &speak, Some("profile=default"))
            .unwrap()
            .as_str(),
        "wss://gateway.example/hermes/api/audio/speak-stream?profile=default"
    );
    assert_eq!(
        build_ws_url(&remote, &transcribe, Some("profile=default&mode=preview"))
            .unwrap()
            .as_str(),
        "wss://gateway.example/hermes/api/audio/transcribe-stream?profile=default&mode=preview"
    );
    remote.url = "https://gateway.example/hermes".into();
    let got = build_ws_url(&remote, "/api/ws", Some("a=1")).unwrap();
    assert_eq!(got.as_str(), "wss://gateway.example/hermes/api/ws?a=1");
}

#[test]
fn enforces_protocol_header_hygiene_and_redacts_debug() {
    assert_eq!(format_protocols_header(&[]).unwrap(), None);
    assert_eq!(
        format_protocols_header(&[
            "hermes-gateway-v1".into(),
            "hermes-gateway-ticket.abc_123".into(),
        ])
        .unwrap()
        .as_deref(),
        Some("hermes-gateway-v1, hermes-gateway-ticket.abc_123")
    );
    for bad in ["", "a b", "a,b", "ok\r\nEvil: 1", "ok\n", "ok\0"] {
        let err = format_protocols_header(&[bad.to_owned()]).unwrap_err();
        assert!(!format!("{err:?}").contains(bad) || bad.is_empty());
    }
    let msg = WsMessage::Text("super-sensitive-payload".into());
    assert!(!format!("{msg:?}").contains("super-sensitive-payload"));
}

#[test]
fn open_upstream_ws_relays_frames_without_origin_header() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    let server_thread = std::thread::spawn(move || {
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = accept_hdr_async(tcp, |req: &Request, mut resp: Response| {
                assert!(req.headers().get("origin").is_none());
                assert_eq!(
                    req.headers()
                        .get("sec-websocket-protocol")
                        .and_then(|v| v.to_str().ok()),
                    Some("hermes-gateway-v1, hermes-gateway-ticket.tok1")
                );
                assert!(req.headers().get("x-hermes-session-token").is_none());
                resp.headers_mut().insert(
                    SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static("hermes-gateway-v1"),
                );
                Ok(resp)
            })
            .await
            .unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, Message::Close(_)) {
                    let _ = ws.send(msg).await;
                    break;
                }
                ws.send(msg).await.unwrap();
            }
        });
    });

    let conn = Connection {
        url: format!("http://127.0.0.1:{}", addr.port()),
        token: "unused-when-ticket-present".into(),
        ..Default::default()
    };
    let stream = open_upstream_ws(
        &conn,
        "/api/ws",
        None,
        &[
            "hermes-gateway-v1".into(),
            "hermes-gateway-ticket.tok1".into(),
        ],
    )
    .unwrap();
    assert_eq!(
        stream.selected_protocol.as_deref(),
        Some("hermes-gateway-v1")
    );
    assert!(!format!("{stream:?}").contains("tok1"));
    stream
        .outbound
        .send(WsMessage::Text("ping-text".into()))
        .unwrap();
    assert_eq!(
        stream
            .inbound
            .recv_timeout(Duration::from_secs(15))
            .unwrap(),
        Ok(WsMessage::Text("ping-text".into()))
    );
    stream
        .outbound
        .send(WsMessage::Close(Some((1000, "done".into()))))
        .unwrap();
    server_thread.join().unwrap();
}

#[test]
fn ticket_only_rejects_missing_or_empty_ticket_and_channels_are_bounded() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let conn = Connection {
        url: format!("http://127.0.0.1:{}", addr.port()),
        token: "long-lived-bearer-must-never-be-sent".into(),
        ..Default::default()
    };
    for protos in [
        vec![],
        vec!["hermes-gateway-v1".to_owned()],
        vec!["hermes-gateway-ticket.".to_owned()],
        vec!["hermes-plugin-ticket.".to_owned()],
    ] {
        assert!(matches!(
            open_upstream_ws_with_ticket_only(&conn, "/api/ws", None, &protos),
            Err(ProxyError::InvalidRequest(_))
        ));
    }
    // Confirm no TCP connection was dialed when ticket was missing/empty.
    assert!(matches!(
        listener.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    // Verify `forward_inbound` returns false immediately when receiver is dropped
    // and respects bounded capacity.
    let (tx, rx) = mpsc::sync_channel::<Result<WsMessage, ProxyError>>(WS_CHANNEL_CAPACITY);
    for _ in 0..WS_CHANNEL_CAPACITY {
        assert!(tx.try_send(Ok(WsMessage::Ping(vec![]))).is_ok());
    }
    assert!(matches!(
        tx.try_send(Ok(WsMessage::Ping(vec![]))),
        Err(mpsc::TrySendError::Full(_))
    ));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    drop(rx);
    assert!(!rt.block_on(forward_inbound(&tx, Ok(WsMessage::Ping(vec![])))));
}

async fn loopback_ws_pair() -> (UpstreamSocket, WebSocketStream<TcpStream>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        accept_async(tcp).await.unwrap()
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let req = format!("ws://{addr}/api/ws").into_client_request().unwrap();
    let (client, _) = client_async_tls_with_config(req, tcp, None, None)
        .await
        .unwrap();
    let server = accept.await.unwrap();
    (client, server)
}

#[tokio::test]
async fn keepalive_emits_pings_ignores_pong_and_exits_on_drop() {
    assert_eq!(WS_PING_INTERVAL, Duration::from_secs(25));
    let (client, mut server) = loopback_ws_pair().await;
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_ping(client, out_rx, in_tx, Duration::from_millis(25));
    let (ready_tx, ready_rx) = oneshot::channel();

    let peer = tokio::spawn(async move {
        let wait = Duration::from_secs(10);
        for idx in 0..2 {
            let frame = timeout(wait, server.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match frame {
                Message::Ping(payload) => assert!(payload.is_empty(), "expected empty ping"),
                other => panic!("expected keepalive Ping, got {other:?}"),
            }
            server
                .send(Message::Pong(Default::default()))
                .await
                .unwrap();
            if idx == 0 {
                server
                    .send(Message::Pong(b"unsolicited".to_vec().into()))
                    .await
                    .unwrap();
            }
        }
        let _ = ready_tx.send(());

        loop {
            match timeout(wait, server.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
            {
                Message::Ping(payload) if payload.is_empty() => {}
                Message::Ping(payload) => {
                    assert_eq!(payload.as_ref(), b"caller");
                    server.send(Message::Pong(payload)).await.unwrap();
                    server.send(Message::text("still-open")).await.unwrap();
                    break;
                }
                other => panic!("expected caller Ping, got {other:?}"),
            }
        }

        let mut saw_close = false;
        while let Some(Ok(frame)) = timeout(wait, server.next()).await.unwrap() {
            if matches!(frame, Message::Close(_)) {
                let _ = server.send(Message::Close(None)).await;
                saw_close = true;
                break;
            }
        }
        assert!(
            saw_close,
            "expected Close frame when outbound sender dropped"
        );
    });

    timeout(Duration::from_secs(15), ready_rx)
        .await
        .unwrap()
        .unwrap();
    out_tx.send(WsMessage::Ping(b"caller".to_vec())).unwrap();

    let in_rx = tokio::task::spawn_blocking(move || {
        assert_eq!(
            in_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
            Ok(WsMessage::Pong(b"caller".to_vec()))
        );
        assert_eq!(
            in_rx.recv_timeout(Duration::from_secs(15)).unwrap(),
            Ok(WsMessage::Text("still-open".to_owned()))
        );
        in_rx
    })
    .await
    .unwrap();

    drop(out_tx);
    timeout(Duration::from_secs(15), relay)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(15), bridge)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(15), peer)
        .await
        .unwrap()
        .unwrap();
    drop(in_rx);
}

#[tokio::test]
async fn relay_exits_cleanly_on_upstream_close_without_dropping_outbound() {
    let (client, mut server) = loopback_ws_pair().await;
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_ping(client, out_rx, in_tx, Duration::from_millis(25));

    let wait = Duration::from_secs(10);
    let frame = timeout(wait, server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(frame, Message::Ping(ref p) if p.is_empty()));
    server
        .send(Message::Close(Some(CloseFrame {
            code: 1000u16.into(),
            reason: "bye".into(),
        })))
        .await
        .unwrap();

    let received = tokio::task::spawn_blocking(move || in_rx.recv_timeout(wait).unwrap())
        .await
        .unwrap();
    assert_eq!(
        received,
        Ok(WsMessage::Close(Some((1000, "bye".to_owned()))))
    );

    timeout(wait, relay).await.unwrap().unwrap();
    timeout(wait, bridge).await.unwrap().unwrap();
    drop(out_tx);
}

#[tokio::test]
async fn delivers_4001_close_frame_even_when_inbound_channel_is_full() {
    let (client, mut server) = loopback_ws_pair().await;
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_ping(client, out_rx, in_tx, Duration::from_secs(60));
    let wait = Duration::from_secs(10);

    for i in 0..WS_CHANNEL_CAPACITY {
        server.send(Message::text(format!("m{i}"))).await.unwrap();
    }
    server
        .send(Message::Close(Some(CloseFrame {
            code: 4001u16.into(),
            reason: "unauthorized".into(),
        })))
        .await
        .unwrap();

    // Let the relay fill the bounded channel and reach the Close(4001) frame.
    tokio::time::sleep(Duration::from_millis(30)).await;

    let drained = tokio::task::spawn_blocking(move || {
        let mut items = Vec::with_capacity(WS_CHANNEL_CAPACITY + 1);
        for _ in 0..=WS_CHANNEL_CAPACITY {
            items.push(in_rx.recv_timeout(wait).unwrap());
        }
        items
    })
    .await
    .unwrap();

    assert_eq!(drained.len(), WS_CHANNEL_CAPACITY + 1);
    assert_eq!(drained[0], Ok(WsMessage::Text("m0".to_owned())));
    assert_eq!(
        drained[WS_CHANNEL_CAPACITY],
        Ok(WsMessage::Close(Some((4001, "unauthorized".to_owned()))))
    );
    let reply = timeout(wait, server.next()).await.unwrap();
    assert!(
        matches!(reply, Some(Ok(Message::Close(_))) | None),
        "unexpected close reply: {reply:?}"
    );
    timeout(wait, relay).await.unwrap().unwrap();
    timeout(wait, bridge).await.unwrap().unwrap();
    drop(out_tx);
}

#[tokio::test]
async fn sanitizes_outbound_close_frame_and_completes_half_close() {
    for bad in [0, 999, 1004, 1005, 1006, 1015, 2999, 5000] {
        assert!(sanitize_close_frame(Some((bad, "x".into()))).is_none());
    }
    assert!(sanitize_close_frame(None).is_none());

    let long_utf8 = "é".repeat(100); // 200 UTF-8 bytes; must truncate to 122 bytes.
    let sanitized = sanitize_close_frame(Some((4001, long_utf8.clone()))).unwrap();
    assert_eq!(u16::from(sanitized.code), 4001);
    assert_eq!(sanitized.reason.len(), 122);

    let (client, mut server) = loopback_ws_pair().await;
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, _in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_ping(client, out_rx, in_tx, Duration::from_secs(60));
    let wait = Duration::from_secs(10);

    out_tx
        .send(WsMessage::Close(Some((4001, long_utf8))))
        .unwrap();
    let frame = timeout(wait, server.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match frame {
        Message::Close(Some(cf)) => {
            assert_eq!(u16::from(cf.code), 4001);
            assert_eq!(cf.reason.len(), 122);
        }
        other => panic!("expected sanitized Close frame, got {other:?}"),
    }
    let _ = server.send(Message::Close(None)).await;
    timeout(wait, relay).await.unwrap().unwrap();
    timeout(wait, bridge).await.unwrap().unwrap();
}

#[test]
fn strips_echoed_ticket_protocol_and_relays_transcribe_stream_binary() {
    use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    let server_thread = std::thread::spawn(move || {
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = accept_hdr_async(tcp, |req: &Request, mut resp: Response| {
                assert_eq!(req.uri().path(), "/api/audio/transcribe-stream");
                assert!(req.headers().get("x-hermes-session-token").is_none());
                assert!(req.headers().get("proxy-authorization").is_none());
                assert_eq!(
                    req.headers()
                        .get("cf-access-client-id")
                        .and_then(|v| v.to_str().ok()),
                    Some("cid-ok")
                );
                // Echo ticket subprotocol; client must discard it instead of storing/printing it.
                resp.headers_mut().insert(
                    SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static("hermes-gateway-ticket.tok_secret"),
                );
                Ok(resp)
            })
            .await
            .unwrap();
            for _ in 0..3 {
                let msg = ws.next().await.unwrap().unwrap();
                ws.send(msg).await.unwrap();
            }
            let _ = ws.next().await;
            let _ = ws.send(Message::Close(None)).await;
        });
    });

    let base = format!("http://127.0.0.1:{}", addr.port());
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers: vec![
                ("X-Hermes-Session-Token".into(), "leaked-sess".into()),
                ("Proxy-Authorization".into(), "Basic leaked".into()),
                ("CF-Access-Client-Id".into(), "cid-ok".into()),
            ],
            ..Default::default()
        },
    );
    let conn = Connection {
        url: base.clone(),
        token: "unused-session".into(),
        ..Default::default()
    };
    let path = resolve_socket_path("transcribe-stream", None).unwrap();
    let stream = open_upstream_ws_with_ticket_only(
        &conn,
        &path,
        None,
        &[
            "hermes-gateway-v1".into(),
            "hermes-gateway-ticket.tok_secret".into(),
        ],
    )
    .unwrap();
    clear_runtime_record(&base);

    assert_eq!(stream.selected_protocol, None);
    assert!(!format!("{stream:?}").contains("tok_secret"));

    let wait = Duration::from_secs(10);
    for msg in [
        WsMessage::Binary(vec![0x00, 0x01, 0xfe, 0xff]),
        WsMessage::Binary(Vec::new()),
        WsMessage::Text(r#"{"type":"stop"}"#.to_owned()),
    ] {
        stream.outbound.send(msg.clone()).unwrap();
        assert_eq!(stream.inbound.recv_timeout(wait).unwrap(), Ok(msg));
    }
    stream.outbound.send(WsMessage::Close(None)).unwrap();
    server_thread.join().unwrap();
}

#[test]
fn rejects_url_path_query_controls_and_backslashes_and_reserved_ticket_header() {
    for bad_url in [
        "https://example.invalid\\a",
        "https://example.invalid\r\n/a",
        "https://example.invalid\t/a",
        "https://example.invalid/a\x01b",
        "https://example.invalid/a\x7fb",
    ] {
        let conn = Connection {
            url: bad_url.into(),
            ..Default::default()
        };
        assert_eq!(
            build_ws_url(&conn, "/api/ws", None),
            Err(ProxyError::InvalidUrl("invalid gateway URL")),
            "url={bad_url:?}"
        );
    }
    let local = Connection {
        url: "http://127.0.0.1:8642".into(),
        ..Default::default()
    };
    for bad_path in [
        "/api/plugins/a\\b",
        "/api/plugins/a\tb",
        "/api/plugins/a\x01b",
        "/api/plugins/a\x7fb",
    ] {
        assert!(matches!(
            resolve_socket_path("plugin", Some(bad_path)),
            Err(ProxyError::InvalidPath(_))
        ));
        assert!(matches!(
            build_ws_url(&local, bad_path, None),
            Err(ProxyError::InvalidPath(_))
        ));
    }
    for bad_query in ["a=1\tb", "a=1\x01b", "a=1\x7fb", "to\tken=leak", "a=1\\b"] {
        assert!(matches!(
            build_ws_url(&local, "/api/ws", Some(bad_query)),
            Err(ProxyError::InvalidRequest(_))
        ));
    }
    assert!(is_reserved_ws_runtime_header("X-Hermes-Gateway-Ticket"));
    assert!(is_reserved_ws_runtime_header("x-hermes-gateway-ticket"));
    assert!(is_reserved_ws_runtime_header("Sec-WebSocket-Protocol"));
    assert!(!is_reserved_ws_runtime_header("CF-Access-Client-Id"));
}

#[tokio::test]
async fn rejects_non_graphic_tokens_without_dialing_and_strips_runtime_gateway_ticket() {
    use crate::credentials::{
        StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
    };
    deny_os_keychain();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    for oauth in [false, true] {
        for bad_tok in [
            "   ", " tok", "tok ", "tok bad", "tok\tbad", "tok\x7f", "toké",
        ] {
            let conn = Connection {
                url: base.clone(),
                token: bad_tok.into(),
                oauth,
                ..Default::default()
            };
            assert_eq!(
                open_upstream_ws_async(&conn, "/api/ws", None, &["hermes-gateway-v1".into()])
                    .await
                    .err(),
                Some(ProxyError::InvalidRequest("invalid authorization token")),
                "oauth={oauth} tok={bad_tok:?}"
            );
        }
    }
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers: vec![
                ("X-Hermes-Gateway-Ticket".into(), "stale-gw-tkt".into()),
                ("CF-Access-Client-Id".into(), "cid-ws2".into()),
            ],
            ..Default::default()
        },
    );
    let srv = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut saw_ticket = false;
        let mut saw_cid = false;
        let mut ws = accept_hdr_async(tcp, |req: &Request, resp: Response| {
            saw_ticket = req.headers().contains_key("x-hermes-gateway-ticket");
            saw_cid = req
                .headers()
                .get("cf-access-client-id")
                .and_then(|v| v.to_str().ok())
                == Some("cid-ws2");
            Ok(resp)
        })
        .await
        .unwrap();
        let _ = ws.close(None).await;
        (saw_ticket, saw_cid)
    });
    let ok_conn = Connection {
        url: base.clone(),
        token: "valid-sess_1".into(),
        ..Default::default()
    };
    let _ = open_upstream_ws_async(&ok_conn, "/api/ws", None, &[])
        .await
        .unwrap();
    clear_runtime_record(&base);
    assert_eq!(srv.await.unwrap(), (false, true));
}

#[tokio::test]
async fn relay_rejects_oversized_outbound_frames_without_sending() {
    assert!(!outbound_too_large(&WsMessage::Binary(
        vec![0; MAX_WS_MESSAGE_BYTES]
    )));
    assert!(outbound_too_large(&WsMessage::Binary(vec![
        0;
        MAX_WS_MESSAGE_BYTES
            + 1
    ])));
    assert!(!outbound_too_large(&WsMessage::Ping(vec![
        0;
        MAX_CONTROL_PAYLOAD
    ])));
    assert!(outbound_too_large(&WsMessage::Pong(vec![
        0;
        MAX_CONTROL_PAYLOAD
            + 1
    ])));

    let (client, mut server) = loopback_ws_pair().await;
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_ping(client, out_rx, in_tx, Duration::from_secs(60));
    out_tx
        .send(WsMessage::Ping(vec![b'x'; MAX_CONTROL_PAYLOAD + 1]))
        .unwrap();
    let got = tokio::task::spawn_blocking(move || in_rx.recv_timeout(Duration::from_secs(2)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        got,
        Err(ProxyError::InvalidRequest(
            "outbound WebSocket message too large"
        ))
    );
    let peer_frame = timeout(Duration::from_secs(15), server.next())
        .await
        .unwrap();
    assert!(matches!(peer_frame, Some(Ok(Message::Close(_))) | None));
    timeout(Duration::from_secs(15), relay)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(15), bridge)
        .await
        .unwrap()
        .unwrap();
    drop(out_tx);
}

#[test]
fn resolve_socket_path_validates_relay_plugin_paths() {
    assert_eq!(
        resolve_socket_path("relay", Some("/api/relay/conn-1/api/plugins/kanban/events")).unwrap(),
        "/api/relay/conn-1/api/plugins/kanban/events"
    );
    assert_eq!(
        resolve_socket_path("relay", Some("/api/relay/box.2/api/plugins/p1")).unwrap(),
        "/api/relay/box.2/api/plugins/p1"
    );
    for bad in [
        None,
        Some(""),
        Some("/api/plugins/kanban/events"),
        Some("/api/relay/"),
        Some("/api/relay/local/api/plugins/kanban/events"),
        Some("/api/relay/../api/plugins/kanban/events"),
        Some("/api/relay/./api/plugins/kanban/events"),
        Some("/api/relay/conn-1/api/ws"),
        Some("/api/relay/conn-1/api/plugins/"),
        Some("/api/relay/conn-1/api/plugins/kanban/../secret"),
        Some("/api/relay/conn-1/api/plugins/kanban/./ws"),
        Some("/api/relay/conn-1/api/plugins/%2e%2e/ws"),
        Some("/api/relay/conn-1/api/plugins/kanban%5cws"),
        Some("/api/relay/conn-1/api/plugins/kanban\nws"),
        Some("/api/relay/conn-1/api/plugins/kanban/"),
    ] {
        assert!(
            matches!(
                resolve_socket_path("relay", bad),
                Err(ProxyError::InvalidPath(_))
            ),
            "expected rejection for {bad:?}"
        );
    }
}
