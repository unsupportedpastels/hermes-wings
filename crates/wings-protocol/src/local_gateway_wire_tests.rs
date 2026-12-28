//! Voice, link previews and embedded sockets authenticate to the local gateway with one-use
//! tickets, checked on the wire against a mock control socket and HTTP server.

use super::*;
use crate::link_previews::{GitHubPrRef, LinkPreviewClient};
use crate::ws_tunnel::open_upstream_ws_with_token;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::thread::JoinHandle;

/// Registers a mock local gateway that mints one ticket for, and answers, each request.
struct Mock {
    conn: Connection,
    dir: PathBuf,
    mint: JoinHandle<Value>,
    server: JoinHandle<String>,
    _slot: std::sync::MutexGuard<'static, ()>,
}

impl Mock {
    fn start(body: &'static str) -> Self {
        Self::start_for(body, 1)
    }

    /// Answers `rounds` requests, and with 304 the ones that name the body's `ETag`.
    fn start_for(body: &'static str, rounds: usize) -> Self {
        let slot = test_slot();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("wgm-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let mode = std::fs::Permissions::from_mode;
        std::fs::set_permissions(&dir, mode(0o700)).unwrap();
        let sock = dir.join("gateway.sock");
        let control = UnixListener::bind(&sock).unwrap();
        control.set_nonblocking(true).unwrap();
        std::fs::set_permissions(&sock, mode(0o600)).unwrap();
        let home = dir.to_string_lossy().into_owned();
        let reply_home = home.clone();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", http.local_addr().unwrap());

        let server = std::thread::spawn(move || {
            let mut heads = String::new();
            for _ in 0..rounds {
                let (mut stream, _) = http.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head).unwrap() == 0 {
                        break;
                    }
                }
                let head = head.to_lowercase();
                let (status, body) = if head.contains("if-none-match: \"v1\"") {
                    ("304 Not Modified", "")
                } else {
                    ("200 OK", body)
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                heads.push_str(&head);
            }
            heads
        });
        // Waits a bounded time, so a request without a ticket fails the test instead of hanging.
        let mint = std::thread::spawn(move || {
            let mut minted = 0;
            for _ in 0..500 {
                let Ok((mut stream, _)) = control.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap().take(4096));
                reader.read_line(&mut line).unwrap();
                minted += 1;
                let ticket = format!("tkt-{minted}");
                let reply = serde_json::json!({"ok": true, "protocol": 1, "id": 1, "result": {
                    "instance_id": "i1", "profile_id": reply_home, "ticket": ticket}});
                writeln!(stream, "{reply}").unwrap();
                if minted == rounds {
                    return serde_json::from_str(&line).unwrap();
                }
            }
            Value::Null
        });
        register_local_gateway(Some(LocalGatewayEndpoint {
            profile_id: home,
            instance_id: "i1".into(),
            authority_epoch: 1,
            runtime_protocol: 1,
            api_origin: origin.clone(),
            supervisor: "none".into(),
            capabilities: vec!["session-authority-v1".into()],
            control_home: None,
            expected_uid: Some(std::fs::metadata(&dir).unwrap().uid()),
        }));
        let conn = Connection {
            url: origin,
            ..Connection::default()
        };
        Self {
            conn,
            dir,
            mint,
            server,
            _slot: slot,
        }
    }

    /// Returns the request head and the purpose of the ticket that was minted for it.
    fn finish(self) -> (String, String) {
        let head = self.server.join().unwrap();
        let asked = self.mint.join().unwrap();
        clear_local_gateway();
        let _ = std::fs::remove_dir_all(&self.dir);
        let purpose = asked["params"]["purpose"].as_str().unwrap_or_default();
        (head, purpose.to_owned())
    }
}

#[test]
fn voice_sends_a_one_use_ticket() {
    let mock = Mock::start("{}");
    assert!(crate::voice::check_voice_ready(&mock.conn).unwrap());
    let (head, purpose) = mock.finish();
    assert!(
        head.contains("x-hermes-gateway-ticket: tkt-1\r\n"),
        "{head}"
    );
    assert_eq!(purpose, "native-http");
}

/// A new ticket on every request must not make every read a full download.
#[test]
fn a_repeated_read_is_conditional_although_its_ticket_is_new() {
    use crate::http_proxy::{HttpProxyClient, ProxyRequest};
    let mock = Mock::start_for(r#"{"sessions":[]}"#, 2);
    let client = HttpProxyClient::new(mock.conn.clone()).unwrap();
    let read = || {
        let request = ProxyRequest {
            method: "GET".into(),
            path: "/api/profiles/sessions".into(),
            ..ProxyRequest::default()
        };
        client.forward_conditional(&request).unwrap()
    };
    let (first, second) = (read(), read());
    let (heads, _) = mock.finish();
    assert!(!first.not_modified && second.not_modified, "{heads}");
    assert_eq!(first.response.body, second.response.body);
    assert!(heads.contains("tkt-1\r\n") && heads.contains("tkt-2\r\n"));
    assert_eq!(heads.matches("if-none-match").count(), 1);
}

#[test]
fn link_previews_send_a_one_use_ticket() {
    let mock = Mock::start(r#"{"owner":"o","repo":"r","number":7,"state":"open","title":"t"}"#);
    let pr = GitHubPrRef {
        owner: "o".into(),
        repo: "r".into(),
        number: 7,
        subpath: String::new(),
        fragment: String::new(),
    };
    let service = LinkPreviewClient::new().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _ = rt.block_on(service.fetch_github_pr(&mock.conn, &pr));
    let (head, purpose) = mock.finish();
    assert!(
        head.contains("x-hermes-gateway-ticket: tkt-1\r\n"),
        "{head}"
    );
    assert_eq!(purpose, "native-http");
}

#[test]
fn embedded_sockets_send_a_one_use_ticket() {
    let mock = Mock::start("{}");
    // The mock answers 200, not an upgrade: only the request matters here.
    assert!(open_upstream_ws_with_token(&mock.conn, "/api/ws", None, &[]).is_err());
    let (head, purpose) = mock.finish();
    let offered = "sec-websocket-protocol: hermes-gateway-v1, hermes-gateway-ticket.tkt-1\r\n";
    assert!(head.contains(offered), "{head}");
    assert_eq!(purpose, "interactive");
}
