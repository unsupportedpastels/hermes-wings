//! Live end-to-end `core::Client` protocol contract tests against a real
//! spawned `tools/mock_gateway.mjs` process over loopback WebSocket/HTTP.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use wings_protocol::api::{Connection, Event, Rx};
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::deny_os_keychain;
use wings_protocol::transport;

const TIMEOUT: Duration = Duration::from_secs(10);
const PRIMARY_PROFILE: &str = "primary-agent";
const GOLDEN_ACTIVE_SESSIONS: usize = 138;
const GOLDEN_PROJECT_COUNT: usize = 5;
const GOLDEN_PROFILE_COUNT: usize = 3;
const BAD_TOKEN: &str = "wrong-token-000";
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
            .is_ok_and(|s| s.success())
    })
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
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/mock_gateway.mjs");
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
        // Arm Drop before waiting so a panic or timeout cannot leak the child.
        let mut guard = Self {
            child,
            url: String::new(),
            token: String::new(),
        };

        let (stderr_tx, stderr_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut buf);
            let _ = stderr_tx.send(buf);
        });
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let _ = ready_tx.send(reader.read_line(&mut line).map(|n| (n, line)));
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });

        let line = match ready_rx.recv_timeout(TIMEOUT) {
            Ok(Ok((n, line))) if n > 0 => line,
            other => {
                let _ = guard.child.kill();
                let _ = guard.child.wait();
                let err = stderr_rx
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap_or_default();
                panic!("mock_gateway.mjs ready line failed ({other:?}); stderr={err}");
            }
        };

        let ready: Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("invalid ready JSON `{}`: {e}", line.trim()));
        guard.url = ready["url"].as_str().expect("missing url").to_owned();
        guard.token = ready["token"].as_str().expect("missing token").to_owned();
        assert!(
            guard.url.starts_with("http://127.0.0.1:"),
            "bad url: {}",
            guard.url
        );
        assert!(!guard.token.is_empty(), "mock_gateway token is empty");
        Some(guard)
    }

    fn connection(&self, token: &str) -> Connection {
        Connection {
            url: self.url.clone(),
            token: token.to_owned(),
            oauth: false,
            profile: PRIMARY_PROFILE.to_owned(),
        }
    }
}

fn start_client() -> (Client, Rx) {
    let (tx, rx) = transport::start(|| {});
    (Client::new(tx), rx)
}

fn pump_until(
    client: &mut Client,
    rx: &Rx,
    label: &str,
    mut on_event: impl FnMut(&Event),
    mut done: impl FnMut(&Client) -> bool,
) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        client.poll_history(|| {});
        if done(client) {
            return;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            panic!(
                "timeout waiting for {label}: phase={:?} reason={:?} settled={} failed={} \
                 sessions={} models={} agents={:?} err={:?} chat={:?} stored={:?} busy={} \
                 opening={} creating={} stopping={} hist={}",
                client.phase,
                client.recovery.reason,
                client.list_settled,
                client.list_failed,
                client.sessions.len(),
                client.models.len(),
                client.agent_profiles(),
                client.error,
                client.chat.id,
                client.chat.stored,
                client.chat.busy,
                client.opening(),
                client.creating.is_some(),
                client.stopping(),
                client.history.is_loading(),
            );
        };
        match rx.recv_timeout(remaining.min(Duration::from_millis(25))) {
            Ok(ev) => {
                on_event(&ev);
                client.event(ev);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("transport disconnected while waiting for {label}");
            }
        }
    }
}

fn pump(client: &mut Client, rx: &Rx, label: &str, done: impl FnMut(&Client) -> bool) {
    pump_until(client, rx, label, |_| {}, done);
}

fn connect_and_settle(client: &mut Client, rx: &Rx, conn: Connection) {
    client.connect(conn);
    pump(client, rx, "online + settled", |c| {
        c.phase == Phase::Online
            && c.sessions_settled()
            && !c.models_loading()
            && !c.agent_profiles().is_empty()
    });
}

fn drain_sessions(client: &mut Client, rx: &Rx) {
    let mut pages = 1usize;
    while !client.cursor.is_empty() {
        assert!(pages < 10, "session.list pagination did not terminate");
        pages += 1;
        client.list(true);
        pump(client, rx, "session.list page", Client::sessions_settled);
    }
}

fn call_agent_rpc(client: &mut Client, rx: &Rx, method: &'static str, params: Value) -> Value {
    let reply_rx = client.agent_rpc(None, method, params);
    pump(client, rx, method, |_| !reply_rx.is_empty());
    reply_rx
        .try_recv()
        .unwrap_or_else(|e| panic!("{method} channel reply missing: {e}"))
        .unwrap_or_else(|e| panic!("{method} RPC failed: {e}"))
}

#[test]
fn live_client_projects_connectors_and_profiles_rpc() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };

    let (mut client, rx) = start_client();
    connect_and_settle(&mut client, &rx, gw.connection(&gw.token));
    drain_sessions(&mut client, &rx);
    assert_eq!(client.sessions.len(), GOLDEN_ACTIVE_SESSIONS);
    assert!(!client.models.is_empty(), "expected non-empty models");
    assert!(
        !client.model_catalog.is_empty(),
        "expected non-empty catalog"
    );
    assert_eq!(client.profile(), PRIMARY_PROFILE);
    assert_eq!(client.agent_profiles().len(), GOLDEN_PROFILE_COUNT);
    assert!(client.agent_available(PRIMARY_PROFILE));
    assert_eq!(client.roster_rows.len(), GOLDEN_PROFILE_COUNT);

    let tree = call_agent_rpc(&mut client, &rx, "projects.tree", json!({}));
    assert!(tree["scoped_session_ids"].is_array());
    assert!(tree.get("active_id").is_some());
    let projects = tree["projects"].as_array().expect("projects array");
    assert_eq!(projects.len(), GOLDEN_PROJECT_COUNT);

    let first_id = projects[0]["id"].as_str().expect("first project id");
    assert!(!first_id.is_empty());
    let first_count = projects[0]["sessionCount"].as_u64().expect("sessionCount");
    let proj_sessions = call_agent_rpc(
        &mut client,
        &rx,
        "projects.project_sessions",
        json!({ "project_id": first_id, "limit": 50 }),
    );
    let node = &proj_sessions["project"];
    assert_eq!(node["id"], first_id);
    assert_eq!(node["sessionCount"], first_count);
    assert!(node["label"].is_string() && node["path"].is_string());
    assert!(node["hasMore"].is_boolean());
    for key in ["repos", "previewSessions", "sessionIds"] {
        assert!(node[key].is_array(), "missing array field `{key}`");
    }

    let cases = [
        (
            "connectors.list",
            json!({ "owner": { "type": "account" } }),
            json!({ "available": true, "connectors": [] }),
        ),
        (
            "connectors.list",
            json!({ "owner": { "type": "session", "session_id": "chat-rich" } }),
            json!({ "available": true, "connectors": [] }),
        ),
        ("connectors.catalog", json!({}), json!({ "connectors": [] })),
        ("connectors.accounts", json!({}), json!({ "accounts": [] })),
        ("mcp.servers.list", json!({}), json!({ "servers": [] })),
    ];
    for (method, params, expected) in cases {
        let actual = call_agent_rpc(&mut client, &rx, method, params);
        assert_eq!(actual, expected, "unexpected shape for {method}");
    }

    let profiles = call_agent_rpc(&mut client, &rx, "profiles.list", json!({}));
    assert_eq!(
        profiles["profiles"]
            .as_array()
            .expect("profiles array")
            .len(),
        GOLDEN_PROFILE_COUNT
    );

    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);
}

#[test]
fn live_client_session_resume_switch_and_cancel_turn() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };

    let (mut client, rx) = start_client();
    connect_and_settle(&mut client, &rx, gw.connection(&gw.token));

    client.open_session("chat-rich");
    pump(&mut client, &rx, "resume chat-rich", |c| {
        c.chat.stored == "chat-rich"
            && !c.chat.id.is_empty()
            && !c.opening()
            && !c.history.is_loading()
            && !c.chat.rows.is_empty()
    });
    assert!(client.error.is_empty(), "resume error: {}", client.error);
    let rich_tab = client.selected;
    let rich_rows = client.chat.rows.len();

    client.new_tab();
    assert_ne!(client.selected, rich_tab);
    assert!(client.chat.id.is_empty() && client.chat.rows.is_empty());

    client.draft = "Interrupt this live streaming turn".to_owned();
    client.send();
    pump(&mut client, &rx, "admitted active turn", |c| {
        c.creating.is_none()
            && !c.opening()
            && !c.chat.id.is_empty()
            && c.chat.busy
            && !c.chat.admission.is_empty()
    });

    client.stop();
    assert!(client.stopping(), "expected in-flight session.interrupt");
    pump(&mut client, &rx, "stop settlement", |c| {
        !c.chat.busy && !c.stopping()
    });
    assert_eq!(client.phase, Phase::Online);
    assert!(client.error.is_empty(), "stop error: {}", client.error);
    assert!(client.take_create_failures().is_empty());
    assert!(client.chat.rows.iter().all(|r| r.role != "error"));

    client.select(rich_tab);
    assert_eq!(client.chat.stored, "chat-rich");
    assert_eq!(client.chat.rows.len(), rich_rows);
    assert_eq!(client.phase, Phase::Online);

    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);
}

#[test]
fn live_client_disconnect_and_clean_reconnect_plus_bad_token() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };

    let (mut client, rx) = start_client();
    connect_and_settle(&mut client, &rx, gw.connection(&gw.token));
    drain_sessions(&mut client, &rx);
    assert_eq!(client.phase, Phase::Online);
    assert_eq!(client.sessions.len(), GOLDEN_ACTIVE_SESSIONS);

    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);
    assert!(client.sessions.is_empty());
    let offline_err = client
        .agent_rpc(None, "projects.tree", json!({}))
        .try_recv()
        .expect("immediate offline reply")
        .expect_err("RPC while disconnected must fail");
    assert!(!offline_err.contains(&gw.token));

    connect_and_settle(&mut client, &rx, gw.connection(&gw.token));
    drain_sessions(&mut client, &rx);
    assert_eq!(client.phase, Phase::Online);
    assert_eq!(client.sessions.len(), GOLDEN_ACTIVE_SESSIONS);
    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);

    let (mut bad_client, bad_rx) = start_client();
    bad_client.connect(gw.connection(BAD_TOKEN));

    let mut saw_connected = false;
    let mut saw_online = false;
    let mut wire_errors = Vec::new();
    pump_until(
        &mut bad_client,
        &bad_rx,
        "bad-token rejection",
        |ev| match ev {
            Event::Connected => saw_connected = true,
            Event::Disconnected(msg) => wire_errors.push(msg.clone()),
            Event::Result { result: Err(e), .. } => wire_errors.push(e.clone()),
            _ => {}
        },
        |c| {
            saw_online |= c.phase == Phase::Online;
            c.phase == Phase::Lost
        },
    );

    assert!(
        !saw_connected && !saw_online,
        "bad token must never reach Phase::Online"
    );
    assert_eq!(bad_client.phase, Phase::Lost);
    assert!(!bad_client.recovery.reason.is_empty());
    assert!(!bad_client.recovery.retryable);
    assert!(bad_client.recovery.escalated);
    assert!(bad_client.recovery.timer.is_none());

    for surface in [&bad_client.recovery.reason, &bad_client.error]
        .into_iter()
        .chain(wire_errors.iter())
    {
        let display = surface.to_string();
        let debug = format!("{surface:?}");
        assert!(
            !display.contains(BAD_TOKEN) && !debug.contains(BAD_TOKEN),
            "bad token leaked into error output"
        );
    }

    bad_client.disconnect();
    assert_eq!(bad_client.phase, Phase::Setup);
}
