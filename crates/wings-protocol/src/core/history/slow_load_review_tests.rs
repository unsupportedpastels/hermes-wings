//! Races and failure paths around eager history, push-covered settlement,
//! reconnect reuse, resume timeouts, and background read fairness.
use super::slow_load_tests::*;
use super::*;
use crate::api::{Command, Event};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// Serves `/messages` from a mutable row list, honoring `limit`, and records
/// each requested limit.
struct RowServer {
    addr: std::net::SocketAddr,
    rows: Arc<Mutex<Vec<Value>>>,
    limits: Arc<Mutex<Vec<usize>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RowServer {
    fn start(rows: Value) -> Self {
        Self::start_delayed(rows, Duration::ZERO)
    }
    fn start_delayed(rows: Value, delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let rows = Arc::new(Mutex::new(rows.as_array().unwrap().clone()));
        let limits = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (rows_bg, limits_bg, stop_bg) = (rows.clone(), limits.clone(), stop.clone());
        let handle = thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                if stop_bg.load(Ordering::SeqCst) {
                    break;
                }
                let head = read_head(&mut stream);
                let limit: usize = head
                    .split("limit=")
                    .nth(1)
                    .and_then(|s| s.split(['&', ' ']).next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(120);
                limits_bg.lock().unwrap().push(limit);
                let all = rows_bg.lock().unwrap().clone();
                let tail = &all[all.len().saturating_sub(limit)..];
                let more = tail.len() < all.len();
                let body = json!({
                    "session_id": req_sid(&head),
                    "profile": "default",
                    "messages": tail,
                    "pagination": {
                        "limit": limit,
                        "order": "latest",
                        "returned": tail.len(),
                        "has_more": more,
                        "next_cursor": more.then_some("cur")
                    }
                });
                thread::sleep(delay);
                write_resp(&mut stream, "200 OK", &body.to_string());
            }
        });
        Self {
            addr,
            rows,
            limits,
            stop,
            handle: Some(handle),
        }
    }
    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
    fn limits(&self) -> Vec<usize> {
        self.limits.lock().unwrap().clone()
    }
    fn push(&self, row: Value) {
        self.rows.lock().unwrap().push(row);
    }
}

impl Drop for RowServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Polls until no history read is pending or running.
fn drain(c: &mut Client) {
    let end = Instant::now() + WAIT;
    loop {
        c.poll_history(|| {});
        if c.reader.jobs.is_empty() && !c.tabs.iter().any(|t| t.history.is_loading()) {
            return;
        }
        assert!(Instant::now() < end, "history reads never settled");
        thread::sleep(Duration::from_millis(5));
    }
}

fn msg(id: u64, role: &str, text: &str) -> Value {
    json!({"id": id, "role": role, "content": text})
}

fn long_chat(n: u64) -> Value {
    (1..=n)
        .map(|i| {
            let role = if i % 2 == 1 { "user" } else { "assistant" };
            msg(i, role, &format!("m{i}"))
        })
        .collect()
}

fn open(c: &mut Client, rx: &mut UnboundedReceiver<Command>, sid: &str) -> u64 {
    c.open_session_in_place(sid);
    take_rpc(rx, "session.resume")
}

fn reply(c: &mut Client, id: u64, v: Value) {
    c.event(Event::Result { id, result: Ok(v) });
}

fn push(c: &mut Client, sid: &str, seq: u64, kind: &str, payload: Value) {
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({
            "type": kind, "session_id": format!("rt:{sid}"),
            "subscription_id": format!("sub:{sid}:1"), "replay_epoch": "ep-1",
            "seq": seq, "payload": payload
        }),
    });
}

fn texts(c: &Client) -> Vec<&str> {
    c.chat.rows.iter().map(|r| r.text.as_str()).collect()
}

/// Starts the eager read, answers resume with `resume`, then releases `page`
/// as the (older) answer to the read that was already in flight.
fn overtaken_read(sid: &str, page: Value, resume: Value) -> (Client, GatedServer) {
    let srv = GatedServer::start(3);
    let (mut c, mut rx) = modern_client(&srv.base, "default");
    let id = open(&mut c, &mut rx, sid);
    c.poll_history(|| {});
    srv.accepted.recv_timeout(WAIT).unwrap();
    reply(&mut c, id, resume);
    c.poll_history(|| {});
    srv.release("200 OK", page.to_string());
    let end = Instant::now() + WAIT;
    while c.chat.rows.iter().all(|r| r.durable.is_none()) {
        assert!(Instant::now() < end, "eager page never applied");
        c.poll_history(|| {});
        thread::sleep(Duration::from_millis(5));
    }
    (c, srv)
}

fn page(sid: &str, rows: Value) -> Value {
    serde_json::from_str(&page_json(sid, "default", rows)).unwrap()
}

#[test]
fn in_flight_read_older_than_resume_is_repaired() {
    // The read was answered before the final reply was stored; the resume
    // snapshot already counts it and no push will ever carry it.
    let (mut c, srv) = overtaken_read(
        "s",
        page("s", json!([msg(1, "user", "ask")])),
        omitted_resume("s", 1, 9, 2, false, json!([])),
    );
    assert_eq!(texts(&c), ["ask"]);
    let rows = json!([msg(1, "user", "ask"), msg(2, "assistant", "answer")]);
    let mut probe = page("s", json!([msg(2, "assistant", "answer")]));
    probe["pagination"]["limit"] = json!(1);
    srv.release("200 OK", probe.to_string());
    srv.release("200 OK", page("s", rows).to_string());
    drain(&mut c);
    assert_eq!(texts(&c), ["ask", "answer"]);
}

#[test]
fn long_chat_downloads_its_tail_once_when_unchanged() {
    let srv = RowServer::start(long_chat(200));
    let (mut c, mut rx) = modern_client(&srv.base(), "default");
    let id = open(&mut c, &mut rx, "long");
    drain(&mut c);
    assert_eq!(c.chat.rows.len(), 30);
    reply(
        &mut c,
        id,
        omitted_resume("long", 1, 9, 200, false, json!([])),
    );
    drain(&mut c);
    assert_eq!(c.chat.rows.len(), 30);
    assert_eq!(srv.limits(), [30, 1], "one first page plus a one-row check");
    assert!(c.history.cursor.is_some(), "older pages stay reachable");
}

#[test]
fn long_chat_changed_before_resume_loads_the_missing_rows() {
    let srv = RowServer::start(long_chat(200));
    let (mut c, mut rx) = modern_client(&srv.base(), "default");
    let id = open(&mut c, &mut rx, "long");
    drain(&mut c);
    srv.push(msg(201, "user", "from phone"));
    srv.push(msg(202, "assistant", "phone answer"));
    reply(
        &mut c,
        id,
        omitted_resume("long", 1, 9, 202, false, json!([])),
    );
    drain(&mut c);
    let t = texts(&c);
    assert_eq!(t[t.len() - 2..], ["from phone", "phone answer"]);
    let ids: Vec<_> = c.chat.rows.iter().filter_map(|r| r.durable).collect();
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "ordered, no duplicates"
    );
}

fn tool_rows(n: u64) -> Vec<Value> {
    let mut rows = vec![msg(1, "user", "run")];
    for i in 0..n {
        let (a, call) = (2 + i * 2, format!("tc-{i}"));
        rows.push(json!({"id": a, "role": "assistant", "content": null, "tool_calls": [
            {"id": call, "type": "function", "function": {"name": "terminal", "arguments": "{}"}}]}));
        rows.push(json!({"id": a + 1, "role": "tool", "tool_call_id": call, "content": "ok"}));
    }
    rows
}

fn running(sid: &str, count: u64) -> Value {
    let pending = json!([{"id": "p", "admission_id": "a", "status": "started", "role": "user", "text": "run"}]);
    omitted_resume(sid, 1, 3, count, true, pending)
}

#[test]
fn overtaken_mid_turn_read_is_reread_at_the_end_of_the_turn() {
    // The page holds one tool, the snapshot already had two: the second was
    // neither in the page nor pushed after the attach.
    let (mut c, _srv) = overtaken_read("t", page("t", json!(tool_rows(1))), running("t", 5));
    push(&mut c, "t", 4, "message.delta", json!({"text": "done"}));
    push(&mut c, "t", 5, "message.complete", json!({"text": "done"}));
    assert!(c.history.loading_tail(), "the missing tool needs a re-read");
}

/// Joins a running turn whose first tool is already stored.
fn joined_mid_turn(srv: &RowServer) -> (Client, UnboundedReceiver<Command>) {
    let (mut c, mut rx) = modern_client(&srv.base(), "default");
    let id = open(&mut c, &mut rx, "j");
    drain(&mut c);
    reply(&mut c, id, running("j", 3));
    drain(&mut c);
    assert!(c.chat.busy && c.history.refresh_on_settle);
    (c, rx)
}

#[test]
fn stopped_or_failed_turn_joined_midway_is_reread() {
    for end in [
        json!({"status": "interrupted"}),
        json!({"status": "error", "error": "boom"}),
    ] {
        let srv = RowServer::start(json!(tool_rows(1)));
        let (mut c, _rx) = joined_mid_turn(&srv);
        // Only the end of the reply was streamed after the attach.
        push(
            &mut c,
            "j",
            4,
            "message.delta",
            json!({"text": "second half"}),
        );
        srv.push(msg(4, "assistant", "first half, second half"));
        push(&mut c, "j", 5, "message.complete", end);
        drain(&mut c);
        assert!(
            texts(&c).contains(&"first half, second half"),
            "{:?}",
            texts(&c)
        );
        assert!(!texts(&c).contains(&"second half"), "{:?}", texts(&c));
    }
}

#[test]
fn reasoning_joined_midway_is_reread() {
    let srv = RowServer::start(json!(tool_rows(1)));
    let (mut c, _rx) = joined_mid_turn(&srv);
    push(
        &mut c,
        "j",
        4,
        "reasoning.delta",
        json!({"text": "tail of thought"}),
    );
    push(&mut c, "j", 5, "message.delta", json!({"text": "done"}));
    let mut last = msg(4, "assistant", "done");
    last["reasoning"] = json!("whole thought, tail of thought");
    srv.push(last);
    push(&mut c, "j", 6, "message.complete", json!({"text": "done"}));
    drain(&mut c);
    assert!(texts(&c).contains(&"whole thought, tail of thought"));
    assert!(!texts(&c).contains(&"tail of thought"));
}

fn redial(c: &mut Client, rx: &mut UnboundedReceiver<Command>, sid: &str, resume: Value) {
    c.event(Event::Disconnected(
        "Gateway connection reset by peer".into(),
    ));
    c.reconnect();
    c.event(Event::Connecting("redial".into()));
    c.event(Event::Connected);
    c.reader.modern = true;
    let since = take_rpc(rx, "session.events.since");
    reply(
        c,
        since,
        json!({"snapshot_required": false, "replay_epoch": "ep-1", "events": []}),
    );
    let id = take_rpc(rx, "session.resume");
    assert_eq!(c.chat.stored, sid);
    reply(c, id, resume);
}

#[test]
fn reconnect_during_a_tail_read_does_not_trust_the_unfinished_rows() {
    let srv = RowServer::start(json!([msg(1, "user", "old")]));
    let (mut c, mut rx) = modern_client(&srv.base(), "default");
    let id = open(&mut c, &mut rx, "r");
    drain(&mut c);
    reply(&mut c, id, omitted_resume("r", 1, 1, 1, false, json!([])));
    drain(&mut c);
    // A refresh learns of a second message, then the socket drops before it loads.
    srv.push(msg(2, "assistant", "new"));
    c.refresh_chat();
    let id = take_rpc(&mut rx, "session.resume");
    let changed = omitted_resume("r", 2, 2, 2, false, json!([]));
    reply(&mut c, id, changed.clone());
    assert!(c.history.loading_tail());
    redial(&mut c, &mut rx, "r", changed);
    drain(&mut c);
    assert_eq!(texts(&c), ["old", "new"]);
}

#[test]
fn streaming_visible_chat_does_not_abort_background_reads() {
    let srv = GatedServer::start(2);
    let (mut c, _rx) = modern_client(&srv.base, "default");
    c.new_tab();
    c.new_tab();
    for (i, sid) in ["vis", "bg1", "bg2"].into_iter().enumerate() {
        c.tabs[i].chat.stored = sid.into();
        c.tabs[i].history.request(Kind::Tail);
    }
    c.select(0);
    // The visible turn defers its read until it settles; it cannot use a slot.
    c.tabs[0].chat.busy = true;
    c.tabs[0].history.wait_for_settlement = true;
    c.poll_history(|| {});
    let ids: Vec<u64> = c.reader.jobs.iter().map(|j| j.id).collect();
    assert_eq!(ids.len(), 2);
    for _ in 0..5 {
        c.poll_history(|| {});
    }
    let after: Vec<u64> = c.reader.jobs.iter().map(|j| j.id).collect();
    assert_eq!(
        after, ids,
        "background reads must not restart on every poll"
    );
}

const TIMED_OUT: &str = "Gateway request timed out; outcome unknown";

fn resumes(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd
            && method == "session.resume"
        {
            out.push((id, params["session_id"].as_str().unwrap().to_owned()));
        }
    }
    out
}

fn fail(c: &mut Client, id: u64, why: &str) {
    c.event(Event::Result {
        id,
        result: Err(why.into()),
    });
}

// Complete the new socket's handshake, if this was the foreground's first retry.
fn poll_recovery(c: &mut Client) {
    c.poll_history(|| {});
    if c.phase == Phase::Connecting {
        c.event(Event::Connecting("redial".into()));
        c.reader.modern = true;
        c.event(Event::Connected);
        c.poll_history(|| {});
    }
}

#[test]
fn timed_out_resume_recovers_by_itself_a_bounded_number_of_times() {
    let srv = RowServer::start(json!([msg(1, "user", "hi")]));
    let (mut c, mut rx) = modern_client(&srv.base(), "default");
    let mut id = open(&mut c, &mut rx, "s");
    drain(&mut c);
    for attempt in 0..3 {
        fail(&mut c, id, TIMED_OUT);
        poll_recovery(&mut c);
        c.poll_history(|| {});
        let sent = resumes(&mut rx);
        assert_eq!(sent.len(), 1, "one resume per timeout (attempt {attempt})");
        assert_eq!(texts(&c), ["hi"], "painted rows stay");
        id = sent[0].0;
    }
    // A late success clears the failure and the budget.
    reply(&mut c, id, omitted_resume("s", 1, 1, 1, false, json!([])));
    drain(&mut c);
    assert!(!c.retry && c.idle(), "the chat can send again");
    c.refresh_chat();
    let mut id = resumes(&mut rx)[0].0;
    for _ in 0..3 {
        fail(&mut c, id, TIMED_OUT);
        poll_recovery(&mut c);
        id = resumes(&mut rx)[0].0;
    }
    fail(&mut c, id, TIMED_OUT);
    c.poll_history(|| {});
    assert!(
        resumes(&mut rx).is_empty() && c.retry,
        "then the user decides"
    );
    // An answered refusal is not retried automatically.
    let view = c.view_id;
    assert!(c.retry_tab_connection(view));
    let id = resumes(&mut rx)[0].0;
    fail(&mut c, id, "not_found");
    c.poll_history(|| {});
    assert!(resumes(&mut rx).is_empty());
}

#[test]
fn background_resume_timeouts_retry_one_at_a_time() {
    let srv = RowServer::start(json!([msg(1, "user", "hi")]));
    let (mut c, mut rx) = modern_client(&srv.base(), "default");
    for sid in ["a", "b", "c", "d"] {
        c.open_session(sid);
    }
    for (id, _) in resumes(&mut rx) {
        fail(&mut c, id, TIMED_OUT);
    }
    for _ in 0..4 {
        poll_recovery(&mut c);
    }
    let sent = resumes(&mut rx);
    assert_eq!(
        sent.len(),
        2,
        "visible chat plus one background chat: {sent:?}"
    );
    assert_eq!(sent[0].1, "d", "visible chat first");
    reply(
        &mut c,
        sent[1].0,
        omitted_resume(&sent[1].1, 1, 1, 1, false, json!([])),
    );
    c.poll_history(|| {});
    assert_eq!(
        resumes(&mut rx).len(),
        1,
        "the next background chat follows"
    );
}

#[test]
fn warm_cache_limit_counts_tool_and_media_payloads() {
    let srv = RowServer::start(json!([]));
    let (mut c, _rx) = modern_client(&srv.base(), "default");
    for i in 0..8 {
        let mut row = Row::test("tool", "x");
        row.tool = Some(chat::ToolData {
            result_json: Some("r".repeat(8 * 1024 * 1024)),
            ..Default::default()
        });
        let version = cache::TranscriptVersion::from_chat(&c.chat, Some(1));
        let tail = cache::ReconnectTail::capture(&c.history);
        c.reader.cache.insert(
            "http://g",
            "default",
            &format!("s{i}"),
            vec![row],
            tail,
            version,
        );
    }
    assert!(
        c.reader.cache.len() <= 4,
        "{} entries",
        c.reader.cache.len()
    );
}

#[test]
fn history_read_slower_than_twelve_seconds_still_succeeds() {
    let rows = json!([msg(1, "user", "slow")]);
    let srv = RowServer::start_delayed(rows, Duration::from_secs(13));
    let conn = crate::api::Connection {
        url: srv.base(),
        token: "tok".into(),
        profile: "default".into(),
        oauth: false,
    };
    let page = http::fetch(&conn, "s", &["s".into()], &Kind::Tail, Vec::new());
    assert_eq!(page.map(|p| p.rows.len()), Ok(1));
}
