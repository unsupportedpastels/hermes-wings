//! Deterministic, gated tests for eager history loading, visible-tab priority,
//! warm-cache switch-back reuse, clean-reconnect reuse, push-covered settle,
//! timeout/retry recovery, and shared `HttpProxyClient` routing.
use super::*;
use crate::api::{Command, Connection, Event};
use crate::credentials::deny_os_keychain;
use crate::http_proxy::{HttpProxyClient, ProxyRequest};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

#[path = "tests_tool_results.rs"]
mod tool_results;

pub(super) const WAIT: Duration = Duration::from_secs(15);

pub(super) fn read_head(stream: &mut TcpStream) -> String {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let Ok(n) = stream.read(&mut tmp) else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub(super) fn req_sid(head: &str) -> String {
    let path = head.split_whitespace().nth(1).unwrap_or_default();
    path.split("/api/sessions/")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn write_resp(stream: &mut TcpStream, status: &str, body: &str) {
    let raw = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(raw.as_bytes());
    let _ = stream.flush();
}

pub(super) fn page_json(sid: &str, profile: &str, messages: Value) -> String {
    let count = messages.as_array().map_or(0, Vec::len);
    json!({
        "session_id": sid,
        "profile": profile,
        "messages": messages,
        "pagination": {
            "limit": 120,
            "order": "latest",
            "returned": count,
            "has_more": false,
            "next_cursor": null
        }
    })
    .to_string()
}

pub(super) struct GatedServer {
    addr: std::net::SocketAddr,
    pub(super) base: String,
    pub(super) accepted: mpsc::Receiver<String>,
    release: Option<mpsc::Sender<(&'static str, String)>>,
    hits: Arc<AtomicUsize>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl GatedServer {
    pub(super) fn start(expected: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let (acc_tx, acc_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel::<(&'static str, String)>();
        let rel_rx = Arc::new(Mutex::new(rel_rx));
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            for _ in 0..expected {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::SeqCst) {
                    break;
                }
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let acc = acc_tx.clone();
                let rel = Arc::clone(&rel_rx);
                workers.push(thread::spawn(move || {
                    let head = read_head(&mut stream);
                    let _ = acc.send(req_sid(&head));
                    if let Ok((status, body)) = rel.lock().unwrap().recv_timeout(WAIT) {
                        write_resp(&mut stream, status, &body);
                    }
                }));
            }
            for w in workers {
                let _ = w.join();
            }
        });
        Self {
            addr,
            base,
            accepted: acc_rx,
            release: Some(rel_tx),
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    pub(super) fn release(&self, status: &'static str, body: String) {
        if let Some(tx) = &self.release {
            let _ = tx.send((status, body));
        }
    }
}

impl Drop for GatedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Drop sender BEFORE joining so blocked worker threads wake immediately.
        drop(self.release.take());
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_counting(
    replies: Vec<(&'static str, String)>,
) -> (String, Arc<AtomicUsize>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let handle = thread::spawn(move || {
        for (status, body) in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let _ = read_head(&mut stream);
            write_resp(&mut stream, status, &body);
        }
    });
    (base, hits, handle)
}

pub(super) fn modern_client(base: &str, profile: &str) -> (Client, UnboundedReceiver<Command>) {
    deny_os_keychain();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: base.to_owned(),
        token: "tok-sample".into(),
        oauth: false,
        profile: profile.to_owned(),
    });
    c.event(Event::Connecting("dial".into()));
    c.event(Event::Connected);
    c.reader.modern = true;
    while rx.try_recv().is_ok() {}
    (c, rx)
}

pub(super) fn take_rpc(rx: &mut UnboundedReceiver<Command>, method: &str) -> u64 {
    let mut found = None;
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method: m, .. } = cmd
            && m == method
        {
            found = Some(id);
        }
    }
    found.unwrap_or_else(|| panic!("expected {method} RPC"))
}

pub(super) fn poll_once(c: &mut Client) {
    let (tx, rx) = mpsc::channel();
    c.poll_history(move || {
        let _ = tx.send(());
    });
    rx.recv_timeout(WAIT).expect("history worker woke");
    c.poll_history(|| {});
}

pub(super) fn omitted_resume(
    sid: &str,
    rev: u64,
    seq: u64,
    count: u64,
    running: bool,
    pending: Value,
) -> Value {
    json!({
        "session_id": format!("rt:{sid}"),
        "stored_session_id": sid,
        "subscription_id": format!("sub:{sid}:{rev}"),
        "replay_epoch": "ep-1",
        "execution_generation": 1,
        "revision": rev,
        "last_sequence": seq,
        "running": running,
        "pending": pending,
        "messages": [],
        "messages_omitted": true,
        "message_count": count,
    })
}

#[test]
fn history_painted_while_resume_is_blocked_and_not_duplicated() {
    let body = page_json(
        "s1",
        "default",
        json!([
            {"id": 1, "role": "user", "content": "hello"},
            {"id": 2, "role": "assistant", "content": "stored reply"}
        ]),
    );
    let (base, hits, srv) = spawn_counting(vec![("200 OK", body)]);
    let (mut c, mut rx) = modern_client(&base, "default");

    c.open_session_in_place("s1");
    let resume_id = take_rpc(&mut rx, "session.resume");
    let view = c.tabs[c.selected].view_id;
    assert!(c.opening_tab(view));

    poll_once(&mut c);
    // Stored rows are painted while session.resume has NOT returned yet.
    assert!(c.opening_tab(view));
    assert_eq!(c.chat.rows.len(), 2);
    assert_eq!(c.chat.rows[1].text, "stored reply");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Late resume with matching count reuses the painted rows with zero extra GETs.
    c.event(Event::Result {
        id: resume_id,
        result: Ok(omitted_resume("s1", 1, 2, 2, false, json!([]))),
    });
    c.poll_history(|| {});
    assert!(!c.opening_tab(view));
    assert!(!c.history.is_loading());
    assert_eq!(c.chat.rows.len(), 2);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    srv.join().unwrap();
}

#[test]
fn mid_turn_eager_history_reused_when_pending_matches() {
    let body = page_json(
        "s-live",
        "default",
        json!([
            {"id": 1, "role": "user", "content": "prior"},
            {"id": 2, "role": "assistant", "content": "prior answer"},
            {"id": 3, "role": "user", "content": "active prompt"},
            {"id": 4, "role": "assistant", "content": null, "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\":\"ls\"}"}}]},
            {"id": 5, "role": "tool", "tool_call_id": "tc-1", "content": "ok"}
        ]),
    );
    let (base, hits, srv) = spawn_counting(vec![("200 OK", body)]);
    let (mut c, mut rx) = modern_client(&base, "default");

    c.open_session_in_place("s-live");
    let resume_id = take_rpc(&mut rx, "session.resume");
    poll_once(&mut c);
    assert_eq!(c.chat.rows.len(), 4);
    assert!(c.opening());

    let pending = json!([{"id": "p-1", "admission_id": "adm-1", "status": "started", "role": "user", "text": "active prompt"}]);
    c.event(Event::Result {
        id: resume_id,
        result: Ok(omitted_resume("s-live", 1, 5, 5, true, pending)),
    });
    c.poll_history(|| {});
    assert!(!c.opening());
    assert!(c.chat.busy);
    assert!(!c.history.is_loading());
    assert_eq!(c.chat.rows.len(), 4, "pending user row must not duplicate");
    assert_eq!(c.chat.active_user, Some(2));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    srv.join().unwrap();
}

#[test]
fn eager_in_flight_reused_when_resume_returns_first() {
    let srv = GatedServer::start(1);
    let (mut c, mut rx) = modern_client(&srv.base, "default");

    c.open_session_in_place("s-race");
    let resume_id = take_rpc(&mut rx, "session.resume");
    let (wtx, wrx) = mpsc::channel();
    c.poll_history(move || {
        let _ = wtx.send(());
    });
    assert_eq!(srv.accepted.recv_timeout(WAIT).unwrap(), "s-race");
    assert_eq!(c.reader.jobs.len(), 1);

    c.event(Event::Result {
        id: resume_id,
        result: Ok(omitted_resume("s-race", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert_eq!(c.reader.jobs.len(), 1, "must keep the single in-flight GET");
    assert_eq!(srv.hits(), 1);

    srv.release(
        "200 OK",
        page_json(
            "s-race",
            "default",
            json!([{"id": 1, "role": "user", "content": "hi"}]),
        ),
    );
    wrx.recv_timeout(WAIT).unwrap();
    c.poll_history(|| {});
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(srv.hits(), 1);
}

#[test]
fn visible_chat_prioritized_and_preempts_blocked_background() {
    let srv = GatedServer::start(3);
    let (mut c, _rx) = modern_client(&srv.base, "default");
    c.new_tab();
    c.new_tab();
    for (i, sid) in ["bg1", "bg2", "vis"].into_iter().enumerate() {
        c.tabs[i].chat.stored = sid.into();
    }
    // Start bg1 and bg2 while bg1 is selected.
    c.select(0);
    c.tabs[0].history.request(Kind::Tail);
    c.tabs[1].history.request(Kind::Tail);
    c.poll_history(|| {});
    let mut first_two = vec![
        srv.accepted.recv_timeout(WAIT).unwrap(),
        srv.accepted.recv_timeout(WAIT).unwrap(),
    ];
    first_two.sort();
    assert_eq!(first_two, vec!["bg1", "bg2"]);
    assert_eq!(c.reader.jobs.len(), 2);

    // Select vis while both bg1 and bg2 remain blocked; vis must preempt the oldest slot (bg1).
    c.select(2);
    c.tabs[2].history.request(Kind::Tail);
    c.poll_history(|| {});
    assert_eq!(c.reader.jobs.len(), 2);
    assert!(c.tabs[2].history.running.is_some());
    assert!(c.tabs[0].history.running.is_none());
    assert!(c.tabs[1].history.running.is_some());
    assert_eq!(srv.accepted.recv_timeout(WAIT).unwrap(), "vis");

    for sid in ["bg1", "bg2", "vis"] {
        srv.release("200 OK", page_json(sid, "default", json!([])));
    }
}

#[test]
fn switching_chats_discards_old_reply_and_aborts_retired_job() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (acc_tx, acc_rx) = mpsc::channel();
    let (s1_rel_tx, s1_rel_rx) = mpsc::channel::<()>();
    let srv = thread::spawn(move || {
        let mut threads = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let sid = req_sid(&read_head(&mut stream));
            acc_tx.send(sid.clone()).unwrap();
            if sid == "s-old" {
                let _ = s1_rel_rx.recv_timeout(WAIT);
                let body = page_json(
                    "s-old",
                    "default",
                    json!([{"id": 1, "role": "user", "content": "OLD"}]),
                );
                write_resp(&mut stream, "200 OK", &body);
            } else {
                threads.push(thread::spawn(move || {
                    let body = page_json(
                        "s-new",
                        "default",
                        json!([{"id": 2, "role": "user", "content": "NEW"}]),
                    );
                    write_resp(&mut stream, "200 OK", &body);
                }));
            }
        }
        for t in threads {
            let _ = t.join();
        }
    });

    // Spawn s-old handler on its own thread? Use two sequential accepts via per-conn threads:
    let (mut c, _rx) = modern_client(&base, "default");
    c.open_session_in_place("s-old");
    c.poll_history(|| {});
    assert_eq!(acc_rx.recv_timeout(WAIT).unwrap(), "s-old");
    assert_eq!(c.reader.jobs.len(), 1);

    // Switch away before releasing s-old.
    c.open_session_in_place("s-new");
    let (wtx, wrx) = mpsc::channel();
    c.poll_history(move || {
        let _ = wtx.send(());
    });
    // Retired s-old job is dropped immediately (slot freed before releasing s-old).
    assert_eq!(c.reader.jobs.len(), 1);
    assert_eq!(c.reader.jobs[0].sid, "s-new");

    // Release s-old so the single-threaded accept loop accepts s-new and finishes cleanly.
    s1_rel_tx.send(()).unwrap();
    assert_eq!(acc_rx.recv_timeout(WAIT).unwrap(), "s-new");
    wrx.recv_timeout(WAIT).unwrap();
    c.poll_history(|| {});
    assert_eq!(c.chat.stored, "s-new");
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "NEW");
    srv.join().unwrap();
}

#[test]
fn failed_tail_retries_via_retry_tab_connection_even_while_opening() {
    let ok_body = page_json(
        "s-retry",
        "default",
        json!([{"id": 1, "role": "assistant", "content": "recovered"}]),
    );
    let (base, hits, srv) = spawn_counting(vec![
        ("503 Service Unavailable", "{}".into()),
        ("200 OK", ok_body),
    ]);
    let (mut c, _rx) = modern_client(&base, "default");

    c.open_session_in_place("s-retry");
    let view = c.tabs[c.selected].view_id;
    poll_once(&mut c);
    assert!(c.opening_tab(view));
    assert!(c.history.tail_failed());
    assert!(c.chat.rows.is_empty());

    assert!(c.retry_tab_connection(view));
    poll_once(&mut c);
    assert!(!c.history.tail_failed());
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "recovered");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    srv.join().unwrap();
}

#[test]
fn eager_404_defers_fallback_and_uses_inline_resume() {
    let (base, hits, srv) = spawn_counting(vec![("404 Not Found", "{}".into())]);
    let (mut c, mut rx) = modern_client(&base, "default");

    c.open_session_in_place("s-legacy");
    let resume_id = take_rpc(&mut rx, "session.resume");
    poll_once(&mut c);
    assert!(c.opening(), "must not cancel in-flight resume on eager 404");
    assert!(rx.try_recv().is_err(), "no duplicate resume RPC");
    assert!(c.history.error.is_none());

    c.event(Event::Result {
        id: resume_id,
        result: Ok(json!({
            "session_id": "rt:s-legacy",
            "stored_session_id": "s-legacy",
            "subscription_id": "sub:legacy",
            "replay_epoch": "ep-1",
            "execution_generation": 1,
            "revision": 1,
            "last_sequence": 1,
            "messages": [{"id": 1, "role": "assistant", "content": "inline ok"}],
            "message_count": 1,
        })),
    });
    assert!(!c.opening());
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "inline ok");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    srv.join().unwrap();
}

#[test]
fn warm_cache_reuses_on_switch_back_and_evicts_on_change() {
    let body_a = page_json(
        "a",
        "default",
        json!([{"id": 1, "role": "user", "content": "A1"}]),
    );
    let body_b = page_json(
        "b",
        "default",
        json!([{"id": 2, "role": "user", "content": "B1"}]),
    );
    let body_a_v2 = page_json(
        "a",
        "default",
        json!([
            {"id": 1, "role": "user", "content": "A1"},
            {"id": 3, "role": "assistant", "content": "A2"}
        ]),
    );
    let (base, hits, srv) = spawn_counting(vec![
        ("200 OK", body_a),
        ("200 OK", body_b),
        ("200 OK", body_a_v2),
    ]);
    let (mut c, mut rx) = modern_client(&base, "default");

    // Open A (hit 1)
    c.open_session_in_place("a");
    let ra1 = take_rpc(&mut rx, "session.resume");
    poll_once(&mut c);
    c.event(Event::Result {
        id: ra1,
        result: Ok(omitted_resume("a", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Switch to B (hit 2); A is cached.
    c.open_session_in_place("b");
    let rb1 = take_rpc(&mut rx, "session.resume");
    poll_once(&mut c);
    c.event(Event::Result {
        id: rb1,
        result: Ok(omitted_resume("b", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(c.reader.cache.len(), 1);

    // Switch back to A -> painted immediately before resume returns, 0 GETs!
    c.open_session_in_place("a");
    let ra2 = take_rpc(&mut rx, "session.resume");
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(c.chat.rows[0].text, "A1");
    assert!(!c.history.is_loading());
    c.poll_history(|| {});
    c.event(Event::Result {
        id: ra2,
        result: Ok(omitted_resume("a", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert!(!c.history.is_loading());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "unchanged A must not re-fetch"
    );

    // Switch to B (cached -> 0 GETs), then back to A with bumped revision/count (hit 3).
    c.open_session_in_place("b");
    let rb2 = take_rpc(&mut rx, "session.resume");
    c.event(Event::Result {
        id: rb2,
        result: Ok(omitted_resume("b", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    c.open_session_in_place("a");
    let ra3 = take_rpc(&mut rx, "session.resume");
    c.event(Event::Result {
        id: ra3,
        result: Ok(omitted_resume("a", 2, 3, 2, false, json!([]))),
    });
    poll_once(&mut c);
    assert_eq!(c.chat.rows.len(), 2);
    assert_eq!(c.chat.rows[1].text, "A2");
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // Deletion and reauthentication clear cached entries.
    c.remove_stored_session("default", "b");
    assert_eq!(c.reader.cache.len(), 0);
    c.open_session_in_place("b"); // moves A into cache
    assert_eq!(c.reader.cache.len(), 1);
    let _ = c.reauthenticate("new-tok".into());
    assert_eq!(c.reader.cache.len(), 0);
    srv.join().unwrap();
}

#[test]
fn clean_reconnect_skips_redownload_and_snapshot_required_refetches() {
    let body = page_json(
        "r1",
        "default",
        json!([{"id": 1, "role": "user", "content": "R1"}]),
    );
    let body2 = page_json(
        "r1",
        "default",
        json!([
            {"id": 1, "role": "user", "content": "R1"},
            {"id": 2, "role": "assistant", "content": "R2"}
        ]),
    );
    let (base, hits, srv) = spawn_counting(vec![("200 OK", body), ("200 OK", body2)]);
    let (mut c, mut rx) = modern_client(&base, "default");

    c.open_session_in_place("r1");
    let r0 = take_rpc(&mut rx, "session.resume");
    poll_once(&mut c);
    c.event(Event::Result {
        id: r0,
        result: Ok(omitted_resume("r1", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Clean reconnect (snapshot_required: false, version unchanged) -> 0 GETs.
    c.event(Event::Disconnected(
        "Gateway connection reset by peer".into(),
    ));
    c.reconnect();
    c.event(Event::Connecting("redial".into()));
    c.event(Event::Connected);
    c.reader.modern = true;
    let since1 = take_rpc(&mut rx, "session.events.since");
    c.event(Event::Result {
        id: since1,
        result: Ok(json!({"snapshot_required": false, "replay_epoch": "ep-1", "events": []})),
    });
    let r1 = take_rpc(&mut rx, "session.resume");
    c.event(Event::Result {
        id: r1,
        result: Ok(omitted_resume("r1", 1, 1, 1, false, json!([]))),
    });
    c.poll_history(|| {});
    assert!(!c.history.is_loading());
    assert_eq!(c.chat.rows.len(), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Gap reconnect (snapshot_required: true) -> refetches (hit 2).
    c.event(Event::Disconnected(
        "Gateway connection reset by peer".into(),
    ));
    c.reconnect();
    c.event(Event::Connecting("redial".into()));
    c.event(Event::Connected);
    c.reader.modern = true;
    let since2 = take_rpc(&mut rx, "session.events.since");
    c.event(Event::Result {
        id: since2,
        result: Ok(json!({"snapshot_required": true, "replay_epoch": "ep-1", "events": []})),
    });
    let r2 = take_rpc(&mut rx, "session.resume");
    c.event(Event::Result {
        id: r2,
        result: Ok(omitted_resume("r1", 2, 2, 2, false, json!([]))),
    });
    poll_once(&mut c);
    assert_eq!(c.chat.rows.len(), 2);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    srv.join().unwrap();
}

#[test]
fn mid_turn_settle_skips_reread_only_when_pushes_cover_turn() {
    let mid_body = page_json(
        "m1",
        "default",
        json!([
            {"id": 1, "role": "user", "content": "run"},
            {"id": 2, "role": "assistant", "content": null, "tool_calls": [{"id": "tc-1", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\":\"ok\"}"}}]},
            {"id": 3, "role": "tool", "tool_call_id": "tc-1", "content": "done"}
        ]),
    );
    let (base, hits, srv) = spawn_counting(vec![("200 OK", mid_body)]);
    let (mut c, mut rx) = modern_client(&base, "default");
    c.open_session_in_place("m1");
    let r0 = take_rpc(&mut rx, "session.resume");
    let pending = json!([{"id": "p1", "admission_id": "a1", "status": "started", "role": "user", "text": "run"}]);
    c.event(Event::Result {
        id: r0,
        result: Ok(omitted_resume("m1", 1, 3, 3, true, pending)),
    });
    poll_once(&mut c);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Pushed delta + complete with no unresolved streaming tool -> 0 extra GETs.
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "message.delta", "session_id": "rt:m1", "subscription_id": "sub:m1:1", "replay_epoch": "ep-1", "seq": 4, "payload": {"delta": "all "}}),
    });
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": "message.complete", "session_id": "rt:m1", "subscription_id": "sub:m1:1", "replay_epoch": "ep-1", "seq": 5, "payload": {"text": "all done"}}),
    });
    c.poll_history(|| {});
    assert!(!c.history.is_loading());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(c.chat.rows.last().unwrap().text, "all done");
    srv.join().unwrap();
}

#[test]
fn history_fetch_shares_http_proxy_loopback_pool() {
    let body = page_json(
        "p1",
        "default",
        json!([{"id": 1, "role": "user", "content": "ok"}]),
    );
    let (base, hits, srv) = spawn_counting(vec![("200 OK", "{}".into()), ("200 OK", body)]);
    let conn = Connection {
        url: base,
        token: "tok-sample".into(),
        oauth: false,
        profile: "default".into(),
    };
    let proxy = HttpProxyClient::new(conn.clone()).unwrap();
    let warm = proxy
        .forward(&ProxyRequest {
            method: "GET".into(),
            path: "/api/health".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(warm.status, 200);
    let builds_before = crate::http_proxy::loopback_build_count();

    let (wtx, wrx) = mpsc::channel();
    let (tx, rx) = mpsc::sync_channel(1);
    let _handle = http::spawn_fetch(
        conn,
        "p1".into(),
        vec!["p1".into()],
        Kind::Tail,
        painted::Base::default(),
        tx,
        Arc::new(move || {
            let _ = wtx.send(());
        }),
    )
    .unwrap();
    wrx.recv_timeout(WAIT).unwrap();
    let page = rx.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(crate::http_proxy::loopback_build_count(), builds_before);
    srv.join().unwrap();
}
