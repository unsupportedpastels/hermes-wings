//! A transcript changed on another device is read again once, and only then. Every test
//! asserts the number of history requests.
use super::slow_load_tests::{WAIT, modern_client, omitted_resume, page_json, read_head, take_rpc};
use crate::api::{Command, Event};
use crate::core::*;
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

/// Serves the current transcript, honoring `limit`, and counts the requests.
#[derive(Clone)]
struct Store(Arc<Mutex<(Value, Vec<String>)>>, Arc<AtomicUsize>);

fn hash_of(body: &str) -> u64 {
    let mut h = DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

fn write_tagged(stream: &mut TcpStream, status: &str, etag: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nETag: {etag}\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

impl Store {
    fn not_modified(&self) -> usize {
        self.1.load(Ordering::SeqCst)
    }
    fn start(messages: Value) -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let store = Self(Arc::new(Mutex::new((messages, Vec::new()))), Arc::default());
        let bg = store.clone();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let head = read_head(&mut stream);
                let mut g = bg.0.lock().unwrap();
                let limit: usize = head
                    .split("limit=")
                    .nth(1)
                    .and_then(|r| r.split(['&', ' ']).next())
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(120);
                let sid = super::slow_load_tests::req_sid(&head);
                g.1.push(format!("{sid}:{limit}"));
                let all = g.0.as_array().unwrap();
                let page = all[all.len().saturating_sub(limit)..].to_vec();
                let body = page_json(&sid, "default", json!(page));
                let etag = format!("\"{:x}\"", hash_of(&body));
                if head.to_ascii_lowercase().contains(&etag) {
                    bg.1.fetch_add(1, Ordering::SeqCst);
                    write_tagged(&mut stream, "304 Not Modified", &etag, "");
                } else {
                    write_tagged(&mut stream, "200 OK", &etag, &body);
                }
            }
        });
        (store, base)
    }
    fn set(&self, messages: Value) {
        self.0.lock().unwrap().0 = messages;
    }
    fn hits(&self) -> usize {
        self.0.lock().unwrap().1.len()
    }
}

fn msgs(rows: &[(u64, &str, &str)]) -> Value {
    json!(
        rows.iter()
            .map(|(id, role, text)| json!({"id": id, "role": role, "content": text}))
            .collect::<Vec<_>>()
    )
}

fn before() -> Value {
    msgs(&[
        (1, "user", "Q1"),
        (2, "assistant", "A1"),
        (3, "user", "Q2"),
        (4, "assistant", "old"),
    ])
}

/// Same row count: the last two rows were rewound and sent again.
fn after() -> Value {
    msgs(&[
        (1, "user", "Q1"),
        (2, "assistant", "A1"),
        (5, "user", "Q2b"),
        (6, "assistant", "new"),
    ])
}

/// Polls until no read is running.
fn settle(c: &mut Client) {
    let end = Instant::now() + WAIT;
    loop {
        c.poll_history(|| {});
        let idle = c
            .tabs
            .iter()
            .all(|t| !t.history.is_loading() && !t.history.fresh.is_stale());
        if (idle && c.reader.jobs.is_empty()) || Instant::now() > end {
            return;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn open(c: &mut Client, rx: &mut UnboundedReceiver<Command>, sid: &str, rev: u64) {
    c.open_session_in_place(sid);
    let id = take_rpc(rx, "session.resume");
    let v = omitted_resume(sid, rev, rev, 4, false, json!([]));
    c.event(Event::Result { id, result: Ok(v) });
    settle(c);
}

fn row(rewinds: Option<u64>, revision: Option<u64>, count: u64) -> Value {
    json!({"id": "a", "title": "A", "source": "desktop", "message_count": count, "ended_at": null,
           "rewind_count": rewinds, "transcript_revision": revision, "started_at": 1.0, "last_active": 2.0})
}

fn see(c: &mut Client, row: &Value) {
    let mark = c.row_read_mark();
    c.apply_session_row_read("default", row, mark);
    settle(c);
}

fn push(c: &mut Client, seq: u64, kind: &str, payload: Value) {
    let mut params = json!({"type": kind, "session_id": "rt:a", "subscription_id": "sub:a:1",
        "replay_epoch": "ep-1", "seq": seq, "payload": payload});
    if let Some(rev) = params["payload"]["revision"].as_u64() {
        params["revision"] = json!(rev);
    }
    c.event(Event::Notification {
        method: "event".into(),
        params,
    });
}

fn texts(c: &Client) -> Vec<&str> {
    c.chat.rows.iter().map(|r| r.text.as_str()).collect()
}

#[test]
fn open_chat_rewound_elsewhere_is_read_once_from_its_row() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    assert_eq!(store.hits(), 1, "{:?}", store.0.lock().unwrap().1);
    see(&mut c, &row(Some(0), Some(0), 4));
    assert_eq!(store.hits(), 1, "{:?}", store.0.lock().unwrap().1);
    let keys: Vec<_> = c.chat.rows.iter().take(2).map(|r| r.key).collect();
    let i = c.selected;
    c.tabs[i].draft = "half a thought".into();

    store.set(after());
    see(&mut c, &row(Some(1), Some(0), 4));
    assert_eq!(texts(&c), ["Q1", "A1", "Q2b", "new"]);
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
    // What reading position, selection and widgets hang on survives.
    assert_eq!(
        keys,
        c.chat
            .rows
            .iter()
            .take(2)
            .map(|r| r.key)
            .collect::<Vec<_>>()
    );
    assert_eq!(c.tabs[c.selected].draft, "half a thought");
    for _ in 0..5 {
        see(&mut c, &row(Some(1), Some(0), 4));
    }
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);

    // A rewrite in place moves neither the count nor the newest row.
    store.set(msgs(&[
        (1, "user", "Q1"),
        (2, "assistant", "A1, edited"),
        (5, "user", "Q2b"),
        (6, "assistant", "new"),
    ]));
    see(&mut c, &row(Some(1), Some(3), 4));
    assert_eq!(texts(&c)[1], "A1, edited");
    assert_eq!(store.hits(), 3, "{:?}", store.0.lock().unwrap().1);
}

#[test]
fn pushed_rewind_is_read_at_once_and_its_row_adds_nothing() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    store.set(msgs(&[(1, "user", "Q1"), (2, "assistant", "A1")]));
    push(
        &mut c,
        2,
        "session.updated",
        json!({"operation": "rewind", "revision": 2}),
    );
    settle(&mut c);
    assert_eq!(texts(&c), ["Q1", "A1"]);
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
    see(&mut c, &row(Some(1), Some(0), 2));
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
}

#[test]
fn turns_and_rewinds_made_here_read_nothing() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    let mut seq = 1;
    for turn in 1..=10 {
        for (kind, p) in [
            ("message.start", json!({})),
            ("message.delta", json!({"text": "hi"})),
            ("message.complete", json!({"text": "hi"})),
        ] {
            seq += 1;
            push(&mut c, seq, kind, p);
        }
        see(&mut c, &row(Some(0), Some(turn), 4 + 2 * turn));
    }
    assert_eq!(store.hits(), 1, "{:?}", store.0.lock().unwrap().1);
    c.note_own_rewind();
    see(&mut c, &row(Some(1), Some(10), 6));
    assert_eq!(store.hits(), 1, "{:?}", store.0.lock().unwrap().1);
}

#[test]
fn streaming_chat_waits_for_its_turn_to_end() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    push(&mut c, 2, "message.start", json!({}));
    push(&mut c, 3, "message.delta", json!({"text": "ne"}));
    let mark = c.row_read_mark();
    c.apply_session_row_read("default", &row(Some(1), Some(0), 4), mark);
    for _ in 0..20 {
        c.poll_history(|| {});
    }
    assert_eq!(store.hits(), 1, "{:?}", store.0.lock().unwrap().1);
    store.set(after());
    push(&mut c, 4, "message.complete", json!({"text": "new"}));
    settle(&mut c);
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
    assert_eq!(texts(&c), ["Q1", "A1", "Q2b", "new"]);
}

#[test]
fn cached_chat_rewound_elsewhere_is_read_when_opened() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    open(&mut c, &mut rx, "b", 1);
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
    // Unchanged: painted from the cache with no request.
    see(&mut c, &row(Some(0), Some(0), 4));
    open(&mut c, &mut rx, "a", 1);
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
    open(&mut c, &mut rx, "b", 1);

    store.set(after());
    see(&mut c, &row(Some(1), Some(0), 4));
    assert_eq!(store.hits(), 2, "{:?}", store.0.lock().unwrap().1);
    open(&mut c, &mut rx, "a", 1);
    assert_eq!(texts(&c), ["Q1", "A1", "Q2b", "new"]);
    assert_eq!(store.hits(), 3, "{:?}", store.0.lock().unwrap().1);
}

#[test]
fn older_gateway_rows_only_probe_when_the_count_moved() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    for _ in 0..3 {
        see(&mut c, &row(None, None, 4));
    }
    assert_eq!(store.hits(), 1, "{:?}", store.0.lock().unwrap().1);
    store.set(msgs(&[(1, "user", "Q1"), (2, "assistant", "A1")]));
    see(&mut c, &row(None, None, 2));
    assert_eq!(texts(&c), ["Q1", "A1"]);
    assert_eq!(store.hits(), 3, "{:?}", store.0.lock().unwrap().1);
}

#[test]
fn undo_typed_in_a_messaging_app_reaches_the_open_chat() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    // A messaging chat's stored row can have its own id and name the chat it belongs to.
    let telegram = |rewinds, count| {
        let mut r = row(Some(rewinds), Some(0), count);
        (r["id"], r["chat_id"], r["source"]) = (json!("seg-7"), json!("a"), json!("telegram"));
        r
    };
    see(&mut c, &telegram(0, 4));
    assert_eq!(store.hits(), 1);
    store.set(msgs(&[(1, "user", "Q1"), (2, "assistant", "A1")]));
    see(&mut c, &telegram(1, 2));
    assert_eq!(texts(&c), ["Q1", "A1"]);
    assert_eq!(store.hits(), 2);
}

#[test]
fn signing_in_as_someone_else_forgets_cached_chats_and_rows() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    open(&mut c, &mut rx, "b", 1);
    assert_eq!((c.reader.cache.len(), store.hits()), (1, 2));
    c.disconnect();
    assert_eq!(c.reader.cache.len(), 0);
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    open(&mut c, &mut rx, "b", 1);
    let _ = c.reauthenticate("someone-else".into());
    assert_eq!(c.reader.cache.len(), 0);
}

/// Allocations behind the painted rows: a rebuilt row gets a new one.
fn painted(c: &Client) -> (Vec<Arc<RowContent>>, u64) {
    let rows = c.chat.rows.iter().map(|r| Arc::clone(r.snapshot()));
    (rows.collect(), c.chat.timeline_revision)
}

#[test]
fn unchanged_transcript_is_neither_parsed_nor_painted_again() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    see(&mut c, &row(Some(0), Some(0), 4));
    // The row says something was rewritten, but the page is the painted one.
    let (rows, revision) = painted(&c);
    for n in 1..=3 {
        see(&mut c, &row(Some(0), Some(n), 4));
        assert_eq!(
            (store.hits(), store.not_modified()),
            (1 + n as usize, n as usize)
        );
        let (now, now_revision) = painted(&c);
        assert!(rows.iter().zip(&now).all(|(a, b)| Arc::ptr_eq(a, b)));
        assert_eq!((rows.len(), revision), (now.len(), now_revision));
    }
    assert!(c.chat.rows.len() == 4 && c.history.error.is_none());

    // Rows that are no longer that page are read and painted, from the same 304.
    c.chat.rows[3].text = "half a stream".into();
    see(&mut c, &row(Some(0), Some(9), 4));
    assert_eq!(texts(&c), ["Q1", "A1", "Q2", "old"]);
    assert_eq!(store.not_modified(), 4);

    // And a real change still arrives.
    store.set(after());
    see(&mut c, &row(Some(1), Some(9), 4));
    assert_eq!(texts(&c), ["Q1", "A1", "Q2b", "new"]);
}

#[test]
fn chat_opened_again_paints_its_unchanged_page() {
    let (store, base) = Store::start(before());
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    // Another client has no painted rows, whatever the shared cache holds.
    let (mut other, mut rx2) = modern_client(&base, "default");
    open(&mut other, &mut rx2, "a", 1);
    assert_eq!(texts(&other), texts(&c));
    assert_eq!((store.hits(), store.not_modified()), (2, 1));
}

#[test]
fn a_plugin_card_is_read_as_a_note_and_its_replayed_event_adds_nothing() {
    let card = json!({"plugin_id": "deploys", "card_id": "c1"});
    let mut all = before();
    let stored = json!({"id": 5, "role": "user", "content": "[deploys posted a card c1]",
        "display_kind": "plugin_card",
        "display_metadata": {"display_text": "Deploy finished", "plugin_card": card}});
    all.as_array_mut().unwrap().push(stored);
    let (store, base) = Store::start(all);
    let (mut c, mut rx) = modern_client(&base, "default");
    open(&mut c, &mut rx, "a", 1);
    let last = c.chat.rows.last().unwrap();
    assert_eq!(
        (last.role, last.text.as_str()),
        ("system", "Deploy finished")
    );
    let event = json!({"plugin_id": "deploys", "card_id": "c1", "text": "Deploy finished"});
    push(&mut c, 7, "plugin.card", event);
    settle(&mut c);
    let cards = texts(&c)
        .iter()
        .filter(|t| **t == "Deploy finished")
        .count();
    assert_eq!(cards, 1, "{:?}", texts(&c));
    assert_eq!(store.hits(), 1);
}
