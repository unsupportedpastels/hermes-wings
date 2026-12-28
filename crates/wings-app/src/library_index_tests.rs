use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wings_protocol::api::Connection;
use wings_protocol::core::save_saved_library;
use wings_protocol::http_proxy::clear_conditional_cache;

use super::handle_bridge;
use super::store::{ChatEntry, IndexData, LIBRARY_SLOT, StoredItem, WalkCheckpoint, internal_key};
use crate::upstream::GatewayPortalUpstream;

struct MockChat {
    id: String,
    profile: String,
    title: String,
    last_active: i64,
    /// Exposed `message_count` in `/api/profiles/sessions` (may be `< rows.len()` when compacted).
    message_count: u64,
    rows: Vec<Value>,
}

#[derive(Default)]
struct MockState {
    chats: Vec<MockChat>,
    requests: Vec<String>,
    list_status: Option<u16>,
    /// Queued one-shot status codes keyed by substring of request target.
    inject: HashMap<String, VecDeque<u16>>,
    reject_limit_over: Option<u64>,
    append_on_second_page: Option<(String, Value)>,
    long_page_hits: usize,
    delay_ms: u64,
}

struct MockServer {
    url: String,
    state: Arc<Mutex<MockState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn start(state: MockState) -> Self {
        // wings:loopback-only
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let st = Arc::new(Mutex::new(state));
        let stop = Arc::new(AtomicBool::new(false));
        let (st_c, stop_c) = (Arc::clone(&st), Arc::clone(&stop));
        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let st_r = Arc::clone(&st_c);
                        thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 8192];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            let head = String::from_utf8_lossy(&buf[..n]);
                            let target = head
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_owned();
                            let (status, body, delay) = respond(&st_r, &target);
                            if delay > 0 {
                                thread::sleep(Duration::from_millis(delay));
                            }
                            let resp = format!(
                                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.write_all(&body);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            state: st,
            stop,
            handle: Some(handle),
        }
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().requests)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn query_u64(target: &str, key: &str, default: u64) -> u64 {
    let Some((_, q)) = target.split_once('?') else {
        return default;
    };
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return v.parse().unwrap_or(default);
        }
    }
    default
}

fn query_str<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    let (_, q) = target.split_once('?')?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn respond(state: &Arc<Mutex<MockState>>, target: &str) -> (u16, Vec<u8>, u64) {
    let mut g = state.lock().unwrap();
    g.requests.push(target.to_owned());
    let delay = g.delay_ms;
    let mut injected = None;
    for (pat, q) in &mut g.inject {
        if target.contains(pat.as_str())
            && let Some(code) = q.pop_front()
        {
            injected = Some(code);
            break;
        }
    }
    if let Some(code) = injected {
        return (code, b"{\"detail\":\"injected\"}".to_vec(), delay);
    }
    let path = target.split('?').next().unwrap_or(target);
    if path == "/api/profiles/sessions" {
        if let Some(code) = g.list_status {
            return (code, b"{\"detail\":\"list error\"}".to_vec(), delay);
        }
        let sessions: Vec<Value> = g
            .chats
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "profile": c.profile,
                    "title": c.title,
                    "last_active": c.last_active,
                    "message_count": c.message_count,
                })
            })
            .collect();
        let body = json!({ "sessions": sessions, "total": sessions.len(), "errors": [] })
            .to_string()
            .into_bytes();
        return (200, body, delay);
    }
    if let Some(rest) = path.strip_prefix("/api/sessions/")
        && let Some(sid) = rest.strip_suffix("/messages")
    {
        let limit = query_u64(target, "limit", 500).min(500);
        if let Some(cap) = g.reject_limit_over
            && limit > cap
        {
            return (413, b"{\"detail\":\"too large\"}".to_vec(), delay);
        }
        let offset = query_u64(target, "offset", 0) as usize;
        let order = query_str(target, "order").unwrap_or("oldest");
        if let Some((target_sid, extra)) = g.append_on_second_page.clone()
            && target_sid == sid
        {
            g.long_page_hits += 1;
            if g.long_page_hits == 2
                && let Some(chat) = g.chats.iter_mut().find(|c| c.id == sid)
            {
                chat.rows.push(extra);
                chat.message_count += 1;
                chat.last_active += 10;
                g.append_on_second_page = None;
            }
        }
        let Some(chat) = g.chats.iter().find(|c| c.id == sid) else {
            return (404, b"{\"detail\":\"not found\"}".to_vec(), delay);
        };
        let slice: Vec<Value> = if order == "latest" {
            let start = chat.rows.len().saturating_sub(limit as usize);
            chat.rows[start..].to_vec()
        } else {
            let start = offset.min(chat.rows.len());
            let end = (start + limit as usize).min(chat.rows.len());
            chat.rows[start..end].to_vec()
        };
        let body = json!({
            "session_id": sid,
            "profile": chat.profile,
            "messages": slice,
            "pagination": {
                "limit": limit,
                "offset": offset,
                "order": order,
                "returned": slice.len(),
                "has_more": (offset + slice.len()) < chat.rows.len(),
            }
        })
        .to_string()
        .into_bytes();
        return (200, body, delay);
    }
    (404, b"{}".to_vec(), delay)
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!("wings-libidx-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn make_upstream(url: &str, token: &str, dir: PathBuf) -> GatewayPortalUpstream {
    clear_conditional_cache();
    let up = GatewayPortalUpstream::default();
    up.set_library_index_dir(dir);
    let conn = Connection {
        url: url.to_owned(),
        token: token.to_owned(),
        profile: "default".to_owned(),
        oauth: false,
    };
    up.set_connection(Some(conn));
    up
}

fn run_to_done(up: &GatewayPortalUpstream, owner: &str, force: bool) -> (Vec<Value>, Value) {
    let mut frames = Vec::new();
    let mut res = handle_bridge(
        up,
        "library.start",
        &[json!({ "owner": owner, "limit": 30, "minMessages": 1, "force": force })],
    )
    .unwrap();
    frames.push(res.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while res["done"] != json!(true) {
        assert!(Instant::now() < deadline, "library sync timed out: {res}");
        let rev = res["revision"].as_u64().unwrap_or(0);
        res = handle_bridge(
            up,
            "library.poll",
            &[json!({ "owner": owner, "sinceRevision": rev, "waitMs": 500 })],
        )
        .unwrap();
        frames.push(res.clone());
    }
    (frames, res)
}

fn msg(id: i64, ts: i64, content: &str) -> Value {
    json!({ "id": id, "role": "assistant", "timestamp": ts, "content": content })
}

fn count_items(snap: &Value) -> usize {
    snap["chats"].as_array().map_or(0, |cs| {
        cs.iter()
            .map(|c| c["i"].as_array().map_or(0, Vec::len))
            .sum()
    })
}

fn build_chat(id: &str, last_active: i64, total: usize, artifact_at: &[usize]) -> MockChat {
    let mut rows = Vec::with_capacity(total);
    for i in 0..total {
        let rid = (i + 1) as i64;
        let ts = last_active - (total - i) as i64;
        let content = if artifact_at.contains(&i) {
            format!("Saved /srv/{id}-{i}.md")
        } else {
            "plain text".to_owned()
        };
        rows.push(msg(rid, ts, &content));
    }
    MockChat {
        id: id.to_owned(),
        profile: "default".to_owned(),
        title: format!("Chat {id}"),
        last_active,
        message_count: total as u64,
        rows,
    }
}

#[test]
fn snapshot_makes_zero_requests_before_start_and_empty_list_completes() {
    let srv = MockServer::start(MockState::default());
    let dir = temp_dir("empty");
    let up = make_upstream(&srv.url, "tok-1", dir.clone());
    let snap = handle_bridge(&up, "library.snapshot", &[json!({ "owner": "local" })]).unwrap();
    assert_eq!(snap["ok"], true);
    assert!(snap["snapshot"].is_null());
    assert!(srv.take_requests().is_empty(), "must not read before start");

    let (_, done) = run_to_done(&up, "local", false);
    assert!(done["error"].is_null());
    assert_eq!(count_items(&done["snapshot"]), 0);
    let reqs = srv.take_requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].starts_with("/api/profiles/sessions?"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn orders_small_chats_first_and_walks_long_chat_with_limit_250() {
    let mut chats = vec![build_chat("long", 2_000_000, 6_600, &[10, 3_000, 6_590])];
    for i in 1..=5 {
        chats.push(build_chat(&format!("s{i}"), 1_900_000 - i * 10, 20, &[19]));
    }
    let srv = MockServer::start(MockState {
        chats,
        ..Default::default()
    });
    let dir = temp_dir("order");
    let up = make_upstream(&srv.url, "tok-2", dir.clone());
    let (frames, done) = run_to_done(&up, "local", false);
    assert!(done["error"].is_null(), "err={}", done["error"]);
    assert_eq!(count_items(&done["snapshot"]), 8);

    // At least one non-final frame delivered early items before the whole walk finished.
    let early = frames
        .iter()
        .any(|f| f["done"] == false && count_items(&f["snapshot"]) > 0);
    assert!(early, "expected early items before done");

    let reqs = srv.take_requests();
    let msg_reqs: Vec<&String> = reqs.iter().filter(|r| r.contains("/messages")).collect();
    // Every small chat starts before the first `long` page request.
    let first_long = msg_reqs
        .iter()
        .position(|r| r.contains("/sessions/long/"))
        .unwrap();
    let last_small = msg_reqs
        .iter()
        .rposition(|r| r.contains("/sessions/s"))
        .unwrap();
    assert!(
        last_small < first_long,
        "small chats must run before long: {msg_reqs:?}"
    );
    let long_reqs: Vec<&&String> = msg_reqs.iter().filter(|r| r.contains("/long/")).collect();
    assert!(
        long_reqs.len() <= 28,
        "expected <= 28 reqs for 6600 msgs at limit=250, got {}",
        long_reqs.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tail_read_compacted_rows_and_quiet_revisit_avoid_full_reread() {
    let mut long = build_chat("long", 2_000_000, 1_200, &[5, 1_199]);
    // Simulate 200 compacted rows included in `/messages` but excluded from `message_count`.
    long.message_count = 1_000;
    let srv = MockServer::start(MockState {
        chats: vec![long],
        ..Default::default()
    });
    let dir = temp_dir("tail");
    let up = make_upstream(&srv.url, "tok-3", dir.clone());
    let (_, done1) = run_to_done(&up, "local", false);
    assert_eq!(count_items(&done1["snapshot"]), 2);
    srv.take_requests();

    // Append 2 messages with 1 new file.
    {
        let mut g = srv.state.lock().unwrap();
        let c = &mut g.chats[0];
        c.rows.push(msg(1_201, 2_000_010, "hi"));
        c.rows.push(msg(1_202, 2_000_011, "Saved /srv/long-new.md"));
        c.message_count = 1_002;
        c.last_active = 2_000_011;
    }
    let (_, done2) = run_to_done(&up, "local", true);
    assert_eq!(count_items(&done2["snapshot"]), 3);
    let tail_reqs: Vec<String> = srv
        .take_requests()
        .into_iter()
        .filter(|r| r.contains("/messages"))
        .collect();
    assert_eq!(
        tail_reqs.len(),
        1,
        "expected 1 tail read, got {tail_reqs:?}"
    );
    assert!(
        tail_reqs[0].contains("offset=1199"),
        "expected overlap at 1199, got {}",
        tail_reqs[0]
    );

    // Quiet revisit: 0 `/messages` requests (no forced full reconcile after a single tail read).
    let (_, done3) = run_to_done(&up, "local", true);
    assert_eq!(count_items(&done3["snapshot"]), 3);
    let quiet_msgs: Vec<String> = srv
        .take_requests()
        .into_iter()
        .filter(|r| r.contains("/messages"))
        .collect();
    assert!(
        quiet_msgs.is_empty(),
        "quiet revisit must not re-read: {quiet_msgs:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rewind_anchor_mismatch_and_chat_appended_during_walk() {
    let srv = MockServer::start(MockState {
        chats: vec![build_chat("c1", 2_000_000, 1_100, &[10, 1_090])],
        append_on_second_page: Some((
            "c1".into(),
            msg(1_101, 2_000_010, "Saved /srv/c1-midwalk.md"),
        )),
        ..Default::default()
    });
    let dir = temp_dir("rewind");
    let up = make_upstream(&srv.url, "tok-4", dir.clone());
    let (_, done1) = run_to_done(&up, "local", false);
    assert_eq!(count_items(&done1["snapshot"]), 3);
    srv.take_requests();

    // Rewrite tail row id (simulate rewind + replacement at same count).
    {
        let mut g = srv.state.lock().unwrap();
        let c = &mut g.chats[0];
        c.rows.truncate(50);
        c.rows
            .push(msg(9_999, 2_000_500, "Saved /srv/c1-after-rewind.md"));
        c.message_count = 51;
        c.last_active = 2_000_500;
    }
    let (_, done2) = run_to_done(&up, "local", true);
    assert_eq!(count_items(&done2["snapshot"]), 2);
    let reqs = srv.take_requests();
    assert!(reqs.iter().any(|r| r.contains("offset=0")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn persists_across_restart_resumes_checkpoint_and_forgets_on_remove() {
    let srv = MockServer::start(MockState {
        chats: vec![build_chat("long", 2_000_000, 1_500, &[5, 1_400])],
        ..Default::default()
    });
    let dir = temp_dir("persist");
    let conn = Connection {
        url: srv.url.clone(),
        token: "tok-5".to_owned(),
        profile: "default".to_owned(),
        oauth: false,
    };

    // Seed a mid-walk checkpoint at offset 1000 so restart resumes at offset 999 without reading 0.
    let mut seed = IndexData::default();
    let key = internal_key(None, "default", "long");
    seed.chats.insert(
        key,
        ChatEntry {
            session_id: "long".into(),
            profile: "default".into(),
            row_connection_id: None,
            title: "Chat long".into(),
            last_active_ms: 2_000_000_000,
            marker: None,
            indexed_count: None,
            last_row_id: None,
            updated_at: 1,
            items: Vec::new(),
            checkpoint: Some(WalkCheckpoint {
                source_marker: "2000000:1500".into(),
                next_offset: 1_000,
                last_row_id: 1_000,
                items: vec![StoredItem {
                    id: "long:/srv/long-5.md".into(),
                    kind: "file",
                    value: "/srv/long-5.md".into(),
                    href: "file:///srv/long-5.md".into(),
                    label: "long-5.md".into(),
                    timestamp: 1_998_505_000,
                }],
            }),
        },
    );
    save_saved_library(&conn, LIBRARY_SLOT, &seed.to_disk_bytes(), Some(&dir));

    let up1 = make_upstream(&srv.url, "tok-5", dir.clone());
    let (_, done1) = run_to_done(&up1, "local", false);
    assert_eq!(count_items(&done1["snapshot"]), 2);
    let reqs = srv.take_requests();
    assert!(
        !reqs.iter().any(|r| r.contains("offset=0&order=oldest")),
        "checkpoint resume must not re-read offset 0: {reqs:?}"
    );
    assert!(reqs.iter().any(|r| r.contains("offset=999")));
    drop(up1);

    // Restart with fresh GatewayPortalUpstream: instant snapshot + 0 `/messages` requests.
    let up2 = make_upstream(&srv.url, "tok-5", dir.clone());
    let snap = handle_bridge(&up2, "library.snapshot", &[json!({ "owner": "remote-1" })]).unwrap();
    assert_eq!(count_items(&snap["snapshot"]), 2);
    assert_eq!(snap["snapshot"]["chats"][0]["c"], "remote-1");
    let (_, done2) = run_to_done(&up2, "remote-1", false);
    assert_eq!(count_items(&done2["snapshot"]), 2);
    let restart_reqs = srv.take_requests();
    assert!(
        restart_reqs.iter().all(|r| !r.contains("/messages")),
        "unexpected message reqs after restart: {restart_reqs:?}"
    );

    // Coalesce owner rewrite within window: 0 extra list requests.
    let (_, done3) = run_to_done(&up2, "local", false);
    assert_eq!(done3["snapshot"]["chats"][0]["c"], "local");
    assert!(srv.take_requests().is_empty());

    // Same owner reopening does NOT coalesce away a real check.
    let _ = run_to_done(&up2, "local", false);
    assert_eq!(srv.take_requests().len(), 1);

    // Forget removes in-memory + on-disk data.
    up2.library_index
        .forget_connection("remote-1", Some(&srv.url));
    let up3 = make_upstream(&srv.url, "tok-5", dir.clone());
    let after = handle_bridge(&up3, "library.snapshot", &[json!({ "owner": "local" })]).unwrap();
    assert!(after["snapshot"].is_null());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn handles_429_404_413_and_all_large_latest_preview() {
    let mut inject = HashMap::new();
    inject.insert("ok-429".to_owned(), VecDeque::from([429]));
    inject.insert("gone".to_owned(), VecDeque::from([404]));
    let srv = MockServer::start(MockState {
        chats: vec![
            build_chat("ok-429", 2_000_000, 10, &[9]),
            build_chat("gone", 1_999_000, 10, &[9]),
            build_chat("big", 1_998_000, 250, &[200]),
        ],
        inject,
        reject_limit_over: Some(100),
        ..Default::default()
    });
    let dir = temp_dir("errors");
    let up = make_upstream(&srv.url, "tok-6", dir.clone());
    let (_, done) = run_to_done(&up, "local", false);
    assert!(done["error"].is_null());
    assert_eq!(count_items(&done["snapshot"]), 2);
    let _ = std::fs::remove_dir_all(&dir);

    // Single all-large chat (>1000 msgs) fetches latest preview first.
    let srv2 = MockServer::start(MockState {
        chats: vec![build_chat("only-big", 2_000_000, 1_500, &[10, 1_495])],
        ..Default::default()
    });
    let dir2 = temp_dir("preview");
    let up2 = make_upstream(&srv2.url, "tok-7", dir2.clone());
    let (_, done2) = run_to_done(&up2, "local", false);
    assert_eq!(count_items(&done2["snapshot"]), 2);
    let msg_reqs: Vec<String> = srv2
        .take_requests()
        .into_iter()
        .filter(|r| r.contains("/messages"))
        .collect();
    assert!(
        msg_reqs[0].contains("order=latest"),
        "expected latest preview first: {msg_reqs:?}"
    );
    let _ = std::fs::remove_dir_all(&dir2);

    // List failure surfaces error cleanly.
    let srv3 = MockServer::start(MockState {
        list_status: Some(503),
        ..Default::default()
    });
    let dir3 = temp_dir("fail");
    let up3 = make_upstream(&srv3.url, "tok-8", dir3.clone());
    let (_, done3) = run_to_done(&up3, "local", false);
    assert_eq!(done3["status"], 503);
    assert!(done3["error"].as_str().unwrap_or("").contains("503"));
    let _ = std::fs::remove_dir_all(&dir3);
}

#[test]
fn two_windows_share_one_walk_and_leave_pauses_cleanly() {
    let srv = MockServer::start(MockState {
        chats: vec![
            build_chat("c1", 2_000_010, 10, &[9]),
            build_chat("c2", 2_000_009, 10, &[9]),
            build_chat("c3", 2_000_008, 10, &[9]),
            build_chat("long", 2_000_000, 1_000, &[5, 995]),
        ],
        delay_ms: 40,
        ..Default::default()
    });
    let dir = temp_dir("shared");
    let up_a = make_upstream(&srv.url, "tok-s", dir.clone());
    let up_b = make_upstream(&srv.url, "tok-s", dir.clone());
    let r_a = handle_bridge(
        &up_a,
        "library.start",
        &[json!({"owner":"local","watchId":"w1"})],
    )
    .unwrap();
    let r_b = handle_bridge(
        &up_b,
        "library.start",
        &[json!({"owner":"local","watchId":"w2"})],
    )
    .unwrap();
    assert_eq!(
        (
            &r_a["revision"],
            &handle_bridge(&up_a, "library.leave", &[json!({"watchId":"w1"})]).unwrap()["watchers"]
        ),
        (&r_b["revision"], &json!(1))
    );
    let (mut cur, dl) = (r_b, Instant::now() + Duration::from_secs(5));
    while cur["done"] != json!(true) {
        assert!(Instant::now() < dl, "shared walk timed out: {cur}");
        cur = handle_bridge(
            &up_b,
            "library.poll",
            &[json!({"owner":"local","watchId":"w2","sinceRevision":cur["revision"],"waitMs":500})],
        )
        .unwrap();
    }
    assert_eq!(count_items(&cur["snapshot"]), 5);
    let reqs = srv.take_requests();
    assert_eq!(
        reqs.iter()
            .filter(|r| r.starts_with("/api/profiles/sessions?"))
            .count(),
        1
    );

    // Fresh store: leave the sole watcher while walking a long chat -> pauses cleanly, then resumes.
    let dir2 = temp_dir("leave");
    let srv2 = MockServer::start(MockState {
        chats: vec![build_chat("big", 2_000_000, 2_000, &[5, 1_990])],
        delay_ms: 60,
        ..Default::default()
    });
    let up = make_upstream(&srv2.url, "tok-l", dir2.clone());
    let _ = handle_bridge(
        &up,
        "library.start",
        &[json!({"owner":"local","watchId":"only"})],
    )
    .unwrap();
    thread::sleep(Duration::from_millis(90));
    let lv2 = handle_bridge(&up, "library.leave", &[json!({"watchId":"only"})]).unwrap();
    assert_eq!(lv2["watchers"], 0);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut st = json!({});
    while Instant::now() < deadline {
        st = handle_bridge(
            &up,
            "library.poll",
            &[json!({"owner":"local","sinceRevision":0,"waitMs":200})],
        )
        .unwrap();
        if st["done"] == json!(true) {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(st["paused"], json!(true), "expected paused=true: {st}");
    assert!(srv2.take_requests().len() < 8);
    assert_eq!(
        count_items(&run_to_done(&up, "local", false).1["snapshot"]),
        2
    );
    let _ = (
        std::fs::remove_dir_all(&dir),
        std::fs::remove_dir_all(&dir2),
    );
}

#[test]
fn sign_out_cancels_immediately_and_gentle_mode_limits_concurrency() {
    let srv = MockServer::start(MockState {
        chats: vec![build_chat("slow", 2_000_000, 10, &[9])],
        delay_ms: 4_000,
        ..Default::default()
    });
    let dir = temp_dir("cancel");
    let up = make_upstream(&srv.url, "tok-c", dir.clone());
    let _ = handle_bridge(
        &up,
        "library.start",
        &[json!({"owner":"local","watchId":"w"})],
    )
    .unwrap();
    thread::sleep(Duration::from_millis(40));
    let t0 = Instant::now();
    up.set_connection(None);
    let st = handle_bridge(
        &up,
        "library.poll",
        &[json!({"owner":"local","sinceRevision":0,"waitMs":2_000})],
    )
    .unwrap();
    assert_eq!(st["done"], json!(true));
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "cancel took {:?}",
        t0.elapsed()
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Gentle mode: while a reply is running, concurrency is capped at 1.
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    // wings:loopback-only
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (inf_c, pk_c, st_c) = (Arc::clone(&in_flight), Arc::clone(&peak), Arc::clone(&stop));
    let h = thread::spawn(move || {
        while !st_c.load(Ordering::Relaxed) {
            if let Ok((mut s, _)) = listener.accept() {
                let (i, p) = (Arc::clone(&inf_c), Arc::clone(&pk_c));
                thread::spawn(move || {
                    let _ = s.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    let body = if line.contains("/profiles/sessions") {
                        json!({"sessions": (1..=3).map(|k| json!({"id":format!("c{k}"),"profile":"default","title":"T","last_active":100-k,"message_count":1})).collect::<Vec<_>>(),"total":3,"errors":[]}).to_string()
                    } else {
                        let cur = i.fetch_add(1, Ordering::AcqRel) + 1;
                        p.fetch_max(cur, Ordering::AcqRel);
                        thread::sleep(Duration::from_millis(60));
                        i.fetch_sub(1, Ordering::AcqRel);
                        json!({"messages":[{"id":1,"role":"assistant","timestamp":100,"content":"ok"}],"pagination":{"limit":250,"offset":0,"order":"oldest","returned":1}}).to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                });
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
    });
    let dir2 = temp_dir("gentle");
    super::set_reply_running(true);
    let up2 = make_upstream(&format!("http://127.0.0.1:{port}"), "tok-g", dir2.clone());
    let (_, done) = run_to_done(&up2, "local", false);
    super::set_reply_running(false);
    stop.store(true, Ordering::Relaxed);
    let _ = h.join();
    assert!(done["error"].is_null() && peak.load(Ordering::Acquire) == 1);
    let _ = std::fs::remove_dir_all(&dir2);
}
#[path = "library_slow_tests.rs"]
mod library_slow_tests;
