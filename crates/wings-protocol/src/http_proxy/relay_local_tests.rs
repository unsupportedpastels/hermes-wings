use super::*;

#[test]
fn http_proxy_mint_scoped_rejects_local_connection_id_case_insensitively() {
    let client = HttpProxyClient::new(Connection {
        url: "http://127.0.0.1:1".into(),
        ..Default::default()
    })
    .unwrap();
    for cid in ["local", "LOCAL", "Local", "lOcAl", "  Local  "] {
        let req = ScopedWsTicketRequest {
            socket: "relay".into(),
            profile: Some("atlas".into()),
            plugin: Some("kanban".into()),
            connection_id: Some(cid.into()),
        };
        assert_eq!(
            client.mint_scoped_ws_ticket(&req),
            Err(ProxyError::InvalidRequest("invalid connection id")),
            "expected InvalidRequest for {cid:?}"
        );
    }
}
