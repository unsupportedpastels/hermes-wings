use super::*;
use tokio_tungstenite::accept_async;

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
    (client, accept.await.unwrap())
}

#[tokio::test]
async fn pong_timeout_closes_silent_relay_and_reports_transport_error() {
    assert_eq!(WS_PING_INTERVAL, Duration::from_secs(25));
    assert_eq!(WS_PONG_TIMEOUT, Duration::from_secs(50));
    let (client, _silent_server) = loopback_ws_pair().await;
    let (_out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_timeouts(
        client,
        out_rx,
        in_tx,
        Duration::from_millis(20),
        Duration::from_millis(50),
    );
    let wait = Duration::from_secs(10);
    let got = tokio::task::spawn_blocking(move || in_rx.recv_timeout(wait).unwrap())
        .await
        .unwrap();
    assert_eq!(
        got,
        Err(ProxyError::Transport("upstream WebSocket pong timed out"))
    );
    timeout(wait, relay).await.unwrap().unwrap();
    timeout(wait, bridge).await.unwrap().unwrap();
}

#[tokio::test]
async fn pong_and_inbound_frames_keep_relay_alive_past_pong_timeout() {
    let (client, mut server) = loopback_ws_pair().await;
    let (out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_timeouts(
        client,
        out_rx,
        in_tx,
        Duration::from_millis(20),
        Duration::from_millis(60),
    );
    let wait = Duration::from_secs(10);
    let peer = tokio::spawn(async move {
        for _ in 0..3 {
            let frame = timeout(wait, server.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(matches!(frame, Message::Ping(_)));
            server
                .send(Message::Pong(Default::default()))
                .await
                .unwrap();
        }
        // Switch to sending text frames without polling `stream` (so no Pong is sent).
        let (mut sink, mut stream) = server.split();
        for idx in 0..4 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            sink.send(Message::text(format!("beat-{idx}")))
                .await
                .unwrap();
        }
        while let Some(Ok(frame)) = timeout(wait, stream.next()).await.unwrap() {
            if matches!(frame, Message::Close(_)) {
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
        }
    });
    let in_rx = tokio::task::spawn_blocking(move || {
        for idx in 0..4 {
            assert_eq!(
                in_rx.recv_timeout(wait).unwrap(),
                Ok(WsMessage::Text(format!("beat-{idx}")))
            );
        }
        in_rx
    })
    .await
    .unwrap();
    drop(out_tx);
    timeout(wait, relay).await.unwrap().unwrap();
    timeout(wait, bridge).await.unwrap().unwrap();
    timeout(wait, peer).await.unwrap().unwrap();
    drop(in_rx);
}

#[tokio::test]
async fn silent_relay_exits_when_only_inbound_is_dropped() {
    let (client, _silent_server) = loopback_ws_pair().await;
    let (_out_tx, out_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let (in_tx, in_rx) = mpsc::sync_channel(WS_CHANNEL_CAPACITY);
    let [bridge, relay] = spawn_relay_with_timeouts(
        client,
        out_rx,
        in_tx,
        Duration::from_millis(20),
        Duration::from_millis(50),
    );
    drop(in_rx);
    let wait = Duration::from_secs(10);
    timeout(wait, relay).await.unwrap().unwrap();
    timeout(wait, bridge).await.unwrap().unwrap();
}
