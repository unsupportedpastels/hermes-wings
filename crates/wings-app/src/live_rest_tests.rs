use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpListener;

use wings_protocol::api::Connection;
use wings_protocol::http_proxy::HttpProxyClient;

use super::fetch_sessions_snapshot;
use crate::install_test_guards;
use crate::live_project::subagent_sidebar_sync::parse_sessions_snapshot;

fn client_for(url: String) -> HttpProxyClient {
    let conn = Connection {
        url,
        ..Default::default()
    };
    HttpProxyClient::new(conn).expect("build proxy client")
}

fn serve_many<const N: usize>(
    responses: [(&'static str, &'static str); N],
) -> (String, std::thread::JoinHandle<[String; N]>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));
    let handle = std::thread::spawn(move || {
        responses.map(|(status, body)| {
            let (mut stream, mut buf) = (listener.accept().expect("accept").0, [0u8; 1024]);
            let n = stream.read(&mut buf).unwrap_or(0);
            let reply = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).expect("write reply");
            String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_owned()
        })
    });
    (url, handle)
}

#[test]
fn fetch_sessions_snapshot_and_pinned_delegate_identically() {
    install_test_guards();
    let body = r#"{"sessions":[{"id":"p1","pinned":true,"_branched_from":"root","first_branch_message":"hi"},{"session_id":" p2 ","pinned":true},{"id":"u1","pinned":false,"_reset_from":"old","is_internal_child":true},{"id":"   ","pinned":true}],"total":4}"#;
    let (url, handle) = serve_many([
        ("200 OK", body),
        ("200 OK", body),
        ("200 OK", body),
        ("200 OK", body),
    ]);
    let client = client_for(url);

    let snap_prof = fetch_sessions_snapshot(&client, "work space").expect("snapshot profile");
    let pins_prof =
        parse_sessions_snapshot(&fetch_sessions_snapshot(&client, "work space").unwrap()).0;
    let snap_blank = fetch_sessions_snapshot(&client, "   ").expect("snapshot blank");
    let pins_blank = parse_sessions_snapshot(&fetch_sessions_snapshot(&client, "   ").unwrap()).0;

    assert_eq!(snap_prof, snap_blank);
    assert_eq!(snap_prof["total"], 4);
    assert_eq!(snap_prof["sessions"][0]["_branched_from"], "root");
    assert_eq!(snap_prof["sessions"][0]["first_branch_message"], "hi");
    assert_eq!(snap_prof["sessions"][2]["_reset_from"], "old");
    assert_eq!(snap_prof["sessions"][2]["is_internal_child"], true);

    let want = HashSet::from(["p1".to_owned(), "p2".to_owned()]);
    assert_eq!(pins_prof, want);
    assert_eq!(pins_blank, want);

    let reqs = handle.join().expect("server thread");
    assert!(reqs[0].starts_with("GET /api/sessions?limit=100&profile=work%20space "));
    assert_eq!(reqs[0], reqs[1]);
    assert!(reqs[2].starts_with("GET /api/sessions?limit=100 "));
    assert_eq!(reqs[2], reqs[3]);
}

#[test]
fn fetch_sessions_snapshot_and_pinned_propagate_same_errors() {
    install_test_guards();
    let (url, handle) = serve_many([
        ("503 Service Unavailable", ""),
        ("503 Service Unavailable", ""),
        ("200 OK", "{not-json"),
        ("200 OK", "{not-json"),
    ]);
    let client = client_for(url);

    assert_eq!(
        fetch_sessions_snapshot(&client, "default").unwrap_err(),
        "sessions request returned HTTP 503"
    );
    assert_eq!(
        fetch_sessions_snapshot(&client, "default")
            .map(|snap| parse_sessions_snapshot(&snap))
            .unwrap_err(),
        "sessions request returned HTTP 503"
    );
    assert_eq!(
        fetch_sessions_snapshot(&client, "").unwrap_err(),
        "invalid sessions response JSON"
    );
    assert_eq!(
        fetch_sessions_snapshot(&client, "")
            .map(|snap| parse_sessions_snapshot(&snap))
            .unwrap_err(),
        "invalid sessions response JSON"
    );
    handle.join().expect("server thread");
}
