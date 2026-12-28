//! Freshness tests that try to break the in-place sidebar updates: real single-row shapes,
//! lost reads, closed windows, cached replies, long turns and other profiles.

use std::io::Write;
use std::process::{Child, ChildStdin, Command as ProcCmd, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::http_proxy::HttpProxyClient;

use super::harness::{drain_rpcs, scoped_sessions_changed, synth_runtime, wait_until};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::sync::repair::{
    BUSY_ROW_RECHECK, OTHER_PROFILES_GAP, REMOTE_BUSY_RECHECK, tick_at,
};
use crate::live_client::sync::rest::{
    drain_network_dirty_at, refresh_routines_with_http, refresh_session_meta_with_http,
    refresh_sidebar_usage_with_http,
};
use crate::live_client::sync::{SESSIONS_BACKSTOP_PUSH, revalidate_if_due_at};
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

#[path = "agent_attention_glue_tests.rs"]
mod attention;
#[path = "refetch_freshness_tests.rs"]
mod freshness;
#[path = "refetch_older_tests.rs"]
mod older_pages;
#[path = "project_reads_tests.rs"]
mod project_reads;
#[path = "reconnect_list_tests.rs"]
mod reconnect_list;
#[path = "saved_sidebar_tests.rs"]
mod saved_sidebar;

const STUB_JS: &str = r#"
const http = require('http');
const rl = require('readline').createInterface({ input: process.stdin });
const say = (o) => process.stdout.write(JSON.stringify(o) + '\n');
const routes = {}; let held = [];
rl.on('line', (l) => {
  const m = JSON.parse(l);
  if (m.release) { const h = held; held = []; h.forEach((f) => f()); } else { routes[m.path] = m; }
  say({ ack: m.seq });
});
const srv = http.createServer((req, res) => {
  const path = req.url.split('?')[0];
  const r = routes[path] || { status: 404, body: {} };
  const same = r.etag && req.headers['if-none-match'] === r.etag;
  const status = same ? 304 : r.status;
  const go = () => {
    const h = { 'Content-Type': 'application/json' };
    if (r.etag) h.ETag = r.etag;
    res.writeHead(status, h);
    res.end(same ? undefined : JSON.stringify(r.body));
  };
  say({ path, status });
  if (r.hold) held.push(go); else go();
});
srv.listen(0, '127.0.0.1', () => say({ port: srv.address().port }));
"#;

/// Requests answered so far as `(path, status)`, and the last acknowledged command.
type Seen = (Vec<(String, u64)>, u64);

/// A scripted HTTP gateway whose answers a test changes while the app runs.
struct Stub {
    child: Child,
    input: ChildStdin,
    seen: Arc<Mutex<Seen>>,
    seq: u64,
    url: String,
}

impl Drop for Stub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Stub {
    fn start() -> Self {
        let mut child = ProcCmd::new("node")
            .args(["-e", STUB_JS])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stub gateway");
        let mut lines =
            std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
        let first: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let seen = Arc::new(Mutex::new((Vec::new(), 0)));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || {
            for v in lines
                .map_while(Result::ok)
                .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
            {
                let mut g = sink.lock().unwrap();
                if let Some(ack) = v["ack"].as_u64() {
                    g.1 = ack;
                } else {
                    let path = v["path"].as_str().unwrap().to_owned();
                    g.0.push((path, v["status"].as_u64().unwrap()));
                }
            }
        });
        Self {
            input: child.stdin.take().unwrap(),
            child,
            seen,
            seq: 0,
            url: format!("http://127.0.0.1:{}", first["port"]),
        }
    }

    fn send(&mut self, mut msg: Value) {
        self.seq += 1;
        msg["seq"] = json!(self.seq);
        writeln!(self.input, "{msg}").unwrap();
        while self.seen.lock().unwrap().1 < self.seq {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn route(&mut self, path: &str, status: u16, body: &Value, etag: Option<&str>, hold: bool) {
        self.send(
            json!({"path": path, "status": status, "body": body, "etag": etag, "hold": hold}),
        );
    }

    fn hits(&self, path: &str) -> Vec<u64> {
        let g = self.seen.lock().unwrap();
        g.0.iter()
            .filter(|(p, _)| p == path)
            .map(|(_, s)| *s)
            .collect()
    }

    fn total(&self) -> usize {
        self.seen.lock().unwrap().0.len()
    }
}

struct Rig {
    stub: Stub,
    http: HttpProxyClient,
    rx: UnboundedReceiver<Command>,
    win: WindowHandle<WingsWorkspace>,
    conn: Connection,
    opts: RuntimeOptions,
    t0: Instant,
}

fn list_row(id: &str, title: &str, pinned: bool) -> Value {
    json!({"id": id, "title": title, "source": "desktop", "message_count": 3, "pinned": pinned,
           "started_at": 100.0, "last_active": 200.0, "archived": false, "unread": false})
}

fn stored_row(id: &str, title: &str, active: bool) -> Value {
    json!({"id": id, "title": title, "source": "desktop", "message_count": 4, "pinned": 1,
           "started_at": 100.0, "last_active": 300.0, "archived": 0, "hidden": 0,
           "unread": false, "is_active": active, "parent_session_id": null})
}

fn reply(vcx: &mut VisualTestContext, rx: &mut UnboundedReceiver<Command>, live: &Value) -> usize {
    let rpcs = drain_rpcs(rx);
    let live_read = |m: &str| matches!(m, "session.list" | "session.active_list");
    let n = rpcs.iter().filter(|(_, m, _)| live_read(m)).count();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for (id, method, params) in rpcs {
                let v = match method.as_str() {
                    "session.list" if params["scope"] == "live" => json!({"sessions": live}),
                    "session.active_list" => json!({"sessions": live}),
                    "session.list" => json!({"sessions": [], "next_cursor": null}),
                    "projects.tree" => json!({"projects": []}),
                    "subagent.roster" => json!({"sessions": []}),
                    "inbox.list" => json!({"items": [], "unread_count": 0}),
                    _ => json!({}),
                };
                g.0.event(Event::Result { id, result: Ok(v) });
            }
        });
    });
    vcx.run_until_parked();
    n
}

fn live(running: bool) -> Value {
    json!([{"session_id": "s1", "id": "s1", "title": "One", "running": running,
            "status": if running { "working" } else { "idle" },
            "message_count": 3, "source": "desktop", "last_active_at": 200.0}])
}

fn rig(cx: &mut TestAppContext) -> (Rig, VisualTestContext) {
    install_test_guards();
    let stub = Stub::start();
    let conn = Connection {
        url: stub.url.clone(),
        token: "synthetic-token".into(),
        profile: "default".into(),
        ..Default::default()
    };
    let http = HttpProxyClient::new(conn.clone()).unwrap();
    let (h, mut rx, _etx, _wake) = synth_runtime();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(h)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts.clone(), w, cx));
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.background_executor.allow_parking();
    win.update(&mut vcx, |ws, w, cx| {
        ws.connect_connection(conn.clone(), w, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("d".into()));
            g.0.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": "gateway.ready", "payload": {"change_events": true}}),
            });
            g.0.event(Event::Connected);
        });
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    reply(&mut vcx, &mut rx, &live(false));
    let rig = Rig {
        stub,
        http,
        rx,
        win,
        conn,
        opts,
        t0: Instant::now(),
    };
    (rig, vcx)
}

impl Rig {
    fn change(&self, vcx: &mut VisualTestContext, seq: u64, at: u64, ids: &[&str]) {
        let now = self.t0 + Duration::from_secs(at);
        self.win
            .update(vcx, |ws, w, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(scoped_sessions_changed("default", seq, ids, &[]));
                });
                drain_network_dirty_at(ws, false, true, now, Some(&self.http), w, cx);
            })
            .unwrap();
        vcx.run_until_parked();
    }

    fn tick(&self, vcx: &mut VisualTestContext, at: Duration) {
        self.win
            .update(vcx, |ws, w, cx| {
                tick_at(ws, true, self.t0 + at, Some(&self.http), w, cx);
            })
            .unwrap();
        vcx.run_until_parked();
    }

    fn row(&self, vcx: &VisualTestContext, id: &str) -> Option<(String, bool)> {
        self.win
            .read_with(vcx, |_, cx| {
                let c = &cx.global::<Pcg>().0;
                let row = c.sessions.iter().find(|s| s.id == id);
                row.map(|s| (s.title.clone(), s.busy))
            })
            .unwrap()
    }

    fn meta_title(&self, vcx: &VisualTestContext, id: &str) -> Option<String> {
        self.win
            .read_with(vcx, |ws, _| {
                let rows = ws.live.dirty_refresh.session_meta.for_profile("default");
                rows.iter()
                    .find(|r| r.id == id)
                    .and_then(|r| r.title.clone())
            })
            .unwrap()
    }

    fn load_meta(&self, vcx: &mut VisualTestContext) {
        self.win
            .update(vcx, |ws, w, cx| {
                refresh_session_meta_with_http(ws, &self.http, "default", true, w, cx);
            })
            .unwrap();
        wait_until(vcx, |vcx| self.meta_title(vcx, "s1").is_some());
    }
}

#[gpui::test]
fn message_on_another_device_keeps_the_pin_and_shows_the_turn(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    r.stub.route(
        "/api/sessions",
        200,
        &json!({"sessions": [list_row("s1", "One", true)]}),
        Some("\"a\""),
        false,
    );
    r.load_meta(&mut vcx);
    let pinned = |r: &Rig, vcx: &VisualTestContext| {
        let has = |ws: &WingsWorkspace| ws.live.cached_pinned["default"].contains("s1");
        r.win.read_with(vcx, |ws, _| has(ws)).unwrap()
    };
    assert!(pinned(&r, &vcx));

    let path = "/api/sessions/s1";
    r.stub
        .route(path, 200, &stored_row("s1", "One, more", true), None, false);
    r.change(&mut vcx, 1, 20, &["s1"]);
    wait_until(&mut vcx, |vcx| {
        r.row(vcx, "s1").is_some_and(|x| x.0 == "One, more")
    });
    assert!(pinned(&r, &vcx), "the stored row says pinned: 1");
    assert_eq!(r.stub.hits(path).len(), 1);

    // The chat is active and not open here: one live read finds it working.
    assert_eq!(reply(&mut vcx, &mut r.rx, &live(true)), 1);
    assert!(r.row(&vcx, "s1").unwrap().1);
    // More of its messages cost no further live read before the recheck is due.
    r.change(&mut vcx, 2, 40, &["s1"]);
    wait_until(&mut vcx, |_| r.stub.hits(path).len() == 2);
    assert!(drain_rpcs(&mut r.rx).is_empty());
    assert!(r.row(&vcx, "s1").unwrap().1, "still working");
    // Its end carries no event; the recheck shows it, then stops asking.
    let later = Duration::from_secs(60) + REMOTE_BUSY_RECHECK;
    r.tick(&mut vcx, later);
    assert_eq!(reply(&mut vcx, &mut r.rx, &live(false)), 1);
    assert!(!r.row(&vcx, "s1").unwrap().1);
    r.tick(&mut vcx, later + Duration::from_secs(600));
    assert!(drain_rpcs(&mut r.rx).is_empty(), "idle asks nothing");
}

#[gpui::test]
fn rename_of_a_streaming_chat_shows_before_its_turn_ends(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let path = "/api/sessions/s1";
    r.stub
        .route(path, 200, &stored_row("s1", "Renamed", true), None, false);
    r.win
        .update(&mut vcx, |_, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                let chat = &mut g.0.tabs[0].chat;
                (chat.id, chat.stored) = ("s1".into(), "s1".into());
                chat.busy = true;
            });
        })
        .unwrap();
    r.change(&mut vcx, 1, 20, &["s1"]);
    r.tick(&mut vcx, Duration::from_secs(21));
    r.tick(&mut vcx, BUSY_ROW_RECHECK);
    assert_eq!(r.stub.total(), 0, "a streaming turn reads nothing");
    r.tick(&mut vcx, Duration::from_secs(21) + BUSY_ROW_RECHECK);
    wait_until(&mut vcx, |vcx| {
        r.row(vcx, "s1").is_some_and(|x| x.0 == "Renamed")
    });
    assert_eq!(r.stub.total(), 1);
    r.tick(&mut vcx, Duration::from_secs(900));
    assert_eq!(r.stub.total(), 1, "nothing is pending any more");
}

#[gpui::test]
fn closing_the_window_that_reads_does_not_block_the_other(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = |t| json!({"sessions": [list_row("s1", t, false)]});
    r.stub.route("/api/sessions", 200, &list("One"), None, true);
    let w2 = cx.add_window(|w, cx| WingsWorkspace::new_for_options(r.opts.clone(), w, cx));
    let mut vcx2 = VisualTestContext::from_window(w2.into(), cx);
    let conn = r.conn.clone();
    w2.update(&mut vcx2, |ws, w, cx| ws.connect_connection(conn, w, cx))
        .unwrap();
    cx.update(|cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Connecting("re".into()));
            g.0.event(Event::Connected);
        });
    });
    for (w, v) in [(r.win, &mut vcx), (w2, &mut vcx2)] {
        w.update(v, |ws, w, cx| ws.sync_from_client(w, cx)).unwrap();
    }
    let _ = drain_rpcs(&mut r.rx);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            refresh_session_meta_with_http(ws, &r.http, "default", true, w, cx);
        })
        .unwrap();
    wait_until(&mut vcx, |_| r.stub.hits("/api/sessions").len() == 1);
    r.win.update(&mut vcx, |_, w, _| w.remove_window()).unwrap();
    r.stub.send(json!({"release": true}));
    r.stub
        .route("/api/sessions", 200, &list("One"), None, false);
    let title = |v: &VisualTestContext| {
        w2.read_with(v, |ws, _| {
            ws.live
                .dirty_refresh
                .session_meta
                .for_profile("default")
                .len()
        })
        .unwrap()
    };
    wait_until(&mut vcx2, |v| {
        w2.update(v, |ws, w, cx| {
            tick_at(ws, true, Instant::now(), Some(&r.http), w, cx);
        })
        .unwrap();
        title(v) == 1
    });
    assert_eq!(r.stub.hits("/api/sessions").len(), 2);
}

#[gpui::test]
fn unchanged_list_repairs_a_row_patched_from_an_event(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = json!({"sessions": [list_row("s1", "One", false)]});
    r.stub
        .route("/api/sessions", 200, &list, Some("\"a\""), false);
    r.load_meta(&mut vcx);
    r.stub.route(
        "/api/sessions/s1",
        200,
        &stored_row("s1", "Two", false),
        None,
        false,
    );
    r.change(&mut vcx, 1, 20, &["s1"]);
    wait_until(&mut vcx, |vcx| {
        r.meta_title(vcx, "s1").as_deref() == Some("Two")
    });
    // Renamed back elsewhere, and that event was lost: the list is `"a"` again.
    let revalidate = |r: &Rig, vcx: &mut VisualTestContext, secs: u64| {
        let now = r.t0 + Duration::from_secs(secs);
        r.win
            .update(vcx, |ws, w, cx| {
                revalidate_if_due_at(ws, true, now, Some(&r.http), w, cx)
            })
            .unwrap()
    };
    let due = SESSIONS_BACKSTOP_PUSH.as_secs();
    let _ = drain_rpcs(&mut r.rx);
    assert!(!revalidate(&r, &mut vcx, 30));
    assert!(revalidate(&r, &mut vcx, 30 + due));
    wait_until(&mut vcx, |vcx| {
        r.meta_title(vcx, "s1").as_deref() == Some("One")
    });
    assert_eq!(r.stub.hits("/api/sessions"), [200, 304]);
    assert_eq!(reply(&mut vcx, &mut r.rx, &live(false)), 2, "list repaired");
    // Nothing patched since: the next `304` stops there.
    assert!(revalidate(&r, &mut vcx, 30 + 2 * due));
    wait_until(&mut vcx, |_| r.stub.hits("/api/sessions").len() == 3);
    vcx.run_until_parked();
    assert!(drain_rpcs(&mut r.rx).is_empty());
}

#[gpui::test]
fn failed_list_read_is_retried_with_backoff_then_left_to_the_backstop(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    r.stub.route("/api/sessions", 503, &json!({}), None, false);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            refresh_session_meta_with_http(ws, &r.http, "default", true, w, cx);
        })
        .unwrap();
    wait_until(&mut vcx, |_| r.stub.hits("/api/sessions").len() == 1);
    vcx.run_until_parked();
    r.tick(&mut vcx, Duration::ZERO);
    assert_eq!(r.stub.hits("/api/sessions").len(), 1, "not at once");
    for n in 2..=20 {
        r.tick(&mut vcx, Duration::from_secs(n * 120));
        let _ = r.stub.total();
        std::thread::sleep(Duration::from_millis(30));
        vcx.run_until_parked();
    }
    let tries = r.stub.hits("/api/sessions").len();
    assert!((3..=8).contains(&tries), "bounded retries, got {tries}");

    let list = json!({"sessions": [list_row("s1", "One", false)]});
    r.stub.route("/api/sessions", 200, &list, None, false);
    r.load_meta(&mut vcx);
}

#[gpui::test]
fn other_profiles_refresh_pins_and_counts_at_a_bounded_rate(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let path = "/api/profiles/sessions/sidebar";
    let body = |n: usize| {
        json!({"recents": {"sessions": [], "profiles_usage": {"work": {"sessions": n}}},
               "cron": {"sessions": []}, "messaging": {"sessions": []}})
    };
    r.stub.route(path, 200, &body(1), Some("\"1\""), false);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            refresh_sidebar_usage_with_http(ws, &r.http, "default", true, w, cx);
        })
        .unwrap();
    let count = |r: &Rig, vcx: &VisualTestContext| {
        let get = |ws: &WingsWorkspace| ws.live.cached_profile_usage.get("work").copied();
        r.win.read_with(vcx, |ws, _| get(ws)).unwrap()
    };
    wait_until(&mut vcx, |vcx| count(&r, vcx) == Some(1));
    r.stub.route(path, 200, &body(2), Some("\"2\""), false);
    let other = |r: &Rig, vcx: &mut VisualTestContext, seq: u64| {
        r.win
            .update(vcx, |_, _, cx| {
                cx.update_global::<Pcg, _>(|g, _| {
                    g.0.event(scoped_sessions_changed("work", seq, &["w1"], &[]));
                });
            })
            .unwrap();
    };
    other(&r, &mut vcx, 1);
    r.tick(&mut vcx, Duration::from_secs(5));
    wait_until(&mut vcx, |vcx| count(&r, vcx) == Some(2));
    for i in 0..10 {
        other(&r, &mut vcx, 2 + i);
        r.tick(&mut vcx, Duration::from_secs(6 + i));
    }
    assert_eq!(r.stub.hits(path).len(), 2, "burst waits for the gap");
    r.tick(&mut vcx, Duration::from_secs(5) + OTHER_PROFILES_GAP);
    wait_until(&mut vcx, |_| r.stub.hits(path) == [200, 200, 304]);
    r.tick(&mut vcx, Duration::from_secs(500));
    assert_eq!(r.stub.hits(path).len(), 3);
}

#[gpui::test]
fn a_long_turn_delays_the_backstop_by_one_interval_only(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let list = json!({"sessions": [list_row("s1", "One", false)]});
    r.stub.route("/api/sessions", 200, &list, None, false);
    let due = SESSIONS_BACKSTOP_PUSH;
    r.win
        .update(&mut vcx, |ws, w, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
            let mut at = |t| revalidate_if_due_at(ws, true, r.t0 + t, Some(&r.http), w, cx);
            assert!(!at(Duration::ZERO));
            assert!(!at(due + Duration::from_secs(1)));
            assert!(at(due * 2));
        })
        .unwrap();
    wait_until(&mut vcx, |_| r.stub.hits("/api/sessions").len() == 1);
}

#[gpui::test]
fn scheduled_run_refreshes_the_routine_list(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let jobs = json!([{"id": "j1", "name": "Nightly", "enabled": true}]);
    r.stub.route("/api/cron/jobs", 200, &jobs, None, false);
    r.win
        .update(&mut vcx, |ws, w, cx| {
            refresh_routines_with_http(ws, &r.http, "default", true, w, cx);
        })
        .unwrap();
    wait_until(&mut vcx, |_| r.stub.hits("/api/cron/jobs").len() == 1);
    let mut run = stored_row("run1", "Nightly run", false);
    run["source"] = json!("cron");
    r.stub.route("/api/sessions/run1", 200, &run, None, false);
    r.change(&mut vcx, 1, 20, &["run1"]);
    wait_until(&mut vcx, |_| r.stub.hits("/api/cron/jobs").len() == 2);
}

#[gpui::test]
fn project_folders_follow_a_move_a_rename_and_a_delete(cx: &mut TestAppContext) {
    let (mut r, mut vcx) = rig(cx);
    let key = |p: &str| ("default".to_owned(), p.to_owned());
    r.win
        .update(&mut vcx, |ws, _, _| {
            let mut row: wings_protocol::sidebar_model::SidebarSession =
                serde_json::from_value(list_row("s1", "One", false)).unwrap();
            row.project_id = Some("p1".into());
            let rows = &mut ws.live.cached_project_sessions;
            rows.insert(key("p1"), vec![row]);
            rows.insert(key("p2"), vec![]);
        })
        .unwrap();
    let titles = |r: &Rig, vcx: &VisualTestContext, p: &str| -> Vec<String> {
        r.win
            .read_with(vcx, |ws, _| {
                let rows = &ws.live.cached_project_sessions[&key(p)];
                rows.iter().filter_map(|r| r.title.clone()).collect()
            })
            .unwrap()
    };
    let mut moved = stored_row("s1", "Moved", false);
    moved["project_id"] = json!("p2");
    r.stub.route("/api/sessions/s1", 200, &moved, None, false);
    r.change(&mut vcx, 1, 20, &["s1"]);
    wait_until(&mut vcx, |vcx| titles(&r, vcx, "p2") == ["Moved"]);
    assert!(titles(&r, &vcx, "p1").is_empty());
    r.stub
        .route("/api/sessions/s1", 404, &json!({}), None, false);
    r.change(&mut vcx, 2, 40, &["s1"]);
    wait_until(&mut vcx, |vcx| titles(&r, vcx, "p2").is_empty());
    assert!(r.row(&vcx, "s1").is_none());
}
