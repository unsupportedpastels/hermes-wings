use super::tests::{OK, cli, spawn_json};
use super::{
    ProxyError, ProxyRequest, ProxyResponse, ScopedWsTicketRequest, is_graphic_token,
    is_reserved_runtime_header, validate_api_path, validate_gateway_base,
};
use crate::api::Connection;
use crate::credentials::{
    StoredRecord, clear_runtime_record, deny_os_keychain, sync_runtime_record,
};
use std::net::TcpListener;

#[test]
fn reserved_runtime_header_blocks_gateway_ticket_on_wire() {
    deny_os_keychain();
    assert!(is_reserved_runtime_header("X-Hermes-Gateway-Ticket"));
    assert!(is_reserved_runtime_header("x-hermes-gateway-ticket"));
    assert!(!is_reserved_runtime_header("CF-Access-Client-Id"));

    let (base, cap) = spawn_json(&[(OK, r#"{"ok":true}"#)]);
    sync_runtime_record(
        &base,
        &StoredRecord {
            headers: vec![
                ("X-Hermes-Gateway-Ticket".into(), "stale-ticket".into()),
                ("CF-Access-Client-Id".into(), "cf-keep".into()),
            ],
            ..Default::default()
        },
    );
    let req = ProxyRequest {
        method: "GET".into(),
        path: "/api/status".into(),
        ..Default::default()
    };
    assert_eq!(cli(&base, "", false).forward(&req).unwrap().status, 200);
    clear_runtime_record(&base);
    let head = cap.lock().unwrap()[0].head.to_ascii_lowercase();
    assert!(!head.contains("x-hermes-gateway-ticket:"));
    assert!(!head.contains("stale-ticket"));
    assert!(head.contains("cf-access-client-id: cf-keep\r\n"));
}

#[test]
fn rejects_url_backslash_control_chars_and_mixed_encoded_traversal() {
    for bad_url in [
        "https://host.invalid\\evil",
        "http://127.0.0.1:8642\\evil",
        "https://host.invalid\r\n/api",
        "https://host.invalid\t/api",
        "https://host.invalid/a\x01b",
        "https://host.invalid/a\x7fb",
        "https://host.invalid/a\u{0085}b",
    ] {
        let conn = Connection {
            url: bad_url.into(),
            ..Default::default()
        };
        assert!(
            matches!(validate_gateway_base(&conn), Err(ProxyError::InvalidUrl(_))),
            "accepted {bad_url:?}"
        );
    }

    for bad_path in [
        "/api/.%2e/secret",
        "/api/%2e./secret",
        "/api/.%2E/secret",
        "/api/%2E./secret",
        "/api/foo\x01bar",
        "/api/foo\x7fbar",
        "/api/foo\tbar",
        "/api/foo\u{0085}bar",
    ] {
        assert!(
            matches!(validate_api_path(bad_path), Err(ProxyError::InvalidPath(_))),
            "accepted {bad_path:?}"
        );
    }
}

#[test]
fn rejects_non_graphic_tokens_and_control_bytes_before_dialing() {
    assert!(is_graphic_token("abc-123_XYZ.="));
    for bad in [
        "",
        "   ",
        "tok bad",
        "tok\tbad",
        "tok\r\nbad",
        "tok\x7f",
        "tok\u{00e9}",
    ] {
        assert!(!is_graphic_token(bad), "accepted {bad:?}");
    }

    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());
    let req = ProxyRequest {
        method: "GET".into(),
        path: "/api/status".into(),
        ..Default::default()
    };

    for oauth in [false, true] {
        for bad_tok in [
            "   ",
            "tok bad",
            "tok\tbad",
            "tok\r\nbad",
            "tok\x7f",
            "tok\u{00e9}",
        ] {
            assert!(
                matches!(
                    cli(&base, bad_tok, oauth).forward(&req),
                    Err(ProxyError::InvalidRequest(_))
                ),
                "oauth={oauth} accepted {bad_tok:?}"
            );
        }
    }

    let offline = cli(&base, "", false);
    for bad_query in ["a=1\tb=2", "a=1\x01b", "a=1\x7fb", "a=1\u{0085}b"] {
        let mut r = req.clone();
        r.query = Some(bad_query.into());
        assert!(
            matches!(offline.forward(&r), Err(ProxyError::InvalidRequest(_))),
            "accepted query {bad_query:?}"
        );
    }

    for bad_ct in [
        "application/json\r\n",
        "\tapplication/json",
        "text/plain\x07",
    ] {
        let mut r = req.clone();
        r.content_type = Some(bad_ct.into());
        assert!(
            matches!(offline.forward(&r), Err(ProxyError::InvalidRequest(_))),
            "accepted content-type {bad_ct:?}"
        );
    }

    let bad_scoped = ScopedWsTicketRequest {
        socket: "relay".into(),
        profile: None,
        plugin: Some("kanban".into()),
        connection_id: Some("mini\r\n".into()),
    };
    assert!(matches!(
        offline.mint_scoped_ws_ticket(&bad_scoped),
        Err(ProxyError::InvalidRequest(_))
    ));
    assert!(matches!(
        silent.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
}

#[test]
fn debug_redacts_proxy_request_and_response_sensitive_fields() {
    let req = ProxyRequest {
        method: "POST".into(),
        path: "/api/items".into(),
        query: Some("secret_q=sample-query-val".into()),
        content_type: Some("application/json".into()),
        profile: Some("work".into()),
        connection_id: Some("conn-1".into()),
        extra_headers: vec![("Authorization".into(), "sample-hdr-val".into())],
        body: b"sample-req-body-val".to_vec(),
    };
    let req_dbg = format!("{req:?}");
    for secret in ["sample-query-val", "sample-hdr-val", "sample-req-body-val"] {
        assert!(!req_dbg.contains(secret), "leaked {secret} in {req_dbg}");
    }
    assert!(req_dbg.contains("has_query: true"));
    assert!(req_dbg.contains("extra_header_count: 1"));
    assert!(req_dbg.contains("body_len: 19"));

    let resp = ProxyResponse {
        status: 200,
        content_type: "application/json".into(),
        extra_headers: vec![("etag".into(), "sample-resp-hdr".into())],
        body: b"sample-resp-body-val".to_vec(),
    };
    let resp_dbg = format!("{resp:?}");
    for secret in ["sample-resp-hdr", "sample-resp-body-val"] {
        assert!(!resp_dbg.contains(secret), "leaked {secret} in {resp_dbg}");
    }
    assert!(resp_dbg.contains("extra_header_count: 1"));
    assert!(resp_dbg.contains("body_len: 20"));
}
