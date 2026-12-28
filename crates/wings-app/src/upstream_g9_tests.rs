use std::io::{Read, Write};
use std::net::TcpListener;

use super::*;
use crate::install_test_guards;

fn spawn_raw_replies(replies: Vec<Vec<u8>>) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let handle = thread::spawn(move || {
        for raw in replies {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            while let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            stream.write_all(&raw).expect("write reply");
        }
    });
    (port, handle)
}

#[test]
fn map_proxy_error_and_ws_paths_preserve_http_status_without_body() {
    install_test_guards();
    for code in [400u16, 404, 409, 429, 500, 503] {
        assert_eq!(
            map_proxy_error(ProxyError::HttpStatus(code)),
            UpstreamError::HttpStatus(code)
        );
    }
    assert!(matches!(
        map_proxy_error(ProxyError::HttpStatus(401)),
        UpstreamError::Unauthorized(_)
    ));
    assert!(matches!(
        map_proxy_error(ProxyError::HttpStatus(403)),
        UpstreamError::Forbidden(_)
    ));
    for err in [
        ProxyError::Transport("io"),
        ProxyError::RedirectBlocked(302),
        ProxyError::InvalidResponse("bad"),
    ] {
        assert!(matches!(map_proxy_error(err), UpstreamError::Transport(_)));
    }
    assert!(matches!(
        map_proxy_error(ProxyError::InvalidRequest("bad")),
        UpstreamError::InvalidRequest(_)
    ));

    let canary = "tok-leak-xyz";
    let build_reply = |code: u16| {
        format!(
            "HTTP/1.1 {code} Err\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{canary}",
            canary.len()
        )
        .into_bytes()
    };
    let mint_codes = [400u16, 404, 409, 429, 401, 403, 500];
    let dial_codes = [404u16, 400, 401, 403];
    let replies = mint_codes
        .into_iter()
        .chain(dial_codes)
        .map(build_reply)
        .collect();
    let (port, srv) = spawn_raw_replies(replies);

    let up = GatewayPortalUpstream::offline();
    up.set_connection(Some(Connection {
        url: format!("http://127.0.0.1:{port}"),
        ..Default::default()
    }));
    let target = WsTicketTarget {
        socket: WsSocketKind::Plugin,
        connection_id: "local".into(),
        profile: "default".into(),
        plugin_id: Some("kanban".into()),
        path: Some("/api/plugins/kanban/ws".into()),
    };
    for code in mint_codes {
        let err = up.mint_ws_ticket(&target).unwrap_err();
        assert!(!err.to_string().contains(canary), "code={code}");
        match code {
            401 => assert!(matches!(err, UpstreamError::Unauthorized(_))),
            403 => assert!(matches!(err, UpstreamError::Forbidden(_))),
            other => assert_eq!(err, UpstreamError::HttpStatus(other)),
        }
    }
    for (idx, code) in dial_codes.into_iter().enumerate() {
        let tok = format!("pl-g9-{idx}");
        up.ws_tickets.register(&tok, target.clone()).unwrap();
        let req = WsUpstreamRequest {
            socket: WsSocketKind::Plugin,
            query: Some("path=/api/plugins/kanban/ws".into()),
            protocols: vec![
                "hermes-plugin-v1".into(),
                format!("hermes-plugin-ticket.{tok}"),
            ],
        };
        let err = up.open_ws(&req).unwrap_err();
        assert!(!err.to_string().contains(canary), "code={code}");
        match code {
            401 => assert!(matches!(err, UpstreamError::Unauthorized(_))),
            403 => assert!(matches!(err, UpstreamError::Forbidden(_))),
            other => assert_eq!(err, UpstreamError::HttpStatus(other)),
        }
    }
    srv.join().expect("join server");
}
