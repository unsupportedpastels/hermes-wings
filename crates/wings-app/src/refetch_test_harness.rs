//! Synthetic 1,760-chat / 6-agent mock gateway and loopback counting proxy
//! harness for `refetch_tests`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Child, Command as ProcCmd, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use gpui::VisualTestContext;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_platform::services;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};

use crate::runtime::{Inbox, RuntimeHandle, Wake};

pub(crate) fn synth_runtime() -> (
    RuntimeHandle,
    UnboundedReceiver<Command>,
    mpsc::Sender<Event>,
    Wake,
) {
    let (wtx, wrx) = unbounded_channel();
    let (etx, erx) = mpsc::channel();
    let (dtx, drx) = unbounded_channel();
    let (_detx, derx) = mpsc::channel();
    drop(drx);
    let (_, _, broker) = services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready) = Inbox::from_channel(erx);
    let wake = inbox.wake.clone();
    (
        RuntimeHandle::from_parts(wtx, inbox, ready, broker),
        wrx,
        etx,
        wake,
    )
}

pub(crate) fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

#[derive(Default, Clone, Debug)]
pub(crate) struct HttpMetrics {
    pub(crate) counts: BTreeMap<String, usize>,
    pub(crate) bytes_in: BTreeMap<String, usize>,
    pub(crate) statuses: BTreeMap<u16, usize>,
    pub(crate) saw_if_none_match: usize,
    pub(crate) user_agents: Vec<String>,
}

impl HttpMetrics {
    pub(crate) fn total_reqs(&self) -> usize {
        self.counts.values().sum()
    }
    pub(crate) fn total_bytes(&self) -> usize {
        self.bytes_in.values().sum()
    }
}

pub(crate) struct CountingProxy {
    pub(crate) base_url: String,
    metrics: Arc<Mutex<HttpMetrics>>,
    marks: mpsc::Receiver<()>,
    child: Child,
}

impl Drop for CountingProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const PROXY_JS: &str = r#"
const http = require('http');
const up = Number(process.argv[1]);
const srv = http.createServer((req, res) => {
  if (req.url.startsWith('/api/count-mark')) {
    process.stdout.write(JSON.stringify({ mark: true }) + '\n');
    return res.end();
  }
  const pathOnly = (req.url || '/').split('?')[0];
  const inm = Boolean(req.headers['if-none-match']);
  const ua = String(req.headers['user-agent'] || '');
  const fwd = { ...req.headers, host: '127.0.0.1:' + up, connection: 'close' };
  const ureq = http.request({ host: '127.0.0.1', port: up, method: req.method, path: req.url, headers: fwd }, (ures) => {
    let bytes = 0;
    res.writeHead(ures.statusCode || 502, ures.headers);
    ures.on('data', (c) => { bytes += c.length; res.write(c); });
    ures.on('end', () => {
      process.stdout.write(JSON.stringify({ path: pathOnly, status: ures.statusCode || 0, bytes, inm, ua }) + '\n');
      res.end();
    });
  });
  ureq.on('error', () => { res.statusCode = 502; res.end(); });
  req.pipe(ureq);
});
srv.listen(0, '127.0.0.1', () => process.stdout.write(JSON.stringify({ port: srv.address().port }) + '\n'));
"#;

impl CountingProxy {
    pub(crate) fn start(upstream_port: u16) -> Self {
        let mut child = ProcCmd::new("node")
            .args(["-e", PROXY_JS, &upstream_port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn counting proxy");
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut first = String::new();
        std::io::BufRead::read_line(&mut reader, &mut first).expect("proxy port");
        let info: Value = serde_json::from_str(&first).expect("proxy ready json");
        let port = info["port"].as_u64().unwrap() as u16;
        let metrics = Arc::new(Mutex::new(HttpMetrics::default()));
        let m = Arc::clone(&metrics);
        let (mark, marks) = mpsc::channel();
        thread::spawn(move || {
            for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if v["mark"] == true {
                    let _ = mark.send(());
                    continue;
                }
                let p = v["path"].as_str().unwrap_or("/").to_owned();
                let st = v["status"].as_u64().unwrap_or(0) as u16;
                let bytes = v["bytes"].as_u64().unwrap_or(0) as usize;
                let mut g = m.lock().unwrap();
                *g.counts.entry(p.clone()).or_default() += 1;
                *g.bytes_in.entry(p).or_default() += bytes;
                *g.statuses.entry(st).or_default() += 1;
                if v["inm"].as_bool().unwrap_or(false) {
                    g.saw_if_none_match += 1;
                }
                g.user_agents
                    .push(v["ua"].as_str().unwrap_or("").to_owned());
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            metrics,
            marks,
            child,
        }
    }

    pub(crate) fn snapshot(&self) -> HttpMetrics {
        self.metrics.lock().unwrap().clone()
    }

    /// Starts counting anew. The notes come through a pipe, so a mark is sent after the requests
    /// so far and waited for: none of them is counted late.
    pub(crate) fn reset(&self) {
        let client = HttpProxyClient::new(Connection {
            url: self.base_url.clone(),
            ..Default::default()
        });
        let mark = ProxyRequest {
            method: "GET".into(),
            path: "/api/count-mark".into(),
            ..Default::default()
        };
        client.expect("client").forward(&mark).expect("mark");
        let came = self.marks.recv_timeout(Duration::from_secs(30));
        came.expect("the mark came through");
        *self.metrics.lock().unwrap() = HttpMetrics::default();
    }
}

/// A prompt the size a chat with its tools and skills has: about 45 KB.
pub(super) fn system_prompt() -> String {
    (0..560)
        .map(|n| {
            let (tool, skill) = (n % 37, n % 53);
            format!("Line {n}: synthetic instruction about tool {tool} and skill {skill}, keep replies direct.\n")
        })
        .collect()
}

pub(crate) struct MockGateway {
    child: Child,
    pub(crate) port: u16,
    pub(crate) token: String,
    fixture: PathBuf,
}

impl Drop for MockGateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.fixture);
    }
}

impl MockGateway {
    pub(crate) fn spawn_1760() -> Self {
        Self::spawn_with(1760, 6)
    }

    /// `total` chats dealt out to the first `agents` of six agents.
    pub(crate) fn spawn_with(total: usize, agents: usize) -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let gs: Value = serde_json::from_slice(
            &std::fs::read(root.join("fixtures/golden-state.json")).expect("golden"),
        )
        .expect("parse golden");
        let names = [
            "agent-alpha",
            "agent-beta",
            "agent-gamma",
            "agent-delta",
            "agent-epsilon",
            "agent-zeta",
        ];
        let agent_count = agents;
        let base_agent = gs["agents"][0].clone();
        let agents: Vec<Value> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let mut a = base_agent.clone();
                a["name"] = json!(n);
                a["is_default"] = json!(i == 0);
                a["display_name"] = json!(format!("Agent {}", i + 1));
                a["path"] = json!(format!("/srv/hermes/profiles/{n}"));
                a
            })
            .collect();
        let base_proj = gs["projects"][0].clone();
        let mut projects = Vec::new();
        for n in names {
            for pi in 0..5 {
                let mut p = base_proj.clone();
                p["id"] = json!(format!("proj-{n}-{pi}"));
                p["profile"] = json!(n);
                p["slug"] = json!(format!("project-{pi}"));
                p["name"] = json!(format!("Synthetic Project {pi}"));
                p["archived"] = json!(false);
                projects.push(p);
            }
        }
        let base_sess = gs["sessions"][0].clone();
        let base_ts = 1_797_900_000.0_f64;
        let sessions: Vec<Value> = (0..total)
            .map(|idx| {
                let n = names[idx % agent_count];
                let sid = format!("synth-chat-{idx:04}");
                let mut s = base_sess.clone();
                let archived = idx % 7 == 0;
                s["id"] = json!(sid);
                s["profile"] = json!(n);
                s["is_default_profile"] = json!(n == "agent-alpha");
                s["title"] = json!(format!("Synthetic chat {idx:04}"));
                s["preview"] = json!(format!("Preview {idx:04}"));
                s["source"] = json!(if idx % 10 == 0 { "cron" } else { "desktop" });
                s["started_at"] = json!(base_ts - (total - idx) as f64 * 600.0);
                s["last_active"] = json!(base_ts - (total - idx) as f64 * 600.0 + 120.0);
                s["message_count"] = json!(4 + (idx % 20));
                s["archived"] = json!(archived);
                s["pinned"] = json!(!archived && idx % 40 == 1);
                s["unread"] = json!(!archived && idx % 29 == 0);
                s["hidden"] = json!(false);
                s["is_internal_child"] = json!(false);
                if idx == 1752 {
                    // The gateway sends it with the single-chat route, never in a list.
                    s["system_prompt"] = json!(system_prompt());
                }
                s["project_id"] = if !archived && idx % 5 < 3 {
                    json!(format!("proj-{n}-{}", idx % 5))
                } else {
                    Value::Null
                };
                s
            })
            .collect();
        let fixture = json!({
            "meta": gs["meta"],
            "agents": agents,
            "display_status": {"agent-alpha": {"status": "idle"}},
            "projects": projects,
            "routines": [gs["routines"][0]],
            "sessions": sessions,
            "messages": {},
            "live_sessions": [],
            "live_work_roster": [],
            "pending_approvals": {},
            "github_prs": {},
            "linear_issues": {},
            "models": gs["models"],
            "files": {}
        });
        let fix_path = std::env::temp_dir().join(format!(
            "wings-refetch-{}-{total}-{agent_count}.json",
            std::process::id()
        ));
        std::fs::write(&fix_path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        let mut child = ProcCmd::new("node")
            .arg(root.join("tools/mock_gateway.mjs"))
            .args(["--port", "0", "--fixture"])
            .arg(&fix_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mock_gateway");
        let mut line = String::new();
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        std::io::BufRead::read_line(&mut reader, &mut line).expect("ready line");
        thread::spawn(move || {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });
        let info: Value = serde_json::from_str(&line).expect("ready json");
        Self {
            child,
            port: info["port"].as_u64().unwrap() as u16,
            token: info["token"].as_str().unwrap().to_owned(),
            fixture: fix_path,
        }
    }
}

/// Runs the app until `pred` holds. The limit is only there to end a test that can never pass:
/// a busy machine takes seconds for what usually takes milliseconds.
pub(crate) fn wait_until(
    vcx: &mut VisualTestContext,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    vcx.background_executor.allow_parking();
    for _ in 0..3_000 {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for condition");
}

/// Runs the app until it has taken in the answers to exactly `reads` requests. The gateway counts
/// a request before the app has read the answer, and a next step taken in between would only join
/// the read that is still running.
pub(crate) fn wait_answered(vcx: &mut VisualTestContext, proxy: &CountingProxy, reads: usize) {
    wait_until(vcx, |vcx| {
        let seen = proxy.snapshot();
        assert!(seen.total_reqs() <= reads, "asked too often: {seen:?}");
        seen.total_reqs() == reads && !vcx.update(|_, cx| crate::live_client::sync::is_reading(cx))
    });
    vcx.run_until_parked();
}

pub(crate) fn reply_rpcs(
    c: &mut wings_protocol::core::Client,
    rpcs: &[(u64, String, Value)],
    keep_subs: bool,
) {
    let subs: Value = if keep_subs {
        json!(
            (0..20)
                .map(|i| json!({
                    "id": format!("sa-{i:02}"), "goal": format!("goal {i}"),
                    "session_id": format!("synth-sub-{i:02}"), "status": "running",
                    "started_at_ms": 1000, "updated_at_ms": 2000
                }))
                .collect::<Vec<_>>()
        )
    } else {
        json!([])
    };
    for (id, method, params) in rpcs {
        let result = match method.as_str() {
            "session.list" if params["scope"] == "stored" => Ok(json!({
                "sessions": [
                    {"id": "synth-chat-1758", "title": "Active", "message_count": 6, "last_active": 1_797_900_000.0},
                    {"id": "synth-chat-1752", "title": "Older", "message_count": 4, "last_active": 1_797_899_000.0}
                ],
                "next_cursor": null
            })),
            "session.list" => Ok(json!({"sessions": []})),
            "inbox.list" => Ok(json!({"items": [], "unread_count": 0})),
            "projects.tree" => Ok(json!({"projects": []})),
            "subagent.roster" => Ok(json!({"sessions": []})),
            "subagent.list" => Ok(json!({"subagents": subs})),
            "subagent.tail" => Ok(json!({"lines": []})),
            _ => Ok(json!({})),
        };
        c.event(Event::Result { id: *id, result });
    }
}

pub(crate) fn scoped_sessions_changed(
    profile: &str,
    seq: u64,
    sids: &[&str],
    dels: &[&str],
) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({
            "type": "sessions.changed",
            "payload": {
                "profiles": [profile],
                "broadcast_id": format!("ep1:{seq}"),
                "changes": [{
                    "profile": profile,
                    "seq": seq,
                    "session_ids": sids,
                    "deleted_ids": dels,
                    "full_refresh": false,
                    "tree_changed": false
                }]
            }
        }),
    }
}
