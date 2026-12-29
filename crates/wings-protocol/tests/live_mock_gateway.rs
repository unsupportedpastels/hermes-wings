//! Live Rust-to-Node end-to-end integration tests against `tools/mock_gateway.mjs`
//! over real loopback WebSocket and HTTP connections.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use wings_protocol::api::{Connection, Event, Rx};
use wings_protocol::core::{Client, Phase};
use wings_protocol::credentials::deny_os_keychain;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};
use wings_protocol::link_previews::{
    GitHubPrState, LinearIssueStateType, LinkPreviewClient, parse_github_pr_url,
    parse_linear_issue_url,
};
use wings_protocol::sidebar_model::{
    SidebarFilterOptions, SidebarSession, agent_chat_count, filter_sidebar_sessions,
};
use wings_protocol::transport;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const PUMP_TIMEOUT: Duration = Duration::from_secs(10);
const PRIMARY_PROFILE: &str = "primary-agent";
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
        let node = match find_node() {
            Some(bin) => bin,
            None => {
                eprintln!("SKIP: node not found");
                return None;
            }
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
            let assistant_rows: Vec<&str> = client
                .chat
                .rows
                .iter()
                .filter(|r| r.role == "assistant")
                .map(|r| r.text.as_str())
                .collect();
            panic!(
                "timed out waiting for {label}: phase={:?}, recovery_reason={:?}, \
                 list_settled={}, list_failed={}, sessions={}, cursor={:?}, models={}, \
                 agents={:?}, tab_error={:?}, chat_id={:?}, stored={:?}, busy={}, \
                 opening={}, creating={}, history_loading={}, history_err={:?}, \
                 assistant_rows={assistant_rows:?}",
                client.phase,
                client.recovery.reason,
                client.list_settled,
                client.list_failed,
                client.sessions.len(),
                client.cursor,
                client.models.len(),
                client.agent_profiles(),
                client.error,
                client.chat.id,
                client.chat.stored,
                client.chat.busy,
                client.opening(),
                client.creating.is_some(),
                client.history.is_loading(),
                client.history.error,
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

#[test]
fn live_client_connects_lists_resumes_and_streams_turn() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };

    let (tx, rx) = transport::start(|| {});
    let mut client = Client::new(tx);
    client.connect(gw.connection());

    pump_until(
        &mut client,
        &rx,
        PUMP_TIMEOUT,
        "online + settled sessions + models + roster",
        |_, _| {},
        |c| {
            c.phase == Phase::Online
                && c.sessions_settled()
                && !c.models_loading()
                && !c.agent_profiles().is_empty()
        },
    );

    assert!(
        !client.models.is_empty(),
        "expected non-empty model catalog from mock gateway"
    );
    assert!(
        client.agent_available(PRIMARY_PROFILE),
        "expected {PRIMARY_PROFILE} in roster {:?}",
        client.agent_profiles()
    );

    // Client::list fetches 64 stored sessions per page; drain remaining pages to verify 138.
    let mut pages = 1usize;
    while !client.cursor.is_empty() {
        assert!(pages < 10, "session.list pagination did not terminate");
        pages += 1;
        client.list(true);
        pump_until(
            &mut client,
            &rx,
            PUMP_TIMEOUT,
            "session.list next page",
            |_, _| {},
            |c| c.sessions_settled(),
        );
    }

    let sidebar_rows: Vec<SidebarSession> = client
        .sessions
        .iter()
        .map(|s| {
            SidebarSession::from_core(
                s,
                client.session_extras.get(&s.id),
                None,
                Some(PRIMARY_PROFILE.to_owned()),
                false,
                false,
            )
        })
        .collect();
    let filtered = filter_sidebar_sessions(
        &sidebar_rows,
        &SidebarFilterOptions {
            profile: Some(PRIMARY_PROFILE.to_owned()),
            ..Default::default()
        },
    );
    let count = agent_chat_count(
        PRIMARY_PROFILE,
        filtered.len(),
        !client.cursor.is_empty(),
        &HashMap::new(),
    );
    assert_eq!(filtered.len(), GOLDEN_ACTIVE_SESSIONS);
    assert_eq!(count.value, GOLDEN_ACTIVE_SESSIONS);
    assert!(!count.more);
    assert_eq!(client.sessions.len(), GOLDEN_ACTIVE_SESSIONS);

    // Resume an existing golden session and verify paged history loads cleanly.
    client.open_session("chat-rich");
    pump_until(
        &mut client,
        &rx,
        PUMP_TIMEOUT,
        "resume chat-rich",
        |_, _| {},
        |c| {
            c.chat.stored == "chat-rich"
                && !c.chat.id.is_empty()
                && !c.opening()
                && !c.history.is_loading()
                && !c.chat.rows.is_empty()
        },
    );
    assert!(
        client.error.is_empty(),
        "unexpected resume error: {}",
        client.error
    );

    // Canonical pending approval prompt is surfaced with choices and settles via approval.respond.
    let cards = client.tabs[client.selected].approval_cards();
    assert_eq!(cards.len(), 1, "expected 1 approval card on chat-rich");
    assert_eq!(cards[0].command, "cargo test --workspace");
    assert!(cards[0].allow_session && cards[0].allow_always);
    let pending_q = client.question().expect("pending approval question");
    assert_eq!(pending_q.id, json!("apr_rich_001"));
    assert_eq!(pending_q.generation, Some(1));
    assert!(pending_q.approval);
    for choice in ["once", "session", "always", "deny"] {
        assert!(pending_q.allows(choice), "expected choice {choice} allowed");
    }
    let saw_settled = std::cell::Cell::new(false);
    client.answer_for(&cards[0].decision, "once");
    pump_until(
        &mut client,
        &rx,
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
        |c| saw_settled.get() && c.tabs[c.selected].approval_cards().is_empty(),
    );
    assert!(
        client.error.is_empty(),
        "unexpected error after approval.respond: {}",
        client.error
    );

    // Open a fresh tab and stream a complete user -> assistant turn.
    client.new_tab();
    client.draft = "Hello live gateway".to_owned();
    client.send();

    let mut delta_events = 0usize;
    let mut saw_streaming_row = false;
    pump_until(
        &mut client,
        &rx,
        PUMP_TIMEOUT,
        "streaming turn completion",
        |ev, _| {
            if let Event::Notification { method, params } = ev
                && method == "event"
                && params["type"] == "message.delta"
            {
                delta_events += 1;
            }
        },
        |c| {
            if c.chat
                .rows
                .iter()
                .any(|r| r.role == "assistant" && r.streaming && !r.text.is_empty())
            {
                saw_streaming_row = true;
            }
            c.creating.is_none()
                && !c.opening()
                && !c.chat.id.is_empty()
                && !c.chat.busy
                && c.chat
                    .rows
                    .iter()
                    .any(|r| r.role == "assistant" && !r.text.is_empty())
        },
    );

    assert!(
        delta_events >= 2,
        "expected >= 2 message.delta chunks, saw {delta_events}"
    );
    assert!(
        saw_streaming_row,
        "expected to observe an in-flight streaming assistant row"
    );
    assert!(
        client.error.is_empty(),
        "unexpected tab error after turn: {}",
        client.error
    );
    assert!(
        client.take_create_failures().is_empty(),
        "unexpected session.create failure"
    );
    assert!(
        client.chat.rows.iter().all(|r| r.role != "error"),
        "unexpected error row in transcript"
    );
    let assistant_text = client
        .chat
        .rows
        .iter()
        .rev()
        .find(|r| r.role == "assistant")
        .expect("assistant row present");
    assert!(!assistant_text.streaming);
    assert!(
        assistant_text.text.contains("Hello live gateway"),
        "unexpected assistant reply: {:?}",
        assistant_text.text
    );

    // Issue projects.tree via agent_rpc and verify 5 golden projects.
    let projects_rx = client.agent_rpc(None, "projects.tree", json!({}));
    pump_until(
        &mut client,
        &rx,
        PUMP_TIMEOUT,
        "projects.tree RPC reply",
        |_, _| {},
        |_| !projects_rx.is_empty(),
    );
    let projects_val = projects_rx
        .try_recv()
        .expect("projects.tree channel reply")
        .expect("projects.tree RPC ok");
    let projects = projects_val["projects"]
        .as_array()
        .expect("projects.tree projects array");
    assert_eq!(projects.len(), 5, "expected 5 golden projects");

    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);
}

#[test]
fn live_http_proxy_and_link_previews_round_trip() {
    deny_os_keychain();
    let Some(gw) = MockGatewayGuard::spawn() else {
        return;
    };

    let conn = gw.connection();
    let proxy = HttpProxyClient::new(conn.clone()).expect("build HttpProxyClient");

    let ticket = proxy.mint_ws_ticket().expect("mint_ws_ticket");
    assert!(!ticket.is_empty(), "minted WS ticket must be non-empty");

    let jobs_resp = proxy
        .forward(&ProxyRequest {
            method: "GET".to_owned(),
            path: "/api/cron/jobs".to_owned(),
            ..Default::default()
        })
        .expect("GET /api/cron/jobs");
    assert_eq!(jobs_resp.status, 200);
    let jobs: Value = serde_json::from_slice(&jobs_resp.body).expect("parse cron jobs JSON");
    assert!(
        jobs.as_array()
            .expect("cron jobs array")
            .iter()
            .any(|j| j["name"] == "daily-health-check"),
        "daily-health-check missing from /api/cron/jobs"
    );

    let paused_resp = proxy
        .forward(&ProxyRequest {
            method: "POST".to_owned(),
            path: "/api/cron/jobs/daily-health-check/pause".to_owned(),
            ..Default::default()
        })
        .expect("POST pause daily-health-check");
    assert_eq!(paused_resp.status, 200);
    let paused: Value = serde_json::from_slice(&paused_resp.body).expect("parse pause JSON");
    assert_eq!(paused["enabled"], false);
    assert_eq!(paused["state"], "paused");

    let resumed_resp = proxy
        .forward(&ProxyRequest {
            method: "POST".to_owned(),
            path: "/api/cron/jobs/daily-health-check/resume".to_owned(),
            ..Default::default()
        })
        .expect("POST resume daily-health-check");
    assert_eq!(resumed_resp.status, 200);
    let resumed: Value = serde_json::from_slice(&resumed_resp.body).expect("parse resume JSON");
    assert_eq!(resumed["enabled"], true);
    assert_eq!(resumed["state"], "active");

    let snap_resp = proxy
        .forward(&ProxyRequest {
            method: "GET".to_owned(),
            path: "/api/sessions/chat-rich/mutation-snapshot".to_owned(),
            ..Default::default()
        })
        .expect("GET mutation-snapshot");
    assert_eq!(snap_resp.status, 200);
    let snap: Value = serde_json::from_slice(&snap_resp.body).expect("parse snapshot JSON");
    assert_eq!(snap["exists"], true);
    assert!(
        snap["revision"].as_i64().is_some(),
        "mutation-snapshot missing integer revision: {snap}"
    );

    // Reject path traversal locally before opening any connection (proved against port 1).
    let offline_proxy = HttpProxyClient::new(Connection {
        url: "http://127.0.0.1:1".to_owned(),
        token: conn.token.clone(),
        oauth: false,
        profile: PRIMARY_PROFILE.to_owned(),
    })
    .expect("build offline HttpProxyClient");
    for bad_path in ["/../etc/passwd", "/api/../etc/passwd"] {
        let err = offline_proxy
            .forward(&ProxyRequest {
                method: "GET".to_owned(),
                path: bad_path.to_owned(),
                ..Default::default()
            })
            .expect_err("traversal path must be rejected");
        assert!(
            matches!(err, ProxyError::InvalidPath(_)),
            "expected InvalidPath for {bad_path}, got {err:?}"
        );
    }

    // Link previews round trip for GitHub PR #252 and Linear issue ENG-418.
    let pr_ref = parse_github_pr_url("https://github.com/acme/widget-app/pull/252")
        .expect("parse GitHub PR URL");
    let issue_ref = parse_linear_issue_url("https://linear.app/acme/issue/ENG-418")
        .expect("parse Linear issue URL");
    let previews = LinkPreviewClient::new().expect("build LinkPreviewClient");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    rt.block_on(async {
        let pr = previews
            .fetch_github_pr(&conn, &pr_ref)
            .await
            .expect("fetch GitHub PR preview");
        assert_eq!(pr.number, 252);
        assert_eq!(pr.state, GitHubPrState::Merged);
        assert!(pr.merged);
        assert!(!pr.title.trim().is_empty());

        let issue = previews
            .fetch_linear_issue(&conn, &issue_ref)
            .await
            .expect("fetch Linear issue preview");
        assert_eq!(issue.identifier, "ENG-418");
        assert_eq!(issue.state_name, "In Progress");
        assert_eq!(issue.state_type, LinearIssueStateType::Started);
        assert!(!issue.title.trim().is_empty());
    });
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
    let (tx, rx) = transport::start(|| {});
    let mut client = Client::new(tx);
    client.connect(gw.connection());
    let ready = |c: &Client| c.phase == Phase::Online && c.sessions_settled();
    pump_until(&mut client, &rx, PUMP_TIMEOUT, "online", |_, _| {}, ready);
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
