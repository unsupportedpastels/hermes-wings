use super::*;
use tokio::task::JoinHandle;
use tokio_tungstenite::{
    accept_async, client_async_tls_with_config, tungstenite::client::IntoClientRequest,
};

type Peer = WebSocketStream<TcpStream>;
type Driver = JoinHandle<Result<Option<Connection>, String>>;

async fn open_session(
    heartbeat: bool,
    ws_ping: Duration,
    ws_pong: Duration,
) -> (Peer, Tx, Rx, Driver) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        accept_async(tcp).await.unwrap()
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let req = format!("ws://{addr}/api/ws").into_client_request().unwrap();
    let (mut socket, _) = client_async_tls_with_config(req, tcp, None, None)
        .await
        .unwrap();
    let mut peer = accept.await.unwrap();
    let (tx, mut cmds) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = mpsc::channel();
    let ui = Ui {
        events,
        slot: 0,
        wake: std::sync::Arc::new(|| {}),
    };
    let driver = tokio::spawn(async move {
        let mut session = Session::new(&ui, "lab".into());
        session
            .drive_with_ws_timeouts(&mut socket, &mut cmds, ws_ping, ws_pong)
            .await
    });
    let ready = json!({
        "jsonrpc": "2.0", "method": "event", "params": {
            "type": "gateway.ready",
            "payload": {"session_authority": true, "heartbeat": heartbeat}
        }
    });
    peer.send(Message::text(ready.to_string())).await.unwrap();
    let wait = Duration::from_secs(10);
    let caps_msg = timeout(wait, peer.next()).await.unwrap().unwrap().unwrap();
    let caps: Value = serde_json::from_str(caps_msg.to_text().unwrap()).unwrap();
    assert_eq!(caps["method"], "client.capabilities");
    peer.send(Message::text(
        json!({"jsonrpc": "2.0", "id": caps["id"], "result": {}}).to_string(),
    ))
    .await
    .unwrap();
    let rx = tokio::task::spawn_blocking(move || {
        assert!(matches!(
            rx.recv_timeout(wait).unwrap(),
            Event::Notification { .. }
        ));
        assert!(matches!(rx.recv_timeout(wait).unwrap(), Event::Connected));
        assert!(matches!(
            rx.recv_timeout(wait).unwrap(),
            Event::Notification { .. }
        ));
        rx
    })
    .await
    .unwrap();
    (peer, tx, rx, driver)
}

#[tokio::test]
async fn ws_pong_timeout_closes_silent_session_without_app_heartbeat() {
    assert_eq!(WS_PING_INTERVAL, Duration::from_secs(25));
    assert_eq!(WS_PONG_TIMEOUT, Duration::from_secs(50));
    let (_peer, _tx, _rx, driver) =
        open_session(false, Duration::from_millis(20), Duration::from_millis(50)).await;
    let res = timeout(Duration::from_secs(15), driver)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.err().as_deref(), Some(HEARTBEAT_TIMEOUT));
    assert!(retryable_disconnect(HEARTBEAT_TIMEOUT));
}

#[tokio::test]
async fn ws_pong_timeout_is_skipped_when_app_heartbeat_is_enabled() {
    let (_peer, tx, _rx, mut driver) =
        open_session(true, Duration::from_millis(20), Duration::from_millis(50)).await;
    assert!(
        timeout(Duration::from_millis(160), &mut driver)
            .await
            .is_err()
    );
    tx.send(Command::Disconnect).unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(15), driver)
            .await
            .unwrap()
            .unwrap(),
        Ok(None)
    ));
}

#[tokio::test]
async fn ws_pong_keeps_session_alive_without_app_heartbeat() {
    let (mut peer, tx, _rx, driver) =
        open_session(false, Duration::from_millis(20), Duration::from_millis(60)).await;
    let wait = Duration::from_secs(10);
    for _ in 0..4 {
        let frame = timeout(wait, peer.next()).await.unwrap().unwrap().unwrap();
        assert!(matches!(frame, Message::Ping(_)));
        peer.send(Message::Pong(Default::default())).await.unwrap();
    }
    tx.send(Command::Disconnect).unwrap();
    assert!(matches!(
        timeout(wait, driver).await.unwrap().unwrap(),
        Ok(None)
    ));
}
