use super::*;
use tokio::io::AsyncWriteExt;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

pub(super) async fn connect() -> (Tx, Rx, Peer) {
    let (l, c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    (tx, rx, peer(&l, false).await)
}

#[tokio::test]
async fn a_peer_link_has_slot_zero_but_can_only_read_its_own_agent() {
    let (listener, connection) = listener().await;
    let (tx, rx) = start_peer();
    tx.send(Command::Connect(connection)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    ready(&mut p, &rx, true).await;
    for (id, method, agent) in [
        (1, "inbox.list", "other"),
        (2, "session.active_list", "other"),
        (3, "inbox.list", "lab"),
    ] {
        tx.send(Command::Rpc {
            id,
            method: method.into(),
            params: json!({"profile":agent}),
        })
        .unwrap();
    }
    // The first request the peer receives must be the one for its own agent.
    let frame = read(&mut p).await;
    assert_eq!(frame["params"]["profile"], "lab");
    assert_eq!(frame["id"], 3);
    for expected in [1, 2] {
        assert!(matches!(event(&rx), Event::Result { id, result: Err(_) } if id == expected));
    }
}

fn disconnected(rx: &Rx) -> String {
    let Event::Disconnected(reason) = event(rx) else {
        panic!("expected disconnect")
    };
    reason
}

async fn binary(p: &mut Peer, frame: Value) {
    p.send(Message::binary(serde_json::to_vec(&frame).unwrap()))
        .await
        .unwrap();
}

#[tokio::test]
async fn binary_handshake_and_mixed_traffic() {
    let (tx, rx, mut p) = connect().await;
    binary(&mut p, json!({"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{"session_authority":true,"resumed_handshake":true,"heartbeat":true}}})).await;
    match event(&rx) {
        Event::Notification { params, .. } => assert_eq!(params["type"], "gateway.ready"),
        Event::Disconnected(reason) => panic!("{reason}"),
        _ => panic!("expected ready"),
    }
    let hello = read(&mut p).await;
    assert_eq!(hello["method"], "client.hello");
    binary(
        &mut p,
        json!({"jsonrpc":"2.0","id":hello["id"],"result":{"capabilities_result":{}}}),
    )
    .await;
    assert!(matches!(event(&rx), Event::Connected));
    assert!(matches!(event(&rx), Event::Notification { .. }));
    p.send(Message::Ping(vec![7].into())).await.unwrap();
    assert_eq!(receive(&mut p).await, Message::Pong(vec![7].into()));
    tx.send(Command::Rpc {
        id: 5,
        method: "session.list".into(),
        params: json!({}),
    })
    .unwrap();
    assert!(matches!(receive(&mut p).await, Message::Text(_)));
    binary(
        &mut p,
        json!({"jsonrpc":"2.0","id":5,"result":{"sessions":[]}}),
    )
    .await;
    assert!(matches!(event(&rx), Event::Result{id:5,result:Ok(v)} if v["sessions"]==json!([])));
    let delta = json!({"jsonrpc":"2.0","method":"event","params":{"type":"message.delta","payload":{"text":" 🌙"}}});
    binary(&mut p, delta.clone()).await;
    // The gateway can answer a notification with an explicit null id.
    send(
        &mut p,
        json!({"jsonrpc":"2.0", "id":null, "result":{"ok":true}}),
    )
    .await;
    send(&mut p, delta.clone()).await;
    for _ in 0..2 {
        assert!(matches!(event(&rx), Event::Notification{params,..} if params==delta["params"]));
    }
}

#[tokio::test]
async fn lost_without_close_after_ready() {
    let (_tx, rx, mut p) = connect().await;
    ready(&mut p, &rx, true).await;
    drop(p);
    assert_eq!(
        disconnected(&rx),
        "Gateway connection ended without a close frame"
    );
}

#[tokio::test]
async fn invalid_wire_data_is_not_a_network_failure() {
    for (frame, expected) in [
        (Message::binary(vec![255]), "Invalid gateway UTF-8"),
        (
            Message::binary(b"not-json".to_vec()),
            "Invalid gateway JSON",
        ),
        (Message::text("not-json"), "Invalid gateway JSON"),
        (
            Message::binary(b"{}".to_vec()),
            "Not a Hermes JSON-RPC connection",
        ),
        (
            Message::text(r#"{"jsonrpc":"2.0"}"#),
            "Invalid gateway JSON-RPC envelope",
        ),
    ] {
        let (_tx, rx, mut p) = connect().await;
        ready(&mut p, &rx, false).await;
        p.send(frame).await.unwrap();
        assert_eq!(disconnected(&rx), expected);
        assert!(!retryable_disconnect(expected));
    }
}

#[tokio::test]
async fn close_status_not_reason_is_reported() {
    for code in [
        1000, 1001, 1008, 1009, 1011, 1012, 1013, 4001, 4401, 4403, 4408, 4513, 4514, 4999,
    ] {
        let (_tx, rx, mut p) = connect().await;
        p.close(Some(CloseFrame {
            code: code.into(),
            reason: "do-not-echo".into(),
        }))
        .await
        .unwrap();
        let reason = disconnected(&rx);
        assert_eq!(
            reason,
            format!("Gateway closed the connection (code {code})")
        );
        assert_eq!(
            retryable_disconnect(&reason),
            matches!(code, 1000 | 1001 | 1011..=1014 | 4408 | 4513 | 4514),
            "{reason}"
        );
    }
}

#[tokio::test]
async fn protocol_error_is_not_eof() {
    for (wire, reason) in [
        (&[0x83, 0][..], "Gateway WebSocket protocol error"),
        (&[0x81, 1, 255][..], "Invalid gateway UTF-8"),
    ] {
        let (_tx, rx, mut p) = connect().await;
        p.get_mut().write_all(wire).await.unwrap();
        assert_eq!(disconnected(&rx), reason);
    }
}

#[tokio::test]
async fn large_resume_reply() {
    let (tx, rx, mut p) = connect().await;
    ready(&mut p, &rx, true).await;
    tx.send(Command::Rpc {
        id: 9,
        method: "session.resume".into(),
        params: json!({"session_id":"demo"}),
    })
    .unwrap();
    assert_eq!(read(&mut p).await["id"], 9);
    let n = connection::FRAME - 1024;
    send(
        &mut p,
        json!({"jsonrpc":"2.0","id":9,"result":{"history":[{"content":"x".repeat(n)}]}}),
    )
    .await;
    assert!(
        matches!(event(&rx), Event::Result{id:9,result:Ok(v)} if v["history"][0]["content"].as_str().unwrap().len()==n)
    );
}

#[tokio::test]
async fn tcp_reset_fails_pending_once_before_disconnect() {
    let (tx, rx, mut p) = connect().await;
    ready(&mut p, &rx, true).await;
    tx.send(Command::Rpc {
        id: 42,
        method: "session.list".into(),
        params: json!({}),
    })
    .unwrap();
    assert_eq!(read(&mut p).await["id"], 42);
    p.get_ref().set_zero_linger().unwrap();
    drop(p);
    assert!(
        matches!(event(&rx), Event::Result{id:42,result:Err(e)} if e.contains("outcome unknown"))
    );
    let reason = disconnected(&rx);
    assert_eq!(reason, "Gateway connection reset by peer");
    assert!(retryable_disconnect(&reason));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn over_limit_rejected_from_header_alone() {
    let (_tx, rx, mut p) = connect().await;
    let mut header = vec![0x82, 127];
    header.extend_from_slice(&(connection::MAX_MESSAGE as u64 + 1).to_be_bytes());
    p.get_mut().write_all(&header).await.unwrap();
    assert_eq!(disconnected(&rx), "Gateway frame exceeds the size limit");
}

#[test]
fn only_known_transient_disconnects_retry() {
    for reason in [
        ABRUPT,
        RESET,
        INTERRUPTED,
        DIAL_TIMEOUT,
        INIT_TIMEOUT,
        WRITE_TIMEOUT,
        UNREACHABLE,
        UNAVAILABLE,
        HEARTBEAT_TIMEOUT,
        "Cannot reach gateway for sign-in",
        "Gateway address lookup or connection failed",
        "Gateway socket I/O error",
        "Gateway WebSocket handshake failed",
        "Too many connections. Wait a moment, then reconnect.",
        "Gateway closed the connection",
        "Gateway closed the connection (code 1000)",
        "Gateway closed the connection (code 1001)",
        "Gateway closed the connection (code 1006)",
        "Gateway closed the connection (code 1011)",
        "Gateway closed the connection (code 1012)",
        "Gateway closed the connection (code 1013)",
        "Gateway closed the connection (code 1014)",
        "Gateway closed the connection (code 4408)",
        "Gateway closed the connection (code 4513)",
        "Gateway closed the connection (code 4514)",
    ] {
        assert!(retryable_disconnect(reason), "{reason}");
        assert!(!retryable_disconnect(&format!("{reason} extra")));
    }
    for reason in [
        "Disconnected",
        "",
        INVALID_UTF8,
        "Invalid gateway JSON",
        "Gateway connection lost or invalid frame",
        "Gateway WebSocket protocol error",
        "Gateway frame exceeds the size limit",
        "This endpoint is not a canonical Hermes gateway",
        "Gateway denied access; check the token or obtain a fresh ticket",
        "Your sign-in expired or was declined. Sign in again.",
        "Sign in again to connect",
        "Gateway TLS error",
        "Secure connection failed; check the gateway and TLS certificate",
        "Invalid gateway URL",
        "Gateway rejected the client handshake",
        "Gateway closed the connection (code 1008)",
        "Gateway closed the connection (code 1009)",
        "Gateway closed the connection (code 4001)",
        "Gateway closed the connection (code 4401)",
        "Gateway closed the connection (code 4403)",
        "Gateway closed the connection (code 4999)",
    ] {
        assert!(!retryable_disconnect(reason), "{reason}");
    }
}

#[test]
fn late_heartbeat_does_not_drop_an_answered_or_suspended_socket() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let mut h = Heartbeat::new(start);
    assert_eq!(h.next, at(15));
    let first = h.tick(at(15)).unwrap();
    let second = h.tick(at(30)).unwrap();
    assert_ne!(first["id"], second["id"]);
    assert_eq!(h.tick(at(45)), Err(HEARTBEAT_TIMEOUT));
    let mut h = Heartbeat::new(start);
    h.tick(at(15)).unwrap();
    h.tick(at(75)).unwrap(); // local stall with a ping in flight: one probe
    h.received(at(76));
    h.tick(at(135)).unwrap(); // last probe answered; even a late tick is safe
    assert_eq!(h.tick(at(195)), Err(HEARTBEAT_TIMEOUT));
}

#[tokio::test]
#[ignore = "real-time 15 s heartbeat and 45 s silence deadline"]
async fn idle_heartbeat_control_frames_do_not_hide_a_stalled_gateway() {
    crate::credentials::deny_os_keychain();
    let (_tx, rx, mut p) = connect().await;
    ready(&mut p, &rx, true).await;
    let (older_tx, older_rx, mut older) = connect().await;
    send(&mut older, heartbeat::ready_frame(false)).await;
    let caps = read(&mut older).await;
    assert_eq!(caps["method"], "client.capabilities");
    send(
        &mut older,
        json!({"jsonrpc":"2.0","id":caps["id"],"result":{}}),
    )
    .await;
    heartbeat::assert_ready(&older_rx);

    // Service the older socket while the other gateway stalls. Leaving Pings
    // unread until after Disconnect would turn the healthy peer into a dead one.
    let stalled = async {
        heartbeat::stall(&mut p).await;
        let reason = disconnected(&rx);
        assert_eq!(reason, "Gateway stopped responding");
        assert!(retryable_disconnect(&reason));
        heartbeat::request_list(&older_tx);
    };
    let healthy = async {
        heartbeat::answer_list(&mut older).await;
        heartbeat::assert_list_result(&older_rx);
        older_tx.send(Command::Disconnect).unwrap();
        assert_eq!(
            heartbeat::next_action(&mut older).await,
            Message::Close(None)
        );
        assert_eq!(disconnected(&older_rx), "Disconnected");
    };
    tokio::join!(stalled, healthy);
}

#[path = "heartbeat.rs"]
mod heartbeat;

#[tokio::test]
async fn upgrade_and_ticket_distinguish_outage_from_rejection_without_body() {
    use tokio::io::AsyncReadExt;
    for (code, retry, oauth) in [
        (401, false, false),
        (403, false, false),
        (404, false, false),
        (429, true, false),
        (503, true, false),
        (521, true, false),
        (530, true, false),
        (401, false, true),
        (403, false, true),
        (429, true, true),
        (503, true, true),
        (521, true, true),
        (530, true, true),
    ] {
        let (l, mut c) = listener().await;
        c.oauth = oauth;
        let (tx, rx) = start(|| {});
        tx.send(Command::Connect(c)).unwrap();
        assert!(matches!(event(&rx), Event::Connecting(_)));
        let mut socket = asking(&l, &mut Vec::new()).await;
        let mut req = Vec::new();
        while !req.ends_with(b"\r\n\r\n") {
            assert!(req.len() < 8192);
            req.push(
                timeout(Duration::from_secs(15), socket.read_u8())
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        if oauth {
            let text = String::from_utf8(req).unwrap().to_lowercase();
            assert!(text.lines().any(|l| l == "content-length: 0"));
            assert!(!text.lines().any(|l| l.starts_with("origin:")));
        }
        socket.write_all(format!("HTTP/1.1 {code} rejected\r\nContent-Length: 7\r\nConnection: close\r\n\r\nprivate").as_bytes()).await.unwrap();
        drop(socket);
        let reason = disconnected(&rx);
        assert_eq!(retryable_disconnect(&reason), retry);
        if code == 429 {
            assert_eq!(
                reason,
                "Too many connections. Wait a moment, then reconnect."
            );
        }
        if matches!(code, 521 | 530) {
            assert_eq!(reason, UNAVAILABLE);
        }
        assert!(
            !reason.contains("private")
                && !reason.contains("token=")
                && !reason.contains("test%26")
        );
    }
}

#[test]
fn handshake_rejects_non_bool_authority_and_non_fallback_hello_error() {
    for bad in [
        json!({}),
        json!({"session_authority": false}),
        json!({"session_authority": "true"}),
        json!({"session_authority": 1}),
        json!({"session_authority": null}),
    ] {
        let (events, _rx) = mpsc::channel();
        let ui = Ui {
            events,
            slot: 0,
            wake: std::sync::Arc::new(|| {}),
        };
        let mut s = Session::new(&ui, String::new());
        let err = s
            .incoming(json!({
                "jsonrpc": "2.0",
                "method": "event",
                "params": {"type": "gateway.ready", "payload": bad},
            }))
            .unwrap_err();
        assert_eq!(err, "This endpoint is not a canonical Hermes gateway");
    }

    let (events, _rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, String::new());
    let hello = s.negotiate(true);
    let err = s
        .incoming(json!({
            "jsonrpc": "2.0",
            "id": hello["id"],
            "error": {"code": 4001, "message": "invalid_params"},
        }))
        .unwrap_err();
    assert_eq!(err, "Gateway rejected the client handshake");
    assert!(!retryable_disconnect(err));
    assert_eq!(gateway_failure_kind(err), None);
}

#[tokio::test]
async fn dropping_command_sender_closes_event_channel_cleanly() {
    let (tx, rx) = start(|| {});
    drop(tx);
    let result = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(3)))
        .await
        .unwrap();
    assert!(matches!(result, Err(mpsc::RecvTimeoutError::Disconnected)));
}

#[tokio::test]
async fn oauth_ticket_skips_second_attempt_when_refresh_returns_same_token() {
    use crate::credentials::{
        NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record,
    };
    use tokio::io::AsyncReadExt;

    let (l, mut c) = listener().await;
    c.oauth = true;
    c.token = "same-tok".into();
    let base = c.url.clone();
    let rec = StoredRecord {
        oauth: Some(NativeTokenSet {
            access_token: "same-tok".into(),
            refresh_token: "ref-tok".into(),
            expires_at: 2_500_000_000,
            provider: "nous".into(),
            user_id: "u1".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    sync_runtime_record(&base, &rec);

    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let srv = tokio::spawn(async move {
        let same_body =
            r#"{"access_token":"same-tok","refresh_token":"ref-2","expires_at":2500000000}"#;
        for (status, body) in [("401 Unauthorized", "{}"), ("200 OK", same_body)] {
            let mut sock = asking(&l, &mut Vec::new()).await;
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(
                    timeout(Duration::from_secs(15), sock.read_u8())
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            // Windows resets a connection closed with part of the request unread.
            sock.shutdown().await.unwrap();
            let _ = timeout(Duration::from_secs(3), sock.read_to_end(&mut buf)).await;
        }
        l
    });

    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    let reason = tokio::task::spawn_blocking(move || {
        assert!(matches!(event(&rx), Event::Connecting(_)));
        disconnected(&rx)
    })
    .await
    .unwrap();
    let listener_after = srv.await.unwrap();
    clear_runtime_record(&base);
    assert_eq!(
        reason,
        "Your sign-in expired or was declined. Sign in again."
    );
    assert!(!retryable_disconnect(&reason));
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    // At most the connection opened ahead for the socket, on which nothing was asked.
    while let Ok(Ok((io, _))) = timeout(Duration::from_millis(50), listener_after.accept()).await {
        assert_ne!(io.peek(&mut [0]).await.unwrap_or_default(), 1);
    }
}

#[tokio::test]
async fn oauth_ticket_rejects_oversized_response_body_and_strips_session_header() {
    use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};
    use tokio::io::AsyncReadExt;

    for chunked in [false, true] {
        let (l, mut c) = listener().await;
        c.oauth = true;
        c.token = "oauth-bearer-sample".into();
        let base = c.url.clone();
        sync_runtime_record(
            &base,
            &StoredRecord {
                headers: vec![
                    ("X-Hermes-Session-Token".into(), "stale-sess".into()),
                    ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
                    ("CF-Access-Client-Id".into(), "cf-ok".into()),
                ],
                ..Default::default()
            },
        );
        let srv = tokio::spawn(async move {
            let mut sock = asking(&l, &mut Vec::new()).await;
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                req.push(
                    timeout(Duration::from_secs(15), sock.read_u8())
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
            let lower = String::from_utf8(req).unwrap().to_ascii_lowercase();
            assert!(!lower.contains("x-hermes-session-token:"));
            assert!(!lower.contains("proxy-authorization:"));
            assert!(lower.contains("cf-access-client-id: cf-ok"));
            let pad = "a".repeat(connection::MAX_TICKET_BODY_BYTES + 32);
            let body = format!(r#"{{"ticket":"ok","pad":"{pad}"}}"#);
            if chunked {
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock
                    .write_all(format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).as_bytes())
                    .await;
            } else {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
            }
        });

        let (tx, rx) = start(|| {});
        tx.send(Command::Connect(c)).unwrap();
        let reason = tokio::task::spawn_blocking(move || {
            assert!(matches!(event(&rx), Event::Connecting(_)));
            disconnected(&rx)
        })
        .await
        .unwrap();
        srv.await.unwrap();
        clear_runtime_record(&base);
        assert_eq!(reason, "Invalid gateway ticket response");
        assert!(!retryable_disconnect(&reason));
    }
}

#[tokio::test]
async fn ticketed_ws_upgrade_strips_stale_session_and_proxy_headers() {
    use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};

    let (l, mut c) = listener().await;
    c.token.clear();
    c.url.push_str("api/ws?ticket=test-only");
    let base = c.url.clone();
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers: vec![
                ("X-Hermes-Session-Token".into(), "stale-sess".into()),
                ("Proxy-Authorization".into(), "Basic cHJveHk=".into()),
                ("CF-Access-Client-Id".into(), "cf-ok".into()),
            ],
            ..Default::default()
        },
    );
    let srv = tokio::spawn(async move {
        let (io, _) = timeout(Duration::from_secs(15), l.accept())
            .await
            .unwrap()
            .unwrap();
        accept_hdr_async(io, |req: &Request, mut reply: Response| {
            assert!(!req.headers().contains_key("x-hermes-session-token"));
            assert!(!req.headers().contains_key("proxy-authorization"));
            assert_eq!(req.headers()["cf-access-client-id"], "cf-ok");
            reply.headers_mut().insert(
                "sec-websocket-protocol",
                "hermes-gateway-v1".parse().unwrap(),
            );
            Ok(reply)
        })
        .await
        .unwrap()
    });
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = srv.await.unwrap();
    ready(&mut p, &rx, false).await;
    clear_runtime_record(&base);
    tx.send(Command::Disconnect).unwrap();
    assert!(matches!(event(&rx), Event::Disconnected(_)));
}

#[tokio::test]
async fn ws_upgrade_strips_stale_auth_and_scope_headers_and_rejects_bad_oauth_bearer() {
    use crate::credentials::{StoredRecord, clear_runtime_record, sync_runtime_record};

    for ticketed in [true, false] {
        let (l, mut c) = listener().await;
        if ticketed {
            c.token.clear();
            c.url.push_str("api/ws?ticket=test-only");
        }
        let base = c.url.clone();
        sync_runtime_record(
            &base,
            &StoredRecord {
                headers: vec![
                    ("Authorization".into(), format!("{} stale-bearer", "Bearer")),
                    ("X-Hermes-Session-Token".into(), "stale-sess".into()),
                    ("X-Hermes-Profile".into(), "spoof-prof".into()),
                    ("X-Hermes-Connection-Id".into(), "spoof-conn".into()),
                    ("X-Hermes-Gateway-Ticket".into(), "stale-ticket".into()),
                    ("CF-Access-Client-Id".into(), "cf-ok".into()),
                ],
                ..Default::default()
            },
        );
        let srv = tokio::spawn(async move {
            let (io, _) = timeout(Duration::from_secs(15), l.accept())
                .await
                .unwrap()
                .unwrap();
            accept_hdr_async(io, move |req: &Request, mut reply: Response| {
                for blocked in [
                    "authorization",
                    "x-hermes-session-token",
                    "x-hermes-profile",
                    "x-hermes-connection-id",
                    "x-hermes-gateway-ticket",
                ] {
                    assert!(
                        !req.headers().contains_key(blocked),
                        "ticketed={ticketed} leaked {blocked}"
                    );
                }
                assert_eq!(req.headers()["cf-access-client-id"], "cf-ok");
                if ticketed {
                    reply.headers_mut().insert(
                        "sec-websocket-protocol",
                        "hermes-gateway-v1".parse().unwrap(),
                    );
                }
                Ok(reply)
            })
            .await
            .unwrap()
        });
        let _socket = dial(c).await.unwrap();
        let _peer = srv.await.unwrap();
        clear_runtime_record(&base);
    }

    let (l, base_conn) = listener().await;
    for bad in ["", "   ", "tok bad", "tok\tbad", "tok\r\nbad", "tok\x7f"] {
        let mut c = base_conn.clone();
        c.oauth = true;
        c.token = bad.into();
        let err = dial(c).await.expect_err("invalid bearer must fail");
        assert_eq!(err, "Sign in again to connect", "token={bad:?}");
    }
    let std_l = l.into_std().unwrap();
    std_l.set_nonblocking(true).unwrap();
    assert_eq!(
        std_l.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn oauth_ticket_forced_refresh_transport_error_is_retryable() {
    use crate::credentials::{
        NativeTokenSet, StoredRecord, clear_runtime_record, sync_runtime_record,
    };
    use tokio::io::AsyncReadExt;

    let (l, mut c) = listener().await;
    c.oauth = true;
    c.token = "expired-tok".into();
    let base = c.url.clone();
    sync_runtime_record(
        &base,
        &StoredRecord {
            oauth: Some(NativeTokenSet {
                access_token: "expired-tok".into(),
                refresh_token: "ref-tok".into(),
                expires_at: 2_500_000_000,
                provider: "nous".into(),
                user_id: "u1".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let srv = tokio::spawn(async move {
        for status in ["401 Unauthorized", "503 Service Unavailable"] {
            let mut sock = asking(&l, &mut Vec::new()).await;
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(
                    timeout(Duration::from_secs(15), sock.read_u8())
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{{}}"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    let reason = tokio::task::spawn_blocking(move || {
        assert!(matches!(event(&rx), Event::Connecting(_)));
        disconnected(&rx)
    })
    .await
    .unwrap();
    srv.await.unwrap();
    clear_runtime_record(&base);
    assert_eq!(reason, "Cannot reach gateway for sign-in");
    assert!(retryable_disconnect(&reason));
}
