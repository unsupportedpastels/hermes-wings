use super::*;

#[tokio::test]
async fn ticket_only_strips_device_worker_protocol() {
    use tokio_tungstenite::{accept_hdr_async as acc, tungstenite::handshake::server as s};
    let ln = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", ln.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (tcp, mut seen) = (ln.accept().await.unwrap().0, String::new());
        let h = SEC_WEBSOCKET_PROTOCOL;
        let _ = acc(tcp, |r: &s::Request, mut w: s::Response| {
            seen = r.headers()[&h].to_str().unwrap().into();
            w.headers_mut()
                .insert(h, HeaderValue::from_static("hermes-gateway-v1"));
            Ok(w)
        })
        .await;
        seen
    });
    let c = Connection {
        url,
        ..Default::default()
    };
    let g = ["hermes-gateway-v1", "hermes-gateway-ticket.g"];
    let d = "hermes-device-worker-ticket.";
    let p = [g[0].into(), g[1].into(), format!("{d}d"), d.into()];
    let dial = open_upstream_ws_async_with_ticket_only;
    let st = dial(&c, "/api/ws", None, &p).await.unwrap();
    assert_eq!(st.selected_protocol.as_deref(), Some(g[0]));
    assert_eq!(task.await.unwrap(), g.join(", "));
    assert!(dial(&c, "/api/ws", None, &p[2..3]).await.is_err());
}
