use super::*;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

const TICKET: &str = "hermes-device-worker-ticket.abc";

#[test]
fn device_worker_tickets_are_stripped_and_never_echoed() {
    assert!(is_any_ticket_protocol(TICKET));
    assert!(!is_any_ticket_protocol("hermes-device-worker-v1"));

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let mut offered = Vec::new();
            for _ in 0..2 {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = accept_hdr_async(tcp, |req: &Request, mut resp: Response| {
                    let sent = &req.headers()[SEC_WEBSOCKET_PROTOCOL];
                    offered.push(sent.to_str().unwrap().to_owned());
                    // Reflect the last offered protocol, which may be the ticket.
                    let last = offered[offered.len() - 1].rsplit(", ").next().unwrap();
                    let value = HeaderValue::from_str(last).unwrap();
                    resp.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, value);
                    Ok(resp)
                })
                .await
                .unwrap();
                let _ = ws.next().await;
            }
            offered
        })
    });

    let conn = Connection {
        url,
        token: "session-demo".into(),
        ..Default::default()
    };
    let protocols = ["hermes-device-worker-v1".to_owned(), TICKET.to_owned()];
    let direct = open_upstream_ws_with_token(&conn, "/api/ws", None, &protocols).unwrap();
    assert_eq!(
        direct.selected_protocol.as_deref(),
        Some("hermes-device-worker-v1")
    );
    direct.outbound.send(WsMessage::Close(None)).unwrap();
    let passed = open_upstream_ws(&conn, "/api/ws", None, &protocols).unwrap();
    assert_eq!(passed.selected_protocol, None);
    passed.outbound.send(WsMessage::Close(None)).unwrap();

    let offered = server.join().unwrap();
    assert_eq!(offered[0], "hermes-device-worker-v1");
    assert!(offered[1].ends_with(TICKET));
}
