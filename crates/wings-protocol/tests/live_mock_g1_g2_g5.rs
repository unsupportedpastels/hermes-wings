//! Live Rust-to-Node end-to-end integration tests against `tools/mock_gateway.mjs`
//! covering fenced session PATCH, change-event dirty flags,
//! and modern slash command routing.

use serde_json::{Value, json};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use wings_protocol::api::{Connection, Event, Rx};
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::deny_os_keychain;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_protocol::transport;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const PUMP_TIMEOUT: Duration = Duration::from_secs(10);
const PRIMARY_PROFILE: &str = "primary-agent";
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
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tools")
        .join("mock_gateway.mjs")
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
        Self::spawn_with(&[])
    }

    fn spawn_with(args: &[&std::ffi::OsStr]) -> Option<Self> {
        let Some(node) = find_node() else {
            eprintln!("SKIP: node not found");
            return None;
        };
        let script = mock_gateway_script();
        assert!(
            script.is_file(),
            "mock gateway script missing at {}",
            script.display()
        );

        let mut child = Command::new(node)
            .arg(&script)
            .args(["--port", "0"])
            .args(args)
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
            let _ = BufReader::new(stderr).read_to_string(&mut buf);
            let _ = stderr_tx.send(buf);
        });

        let (ready_tx, ready_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let res = reader.read_line(&mut line).map(|n| (n, line));
            let _ = ready_tx.send(res);
            // Keep draining until EOF so the child never blocks writing to stdout.
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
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
            .unwrap_or_else(|e| panic!("invalid mock_gateway ready JSON `{}`: {e}", line.trim()));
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
            "unexpected mock_gateway url: {}",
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

fn pump_until(
    client: &mut Client,
    rx: &Rx,
    timeout: Duration,
    label: &str,
    mut on_event: impl FnMut(&Event, &Client),
    mut done: impl FnMut(&Client) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        client.poll_history(|| {});
        if done(client) {
            return;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            panic!(
                "timed out waiting for {label}: phase={:?}, list_settled={}, models={}, \
                 agents={:?}, tab_error={:?}, chat_id={:?}, stored={:?}, rev={}, gen={}, \
                 busy={}, opening={}, history_loading={}, history_err={:?}, \
                 dirty=(s:{}, p:{}, j:{})",
                client.phase,
                client.list_settled,
                client.models.len(),
                client.agent_profiles(),
                client.error,
                client.chat.id,
                client.chat.stored,
                client.chat.revision,
                client.chat.generation,
                client.chat.busy,
                client.opening(),
                client.history.is_loading(),
                client.history.error,
                client.mail.dirty,
                client.mail.projects_dirty,
                client.mail.jobs_dirty,
            );
        };
        let wait = remaining.min(Duration::from_millis(25));
        match rx.recv_timeout(wait) {
            Ok(ev) => {
                on_event(&ev, client);
                client.event(ev);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("transport event channel disconnected while waiting for {label}");
            }
        }
    }
}

fn proxy_json(
    proxy: &HttpProxyClient,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let (content_type, bytes) = match body {
        Some(v) => (
            Some("application/json".to_owned()),
            serde_json::to_vec(&v).expect("encode JSON body"),
        ),
        None => (None, Vec::new()),
    };
    let resp = proxy
        .forward(&ProxyRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: query.map(str::to_owned),
            content_type,
            body: bytes,
            ..Default::default()
        })
        .unwrap_or_else(|e| panic!("{method} {path} failed: {e:?}"));
    let json = serde_json::from_slice(&resp.body)
        .unwrap_or_else(|e| panic!("{method} {path} (HTTP {}) invalid JSON: {e}", resp.status));
    (resp.status, json)
}

fn rpc_ok(client: &mut Client, rx: &Rx, method: &'static str, params: Value, label: &str) -> Value {
    let reply_rx = client.agent_rpc(None, method, params);
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        label,
        |_, _| {},
        |_| !reply_rx.is_empty(),
    );
    reply_rx
        .try_recv()
        .unwrap_or_else(|e| panic!("{label} channel recv failed: {e}"))
        .unwrap_or_else(|e| panic!("{label} RPC failed: {e}"))
}

fn wait_and_drain_dirty(
    client: &mut Client,
    rx: &Rx,
    label: &str,
    is_dirty: impl Fn(&Client) -> bool,
    take: impl Fn(&mut Client) -> bool,
) {
    pump_until(client, rx, PUMP_TIMEOUT, label, |_, _| {}, is_dirty);
    assert!(take(client), "{label}: expected dirty flag true");
    assert!(!take(client), "{label}: expected dirty flag to drain false");
}

fn connect_modern_client(conn: Connection) -> (Client, Rx) {
    let (tx, rx) = transport::start(|| {});
    let mut client = Client::new(tx);
    client.connect(conn);

    let mut saw_modern_ready = false;
    pump_until(
        &mut client,
        &rx,
        PUMP_TIMEOUT,
        "online modern gateway ready",
        |ev, _| {
            if let Event::Notification { method, params } = ev
                && method == "event"
                && params["type"] == "gateway.ready"
            {
                let p = &params["payload"];
                assert_eq!(p["change_events"], true);
                assert_eq!(p["session_authority"], true);
                assert_eq!(p["resumed_handshake"], true);
                saw_modern_ready = true;
            }
        },
        |c| {
            c.phase == Phase::Online
                && c.sessions_settled()
                && !c.models_loading()
                && !c.agent_profiles().is_empty()
                && !c.mail.fetching
        },
    );
    assert!(saw_modern_ready, "expected modern gateway.ready event");
    assert!(
        client.mail.pushes,
        "expected mail.pushes from gateway.ready"
    );
    assert!(!client.take_sessions_dirty());
    assert!(!client.take_projects_dirty());
    assert!(!client.take_jobs_dirty());
    (client, rx)
}

fn verify_g1_and_session_dirty(client: &mut Client, rx: &Rx, proxy: &HttpProxyClient) {
    let created = rpc_ok(
        client,
        rx,
        "session.create",
        json!({
            "request_id": "live-g1-create-1",
            "source": "gui",
            "title": "Rust Live G1",
        }),
        "session.create for G1/G2",
    );
    let sid = created["stored_session_id"]
        .as_str()
        .expect("stored_session_id")
        .to_owned();
    wait_and_drain_dirty(
        client,
        rx,
        "sessions.changed on create",
        |c| c.mail.dirty,
        Client::take_sessions_dirty,
    );
    assert!(!client.take_projects_dirty() && !client.take_jobs_dirty());

    let profile_q = Some("profile=primary-agent");
    let snap_path = format!("/api/sessions/{sid}/mutation-snapshot");
    let patch_path = format!("/api/sessions/{sid}");

    let (st, snap0) = proxy_json(proxy, "GET", &snap_path, profile_q, None);
    assert_eq!(st, 200);
    assert_eq!(snap0["exists"], true);
    let rev0 = snap0["runtime_revision"]
        .as_u64()
        .expect("runtime_revision");
    let gen0 = snap0["runtime_generation"]
        .as_u64()
        .expect("runtime_generation");

    // Pin first so archiving proves `archived: true, pinned: false` clears the pin.
    let (st, pinned) = proxy_json(
        proxy,
        "PATCH",
        &patch_path,
        None,
        Some(json!({
            "request_id": "live-g1-pin-1",
            "expected_revision": rev0,
            "expected_generation": gen0,
            "pinned": true,
            "profile": PRIMARY_PROFILE,
        })),
    );
    assert_eq!((st, pinned["pinned"].as_bool()), (200, Some(true)));
    wait_and_drain_dirty(
        client,
        rx,
        "sessions.changed on pin patch",
        |c| c.mail.dirty,
        Client::take_sessions_dirty,
    );

    let (st, snap1) = proxy_json(proxy, "GET", &snap_path, profile_q, None);
    assert_eq!(st, 200);
    assert_eq!(snap1["pinned"], true);
    let rev1 = snap1["runtime_revision"]
        .as_u64()
        .expect("runtime_revision");
    assert_eq!(rev1, rev0 + 1);

    let (st, arch) = proxy_json(
        proxy,
        "PATCH",
        &patch_path,
        None,
        Some(json!({
            "request_id": "live-g1-arch-1",
            "expected_revision": rev1,
            "expected_generation": gen0,
            "archived": true,
            "pinned": false,
            "profile": PRIMARY_PROFILE,
        })),
    );
    assert_eq!(st, 200);
    assert_eq!(arch["ok"], true);
    assert_eq!(arch["archived"], true);
    assert_eq!(arch["pinned"], false);
    assert_eq!(arch["revision"], rev1 + 1);
    wait_and_drain_dirty(
        client,
        rx,
        "sessions.changed on archive patch",
        |c| c.mail.dirty,
        Client::take_sessions_dirty,
    );

    let (st, stale) = proxy_json(
        proxy,
        "PATCH",
        &patch_path,
        None,
        Some(json!({
            "request_id": "live-g1-stale-1",
            "expected_revision": rev1,
            "expected_generation": gen0,
            "archived": false,
            "profile": PRIMARY_PROFILE,
        })),
    );
    assert_eq!(st, 409);
    assert_eq!(stale["detail"], "revision_conflict");

    let (st, snap2) = proxy_json(proxy, "GET", &snap_path, profile_q, None);
    assert_eq!(st, 200);
    assert_eq!(snap2["runtime_revision"], rev1 + 1);

    let (st, restored) = proxy_json(
        proxy,
        "PATCH",
        &patch_path,
        None,
        Some(json!({
            "request_id": "live-g1-restore-1",
            "expected_revision": rev1 + 1,
            "expected_generation": gen0,
            "archived": false,
            "profile": PRIMARY_PROFILE,
        })),
    );
    assert_eq!(st, 200);
    assert_eq!(restored["ok"], true);
    assert_eq!(restored["archived"], false);
    assert_eq!(restored["pinned"], false);
    assert_eq!(restored["revision"], rev1 + 2);
    wait_and_drain_dirty(
        client,
        rx,
        "sessions.changed on restore patch",
        |c| c.mail.dirty,
        Client::take_sessions_dirty,
    );

    let (st, _) = proxy_json(proxy, "DELETE", &patch_path, None, None);
    assert_eq!(st, 200);
    wait_and_drain_dirty(
        client,
        rx,
        "sessions.changed on delete",
        |c| c.mail.dirty,
        Client::take_sessions_dirty,
    );
}

fn verify_g2_projects_and_cron_dirty(client: &mut Client, rx: &Rx, proxy: &HttpProxyClient) {
    let proj = rpc_ok(
        client,
        rx,
        "projects.create",
        json!({
            "name": "Rust Live Mock Project",
            "primary_path": "/srv/workspaces/rust-live-mock-project",
        }),
        "projects.create",
    );
    let proj_id = proj["project"]["id"]
        .as_str()
        .expect("project.id")
        .to_owned();
    wait_and_drain_dirty(
        client,
        rx,
        "projects.changed on create",
        |c| c.mail.projects_dirty,
        Client::take_projects_dirty,
    );

    rpc_ok(
        client,
        rx,
        "projects.delete",
        json!({ "id": proj_id }),
        "projects.delete",
    );
    wait_and_drain_dirty(
        client,
        rx,
        "projects.changed on delete",
        |c| c.mail.projects_dirty,
        Client::take_projects_dirty,
    );

    let (st, paused) = proxy_json(
        proxy,
        "POST",
        "/api/cron/jobs/daily-health-check/pause",
        None,
        None,
    );
    assert_eq!((st, paused["enabled"].as_bool()), (200, Some(false)));
    wait_and_drain_dirty(
        client,
        rx,
        "cron.changed on pause",
        |c| c.mail.jobs_dirty,
        Client::take_jobs_dirty,
    );

    let (st, resumed) = proxy_json(
        proxy,
        "POST",
        "/api/cron/jobs/daily-health-check/resume",
        None,
        None,
    );
    assert_eq!((st, resumed["enabled"].as_bool()), (200, Some(true)));
    wait_and_drain_dirty(
        client,
        rx,
        "cron.changed on resume",
        |c| c.mail.jobs_dirty,
        Client::take_jobs_dirty,
    );
}

fn verify_g5_modern_slash_commands(client: &mut Client, rx: &Rx, proxy: &HttpProxyClient) {
    client.open_session("chat-rich");
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        "open chat-rich",
        |_, _| {},
        |c| {
            c.chat.stored == "chat-rich"
                && !c.chat.id.is_empty()
                && !c.opening()
                && !c.history.is_loading()
                && !c.chat.rows.is_empty()
        },
    );
    // `chat-rich` carries seeded pending approval `apr_rich_001`; settle it before slash sends.
    let pending_q = client
        .question()
        .expect("pending apr_rich_001 on chat-rich");
    assert_eq!(pending_q.id, json!("apr_rich_001"));
    let pending_before = rpc_ok(
        client,
        rx,
        "approval.pending",
        json!({ "session_id": "rt:chat-rich", "profile": PRIMARY_PROFILE }),
        "approval.pending before settle",
    );
    assert_eq!(
        pending_before["approvals"][0]["request_id"],
        json!("apr_rich_001")
    );
    assert_eq!(
        pending_before["approvals"][0]["choices"],
        json!(["once", "session", "always", "deny"])
    );
    let decision = client.decision().expect("decision for apr_rich_001");
    let saw_settled = Cell::new(false);
    client.answer_for(&decision, "once");
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        "approval.settled for apr_rich_001",
        |ev, _| {
            if let Event::Notification { method, params } = ev
                && method == "event"
                && params["type"] == "approval.settled"
                && params["payload"]["prompt_id"] == "apr_rich_001"
            {
                saw_settled.set(true);
            }
        },
        |c| saw_settled.get() && c.question().is_none(),
    );
    let pending_after = rpc_ok(
        client,
        rx,
        "approval.pending",
        json!({ "session_id": "rt:chat-rich" }),
        "approval.pending after settle",
    );
    assert_eq!(pending_after["approvals"], json!([]));
    for (sid, want) in [
        ("rt:scout-chat-001", "profile_mismatch"),
        ("no-such-session", "not_found"),
        (" ", "invalid_params"),
    ] {
        let err_rx = client.agent_rpc(
            Some(PRIMARY_PROFILE),
            "approval.pending",
            json!({ "session_id": sid }),
        );
        pump_until(
            client,
            rx,
            PUMP_TIMEOUT,
            want,
            |_, _| {},
            |_| !err_rx.is_empty(),
        );
        let err = err_rx.try_recv().expect("recv").expect_err(want);
        assert!(err.contains(want), "expected {want}, got {err}");
    }

    let mut rpc_errors = Vec::new();

    let saw_status = Cell::new(false);
    client.draft = "/status".to_owned();
    client.send();
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        "/status via slash.exec",
        |ev, _| match ev {
            Event::Result { result: Ok(v), .. }
                if v["type"] == "exec"
                    && v["output"]
                        .as_str()
                        .is_some_and(|s| s.contains("Session: chat-rich")) =>
            {
                saw_status.set(true);
            }
            Event::Result { result: Err(e), .. } => rpc_errors.push(e.clone()),
            _ => {}
        },
        |c| {
            saw_status.get()
                && c.chat.rows.iter().any(|r| {
                    r.role == "system"
                        && r.text.starts_with("/status\n")
                        && r.text.contains("chat-rich")
                })
        },
    );

    let rev_before_title = client.chat.revision;
    let saw_title = Cell::new(false);
    client.draft = "/title Rust Live Mock".to_owned();
    client.send();
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        "/title via slash.exec",
        |ev, _| match ev {
            Event::Result { result: Ok(v), .. }
                if v["type"] == "exec"
                    && v["output"]
                        .as_str()
                        .is_some_and(|s| s.contains("Rust Live Mock")) =>
            {
                saw_title.set(true);
            }
            Event::Result { result: Err(e), .. } => rpc_errors.push(e.clone()),
            _ => {}
        },
        |c| {
            saw_title.get()
                && c.chat.rows.iter().any(|r| {
                    r.role == "system"
                        && r.text.starts_with("/title\n")
                        && r.text.contains("Rust Live Mock")
                })
        },
    );
    let (st, detail) = proxy_json(proxy, "GET", "/api/sessions/chat-rich", None, None);
    assert_eq!(
        (st, detail["title"].as_str()),
        (200, Some("Rust Live Mock"))
    );
    wait_and_drain_dirty(
        client,
        rx,
        "sessions.changed on /title",
        |c| c.mail.dirty,
        Client::take_sessions_dirty,
    );

    // Sync the client's fenced revision bumped by slash.exec("title") before /compress.
    let saw_pending_reply = Cell::new(false);
    client.refresh_chat();
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        "refresh chat-rich after /title",
        |ev, _| match ev {
            Event::Result { result: Ok(v), .. } if v["approvals"].is_array() => {
                assert_eq!(v["approvals"], json!([]));
                saw_pending_reply.set(true);
            }
            Event::Result { result: Err(e), .. } => rpc_errors.push(e.clone()),
            _ => {}
        },
        |c| {
            c.chat.revision == rev_before_title + 1
                && c.chat.title == "Rust Live Mock"
                && !c.opening()
                && !c.history.is_loading()
                && saw_pending_reply.get()
        },
    );

    let rev_before_compress = client.chat.revision;
    let gen_before_compress = client.chat.generation;
    let rows_before_compress = client.chat.rows.len();
    let saw_compress = Cell::new(false);
    client.draft = "/compress".to_owned();
    client.send();
    pump_until(
        client,
        rx,
        PUMP_TIMEOUT,
        "/compress via session.mutate",
        |ev, _| match ev {
            Event::Result { result: Ok(v), .. }
                if v["operation"] == "compress"
                    && v["status"] == "compressed"
                    && v["revision"].as_u64() == Some(rev_before_compress + 1)
                    && v["execution_generation"].as_u64() == Some(gen_before_compress + 1)
                    && v["summary"]["compacted_messages"]
                        .as_u64()
                        .is_some_and(|n| n >= 1) =>
            {
                saw_compress.set(true);
            }
            Event::Result { result: Err(e), .. } => rpc_errors.push(e.clone()),
            _ => {}
        },
        |c| {
            saw_compress.get()
                && !c.opening()
                && !c.history.is_loading()
                && c.chat.revision == rev_before_compress + 1
                && c.chat.generation == gen_before_compress + 1
                && c.chat.rows.iter().any(|r| r.text.contains("[Summary of "))
        },
    );
    assert!(
        rpc_errors.is_empty(),
        "unexpected G5 RPC errors: {rpc_errors:?}"
    );
    assert!(
        client.error.is_empty(),
        "unexpected tab error: {}",
        client.error
    );
    assert!(client.chat.rows.len() <= rows_before_compress);
    assert!(
        client
            .chat
            .rows
            .iter()
            .all(|r| r.role != "error" && !r.text.starts_with("error:")),
        "unexpected error row after G5 commands"
    );
}

#[test]
fn live_g1_fenced_patch_g2_dirty_flags_and_g5_slash_commands() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };
    let conn = gw.connection();
    let proxy = HttpProxyClient::new(conn.clone()).expect("build HttpProxyClient");
    let (mut client, rx) = connect_modern_client(conn);

    verify_g1_and_session_dirty(&mut client, &rx, &proxy);
    verify_g2_projects_and_cron_dirty(&mut client, &rx, &proxy);
    verify_g5_modern_slash_commands(&mut client, &rx, &proxy);

    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);
}

/// Reads the branches over the socket the app uses, for the chat on screen and its agent only.
#[test]
fn live_session_worktrees_name_the_branch_of_each_subagent() {
    const GOAL: &str = "You are a read-only worker.\nscanId: scan_1\nattemptId: att_1";
    deny_os_keychain();
    let golden = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/golden-state.json"
    );
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(golden).expect("fixture")).expect("json");
    let task = |id: &str, branch: Option<&str>| json!({ "subagent_id": id, "goal": GOAL, "status": "running", "branch": branch });
    state["live_work_roster"] = json!([
        { "session_id": "chat-rich", "profile": PRIMARY_PROFILE, "subagents": 2, "background": 0,
          "tasks": [task("sub-1", Some("main")), task("sub-2", None)] },
        { "session_id": "chat-pin-1", "profile": PRIMARY_PROFILE, "subagents": 1, "background": 0,
          "tasks": [task("sub-3", Some("other-chat"))] },
    ]);
    let file = std::env::temp_dir().join(format!("worktrees-{}.json", std::process::id()));
    std::fs::write(&file, state.to_string()).expect("write fixture");
    let gw = MockGatewayGuard::spawn_with(&["--fixture".as_ref(), file.as_os_str()]);
    let _ = std::fs::remove_file(&file);
    let Some(gw) = gw else {
        return;
    };
    let (mut client, rx) = connect_modern_client(gw.connection());
    client.open_session("chat-rich");
    let opened = |c: &Client| !c.opening() && !c.chat.id.is_empty();
    pump_until(&mut client, &rx, PUMP_TIMEOUT, "chat", |_, _| {}, opened);

    let (view, now) = (client.view_id, Instant::now());
    assert!(client.refresh_session_worktrees(view, now));
    assert!(!client.refresh_session_worktrees(view, now));
    let known = |c: &Client| !c.chat.subagent_controls.branches.by_id().is_empty();
    pump_until(&mut client, &rx, PUMP_TIMEOUT, "branches", |_, _| {}, known);
    let branches = client.chat.subagent_controls.branches.by_id();
    assert_eq!(branches.len(), 1);
    assert_eq!(branches["sub-1"], "main");
    client.disconnect();
}
