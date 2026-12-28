//! Edge-case tests for `Client`, `Connection` URL/secret redaction,
//! `sidebar_model` invariants, attachment staging, and scoped WS tickets.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{fs, net::TcpListener, path::PathBuf, thread};
use wings_protocol::{
    api::{Connection, Event, Rx},
    core::{Attachment, Client, Phase},
    credentials::deny_os_keychain,
    http_proxy::{HttpProxyClient, ProxyError, ProxyRequest, ScopedWsTicketRequest},
    remote_probe::validate_probe_url,
    sidebar_model::{
        SessionDotState, SessionOrdering, SidebarFilterOptions, SidebarSession,
        build_pinned_entries, filter_sidebar_sessions, sort_portal_sessions,
    },
    transport,
};

const TIMEOUT: Duration = Duration::from_secs(10);
const PROFILE: &str = "primary-agent";
const SECRET: &str = "sk-super-secret-xyz";

struct MockGateway {
    child: Child,
    url: String,
    token: String,
}

impl Drop for MockGateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl MockGateway {
    fn spawn() -> Option<Self> {
        let bins = [
            "node",
            "/usr/bin/node",
            "/opt/homebrew/bin/node",
            "/usr/local/bin/node",
        ];
        let node = bins.into_iter().find(|b| {
            let mut cmd = Command::new(b);
            cmd.arg("-v")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.status().is_ok_and(|s| s.success())
        });
        let Some(node) = node else {
            eprintln!("SKIP: node not found");
            return None;
        };
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/mock_gateway.mjs");
        assert!(script.is_file(), "missing {}", script.display());
        let mut cmd = Command::new(node);
        cmd.args([script.as_os_str(), "--port".as_ref(), "0".as_ref()]);
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut r, mut line) = (BufReader::new(stdout), String::new());
            let _ = tx.send(r.read_line(&mut line).map(|n| (n, line)));
            let _ = std::io::copy(&mut r, &mut std::io::sink());
        });
        let mut guard = Self {
            child,
            url: String::new(),
            token: String::new(),
        };
        let Ok(Ok((n, line))) = rx.recv_timeout(TIMEOUT) else {
            panic!("mock ready failed")
        };
        assert!(n > 0);
        let ready: Value = serde_json::from_str(line.trim()).expect("ready JSON");
        guard.url = ready["url"].as_str().expect("url").into();
        guard.token = ready["token"].as_str().expect("token").into();
        Some(guard)
    }

    fn conn(&self) -> Connection {
        conn(&self.url, &self.token)
    }

    fn conn_for(&self, profile: &str) -> Connection {
        Connection {
            profile: profile.into(),
            ..self.conn()
        }
    }
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn conn(url: &str, token: &str) -> Connection {
    Connection {
        url: url.into(),
        token: token.into(),
        oauth: false,
        profile: PROFILE.into(),
    }
}

fn pump(c: &mut Client, rx: &Rx, why: &str, mut done: impl FnMut(&Client) -> bool) {
    let end = Instant::now() + TIMEOUT;
    while {
        c.poll_history(|| {});
        !done(c)
    } {
        let rem = end.checked_duration_since(Instant::now()).expect(why);
        match rx.recv_timeout(rem.min(Duration::from_millis(25))) {
            Ok(ev) => c.event(ev),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => panic!("closed: {why}"),
        }
    }
}

fn rpc(c: &mut Client, rx: &Rx, m: &'static str, p: Value) -> Result<Value, String> {
    let r = c.agent_rpc(None, m, p);
    pump(c, rx, m, |_| !r.is_empty());
    r.try_recv().expect("rpc reply")
}

struct Peer {
    client: Client,
    rx: Rx,
    events: Vec<Value>,
}

impl Peer {
    fn new() -> Self {
        let (tx, rx) = transport::start(|| {});
        Self {
            client: Client::new(tx),
            rx,
            events: Vec::new(),
        }
    }

    fn online(c: Connection) -> Self {
        let mut peer = Self::new();
        peer.connect_online(c);
        peer
    }

    fn connect_online(&mut self, c: Connection) {
        self.client.connect(c);
        let end = Instant::now() + TIMEOUT;
        while {
            self.client.poll_history(|| {});
            self.client.phase != Phase::Online
        } {
            self.step(end, "online");
        }
    }

    fn step(&mut self, end: Instant, why: &str) {
        let rem = end.checked_duration_since(Instant::now()).expect(why);
        match self.rx.recv_timeout(rem.min(Duration::from_millis(25))) {
            Ok(ev) => {
                if let Event::Notification { method, params } = &ev
                    && method == "event"
                {
                    self.events.push(params.clone());
                }
                self.client.event(ev);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => panic!("closed: {why}"),
        }
    }

    fn rpc(&mut self, m: &'static str, p: Value) -> Result<Value, String> {
        let r = self.client.agent_rpc(None, m, p);
        let end = Instant::now() + TIMEOUT;
        while {
            self.client.poll_history(|| {});
            r.is_empty()
        } {
            self.step(end, m);
        }
        r.try_recv().expect("rpc reply")
    }

    // Synchronous FIFO fence: `mock_gateway.mjs` writes `afterSend` events before handling the
    // next frame, and `transport` emits notifications and replies onto one ordered channel.
    fn sync(&mut self) {
        let reply = self.rpc("ping", json!({})).expect("ping");
        assert_eq!(reply["pong"], true);
    }

    fn resume(&mut self, session_id: &str) -> Value {
        self.rpc("session.resume", json!({"session_id": session_id}))
            .expect("session.resume")
    }

    fn detach(&mut self, session_id: &str, subscription_id: &str, expect: bool) {
        let res = self
            .rpc(
                "session.detach",
                json!({"session_id": session_id, "subscription_id": subscription_id}),
            )
            .expect("session.detach");
        assert_eq!(res["session_id"], session_id);
        assert_eq!(res["subscription_id"], subscription_id);
        assert_eq!(res["detached"], expect);
    }

    fn take_settled(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        self.events.retain(|e| {
            let kind = e["type"].as_str().unwrap_or("");
            if matches!(kind, "approval.settled" | "clarify.settled") {
                out.push(e.clone());
                false
            } else {
                true
            }
        });
        out
    }

    fn assert_no_chat_events(&self, stored_id: &str) {
        let runtime_id = format!("rt:{stored_id}");
        let leaked: Vec<&Value> = self
            .events
            .iter()
            .filter(|e| {
                let sid = e["session_id"].as_str().unwrap_or("");
                sid == stored_id || sid == runtime_id
            })
            .collect();
        assert!(
            leaked.is_empty(),
            "unexpected events for {stored_id}: {leaked:?}"
        );
    }

    fn disconnect(&mut self) {
        self.client.disconnect();
    }
}

fn req_str(v: &Value, key: &str) -> String {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("missing {key}"))
        .to_owned()
}

fn assert_quiet(peers: &mut [&mut Peer], stored_id: &str) {
    for p in peers {
        assert!(p.take_settled().is_empty());
        p.assert_no_chat_events(stored_id);
    }
}

struct ExpectedSettled<'a> {
    kind: &'a str,
    subscription_id: &'a str,
    replay_epoch: &'a str,
    prompt_id: &'a str,
    detail: (&'a str, &'a str),
}

fn assert_settled(events: &[Value], want: ExpectedSettled<'_>) -> u64 {
    assert_eq!(events.len(), 1, "expected 1 settled event, got {events:?}");
    let ev = &events[0];
    assert_eq!(ev["type"], want.kind);
    assert_eq!(ev["session_id"], "rt:chat-rich");
    assert_eq!(ev["subscription_id"], want.subscription_id);
    assert_eq!(ev["replay_epoch"], want.replay_epoch);
    assert_eq!(ev["execution_generation"], 1);
    assert_eq!(ev["payload"]["prompt_id"], want.prompt_id);
    assert_eq!(ev["payload"][want.detail.0], want.detail.1);
    ev["seq"].as_u64().expect("seq")
}

fn fetch_sessions(proxy: &HttpProxyClient, q: &str) -> (u64, Vec<SidebarSession>) {
    let req = ProxyRequest {
        method: "GET".into(),
        path: "/api/profiles/sessions".into(),
        query: Some(q.into()),
        ..Default::default()
    };
    let resp = proxy.forward(&req).expect("GET sessions");
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).expect("json");
    let rows = serde_json::from_value(body["sessions"].clone()).expect("rows");
    (body["total"].as_u64().expect("total"), rows)
}

fn mint(c: Connection, socket: &str, plugin: Option<&str>) -> Result<String, ProxyError> {
    let req = ScopedWsTicketRequest {
        socket: socket.into(),
        plugin: plugin.map(str::to_owned),
        ..Default::default()
    };
    HttpProxyClient::new(c)
        .expect("proxy")
        .mint_scoped_ws_ticket(&req)
}

fn stage(c: &mut Client, view: u64, file: Attachment) {
    c.stage_files(view, vec![file], || {});
    let end = Instant::now() + TIMEOUT;
    while {
        c.poll_files();
        c.files.reading()
    } {
        assert!(Instant::now() < end, "stage timeout");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn connection_debug_and_url_redaction() {
    deny_os_keychain();
    // `Connection` omits `Debug`; verify `HttpProxyClient` Debug and `Client` redaction.
    let base = conn("http://127.0.0.1:8642", SECRET);
    let dbg = format!("{:?}", HttpProxyClient::new(base.clone()).expect("proxy"));
    assert!(!dbg.contains(SECRET) && !dbg.contains("8642") && dbg.contains("has_token: true"));

    let (mtx, _mrx) = tokio::sync::mpsc::unbounded_channel();
    let mut off = Client::new(mtx);
    off.connect(conn("   ", SECRET));
    assert!(off.phase == Phase::Setup && !off.error.is_empty());
    off.connect(base);
    off.event(Event::Connecting(String::new()));
    off.event(Event::Disconnected(format!("rejected {SECRET}")));
    let why = &off.recovery.reason;
    assert!(off.phase == Phase::Lost && !why.contains(SECRET) && why.contains("[redacted]"));

    for (raw, hidden) in [
        ("http://user:pass@127.0.0.1:8642", true),
        ("http://127.0.0.1:8642#frag", true),
        ("http://127.0.0.1:8642?ticket=tok123", false),
    ] {
        off.disconnect();
        off.connect(conn(raw, ""));
        let want = (!hidden).then_some("http://127.0.0.1:8642");
        assert_eq!(off.gateway_url(), want, "url={raw}");
        assert_eq!(off.one_use, !hidden);
    }

    let (tx, rx) = transport::start(|| {});
    let (mut c, mut req) = (Client::new(tx), ProxyRequest::default());
    (req.method, req.path) = ("GET".into(), "/api/auth/me".into());
    for bad in [
        "file:///tmp/gateway",
        "javascript:alert(1)",
        "ftp://127.0.0.1:8642",
        "http://user:pass@127.0.0.1:8642",
        "http://example.com:8642",
    ] {
        assert!(validate_probe_url(bad).is_err(), "probe accepted {bad}");
        let bc = conn(bad, SECRET);
        let p = HttpProxyClient::new(bc.clone()).expect("proxy");
        assert!(matches!(p.forward(&req), Err(ProxyError::InvalidUrl(_))));
        c.disconnect();
        c.connect(bc);
        pump(&mut c, &rx, bad, |cl| cl.phase == Phase::Lost);
        let r = &c.recovery.reason;
        assert!(
            !c.recovery.retryable && !r.is_empty() && !r.contains(SECRET) && !r.contains("pass")
        );
    }
    c.disconnect();
}

#[test]
fn sidebar_model_invariants_and_filtering() {
    deny_os_keychain();
    let Some(gw) = MockGateway::spawn() else {
        return;
    };
    let (tx, rx) = transport::start(|| {});
    let mut c = Client::new(tx);
    c.connect(gw.conn());
    pump(&mut c, &rx, "online", |cl| {
        cl.phase == Phase::Online && cl.sessions_settled() && !cl.agent_profiles().is_empty()
    });
    while !c.cursor.is_empty() {
        c.list(true);
        pump(&mut c, &rx, "page", Client::sessions_settled);
    }
    let ids: HashSet<&str> = c.sessions.iter().map(|s| s.id.as_str()).collect();
    let ordered = c
        .sessions
        .windows(2)
        .all(|w| w[0].active_at >= w[1].active_at);
    assert!(c.sessions.len() == 138 && ids.len() == 138 && ordered);

    let proxy = HttpProxyClient::new(gw.conn()).expect("proxy");
    let (tot, mut active) = fetch_sessions(
        &proxy,
        "profile=primary-agent&exclude_sources=cron&limit=500",
    );
    let mut opts = SidebarFilterOptions {
        profile: Some(PROFILE.into()),
        ..Default::default()
    };
    let vis = filter_sidebar_sessions(&active, &opts);
    let pins = build_pinned_entries(&vis, &HashMap::new(), &HashMap::new(), 0);
    assert!(tot == 138 && vis.len() == 138 && pins.len() == 8);

    let (arch_tot, arch) = fetch_sessions(&proxy, "profile=primary-agent&archived=only&limit=50");
    let mut mix = vis;
    mix.extend(arch);
    opts.include_archived = true;
    let only_arch = filter_sidebar_sessions(&mix, &opts);
    opts.include_archived = false;
    opts.searching = true;
    let searching = filter_sidebar_sessions(&mix, &opts);
    assert!(arch_tot == 1_800 && only_arch.len() == 50 && only_arch.iter().all(|s| s.archived));
    assert_eq!(searching.len(), 188);

    let tail = active.last().expect("tail").id.clone();
    let dots = HashMap::from([(tail.clone(), SessionDotState::NeedsInput)]);
    sort_portal_sessions(&mut active, SessionOrdering::Status, &dots);
    assert_eq!(active[0].id, tail);

    c.search = "chat-rich".into();
    c.list(false);
    pump(&mut c, &rx, "search", Client::sessions_settled);
    assert!(!c.sessions.is_empty() && c.sessions.len() < 138);
    assert!(c.sessions.iter().any(|s| s.id == "chat-rich"));

    let mut mk = |id| rpc(&mut c, &rx, "session.create", json!({"request_id": id})).expect(id);
    let (c1, c2, c3) = (mk("w12-1"), mk("w12-1"), mk("w12-2"));
    assert_eq!(c1["stored_session_id"], c2["stored_session_id"]);
    assert_eq!(c1["session_id"], c2["session_id"]);
    assert_ne!(c1["stored_session_id"], c3["stored_session_id"]);
    c.disconnect();
}

#[test]
fn approval_and_clarify_round_trip_and_agent_rpc_error() {
    deny_os_keychain();
    let Some(gw) = MockGateway::spawn() else {
        return;
    };
    let mut c = Peer::new();
    assert!(
        c.client
            .agent_rpc(None, "projects.tree", json!({}))
            .try_recv()
            .expect("q")
            .is_err()
    );

    c.connect_online(gw.conn());
    let err = c
        .rpc("nonexistent.method.xyz", json!({}))
        .expect_err("unknown");
    assert!(!err.is_empty() && c.client.phase == Phase::Online);

    // Canonical `approval.settled` / `clarify.settled` fan out strictly to active views
    // (`session.resume` / `session.create`), never to unattached or detached sockets.
    let snap_c = c.resume("chat-rich");
    assert_eq!(snap_c["session_id"], "rt:chat-rich");
    assert_eq!(snap_c["stored_session_id"], "chat-rich");
    assert_eq!(snap_c["execution_generation"], 1);
    let (sub_c, epoch) = (
        req_str(&snap_c, "subscription_id"),
        req_str(&snap_c, "replay_epoch"),
    );
    let base_seq = snap_c["last_sequence"].as_u64().expect("last_sequence");
    assert_eq!(snap_c["prompts"][0]["prompt_id"], "apr_rich_001");
    assert_eq!(snap_c["prompts"][0]["kind"], "approval");
    assert_eq!(c.resume("chat-rich")["subscription_id"], sub_c);

    let mut peer = Peer::online(gw.conn());
    let snap_peer = peer.resume("chat-rich");
    assert_eq!(snap_peer["session_id"], "rt:chat-rich");
    let sub_peer = req_str(&snap_peer, "subscription_id");
    assert_ne!(sub_peer, sub_c);

    let mut detached = Peer::online(gw.conn());
    let sub_det = req_str(&detached.resume("chat-rich"), "subscription_id");
    assert!(sub_det != sub_c && sub_det != sub_peer);

    // Wrong-socket, wrong-id (stored vs runtime), and repeated detach requests are rejected.
    detached.detach("rt:chat-rich", &sub_c, false);
    detached.detach("chat-rich", &sub_det, false);
    detached.detach("rt:chat-rich", &sub_det, true);
    detached.detach("rt:chat-rich", &sub_det, false);

    // Separate chat and separate profile peers guard against blanket broadcast.
    let mut other_chat = Peer::online(gw.conn());
    assert_eq!(
        other_chat.resume("chat-one-item")["session_id"],
        "rt:chat-one-item"
    );
    let mut other_profile = Peer::online(gw.conn_for("secondary-agent"));
    assert!(
        other_profile
            .rpc("session.resume", json!({"session_id": "chat-rich"}))
            .is_err()
    );
    assert_eq!(
        other_profile.resume("scout-chat-001")["session_id"],
        "rt:scout-chat-001"
    );
    for p in [
        &mut c,
        &mut peer,
        &mut detached,
        &mut other_chat,
        &mut other_profile,
    ] {
        p.sync();
        p.events.clear();
    }

    // Negative controls: unknown session errors and mismatched prompt_id emits no settled event.
    assert!(c.rpc("approval.respond", json!({"session_id": "rt:no-such-session", "prompt_id": "apr_rich_001", "execution_generation": 1, "choice": "once"})).is_err());
    let wrong_apr = c.rpc("approval.respond", json!({"session_id": "rt:chat-rich", "prompt_id": "apr_wrong_999", "execution_generation": 1, "choice": "once"})).expect("wrong apr");
    assert_eq!(wrong_apr["status"], "already_resolved");
    assert_eq!(wrong_apr["prompt_id"], "apr_wrong_999");
    c.sync();
    peer.sync();
    assert_quiet(&mut [&mut c, &mut peer], "chat-rich");

    let apr_req = json!({"session_id": "rt:chat-rich", "prompt_id": "apr_rich_001", "execution_generation": 1, "choice": "once"});
    let apr = c
        .rpc("approval.respond", apr_req.clone())
        .expect("approval.respond");
    assert_eq!(apr["status"], "resolved");
    assert_eq!(apr["prompt_id"], "apr_rich_001");
    for p in [
        &mut c,
        &mut peer,
        &mut detached,
        &mut other_chat,
        &mut other_profile,
    ] {
        p.sync();
    }
    let apr_seq = assert_settled(
        &c.take_settled(),
        ExpectedSettled {
            kind: "approval.settled",
            subscription_id: &sub_c,
            replay_epoch: &epoch,
            prompt_id: "apr_rich_001",
            detail: ("choice", "once"),
        },
    );
    let apr_peer_seq = assert_settled(
        &peer.take_settled(),
        ExpectedSettled {
            kind: "approval.settled",
            subscription_id: &sub_peer,
            replay_epoch: &epoch,
            prompt_id: "apr_rich_001",
            detail: ("choice", "once"),
        },
    );
    assert!(apr_seq > base_seq && apr_peer_seq == apr_seq);
    assert_quiet(
        &mut [
            &mut c,
            &mut peer,
            &mut detached,
            &mut other_chat,
            &mut other_profile,
        ],
        "chat-rich",
    );

    let apr2 = c.rpc("approval.respond", apr_req).expect("apr2");
    assert_eq!(apr2["status"], "already_resolved");
    assert_eq!(apr2["prompt_id"], "apr_rich_001");
    for p in [&mut c, &mut peer, &mut detached] {
        p.sync();
    }
    assert_quiet(&mut [&mut c, &mut peer, &mut detached], "chat-rich");

    // Reattaching allocates a fresh subscription id and neither replays the already-settled
    // approval event nor restores the resolved prompt.
    let snap_re = detached.resume("chat-rich");
    assert_eq!(snap_re["session_id"], "rt:chat-rich");
    let sub_re = req_str(&snap_re, "subscription_id");
    assert!(sub_re != sub_det && sub_re != sub_c && sub_re != sub_peer);
    assert_eq!(snap_re["last_sequence"], apr_seq);
    assert!(snap_re["pending_approval"].is_null() && snap_re["prompts"].is_null());
    detached.sync();
    assert_quiet(&mut [&mut detached], "chat-rich");

    // Retire `peer` and confirm stale handle detaches cannot touch the reattached view.
    detached.detach("rt:chat-rich", &sub_det, false);
    peer.detach("rt:chat-rich", &sub_peer, true);
    peer.detach("rt:chat-rich", &sub_peer, false);
    peer.sync();

    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .expect("http");
    let url = format!("{}/__wings__/scenario", gw.url);
    let body = json!({"scenario": "clarify-pending", "reset": false});
    let st = http
        .post(url)
        .header("x-hermes-session-token", &gw.token)
        .json(&body)
        .send()
        .expect("s")
        .status();
    assert_eq!(st.as_u16(), 200);

    assert!(c.rpc("clarify.respond", json!({"session_id": "rt:no-such-session", "prompt_id": "clr_rich_001", "execution_generation": 1, "answer": "x"})).is_err());
    let wrong_clr = detached.rpc("clarify.respond", json!({"session_id": "rt:chat-rich", "prompt_id": "clr_wrong_999", "execution_generation": 1, "answer": "wrong"})).expect("wrong clr");
    assert_eq!(wrong_clr["status"], "already_resolved");
    assert_eq!(wrong_clr["prompt_id"], "clr_wrong_999");
    detached.sync();
    c.sync();
    assert_quiet(&mut [&mut detached, &mut c], "chat-rich");

    let answer = "Both REST and sidebar caches (Recommended)";
    let clr_req = json!({"session_id": "rt:chat-rich", "prompt_id": "clr_rich_001", "execution_generation": 1, "answer": answer});
    let clr = c
        .rpc("clarify.respond", clr_req.clone())
        .expect("clarify.respond");
    assert_eq!(clr["status"], "resolved");
    assert_eq!(clr["prompt_id"], "clr_rich_001");
    for p in [
        &mut c,
        &mut detached,
        &mut peer,
        &mut other_chat,
        &mut other_profile,
    ] {
        p.sync();
    }
    let clr_seq = assert_settled(
        &c.take_settled(),
        ExpectedSettled {
            kind: "clarify.settled",
            subscription_id: &sub_c,
            replay_epoch: &epoch,
            prompt_id: "clr_rich_001",
            detail: ("answer", answer),
        },
    );
    let clr_re_seq = assert_settled(
        &detached.take_settled(),
        ExpectedSettled {
            kind: "clarify.settled",
            subscription_id: &sub_re,
            replay_epoch: &epoch,
            prompt_id: "clr_rich_001",
            detail: ("answer", answer),
        },
    );
    assert!(clr_seq > apr_seq && clr_re_seq == clr_seq);
    assert_quiet(
        &mut [
            &mut c,
            &mut detached,
            &mut peer,
            &mut other_chat,
            &mut other_profile,
        ],
        "chat-rich",
    );

    let clr2 = c.rpc("clarify.respond", clr_req).expect("clr2");
    assert_eq!(clr2["status"], "already_resolved");
    assert_eq!(clr2["prompt_id"], "clr_rich_001");
    for p in [&mut c, &mut detached, &mut peer] {
        p.sync();
    }
    assert_quiet(&mut [&mut c, &mut detached, &mut peer], "chat-rich");
    assert_eq!(c.client.phase, Phase::Online);

    let tok = mint(gw.conn(), "gateway", None).expect("gw ticket");
    assert!(!tok.is_empty());
    for plugin in [None, Some(""), Some("   ")] {
        let e = mint(conn("http://127.0.0.1:1", &gw.token), "plugin", plugin);
        assert!(matches!(e, Err(ProxyError::InvalidRequest(_))));
    }

    let ln = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = ln.local_addr().expect("addr");
    let stub = thread::spawn(move || {
        let replies = [
            ("404 Not Found", r#"{"detail":"Not Found"}"#),
            ("200 OK", r#"{"ticket":"fb-gw-tok"}"#),
        ];
        for (st, body) in replies {
            let (mut s, _) = ln.accept().expect("accept");
            let _ = s.set_read_timeout(Some(TIMEOUT));
            let _ = s.read(&mut [0u8; 2048]);
            let len = body.len();
            let r = format!(
                "HTTP/1.1 {st}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}"
            );
            let _ = s.write_all(r.as_bytes());
        }
    });
    let fb = mint(conn(&format!("http://{addr}"), &gw.token), "gateway", None).expect("fb");
    assert_eq!(fb, "fb-gw-tok");
    stub.join().expect("join");
    for p in [
        &mut peer,
        &mut detached,
        &mut other_chat,
        &mut other_profile,
        &mut c,
    ] {
        p.disconnect();
    }
}

#[test]
fn stage_files_rejects_missing_and_directory_paths() {
    deny_os_keychain();
    let root = std::env::temp_dir().join(format!("wings-core-edge-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("mkdir");
    let _guard = TempDir(root.clone());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    let view = c.view_id;
    let (valid, subdir, missing) = (
        root.join("note.txt"),
        root.join("dir"),
        root.join("nope.txt"),
    );
    fs::write(&valid, b"hello wings").expect("write");
    fs::create_dir(&subdir).expect("mkdir sub");

    c.stage_files(view, vec![Attachment::Path(valid.clone())], || {});
    assert!(!c.files.any());
    c.connect(conn("http://127.0.0.1:1", SECRET));
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    assert_eq!(c.phase, Phase::Online);

    let empty = Attachment::Bytes {
        name: "empty.txt".into(),
        data: vec![],
    };
    for (item, needle) in [
        (Attachment::Path(missing), ""),
        (Attachment::Path(subdir), "regular file"),
        (empty, ""),
    ] {
        stage(&mut c, view, item);
        let issue = c.files.issue().expect("expected stage issue");
        assert!(c.files.items().is_empty() && !c.sendable() && issue.contains(needle));
        c.dismiss_file_error();
    }

    c.stage_files(view + 999, vec![Attachment::Path(valid.clone())], || {});
    assert!(!c.files.any());
    stage(&mut c, view, Attachment::Path(valid));
    assert!(c.files.items().len() == 1 && c.files.issue().is_none());
    c.remove_file(99);
    assert_eq!(c.files.items().len(), 1);
    c.remove_file(0);
    assert!(c.files.items().is_empty());
}
