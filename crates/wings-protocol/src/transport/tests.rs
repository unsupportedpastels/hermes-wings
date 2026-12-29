#[path = "tests/liveness_tests.rs"]
mod liveness_tests;
mod wire;
use super::connection::{endpoint, is_reserved_runtime_header, ticket_endpoint};
use super::*;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

#[test]
fn secure_endpoints() {
    let parse = |url: &str| {
        endpoint(&Connection {
            url: url.into(),
            ..Default::default()
        })
    };
    for bad in [
        "ws://host.invalid",
        "http://localhost.invalid",
        "ws://192.0.2.2",
        "wss://user@host.invalid",
        "https://host.invalid?x=1",
        "https://host.invalid\\evil",
        "https://host.invalid\r\n/api",
        "https://host.invalid/a\x01b",
        "https://host.invalid/a\x7fb",
        "ftp://localhost",
        "ws://localhost/?ticket=x&ticket=y",
        "ws://localhost/?ticket=a%2Cz",
        "ws://localhost/?ticket=",
    ] {
        assert!(parse(bad).is_err(), "accepted {bad:?}");
    }
    for (url, expected) in [
        ("https://host.invalid", "wss://host.invalid/api/ws"),
        ("https://host.invalid/", "wss://host.invalid/api/ws"),
        (
            "https://host.invalid/hermes",
            "wss://host.invalid/hermes/api/ws",
        ),
        (
            "https://host.invalid/hermes/",
            "wss://host.invalid/hermes/api/ws",
        ),
        (
            "https://host.invalid/hermes/api/ws",
            "wss://host.invalid/hermes/api/ws",
        ),
        (
            "https://host.invalid/hermes?ticket=abc-1_2.3",
            "wss://host.invalid/hermes/api/ws?ticket=abc-1_2.3",
        ),
        ("https://host.invalid/gw/", "wss://host.invalid/gw/api/ws"),
        ("wss://host.invalid/api/ws/", "wss://host.invalid/api/ws"),
        ("http://127.0.0.1:1234", "ws://127.0.0.1:1234/api/ws"),
        ("ws://[::1]:1234", "ws://[::1]:1234/api/ws"),
    ] {
        assert_eq!(parse(url).unwrap().as_str(), expected);
    }
    for (ws_url, expected) in [
        (
            "wss://host.invalid/api/ws",
            "https://host.invalid/api/auth/ws-ticket",
        ),
        (
            "wss://host.invalid/hermes/api/ws?ticket=drop-me",
            "https://host.invalid/hermes/api/auth/ws-ticket",
        ),
        (
            "ws://127.0.0.1:1234/prefix/api/ws",
            "http://127.0.0.1:1234/prefix/api/auth/ws-ticket",
        ),
    ] {
        let parsed = url::Url::parse(ws_url).unwrap();
        assert_eq!(ticket_endpoint(&parsed).unwrap().as_str(), expected);
    }
    assert!(is_reserved_runtime_header("Origin", true));
    assert!(is_reserved_runtime_header("Origin", false));
    assert!(is_reserved_runtime_header("Content-Length", false));
    assert!(is_reserved_runtime_header("Connection", false));
    assert!(is_reserved_runtime_header("Upgrade", false));
    assert!(is_reserved_runtime_header("Proxy-Connection", true));
    assert!(is_reserved_runtime_header("Proxy-Authorization", true));
    assert!(is_reserved_runtime_header("Proxy-Authorization", false));
    for hdr in [
        "Authorization",
        "X-Hermes-Session-Token",
        "X-Hermes-Profile",
        "X-Hermes-Connection-Id",
        "X-Hermes-Gateway-Ticket",
    ] {
        assert!(is_reserved_runtime_header(hdr, false), "http {hdr}");
        assert!(is_reserved_runtime_header(hdr, true), "ws {hdr}");
    }
    assert!(is_reserved_runtime_header("Sec-WebSocket-Key", true));
    assert!(is_reserved_runtime_header("Sec-Fetch-Site", true));
    assert!(!is_reserved_runtime_header("CF-Access-Client-Id", true));
    assert!(!is_reserved_runtime_header("CF-Access-Client-Id", false));
}

type Peer = WebSocketStream<TcpStream>;

async fn listener() -> (TcpListener, Connection) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let c = Connection {
        url: format!("http://{}/prefix/", listener.local_addr().unwrap()),
        profile: "lab".into(),
        token: "test&+".into(),
        oauth: false,
    };
    (listener, c)
}

async fn peer(listener: &TcpListener, ticket: bool) -> Peer {
    peer_after(listener, ticket, &mut Vec::new()).await
}

async fn peer_after(listener: &TcpListener, ticket: bool, quiet: &mut Vec<TcpStream>) -> Peer {
    let io = asking(listener, quiet).await;
    accept_hdr_async(io, move |req: &Request, mut reply: Response| {
        assert!(!req.headers().contains_key("origin"));
        let proto = "sec-websocket-protocol";
        if ticket {
            assert_eq!(req.uri(), "/prefix/api/ws");
            assert!(req.headers()[proto] == "hermes-gateway-v1, hermes-gateway-ticket.test-only");
            reply
                .headers_mut()
                .insert(proto, "hermes-gateway-v1".parse().unwrap());
        } else {
            assert!(req.uri() == "/prefix/api/ws?token=test%26%2B");
            assert!(!req.headers().contains_key(proto));
        }
        Ok(reply)
    })
    .await
    .unwrap()
}

fn event(rx: &Rx) -> Event {
    rx.recv_timeout(Duration::from_secs(15)).unwrap()
}

async fn receive(p: &mut Peer) -> Message {
    tokio::time::timeout(Duration::from_secs(15), p.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn read(p: &mut Peer) -> Value {
    serde_json::from_str(receive(p).await.to_text().unwrap()).unwrap()
}

async fn send(p: &mut Peer, value: Value) {
    p.send(Message::text(value.to_string())).await.unwrap();
}

async fn ready(p: &mut Peer, rx: &Rx, folded: bool) {
    send(
        p,
        json!({
            "jsonrpc":"2.0", "method":"event", "params": {
                "type":"gateway.ready", "payload": {
                    "session_authority":true, "resumed_handshake":folded, "heartbeat":true
                }
            }
        }),
    )
    .await;
    let req = read(p).await;
    let caps = json!({"server_requests":["clarify"],"device_bridge":true});
    let decl = if folded {
        assert_eq!(req["method"], "client.hello");
        &req["params"]["capabilities"]
    } else {
        assert_eq!(req["method"], "client.capabilities");
        &req["params"]
    };
    assert_eq!(decl["server_requests"], true);
    assert!(decl.get("device").is_none());
    assert!(
        matches!(event(rx), Event::Notification {method,params} if method=="event" && params["type"]=="gateway.ready")
    );
    if folded {
        assert!(matches!(event(rx), Event::Connected));
    }
    assert!(rx.try_recv().is_err());
    let result = if folded {
        json!({"capabilities_result":caps,"open_requests":[]})
    } else {
        caps.clone()
    };
    send(p, json!({"jsonrpc":"2.0","id":req["id"],"result":result})).await;
    if !folded {
        assert!(matches!(event(rx), Event::Connected));
    }
    assert!(
        matches!(event(rx),Event::Notification {method,params} if method=="native.capabilities" && params==caps)
    );
}

#[path = "tests/handshake_tests.rs"]
pub(crate) mod handshake;
use handshake::asking;

#[tokio::test]
async fn duplex_and_replace() {
    let (listener, mut c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c.clone())).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    ready(&mut p, &rx, true).await;
    let list = || Command::Rpc {
        id: 7,
        method: "session.list".into(),
        params: json!({"scope":"stored"}),
    };
    tx.send(list()).unwrap();
    assert_eq!(
        read(&mut p).await,
        json!({"jsonrpc":"2.0","id":7,"method":"session.list","params":{"scope":"stored","profile":"lab"}})
    );
    send(
        &mut p,
        json!({"jsonrpc":"2.0","id":"srq-3","method":"clarify","params":{"question":"test"}}),
    )
    .await;
    assert!(
        matches!(event(&rx),Event::Request {id,method,params} if method=="clarify" && id=="srq-3" && params["question"]=="test")
    );
    tx.send(Command::Notify {
        method: "test.notify".into(),
        params: json!({}),
    })
    .unwrap();
    assert_eq!(
        read(&mut p).await,
        json!({"jsonrpc":"2.0","method":"test.notify","params":{}})
    );
    tx.send(Command::Reply {
        id: json!("srq-3"),
        result: Ok(json!({"answer":"no"})),
    })
    .unwrap();
    assert_eq!(
        read(&mut p).await,
        json!({"jsonrpc":"2.0","id":"srq-3","result":{"answer":"no"}})
    );
    send(
        &mut p,
        json!({"jsonrpc":"2.0","id":7,"result":{"sessions":[]}}),
    )
    .await;
    assert!(matches!(event(&rx), Event::Result{id:7,result:Ok(v)} if v["sessions"]==json!([])));
    tx.send(list()).unwrap();
    assert_eq!(read(&mut p).await["id"], 7);
    c.token.clear();
    c.url.push_str("api/ws?ticket=test-only");
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(receive(&mut p).await, Message::Close(_)));
    assert!(matches!(
        event(&rx),
        Event::Result {
            id: 7,
            result: Err(_)
        }
    ));
    assert!(matches!(event(&rx), Event::Disconnected(_)));
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, true).await;
    ready(&mut p, &rx, false).await;
    send(
        &mut p,
        json!({"jsonrpc":"2.0","id":"srq-4","method":"device.exec","params":{"session_id":"test"}}),
    )
    .await;
    assert!(
        matches!(event(&rx),Event::Request {id,method,params} if method=="device.exec" && id=="srq-4" && params["session_id"]=="test")
    );
    tx.send(Command::Reply {
        id: json!("srq-4"),
        result: Err("not supported".into()),
    })
    .unwrap();
    let decline = read(&mut p).await;
    assert_eq!(decline["id"], "srq-4");
    assert_eq!(decline["error"]["code"], -32601);
    tx.send(Command::Disconnect).unwrap();
    assert!(matches!(receive(&mut p).await, Message::Close(_)));
    assert!(matches!(event(&rx), Event::Disconnected(_)));
}

#[tokio::test]
async fn cancel_before_ready_and_reject_non_authority() {
    let (listener, c) = listener().await;
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c.clone())).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let _pending = peer(&listener, false).await;
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Disconnected(_)));
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut p = peer(&listener, false).await;
    send(
        &mut p,
        json!({"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{}}}),
    )
    .await;
    assert!(matches!(event(&rx), Event::Disconnected(_)));
}
#[tokio::test]
async fn tls_does_not_fall_back_to_http() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (listener, mut c) = listener().await;
    c.url = c.url.replacen("http:", "https:", 1);
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx),Event::Connecting(msg) if !msg.contains("test")));
    let (mut io, _) = timeout(Duration::from_secs(15), listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(io.read_u8().await.unwrap(), 0x16); // TLS handshake, not HTTP upgrade
    io.write_all(b"HTTP/1.1 403 test\r\n\r\n").await.unwrap();
    assert!(
        matches!(event(&rx),Event::Disconnected(msg) if msg.contains("TLS") && !msg.contains("test"))
    );
}

#[test]
fn groups_route_keeps_room_owner_only() {
    let (events, _rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "atlas".into());
    s.phase = Phase::Open;
    for (i, m) in [
        "groups.send",
        "groups.state",
        "groups.log",
        "groups.disband",
        "groups.capabilities",
        "groups.attachment.upload",
        "groups.attachment.download",
        "groups.members.update",
        "groups.create",
        "prompt.submit",
    ]
    .iter()
    .enumerate()
    {
        let frame = s.outgoing(Command::Rpc {
            id: i as u64 + 1,
            method: m.to_string(),
            params: json!({"profile":"birch","room_id":"garden"}),
        });
        if i < 8 {
            assert_eq!(frame.unwrap()["params"]["profile"], "birch", "{m}");
        } else {
            assert!(frame.is_none(), "{m}");
        }
    }
    for (i, m) in [
        "groups.attachment.upload",
        "groups.attachment.download",
        "groups.members.update",
    ]
    .iter()
    .enumerate()
    {
        let frame = s.outgoing(Command::Rpc {
            id: 100 + i as u64,
            method: m.to_string(),
            params: json!({"profile":"birch"}),
        });
        assert!(frame.is_none(), "{m} without room_id");
    }
}

#[tokio::test]
async fn large_group_attachment_download_reply_stays_connected() {
    let (tx, rx, mut p) = wire::connect().await;
    ready(&mut p, &rx, true).await;
    tx.send(Command::Rpc {
        id: 10,
        method: "groups.attachment.download".into(),
        params: json!({"room_id":"r1","event_id":"e1","attachment_id":"att_0"}),
    })
    .unwrap();
    assert_eq!(read(&mut p).await["id"], 10);
    let n = crate::groups::attachments::MAX_ATTACHMENT_BASE64_BYTES;
    assert_eq!(n, 20_000_000);
    let mut raw = String::with_capacity(n + 64);
    raw.push_str(r#"{"jsonrpc":"2.0","id":10,"result":{"data_base64":""#);
    raw.extend(std::iter::repeat_n('A', n));
    raw.push_str(r#""}}"#);
    p.send(Message::text(raw)).await.unwrap();
    let got = tokio::task::spawn_blocking(move || (rx.recv_timeout(Duration::from_secs(15)), rx))
        .await
        .unwrap();
    let rx = got.1;
    assert!(
        matches!(got.0.unwrap(), Event::Result { id: 10, result: Ok(v) }
            if v["data_base64"].as_str().map(str::len) == Some(n))
    );
    tx.send(Command::Rpc {
        id: 11,
        method: "session.list".into(),
        params: json!({}),
    })
    .unwrap();
    assert_eq!(read(&mut p).await["id"], 11);
    assert!(rx.try_recv().is_err());
}
#[test]
fn inbox_missing_method_does_not_change_other_frames() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "blue".into());
    s.phase = Phase::Open;
    for (id, method, code, want) in [
        (1, "inbox.list", -32601, "Method not found: inbox.list"),
        (2, "session.list", -32601, "-32601: original"),
        (3, "inbox.read", -32601, "-32601: original"),
        (4, "inbox.list", -32000, "original"),
    ] {
        let frame = s
            .outgoing(Command::Rpc {
                id,
                method: method.into(),
                params: json!({"profile":"blue"}),
            })
            .unwrap();
        assert_eq!(frame["params"]["profile"], "blue");
        s.incoming(json!({"id":id,"jsonrpc":"2.0","error":{"code":code,"message":"original"}}))
            .unwrap();
        assert!(matches!(event(&rx),Event::Result{id:i,result:Err(msg)} if i==id && msg==want));
    }
    let params = json!({"type":"message.delta","session_id":"amber","payload":{"text":"hi"}});
    s.incoming(json!({"method":"event","params":params,"jsonrpc":"2.0"}))
        .unwrap();
    assert!(
        matches!(event(&rx),Event::Notification{method,params:p} if method=="event" && p==params)
    );
    assert!(rx.try_recv().is_err());
}
/// The gateway marks a refusal that admitted nothing with `data.admitted ==
/// false` (tui_gateway/methods_groups.py:210-231, methods_groups_forward.py:
/// 156-173); Desktop reads only that flag (canonical-group-workspace.tsx:
/// 74-78). The Session keeps it as ADMITTED_NOTHING after the message; a
/// reason, a code, `admitted: true` or no data at all is not that proof.
#[test]
fn groups_error_with_admitted_false_carries_the_marker_and_nothing_else_does() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "blue".into());
    s.phase = Phase::Open;
    let marked = format!("invalid_params{}", crate::api::ADMITTED_NOTHING);
    for (id, error, want) in [
        (
            11u64,
            json!({"code":4111,"message":"invalid_params","data":{"admitted":false}}),
            marked.as_str(),
        ),
        (
            12,
            json!({"code":4111,"message":"invalid_params","data":{"reason":"room_busy","admitted":false}}),
            marked.as_str(),
        ),
        (
            13,
            json!({"code":4111,"message":"invalid_params","data":{"admitted":true}}),
            "invalid_params",
        ),
        (
            14,
            json!({"code":4111,"message":"invalid_params"}),
            "invalid_params",
        ),
        (
            15,
            json!({"code":4111,"message":"invalid_params","data":{"reason":"room_busy"}}),
            "invalid_params",
        ),
        (
            16,
            json!({"code":4111,"message":marked,"data":{"admitted":true}}),
            "invalid_params",
        ),
        (17, json!({"code":4111,"message":marked}), "invalid_params"),
    ] {
        s.outgoing(Command::Rpc {
            id,
            method: "groups.send".into(),
            params: json!({"room_id":"desk"}),
        })
        .unwrap();
        s.incoming(json!({"id":id,"jsonrpc":"2.0","error":error}))
            .unwrap();
        match event(&rx) {
            Event::Result {
                id: i,
                result: Err(msg),
            } => {
                assert_eq!(i, id);
                assert_eq!(msg, want, "frame {id}");
            }
            _ => panic!("frame {id}: expected an RPC error result"),
        }
    }
    assert!(rx.try_recv().is_err());
}
#[test]
fn fallback_and_replayed_request_lifetime() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "work".into());
    let hello = s.negotiate(true);
    let fallback = s
        .incoming(json!({"jsonrpc":"2.0","id":hello["id"],"error":{"code":-32601}}))
        .unwrap()
        .unwrap();
    assert_eq!(fallback["method"], "client.capabilities");
    s.incoming(json!({"jsonrpc":"2.0","id":fallback["id"],"result":{}}))
        .unwrap();
    assert!(matches!(event(&rx), Event::Connected));
    assert!(matches!(event(&rx), Event::Notification { .. }));
    assert!(
        s.outgoing(Command::Rpc {
            id: 1,
            method: "session.resume".into(),
            params: json!({"session_id":"s","profile":"other"})
        })
        .is_none()
    );
    assert!(matches!(
        event(&rx),
        Event::Result {
            id: 1,
            result: Err(_)
        }
    ));
    s.outgoing(Command::Rpc {
        id: 2,
        method: "session.resume".into(),
        params: json!({"session_id":"s"}),
    })
    .unwrap();
    let request = json!({"id":"srq-9","method":"approval","params":{"session_id":"s"}});
    s.incoming(json!({"jsonrpc":"2.0","id":2,"result":{"open_requests":[request]}}))
        .unwrap();
    assert!(matches!(event(&rx),Event::Request{method,..} if method=="approval"));
    assert!(matches!(
        event(&rx),
        Event::Result {
            id: 2,
            result: Ok(_)
        }
    ));
    s.incoming(json!({"jsonrpc":"2.0","method":"event","params":{"type":"request.cancel","payload":{"id":"srq-9"}}})).unwrap();
    assert!(
        s.outgoing(Command::Reply {
            id: json!("srq-9"),
            result: Err("cancelled".into())
        })
        .is_none()
    );
}

#[tokio::test]
async fn oauth_header_exchanged_for_upgrade_ticket() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (l, mut c) = listener().await;
    c.oauth = true;
    c.token = "fake-qa-bearer".into();
    let (tx, rx) = start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    assert!(matches!(event(&rx), Event::Connecting(_)));
    let mut quiet = Vec::new();
    let mut s = asking(&l, &mut quiet).await;
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        assert!(buf.len() < 8192);
        buf.push(
            timeout(Duration::from_secs(15), s.read_u8())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    let req = String::from_utf8(buf).unwrap().to_lowercase();
    assert!(req.starts_with("post /prefix/api/auth/ws-ticket http/1.1\r\n"));
    assert!(req.lines().any(|l| l == "content-length: 0"));
    assert!(!req.lines().any(|l| l.starts_with("origin:")));
    assert!(
        req.lines()
            .any(|l| l == "authorization: bearer fake-qa-bearer")
    );
    let body = r#"{"ticket":"test-only"}"#;
    s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    drop(s);
    let mut p = peer_after(&l, true, &mut quiet).await;
    ready(&mut p, &rx, true).await;
    tx.send(Command::Disconnect).unwrap();
    assert!(matches!(receive(&mut p).await, Message::Close(_)));
}

#[tokio::test]
async fn ws_ping_keepalive_fires_periodically_without_app_heartbeat() {
    assert_eq!(WS_PING_INTERVAL, Duration::from_secs(25));
    let (l, c) = listener().await;
    let accept = tokio::spawn(async move { peer(&l, false).await });
    let mut socket = dial(c).await.unwrap();
    let mut p = accept.await.unwrap();
    let (tx, mut cmds) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let driver = tokio::spawn(async move {
        let mut session = Session::new(&ui, "lab".into());
        let _ = session
            .drive_with_ws_ping(&mut socket, &mut cmds, Duration::from_millis(40))
            .await;
    });
    send(
        &mut p,
        json!({
            "jsonrpc": "2.0", "method": "event", "params": {
                "type": "gateway.ready", "payload": {"session_authority": true}
            }
        }),
    )
    .await;
    // Handshake is emitted before any keepalive ping (no immediate tick).
    let caps = read(&mut p).await;
    assert_eq!(caps["method"], "client.capabilities");
    send(
        &mut p,
        json!({"jsonrpc": "2.0", "id": caps["id"], "result": {}}),
    )
    .await;
    let rx = tokio::task::spawn_blocking(move || {
        assert!(matches!(event(&rx), Event::Notification { .. }));
        assert!(matches!(event(&rx), Event::Connected));
        assert!(matches!(event(&rx), Event::Notification { .. }));
        rx
    })
    .await
    .unwrap();
    for _ in 0..2 {
        let frame = receive(&mut p).await;
        assert!(
            matches!(frame, Message::Ping(_)),
            "expected Ping, got {frame:?}"
        );
        p.send(Message::Pong(Default::default())).await.unwrap();
    }
    drop(rx);
    tx.send(Command::Disconnect).unwrap();
    let _ = driver.await;
}

#[test]
fn session_bounds_open_questions_count_and_id_length() {
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;

    let too_long = "x".repeat(MAX_QUESTION_ID_BYTES + 1);
    s.incoming(json!({"jsonrpc": "2.0", "id": too_long, "method": "clarify", "params": {}}))
        .unwrap();
    assert!(s.questions.is_empty());
    assert!(rx.try_recv().is_err());

    for i in 0..MAX_QUESTIONS {
        s.incoming(json!({"jsonrpc": "2.0", "id": i, "method": "clarify", "params": {}}))
            .unwrap();
    }
    assert_eq!(s.questions.len(), MAX_QUESTIONS);
    while rx.try_recv().is_ok() {}

    s.incoming(json!({"jsonrpc": "2.0", "id": "overflow-live", "method": "clarify", "params": {}}))
        .unwrap();
    assert_eq!(s.questions.len(), MAX_QUESTIONS);
    assert!(rx.try_recv().is_err());

    s.outgoing(Command::Rpc {
        id: 1,
        method: "session.resume".into(),
        params: json!({"session_id": "s"}),
    })
    .unwrap();
    s.incoming(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"open_requests": [{"id": "overflow-resume", "method": "clarify", "params": {}}]}
    }))
    .unwrap();
    assert_eq!(s.questions.len(), MAX_QUESTIONS);
    assert!(matches!(
        event(&rx),
        Event::Result {
            id: 1,
            result: Ok(_)
        }
    ));
    assert!(rx.try_recv().is_err());

    assert!(
        s.outgoing(Command::Reply {
            id: json!(0),
            result: Ok(json!({})),
        })
        .is_some()
    );
    let exact_len = "y".repeat(MAX_QUESTION_ID_BYTES);
    s.incoming(json!({"jsonrpc": "2.0", "id": exact_len, "method": "clarify", "params": {}}))
        .unwrap();
    assert_eq!(s.questions.len(), MAX_QUESTIONS);
    assert!(matches!(event(&rx), Event::Request { .. }));
}

#[test]
fn only_self_recovering_resume_reads_use_the_short_deadline() {
    let (events, _rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let mut s = Session::new(&ui, "work".into());
    s.phase = Phase::Open;
    let full = json!({"source":"desktop","display_projection":true});
    let paged = json!({"source":"desktop","omit_messages":true});
    for (id, method, params, secs) in [
        (1, "session.events.since", json!({}), 30),
        (2, "session.resume", json!({"omit_messages": true}), 30),
        (
            3,
            "session.resume",
            json!({"display_projection": true}),
            180,
        ),
        (4, "session.resume", json!({}), 180),
        (5, "session.resume", full, 180),
        (6, "session.resume", paged, 25),
    ] {
        let before = Instant::now();
        s.outgoing(Command::Rpc {
            id,
            method: method.into(),
            params,
        })
        .unwrap();
        let left = s.pending[&id].deadline - before;
        let want = Duration::from_secs(secs);
        assert!(left >= want && left < want + Duration::from_secs(5), "{id}");
    }
}
