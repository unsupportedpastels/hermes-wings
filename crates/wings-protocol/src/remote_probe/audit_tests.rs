use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

fn serve_once(l: &TcpListener, body: serde_json::Value) -> String {
    let (mut s, _) = l.accept().unwrap();
    let mut r = BufReader::new(&mut s);
    let mut req = String::new();
    while !req.ends_with("\r\n\r\n") && r.read_line(&mut req).unwrap_or(0) > 0 {}
    let payload = body.to_string();
    write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
    .unwrap();
    req
}

#[test]
fn strips_reserved_hop_by_hop_and_cross_mode_auth_headers() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut seen = Vec::new();
        seen.push(serve_once(&l, json!({"auth_required": false})));
        seen.push(serve_once(&l, json!({"auth_required": true})));
        seen.push(serve_once(&l, json!({"ticket": "tkt-ok"})));
        seen.push(serve_once(&l, json!({"auth_required": false})));
        seen.push(serve_once(&l, json!({"user_id": "u1"})));
        seen
    });

    let hdrs = vec![
        ("Connection".into(), "upgrade".into()),
        ("Upgrade".into(), "h2c".into()),
        ("Proxy-Connection".into(), "keep-alive".into()),
        ("Proxy-Authorization".into(), "Basic stale-proxy".into()),
        ("Sec-Fetch-Site".into(), "cross-site".into()),
        ("X-Hermes-Profile".into(), "spoof-prof".into()),
        ("X-Hermes-Connection-Id".into(), "spoof-cid".into()),
        ("X-Hermes-Gateway-Ticket".into(), "stale-ticket".into()),
        ("Authorization".into(), "stale-auth".into()),
        ("X-Hermes-Session-Token".into(), "stale-sess".into()),
        ("Cookie".into(), "sid=stale-cookie".into()),
        ("CF-Access-Client-Id".into(), "cf-keep".into()),
    ];

    assert!(probe_remote_auth(&base, &hdrs).reachable);
    test_remote_connection(&base, true, "oauth-live", &hdrs).unwrap();
    test_remote_connection(&base, false, "sess-live", &hdrs).unwrap();

    let seen = handle.join().unwrap();
    for raw in &seen {
        let lo = raw.to_ascii_lowercase();
        assert!(lo.contains("cf-access-client-id: cf-keep\r\n"));
        for bad in [
            "upgrade:",
            "h2c",
            "proxy-connection:",
            "proxy-authorization:",
            "stale-proxy",
            "sec-fetch-site:",
            "spoof-prof",
            "spoof-cid",
            "x-hermes-gateway-ticket:",
            "stale-ticket",
            "stale-auth",
            "stale-sess",
            "stale-cookie",
        ] {
            assert!(!lo.contains(bad), "leaked {bad} in {lo}");
        }
    }
    assert!(
        !seen[1]
            .to_ascii_lowercase()
            .contains("x-hermes-session-token:")
    );
    assert!(!seen[3].to_ascii_lowercase().contains("authorization:"));
}

#[test]
fn rejects_non_graphic_tokens_before_dialing_and_redacts_backslash_fallback() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());

    for oauth in [false, true] {
        for bad in [
            "tok bad",
            "tok\tbad",
            "tok\r\n",
            "\ttok",
            "tok\x01",
            "tok\x7f",
            "tok\u{00e9}",
            "\u{00a0}tok",
        ] {
            let err = test_remote_connection(&base, oauth, bad, &[]).unwrap_err();
            assert_eq!(err, "Authentication token contains invalid characters.");
            assert!(!err.contains(bad));
        }
    }
    assert!(matches!(
        silent.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    let res = probe_remote_auth("https://example.test\\secret", &[]);
    assert!(!res.reachable && res.base_url.is_empty());
}
