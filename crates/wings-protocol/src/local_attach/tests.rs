use super::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

#[test]
fn only_explicit_numeric_loopback_and_separate_token() {
    for bad in [
        "",
        "localhost:1234",
        "127.1:1234",
        "192.0.2.1:1234",
        "127.0.0.1:0",
        "127.0.0.1",
        "[::1%2]:1234",
        "127.0.0.1:1234/?ticket=x",
        "user@127.0.0.1:1234",
    ] {
        assert!(target(bad, "fixture".into()).is_err(), "accepted {bad:?}");
    }
    for token in ["", "   ", "a\r\nb", " padded"] {
        assert!(target("127.0.0.1:1234", token.into()).is_err());
    }
    assert_eq!(
        target("[::1]:1234", "fixture".into()).unwrap().url,
        "http://[::1]:1234"
    );
}

async fn fixture() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    (listener, address)
}

async fn accept(listener: &TcpListener) -> TcpStream {
    timeout(Duration::from_secs(15), listener.accept())
        .await
        .unwrap()
        .unwrap()
        .0
}

async fn http(listener: &TcpListener, status: &str, body: &str) {
    let mut stream = BufReader::new(accept(listener).await);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
    }
    assert!(request.starts_with("GET /api/status HTTP/1.1\r\n"));
    let headers = request.to_ascii_lowercase();
    assert!(headers.contains("\r\nx-hermes-session-token: fixture&+\r\n"));
    assert!(!headers.contains("authorization:") && !headers.contains("cookie:"));
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
}

async fn handshake(
    listener: &TcpListener,
    canonical: bool,
) -> tokio_tungstenite::WebSocketStream<TcpStream> {
    let mut ws = accept_hdr_async(accept(listener).await, |req: &Request, reply: Response| {
        assert!(req.uri() == "/api/ws?token=fixture%26%2B");
        assert!(!req.headers().contains_key("sec-websocket-protocol"));
        Ok(reply)
    })
    .await
    .unwrap();
    let ready = json!({"jsonrpc":"2.0","method":"event","params":{"type":"gateway.ready","payload":{"session_authority":canonical}}});
    ws.send(Message::text(ready.to_string())).await.unwrap();
    if canonical {
        let frame = ws.next().await.unwrap().unwrap();
        let req: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(req["method"], "client.capabilities");
        assert!(req["params"].get("device").is_none());
        let reply = json!({"jsonrpc":"2.0", "id": req["id"],"result":{}});
        ws.send(Message::text(reply.to_string())).await.unwrap();
    }
    ws
}

async fn socket(listener: &TcpListener, canonical: bool) {
    let mut ws = handshake(listener, canonical).await;
    assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
}

// The host can use the returned Connection on its own fresh transport. No test
// socket, capability or callback is transferred from the preflight.
async fn use_handoff(listener: &TcpListener, c: Connection) {
    let (tx, events) = transport::start(|| {});
    tx.send(Command::Connect(c)).unwrap();
    let mut ws = handshake(listener, true).await;
    let recv = || events.recv_timeout(Duration::from_secs(15)).unwrap();
    assert!(matches!(recv(), Event::Connecting(_)));
    assert!(matches!(recv(), Event::Notification { .. }));
    assert!(matches!(recv(), Event::Connected));
    assert!(matches!(recv(),Event::Notification{method,..} if method == "native.capabilities"));
    tx.send(Command::Rpc {
        id: 1,
        method: "gateway.ping".into(),
        params: json!({}),
    })
    .unwrap();
    let frame = ws.next().await.unwrap().unwrap();
    let ping: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(ping["method"], "gateway.ping");
    let pong = json!({"jsonrpc":"2.0","id":ping["id"],"result":{"ok":true}});
    ws.send(Message::text(pong.to_string())).await.unwrap();
    assert!(matches!(recv(), Event::Result {id:1,result: Ok(value)} if value["ok"] == true));
    tx.send(Command::Disconnect).unwrap();
    assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
}

#[tokio::test]
async fn authenticated_status_is_not_enough_and_verified_handoff_is_remote() {
    let (listener, address) = fixture().await;
    let mut setup = Setup::default();
    assert_eq!(setup.state(), State::Idle);
    for canonical in [false, true] {
        let attempt = setup.connect(&address, "fixture&+".into()).unwrap();
        assert_eq!(setup.state(), State::Checking);
        assert!(setup.connect(&address, "other".into()).is_none());
        let serve = async {
            http(&listener, "200 OK", r#"{"auth_required":false}"#).await;
            socket(&listener, canonical).await;
        };
        let (done, ()) = timeout(Duration::from_secs(15), async {
            tokio::join!(attempt.run(), serve)
        })
        .await
        .unwrap();
        let result = setup.finish(done);
        if canonical {
            let c = result.unwrap();
            assert_eq!(setup.state(), State::Verified);
            assert_eq!(c.url, format!("http://{address}"));
            assert!(c.token == "fixture&+" && !c.oauth && c.profile == "default");
            timeout(Duration::from_secs(15), use_handoff(&listener, c))
                .await
                .unwrap();
        } else {
            assert!(result.is_none());
            assert_eq!(setup.state(), State::Failed(CHAT));
        }
    }
}

#[tokio::test]
async fn declines_redirect_auth_mismatch_and_bad_or_oversized_status() {
    let (listener, address) = fixture().await;
    let mut setup = Setup::default();
    let large = format!(r#"{{"s":"{}"}}"#, "x".repeat(65536));
    for (status, body, reason) in [
        ("302 Found\r\nLocation: /other", "{}", STATUS),
        ("403 Forbidden", "private server detail", DENIED),
        (
            "200 OK",
            r#"{"auth_required":true}"#,
            "This server requires sign-in, not a session token.",
        ),
        ("200 OK", "<html>private server detail", STATUS),
        ("200 OK", large.as_str(), STATUS),
    ] {
        let attempt = setup.connect(&address, "fixture&+".into()).unwrap();
        let (done, ()) = timeout(Duration::from_secs(15), async {
            tokio::join!(attempt.run(), http(&listener, status, body))
        })
        .await
        .unwrap();
        assert!(setup.finish(done).is_none());
        assert_eq!(setup.state(), State::Failed(reason));
    }
}

#[tokio::test]
async fn cancel_in_flight_closes_socket_and_stale_success_is_ignored() {
    let (listener, address) = fixture().await;
    let mut setup = Setup::default();
    let old = setup.connect(&address, "fixture&+".into()).unwrap();
    let (stale, ()) = timeout(Duration::from_secs(15), async {
        tokio::join!(old.run(), async {
            http(&listener, "200 OK", "{}").await;
            socket(&listener, true).await;
        })
    })
    .await
    .unwrap();
    assert!(stale.1.is_ok());
    setup.cancel();
    let next = setup.connect(&address, "fixture&+".into()).unwrap();
    assert!(setup.finish(stale).is_none());
    assert_eq!(setup.state(), State::Checking);
    let task = tokio::spawn(next.run());
    http(&listener, "200 OK", "{}").await;
    let mut io = accept(&listener).await;
    let mut data = Vec::new();
    timeout(Duration::from_secs(15), async {
        while !data.ends_with(b"\r\n\r\n") {
            data.push(io.read_u8().await.unwrap());
        }
        setup.cancel();
        assert_eq!(io.read(&mut [0; 1]).await.unwrap(), 0);
        assert!(setup.finish(task.await.unwrap()).is_none());
    })
    .await
    .unwrap();
    assert_eq!(setup.state(), State::Cancelled);
}
#[tokio::test]
async fn validation_or_cancel_before_run_makes_no_request() {
    let (listener, address) = fixture().await;
    let mut setup = Setup::default();
    assert!(setup.connect(&address, String::new()).is_none());
    assert!(matches!(setup.state(), State::Failed(_)));
    let attempt = setup.connect(&address, "fixture&+".into()).unwrap();
    setup.cancel();
    let done = attempt.run().await;
    assert!(setup.finish(done).is_none());
    assert_eq!(setup.state(), State::Cancelled);
    let listener = listener.into_std().unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn rejects_oversized_content_length_before_reading_body() {
    let (listener, address) = fixture().await;
    let mut setup = Setup::default();
    let attempt = setup.connect(&address, "fixture&+".into()).unwrap();
    let serve = async {
        let mut stream = BufReader::new(accept(&listener).await);
        let mut req = String::new();
        while !req.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut req).await.unwrap(), 0);
        }
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 104857600\r\nConnection: close\r\n\r\n";
        let _ = stream.get_mut().write_all(resp.as_bytes()).await;
    };
    let (done, ()) = timeout(Duration::from_secs(15), async {
        tokio::join!(attempt.run(), serve)
    })
    .await
    .unwrap();
    assert!(setup.finish(done).is_none());
    assert_eq!(setup.state(), State::Failed(STATUS));
}
