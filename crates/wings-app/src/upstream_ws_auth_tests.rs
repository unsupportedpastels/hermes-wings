use super::*;
use crate::globals::{ProtocolClientGlobal as Pcg, WebViewHostGlobal, register_globals};
use crate::upstream::connection_store::SavedConnection;
use crate::{RuntimeOptions, install_test_guards};
use gpui::BorrowAppContext;
use std::io::{Read, Write};
use std::net::TcpListener;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::{api::Event, core::Client, core::Phase};
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

enum MockReply {
    Http {
        status: &'static str,
        body: &'static str,
        extra: &'static str,
    },
    Ws {
        echo_protocol: Option<&'static str>,
    },
    Gate {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        status: &'static str,
        body: &'static str,
    },
}

fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = input.to_vec();
    let bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (slot, &word) in w[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, tmp);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TAB: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TAB[((n >> 18) & 63) as usize] as char);
        out.push(TAB[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TAB[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TAB[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then_some(v.trim())
    })
}

fn spawn_mock(replies: Vec<MockReply>) -> (u16, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("addr").port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    let handle = thread::spawn(move || {
        for reply in replies {
            let (mut sock, _) = listener.accept().expect("accept");
            let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
            let (mut buf, mut tmp) = (Vec::new(), [0u8; 4096]);
            while let Ok(n) = sock.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            seen_bg.lock().unwrap().push(head.clone());
            match reply {
                MockReply::Http {
                    status,
                    body,
                    extra,
                } => {
                    let raw = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(raw.as_bytes());
                }
                MockReply::Gate {
                    entered,
                    release,
                    status,
                    body,
                } => {
                    let _ = entered.send(());
                    let _ = release.recv_timeout(Duration::from_secs(3));
                    let raw = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(raw.as_bytes());
                }
                MockReply::Ws { echo_protocol } => {
                    let key = header_value(&head, "sec-websocket-key").expect("ws key");
                    let accept = base64_encode(&sha1_digest(format!("{key}{WS_GUID}").as_bytes()));
                    let proto = echo_protocol
                        .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
                        .unwrap_or_default();
                    let raw = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{proto}\r\n"
                    );
                    let _ = sock.write_all(raw.as_bytes());
                    let _ = sock.flush();
                    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut drain = [0u8; 256];
                    let _ = sock.read(&mut drain);
                }
            }
        }
    });
    (port, seen, handle)
}

fn http(status: &'static str, body: &'static str) -> MockReply {
    MockReply::Http {
        status,
        body,
        extra: "",
    }
}

fn gw_conn(port: u16, token: &str, oauth: bool) -> Connection {
    Connection {
        url: format!("http://127.0.0.1:{port}"),
        token: token.into(),
        oauth,
        profile: "default".into(),
    }
}

fn gw_target() -> WsTicketTarget {
    WsTicketTarget {
        socket: WsSocketKind::Gateway,
        connection_id: "local".into(),
        profile: "default".into(),
        plugin_id: None,
        path: None,
    }
}

fn extract_loopback_token(protocols: &[String]) -> String {
    protocols
        .iter()
        .find_map(|p| p.strip_prefix("hermes-gateway-ticket."))
        .expect("ticket subprotocol")
        .to_owned()
}

#[test]
fn ticket_success_uses_ticket_only_without_session_token() {
    install_test_guards();
    let secret = "sess-tok-unused-11";
    let (port, seen, srv) = spawn_mock(vec![
        http("200 OK", r#"{"ticket":"tkt_upstream_ok","ttl_seconds":30}"#),
        MockReply::Ws {
            echo_protocol: Some("hermes-gateway-v1"),
        },
    ]);
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(gw_conn(port, secret, false)));
    let minted = up.mint_ws_ticket(&gw_target()).expect("mint ticket");
    assert_eq!(
        minted.protocols,
        vec![
            "hermes-gateway-v1".to_owned(),
            "hermes-gateway-ticket.tkt_upstream_ok".to_owned()
        ]
    );
    assert!(!minted.ws_url.contains(secret));
    let req = WsUpstreamRequest {
        socket: WsSocketKind::Gateway,
        query: Some("native_dial=1&ticket=tkt_upstream_ok".into()),
        protocols: minted.protocols,
    };
    let handle = up.open_ws(&req).expect("open upstream ws");
    assert_eq!(
        handle.selected_protocol.as_deref(),
        Some("hermes-gateway-v1")
    );
    let _ = handle.outbound.send(WsFrame::Close(None));
    drop(handle);
    srv.join().expect("join server");
    let got = seen.lock().unwrap();
    assert_eq!(got.len(), 2);
    let ws_head = &got[1];
    assert!(ws_head.starts_with("GET /api/ws HTTP/1.1\r\n"));
    assert_eq!(
        header_value(ws_head, "sec-websocket-protocol"),
        Some("hermes-gateway-v1, hermes-gateway-ticket.tkt_upstream_ok")
    );
    assert!(header_value(ws_head, "x-hermes-session-token").is_none());
    assert!(header_value(ws_head, "authorization").is_none());
    assert!(header_value(ws_head, "origin").is_none());
    assert!(!ws_head.contains(secret));
}

#[test]
fn non_webapp_fallback_mints_csprng_ticket_and_dials_with_session_token() {
    install_test_guards();
    let secret = "sess-tok-gw&42=ok";
    let (port, seen, srv) = spawn_mock(vec![
        http(
            "404 Not Found",
            r#"{"detail":"Webapp gateway tickets are unavailable on this surface"}"#,
        ),
        http("401 Unauthorized", r#"{"detail":"Unauthorized"}"#),
        MockReply::Ws {
            echo_protocol: None,
        },
        http("403 Forbidden", r#"{"detail":"Forbidden"}"#),
        http("405 Method Not Allowed", r#"{"detail":"Not Allowed"}"#),
        http("405 Method Not Allowed", r#"{"detail":"Not Allowed"}"#),
        http("401 Unauthorized", r#"{"detail":"no_cookie"}"#),
        http("404 Not Found", r#"{"detail":"Not Found"}"#),
        http("404 Not Found", r#"{"detail":"Not Found"}"#),
        http(
            "404 Not Found",
            r#"{"detail":"Profile 'ghost' does not exist."}"#,
        ),
        http("500 Internal Server Error", r#"{"detail":"boom"}"#),
        http("429 Too Many Requests", r#"{"detail":"slow down"}"#),
        MockReply::Http {
            status: "302 Found",
            body: "",
            extra: "Location: https://example.test/login\r\n",
        },
    ]);
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(gw_conn(port, secret, false)));

    let first = up.mint_ws_ticket(&gw_target()).expect("404->401 fallback");
    let tok1 = extract_loopback_token(&first.protocols);
    assert_eq!(tok1.len(), 43);
    assert!(!tok1.contains(secret) && !first.ws_url.contains(secret));
    assert!(first.ws_url.contains(&tok1));

    let req = WsUpstreamRequest {
        socket: WsSocketKind::Gateway,
        query: Some(format!("native_dial=1&ticket={tok1}&profile=default")),
        protocols: first.protocols.clone(),
    };
    let handle = up.open_ws(&req).expect("direct token dial succeeds");
    // Reflects public protocol for browser RFC 6455 compatibility when upstream omits it.
    assert_eq!(
        handle.selected_protocol.as_deref(),
        Some("hermes-gateway-v1")
    );
    let _ = handle.outbound.send(WsFrame::Close(None));
    drop(handle);
    // Single-use loopback ticket cannot be replayed.
    assert!(matches!(
        up.open_ws(&req),
        Err(UpstreamError::Unauthorized(_))
    ));

    // 403, 405->405, 401, and 404->404 all produce distinct CSPRNG loopback tickets.
    let mut prev = tok1.clone();
    for _ in 0..4 {
        let m = up.mint_ws_ticket(&gw_target()).expect("fallback ticket");
        let tok = extract_loopback_token(&m.protocols);
        assert_eq!(tok.len(), 43);
        assert!(tok != prev && !tok.contains(secret));
        prev = tok;
    }

    // Missing-profile 404, 500, 429, and 302 must NOT fall back.
    let ghost = WsTicketTarget {
        profile: "ghost".into(),
        ..gw_target()
    };
    assert_eq!(
        up.mint_ws_ticket(&ghost),
        Err(UpstreamError::HttpStatus(404))
    );
    assert_eq!(
        up.mint_ws_ticket(&gw_target()),
        Err(UpstreamError::HttpStatus(500))
    );
    assert_eq!(
        up.mint_ws_ticket(&gw_target()),
        Err(UpstreamError::HttpStatus(429))
    );
    assert!(matches!(
        up.mint_ws_ticket(&gw_target()),
        Err(UpstreamError::Transport(_))
    ));

    srv.join().expect("join server");
    let got = seen.lock().unwrap();
    let ws_head = &got[2];
    assert!(
        ws_head.starts_with("GET /api/ws?profile=default&token=sess-tok-gw%2642%3Dok HTTP/1.1\r\n"),
        "ws_head={ws_head}"
    );
    assert!(!ws_head.contains("native_dial") && !ws_head.contains(&tok1));
    assert!(header_value(ws_head, "sec-websocket-protocol").is_none());
    assert_eq!(
        header_value(ws_head, "x-hermes-session-token"),
        Some(secret)
    );
    assert!(header_value(ws_head, "origin").is_none());

    // Direct `open_upstream_ws_with_token` strips ticket subprotocols and keeps non-ticket ones.
    let (p2, seen2, srv2) = spawn_mock(vec![MockReply::Ws {
        echo_protocol: Some("hermes-gateway-v1"),
    }]);
    let s2 = ws_tunnel::open_upstream_ws_with_token(
        &gw_conn(p2, "tok-direct", false),
        "/api/ws",
        None,
        &[
            "hermes-gateway-v1".into(),
            "hermes-gateway-ticket.loopback-only".into(),
            "hermes-gateway-ticket.".into(),
        ],
    )
    .expect("direct helper dial");
    assert_eq!(s2.selected_protocol.as_deref(), Some("hermes-gateway-v1"));
    drop(s2);
    srv2.join().expect("join srv2");
    let h2 = &seen2.lock().unwrap()[0];
    assert_eq!(
        header_value(h2, "sec-websocket-protocol"),
        Some("hermes-gateway-v1")
    );
    assert!(!h2.contains("loopback-only"));
}

#[test]
fn oauth_and_auth_rejections_fail_closed_without_leaking_secrets() {
    install_test_guards();
    let oauth_secret = "oauth-bearer-canary-77";
    let sess_secret = "sess-canary-88";
    let (port, _seen, srv) = spawn_mock(vec![
        http("404 Not Found", oauth_secret),
        http("401 Unauthorized", oauth_secret),
        http("401 Unauthorized", oauth_secret),
        http("403 Forbidden", oauth_secret),
        http("404 Not Found", r#"{"detail":"Not Found"}"#),
        http("404 Not Found", oauth_secret),
        http("403 Forbidden", r#"{"detail":"no ticket"}"#),
        http("401 Unauthorized", sess_secret),
    ]);
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(gw_conn(port, oauth_secret, true)));
    for want in [401u16, 401, 403, 404] {
        let err = up.mint_ws_ticket(&gw_target()).unwrap_err();
        assert!(!err.to_string().contains(oauth_secret), "want={want}");
        match want {
            401 => assert!(matches!(err, UpstreamError::Unauthorized(_))),
            403 => assert!(matches!(err, UpstreamError::Forbidden(_))),
            other => assert_eq!(err, UpstreamError::HttpStatus(other)),
        }
    }
    assert!(up.ws_tickets.is_empty() && up.direct_ws_tickets.is_empty());

    // Direct WS helper refuses oauth, non-graphic tokens, and caller-supplied token query.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let silent_port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    for bad in [
        gw_conn(silent_port, oauth_secret, true),
        gw_conn(silent_port, "bad token", false),
    ] {
        assert!(ws_tunnel::open_upstream_ws_with_token(&bad, "/api/ws", None, &[]).is_err());
    }
    assert!(
        ws_tunnel::open_upstream_ws_with_token(
            &gw_conn(silent_port, "ok", false),
            "/api/ws",
            Some("%74oken=injected"),
            &[],
        )
        .is_err()
    );
    assert!(matches!(
        listener.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    // When direct-token upstream WS itself rejects with 401, fail closed without leaking.
    up.set_connection(Some(gw_conn(port, sess_secret, false)));
    let minted = up.mint_ws_ticket(&gw_target()).expect("fallback ticket");
    let err = up
        .open_ws(&WsUpstreamRequest {
            socket: WsSocketKind::Gateway,
            query: None,
            protocols: minted.protocols,
        })
        .unwrap_err();
    assert!(matches!(err, UpstreamError::Unauthorized(_)));
    assert!(!err.to_string().contains(sess_secret));
    srv.join().expect("join server");
}

#[test]
fn epoch_bump_in_flight_rotation_and_socket_mismatch_reject_direct_tickets() {
    install_test_guards();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (port, _seen, srv) = spawn_mock(vec![
        http("403 Forbidden", r#"{"detail":"no ticket"}"#),
        http("403 Forbidden", r#"{"detail":"no ticket"}"#),
        MockReply::Gate {
            entered: entered_tx,
            release: release_rx,
            status: "403 Forbidden",
            body: r#"{"detail":"no ticket"}"#,
        },
    ]);
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(gw_conn(port, "tok-a", false)));
    let m1 = up.mint_ws_ticket(&gw_target()).unwrap();
    let m2 = up.mint_ws_ticket(&gw_target()).unwrap();

    // Socket-kind mismatch consumes and rejects the direct ticket.
    assert!(matches!(
        up.open_ws(&WsUpstreamRequest {
            socket: WsSocketKind::HostTerminal,
            query: None,
            protocols: m1.protocols.clone(),
        }),
        Err(UpstreamError::Unauthorized(_))
    ));
    assert!(matches!(
        up.open_ws(&WsUpstreamRequest {
            socket: WsSocketKind::Gateway,
            query: None,
            protocols: m1.protocols,
        }),
        Err(UpstreamError::Unauthorized(_))
    ));

    // Connection rotation bumps epoch and revokes outstanding direct tickets.
    up.set_connection(Some(gw_conn(port, "tok-b", false)));
    assert!(matches!(
        up.open_ws(&WsUpstreamRequest {
            socket: WsSocketKind::Gateway,
            query: None,
            protocols: m2.protocols,
        }),
        Err(UpstreamError::Unauthorized(_))
    ));
    assert!(up.direct_ws_tickets.is_empty());

    // Connection change while minting rejects registration.
    let up_bg = up.clone();
    let t = thread::spawn(move || up_bg.mint_ws_ticket(&gw_target()));
    entered_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    up.set_connection(Some(gw_conn(port, "tok-c", false)));
    release_tx.send(()).unwrap();
    assert!(matches!(
        t.join().unwrap(),
        Err(UpstreamError::Transport(_))
    ));
    assert!(up.direct_ws_tickets.is_empty());
    srv.join().expect("join server");
}

#[test]
fn relay_and_sibling_sockets_preserve_scope_and_never_fall_back() {
    install_test_guards();
    let relay_target = WsTicketTarget {
        socket: WsSocketKind::Relay,
        connection_id: "remote-1".into(),
        profile: "atlas".into(),
        plugin_id: Some("kanban".into()),
        path: Some("/api/relay/remote-1/api/plugins/kanban/ws".into()),
    };
    let scoped = build_scoped_ticket_request(&relay_target);
    assert_eq!(scoped.socket, "relay");
    assert_eq!(scoped.plugin.as_deref(), Some("kanban"));
    assert_eq!(scoped.connection_id.as_deref(), Some("remote-1"));
    assert_eq!(scoped.profile.as_deref(), Some("atlas"));

    let relay_no_plugin = WsTicketTarget {
        plugin_id: None,
        path: None,
        ..relay_target.clone()
    };
    assert_eq!(
        build_scoped_ticket_request(&relay_no_plugin).connection_id,
        None
    );

    let (port, _seen, srv) = spawn_mock(vec![
        http(
            "200 OK",
            r#"{"ticket":"tkt_relay_1","plugin":"kanban","connection_id":"remote-1"}"#,
        ),
        http("404 Not Found", r#"{"detail":"unavailable"}"#),
        http("401 Unauthorized", r#"{"detail":"unauth"}"#),
        http("403 Forbidden", r#"{"detail":"forbidden"}"#),
        http("404 Not Found", r#"{"detail":"unavailable"}"#),
        http("404 Not Found", r#"{"detail":"unavailable"}"#),
        http("404 Not Found", r#"{"detail":"unavailable"}"#),
    ]);
    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(gw_conn(port, "tok-relay", false)));
    let ok = up.mint_ws_ticket(&relay_target).expect("relay ticket");
    assert_eq!(
        ok.protocols,
        vec![
            "hermes-plugin-v1".to_owned(),
            "hermes-plugin-ticket.tkt_relay_1".to_owned()
        ]
    );
    assert_eq!(
        up.mint_ws_ticket(&relay_target),
        Err(UpstreamError::HttpStatus(404))
    );
    assert!(matches!(
        up.mint_ws_ticket(&relay_target),
        Err(UpstreamError::Unauthorized(_))
    ));
    assert!(matches!(
        up.mint_ws_ticket(&relay_target),
        Err(UpstreamError::Forbidden(_))
    ));
    for kind in [
        WsSocketKind::HostTerminal,
        WsSocketKind::SpeakStream,
        WsSocketKind::TranscribeStream,
    ] {
        let t = WsTicketTarget {
            socket: kind,
            ..gw_target()
        };
        assert_eq!(up.mint_ws_ticket(&t), Err(UpstreamError::HttpStatus(404)));
    }
    assert!(up.direct_ws_tickets.is_empty());
    srv.join().expect("join server");
}

#[gpui::test]
fn online_transition_notifies_mounted_secondary_webview_once_per_transition(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-qa6-notify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ((tx, _rx), opts) = (unbounded_channel(), RuntimeOptions::default());
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        cx.set_global(Pcg(Client::new(tx)));
    });
    let win = cx.add_window(|w, cx| crate::workspace::WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, window, cx| {
        ws.secondary
            .upstream()
            .set_connection_store_dir(dir.clone());
        let saved = SavedConnection {
            id: "rem-9".into(),
            label: "Remote".into(),
            kind: "remote".into(),
            url: "https://remote.example".into(),
            is_primary: true,
            ..Default::default()
        };
        ws.secondary
            .upstream()
            .with_store(|s| s.save_all(vec![saved]))
            .unwrap();
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let cl = rec.clone();
        ws.secondary.slot_handle = Some(
            cx.update_global::<WebViewHostGlobal, _>(|g, _| {
                g.test_host_mut()
                    .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
            })
            .unwrap(),
        );
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
        let count_changed = |r: &RecordingWebView| -> Vec<Value> {
            const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
            r.calls()
                .into_iter()
                .filter_map(|c| {
                    serde_json::from_str::<Value>(c.strip_prefix(PFX)?.strip_suffix(')')?).ok()
                })
                .filter(|v| v["type"] == "host.connectionsChanged")
                .collect()
        };

        cx.update_global::<Pcg, _>(|g, _| {
            g.0.connect(gw_conn(18699, "tok-live", false));
            g.0.event(Event::Connecting("dialing".into()));
        });
        ws.sync_from_client(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Connecting));
        assert!(count_changed(&rec).is_empty());

        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Connected));
        ws.sync_from_client(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Online));
        let first = count_changed(&rec);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["payload"]["reason"], "updated");

        // Steady-state sync while still Online does not emit a duplicate notification.
        ws.sync_from_client(window, cx);
        assert_eq!(count_changed(&rec).len(), 1);

        // Lost -> force_reconnect -> Online notifies again.
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Disconnected("drop".into())));
        ws.sync_from_client(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Lost));
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.force_reconnect();
            g.0.event(Event::Connecting(String::new()));
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(window, cx);
        assert_eq!(ws.live.last_phase, Some(Phase::Online));
        assert_eq!(count_changed(&rec).len(), 2);
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
