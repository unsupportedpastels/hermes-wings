//! End-to-end integration tests for the ticket-only WebSocket tunnel and scoped
//! HTTP proxy headers against a real spawned `tools/mock_gateway.mjs` process.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use wings_protocol::api::Connection;
use wings_protocol::credentials::deny_os_keychain;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};
use wings_protocol::ws_tunnel::{WsMessage, open_upstream_ws_with_ticket_only};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const PRIMARY_PROFILE: &str = "primary-agent";
const GATEWAY_PROTOCOL: &str = "hermes-gateway-v1";
const GOLDEN_ACTIVE_SESSIONS: usize = 138;
const NODE_CANDIDATES: &[&str] = &[
    "node",
    "/usr/bin/node",
    "/opt/homebrew/bin/node",
    "/usr/local/bin/node",
];

fn find_node() -> Option<&'static str> {
    NODE_CANDIDATES.iter().copied().find(|candidate| {
        Command::new(candidate)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

fn mock_gateway_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/mock_gateway.mjs")
}

fn silent_loopback_connection(token: &str) -> (TcpListener, Connection) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    listener
        .set_nonblocking(true)
        .expect("set listener nonblocking");
    let conn = Connection {
        url: format!("http://127.0.0.1:{}", addr.port()),
        token: token.to_owned(),
        oauth: false,
        profile: PRIMARY_PROFILE.to_owned(),
    };
    (listener, conn)
}

fn assert_no_tcp_dial(listener: &TcpListener) {
    match listener.accept() {
        Err(err) if err.kind() == ErrorKind::WouldBlock => {}
        other => panic!("expected no outbound TCP dial, got {other:?}"),
    }
}

struct MockGatewayGuard {
    child: Child,
    url: String,
    token: String,
}

impl Drop for MockGatewayGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl MockGatewayGuard {
    fn spawn() -> Option<Self> {
        let Some(node) = find_node() else {
            eprintln!("SKIP: node not found");
            return None;
        };
        let script = mock_gateway_script();
        assert!(
            script.is_file(),
            "mock gateway missing: {}",
            script.display()
        );

        let mut child = Command::new(node)
            .args([script.as_os_str(), "--port".as_ref(), "0".as_ref()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mock_gateway.mjs");

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        // Arm the Drop guard before waiting so a panic or timeout cannot leak the child.
        let mut guard = Self {
            child,
            url: String::new(),
            token: String::new(),
        };

        let (stderr_tx, stderr_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = String::new();
            let mut reader = BufReader::new(stderr);
            let _ = reader.read_to_string(&mut buf);
            let _ = stderr_tx.send(buf);
        });

        let (ready_tx, ready_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let res = reader.read_line(&mut line).map(|n| (n, line));
            let _ = ready_tx.send(res);
            // Keep reading until EOF so the child never blocks writing to stdout.
            let mut sink = std::io::sink();
            let _ = std::io::copy(&mut reader, &mut sink);
        });

        let line = match ready_rx.recv_timeout(STARTUP_TIMEOUT) {
            Ok(Ok((n, line))) if n > 0 => line,
            other => {
                let _ = guard.child.kill();
                let _ = guard.child.wait();
                let err_out = stderr_rx
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap_or_default();
                panic!("mock_gateway.mjs failed to emit ready line ({other:?}); stderr={err_out}");
            }
        };

        let ready: Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("invalid ready JSON `{}`: {e}", line.trim()));
        guard.url = ready["url"]
            .as_str()
            .expect("ready JSON missing url")
            .to_owned();
        guard.token = ready["token"]
            .as_str()
            .expect("ready JSON missing token")
            .to_owned();
        assert!(
            guard.url.starts_with("http://127.0.0.1:"),
            "unexpected url: {}",
            guard.url
        );
        assert!(!guard.token.is_empty(), "mock_gateway token is empty");
        Some(guard)
    }

    fn connection(&self) -> Connection {
        Connection {
            url: self.url.clone(),
            token: self.token.clone(),
            oauth: false,
            profile: PRIMARY_PROFILE.to_owned(),
        }
    }
}

fn wait_for_frame<T>(
    inbound: &mpsc::Receiver<Result<WsMessage, ProxyError>>,
    label: &str,
    mut pick: impl FnMut(Option<WsMessage>) -> Option<T>,
) -> T {
    let deadline = Instant::now() + FRAME_TIMEOUT;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("timed out waiting for {label}"));
        let item = match inbound.recv_timeout(remaining) {
            Ok(Ok(msg)) => Some(msg),
            Ok(Err(err)) => panic!("WS error while waiting for {label}: {err:?}"),
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for {label}"),
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
        };
        if let Some(found) = pick(item) {
            return found;
        }
    }
}

fn wait_for_rpc_response(
    inbound: &mpsc::Receiver<Result<WsMessage, ProxyError>>,
    expected_id: u64,
) -> Value {
    let id_value = json!(expected_id);
    wait_for_frame(inbound, "JSON-RPC response", |msg| match msg {
        Some(WsMessage::Text(text)) => {
            let parsed: Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("invalid JSON-RPC frame `{text}`: {e}"));
            (parsed.get("id") == Some(&id_value)).then_some(parsed)
        }
        None | Some(WsMessage::Close(_)) => {
            panic!("WebSocket closed before JSON-RPC response arrived")
        }
        Some(_) => None,
    })
}

#[test]
fn ticket_only_ws_tunnel_connects_exchanges_rpc_and_rejects_replay() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };

    let conn = gw.connection();
    let proxy = HttpProxyClient::new(conn.clone()).expect("build HttpProxyClient");
    let ticket = proxy.mint_ws_ticket().expect("mint_ws_ticket");
    assert!(!ticket.is_empty(), "minted WS ticket must be non-empty");

    let protocols = [
        GATEWAY_PROTOCOL.to_owned(),
        format!("hermes-gateway-ticket.{ticket}"),
    ];
    let stream = open_upstream_ws_with_ticket_only(&conn, "/api/ws", None, &protocols)
        .expect("open ticket-only WebSocket tunnel");
    assert_eq!(stream.selected_protocol.as_deref(), Some(GATEWAY_PROTOCOL));
    assert!(!format!("{stream:?}").contains(&ticket));

    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "session.list",
        "params": {
            "profile": PRIMARY_PROFILE,
            "limit": 200,
        },
    });
    stream
        .outbound
        .send(WsMessage::Text(req.to_string()))
        .expect("send session.list JSON-RPC request");

    let resp = wait_for_rpc_response(&stream.inbound, 1);
    assert_eq!(resp["jsonrpc"], "2.0");
    assert!(
        resp.get("error").is_none(),
        "unexpected JSON-RPC error: {resp}"
    );
    assert_eq!(resp["result"]["scope"], "stored");
    assert!(resp["result"]["next_cursor"].is_null());
    let sessions = resp["result"]["sessions"]
        .as_array()
        .expect("session.list result.sessions array");
    assert_eq!(sessions.len(), GOLDEN_ACTIVE_SESSIONS);

    stream
        .outbound
        .send(WsMessage::Ping(b"hi".to_vec()))
        .expect("send WebSocket Ping");
    let pong = wait_for_frame(&stream.inbound, "WebSocket Pong", |msg| match msg {
        Some(WsMessage::Pong(payload)) => Some(payload),
        None | Some(WsMessage::Close(_)) => panic!("WebSocket closed before Pong arrived"),
        Some(_) => None,
    });
    assert_eq!(pong.as_slice(), b"hi", "unexpected Pong payload");

    stream
        .outbound
        .send(WsMessage::Close(Some((1000, "done".to_owned()))))
        .expect("send WebSocket Close");
    wait_for_frame(&stream.inbound, "clean WebSocket close", |msg| match msg {
        None | Some(WsMessage::Close(_)) => Some(()),
        Some(_) => None,
    });
    drop(stream);

    // Replaying the consumed ticket must fail with 401 even though `conn` still holds the token.
    let replay_err = open_upstream_ws_with_ticket_only(&conn, "/api/ws", None, &protocols)
        .expect_err("replayed WS ticket must be rejected by gateway");
    assert!(
        matches!(replay_err, ProxyError::HttpStatus(401)),
        "expected HTTP 401 for replayed ticket, got {replay_err:?}"
    );
    assert!(!format!("{replay_err:?}").contains(&ticket));
}

#[test]
fn ticket_only_ws_tunnel_rejects_missing_or_wrong_ticket() {
    deny_os_keychain();
    let (listener, silent_conn) = silent_loopback_connection("long-lived-session-token");

    for protocols in [
        vec![],
        vec![GATEWAY_PROTOCOL.to_owned()],
        vec![
            GATEWAY_PROTOCOL.to_owned(),
            "hermes-gateway-ticket.".to_owned(),
        ],
    ] {
        let err = open_upstream_ws_with_ticket_only(&silent_conn, "/api/ws", None, &protocols)
            .expect_err("missing or empty ticket must be rejected locally");
        assert!(
            matches!(err, ProxyError::InvalidRequest(_)),
            "expected InvalidRequest for protocols {protocols:?}, got {err:?}"
        );
    }

    let valid_shape = [
        GATEWAY_PROTOCOL.to_owned(),
        "hermes-gateway-ticket.local-check".to_owned(),
    ];
    let query_err = open_upstream_ws_with_ticket_only(
        &silent_conn,
        "/api/ws",
        Some("%74oken=abc"),
        &valid_shape,
    )
    .expect_err("percent-encoded token query must be rejected locally");
    assert!(
        matches!(query_err, ProxyError::InvalidRequest(_)),
        "expected InvalidRequest for encoded token query, got {query_err:?}"
    );

    let path_query_err =
        open_upstream_ws_with_ticket_only(&silent_conn, "/api/ws?%74oken=abc", None, &valid_shape)
            .expect_err("embedded query in path must be rejected locally");
    assert!(
        matches!(path_query_err, ProxyError::InvalidPath(_)),
        "expected InvalidPath for embedded query, got {path_query_err:?}"
    );
    assert_no_tcp_dial(&listener);

    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };
    let conn = gw.connection();
    let forged = [
        GATEWAY_PROTOCOL.to_owned(),
        "hermes-gateway-ticket.forged-000".to_owned(),
    ];
    let forged_err = open_upstream_ws_with_ticket_only(&conn, "/api/ws", None, &forged)
        .expect_err("forged WS ticket must be rejected by gateway");
    assert!(
        matches!(forged_err, ProxyError::HttpStatus(401)),
        "expected HTTP 401 for forged ticket, got {forged_err:?}"
    );
}

#[test]
fn http_proxy_forwards_scope_headers_and_rejects_invalid() {
    deny_os_keychain();
    let (listener, silent_conn) = silent_loopback_connection("session-token");
    let offline_proxy = HttpProxyClient::new(silent_conn).expect("build offline HttpProxyClient");
    let invalid_err = offline_proxy
        .forward(&ProxyRequest {
            method: "GET".to_owned(),
            path: "/api/cron/jobs".to_owned(),
            profile: Some("bad\r\nheader".to_owned()),
            ..Default::default()
        })
        .expect_err("CRLF profile header must be rejected locally");
    assert!(
        matches!(invalid_err, ProxyError::InvalidRequest(_)),
        "expected InvalidRequest for CRLF profile header, got {invalid_err:?}"
    );
    assert_no_tcp_dial(&listener);

    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };
    let proxy = HttpProxyClient::new(gw.connection()).expect("build HttpProxyClient");

    let jobs_resp = proxy
        .forward(&ProxyRequest {
            method: "GET".to_owned(),
            path: "/api/cron/jobs".to_owned(),
            profile: Some(PRIMARY_PROFILE.to_owned()),
            connection_id: Some("local".to_owned()),
            ..Default::default()
        })
        .expect("GET /api/cron/jobs with scope headers");
    assert_eq!(jobs_resp.status, 200);
    let jobs: Value = serde_json::from_slice(&jobs_resp.body).expect("parse cron jobs JSON");
    assert!(
        jobs.as_array()
            .expect("cron jobs array")
            .iter()
            .any(|job| job["name"] == "daily-health-check"),
        "daily-health-check missing from /api/cron/jobs"
    );

    let oauth_resp = proxy
        .forward(&ProxyRequest {
            method: "GET".to_owned(),
            path: "/api/providers/oauth".to_owned(),
            ..Default::default()
        })
        .expect("GET /api/providers/oauth");
    assert_eq!(oauth_resp.status, 200);
    let oauth: Value = serde_json::from_slice(&oauth_resp.body).expect("parse oauth JSON");
    assert!(
        oauth["providers"].is_array(),
        "expected providers array in /api/providers/oauth response: {oauth}"
    );

    let usage_resp = proxy
        .forward(&ProxyRequest {
            method: "GET".to_owned(),
            path: "/api/analytics/usage".to_owned(),
            query: Some("days=7".to_owned()),
            ..Default::default()
        })
        .expect("GET /api/analytics/usage?days=7");
    assert_eq!(usage_resp.status, 200);
    let usage: Value =
        serde_json::from_slice(&usage_resp.body).expect("parse analytics usage JSON");
    assert_eq!(usage["period_days"], 7);
    assert!(usage["daily"].is_array());
    assert!(usage["by_model"].is_array());
    assert!(usage["by_task"].is_array());
    assert!(usage["totals"].is_object());
    assert!(usage["skills"].is_object());
    assert!(usage["tools"].is_array());
}
