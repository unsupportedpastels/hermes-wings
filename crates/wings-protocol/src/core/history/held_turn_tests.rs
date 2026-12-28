//! A turn the gateway starts itself: until it settles, its assistant messages are stored as hidden
//! rows that hold the calls and thoughts of the tool rows between them. `held_turn.json` has such a
//! turn as history page and as live events, and the rows Hermes Desktop's own code makes of both
//! (`tools/gen_held_turn.mjs`).
use super::slow_load_tests::{WAIT, modern_client, omitted_resume, read_head, take_rpc};
use super::*;
use crate::api::{Command, Event};
use std::io::Write;
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;

fn fixture() -> Value {
    serde_json::from_str(include_str!("held_turn.json")).unwrap()
}

/// Serves one chat page by page and keeps every request line.
struct Store {
    base: String,
    rows: Arc<Mutex<Vec<Value>>>,
    asked: Arc<Mutex<Vec<String>>>,
    down: Arc<std::sync::atomic::AtomicBool>,
}

impl Store {
    fn start(rows: &[Value]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let store = Self {
            base: format!("http://{}", listener.local_addr().unwrap()),
            rows: Arc::new(Mutex::new(rows.to_vec())),
            asked: Arc::default(),
            down: Arc::default(),
        };
        let (rows, asked) = (Arc::clone(&store.rows), Arc::clone(&store.asked));
        let down = Arc::clone(&store.down);
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let head = read_head(&mut stream);
                let line = head.lines().next().unwrap_or_default().to_owned();
                let number = |key: &str| {
                    let rest = line.split(key).nth(1)?;
                    rest.split(['&', ' ']).next()?.parse::<usize>().ok()
                };
                let Some(limit) = number("limit=") else {
                    continue;
                };
                asked.lock().unwrap().push(line.clone());
                let all = rows.lock().unwrap();
                let end = number("before_cursor=c").unwrap_or(all.len());
                let from = end.saturating_sub(limit);
                let body = json!({
                    "session_id": "held", "profile": "default", "messages": all[from..end],
                    "pagination": {"limit": limit, "order": "latest", "returned": end - from,
                        "has_more": from > 0, "next_cursor": (from > 0).then(|| format!("c{from}"))}
                })
                .to_string();
                let status = if down.load(std::sync::atomic::Ordering::SeqCst) {
                    "503 Service Unavailable"
                } else {
                    "200 OK"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        store
    }
    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

fn settle(c: &mut Client) {
    let end = Instant::now() + WAIT;
    loop {
        c.poll_history(|| {});
        if c.reader.jobs.is_empty() && !c.history.is_loading() {
            return;
        }
        assert!(Instant::now() < end, "a read never ended");
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// The turn's prompt as `session.resume` lists it: its producer marks it as automation.
fn pending() -> Value {
    json!([{"admission_id": "adm-2", "status": "started", "automation": true}])
}

fn resume(c: &mut Client, rx: &mut UnboundedReceiver<Command>, seq: u64, count: usize) {
    let id = take_rpc(rx, "session.resume");
    let v = omitted_resume("held", seq, seq, count as u64, true, pending());
    c.event(Event::Result { id, result: Ok(v) });
    settle(c);
}

fn open(c: &mut Client, rx: &mut UnboundedReceiver<Command>, seq: u64, count: usize) {
    c.open_session_in_place("held");
    resume(c, rx, seq, count);
}

fn send(c: &mut Client, seq: u64, kind: &str, payload: &Value) {
    let sub = c.chat.subscription.clone();
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type": kind, "session_id": "rt:held", "subscription_id": sub,
            "replay_epoch": "ep-1", "seq": seq, "execution_generation": 1, "admission_id": "adm-2",
            "payload": payload}),
    });
}

fn live(c: &mut Client, events: &[Value], from: usize) {
    for (i, e) in events.iter().enumerate().skip(from) {
        send(c, 10 + i as u64, e["type"].as_str().unwrap(), &e["payload"]);
    }
}

/// What each row reads, as `held_turn.json` lists it.
fn shown(rows: &[Row]) -> Vec<Value> {
    let role = |r: &Row| match r.role {
        "assistant" => "text",
        "reasoning" => "thought",
        role => role,
    };
    let read = |r: &Row| match r.tool.as_ref() {
        Some(t) => {
            let args = t.args_json.as_deref().unwrap_or("null");
            let args: Value = serde_json::from_str(args).unwrap();
            let title = tool_title::tool_title_with_args(
                &t.name,
                Some(&args),
                &t.context,
                !r.streaming && t.result_json.is_some(),
            );
            let time = t
                .duration_ms
                .map(|ms| tool_title::format_duration_seconds(ms as f64 / 1000.));
            json!(["tool", title.title, time.unwrap_or_default()])
        }
        None => json!([role(r), r.text]),
    };
    rows.iter().map(read).collect()
}

fn list(v: &Value) -> Vec<Value> {
    v.as_array().unwrap().clone()
}

#[test]
fn chat_opened_during_a_held_turn_shows_its_calls_and_thoughts() {
    let f = fixture();
    let store = Store::start(&list(&f["messages"]));
    let (mut c, mut rx) = modern_client(&store.base, "default");
    open(&mut c, &mut rx, 60, 29);
    assert_eq!(shown(&c.chat.rows), list(&f["stored"]));
    assert_eq!(store.asked(), 1, "one page brings all 19 calls");
}

#[test]
fn calls_seen_live_keep_time_and_thought_when_their_page_arrives() {
    let f = fixture();
    let (messages, events) = (list(&f["messages"]), list(&f["events"]));
    let store = Store::start(&messages[..2]);
    let (mut c, mut rx) = modern_client(&store.base, "default");
    open(&mut c, &mut rx, 1, 2);
    live(&mut c, &events, 0);
    let want: Vec<_> = list(&f["stored"])[..3]
        .iter()
        .cloned()
        .chain(list(&f["live"]))
        .collect();
    assert_eq!(shown(&c.chat.rows), want);
    // The gateway cannot replay the gap: the rows come back as a page of hidden messages.
    *store.rows.lock().unwrap() = messages;
    let (before, timed) = (store.asked(), thoughts(&c));
    reconnect(&mut c, &mut rx, 29);
    assert_eq!(shown(&c.chat.rows), want);
    assert_eq!((timed, thoughts(&c)), (5, 5), "thoughts keep their time");
    assert_eq!(store.asked() - before, 1);
}

fn thoughts(c: &Client) -> usize {
    let timed = |r: &&Row| r.role == "reasoning" && r.duration_ms.is_some();
    c.chat.rows.iter().filter(timed).count()
}

/// `n` calls, one per hidden message, as page and as events.
fn long_turn(n: usize) -> (Vec<Value>, Vec<Value>) {
    let f = fixture();
    let mut messages = list(&f["messages"])[..3].to_vec();
    let mut events = list(&f["events"])[..1].to_vec();
    for i in 0..n {
        let (id, args) = (
            format!("c{i}"),
            json!({"path": format!("/srv/demo/f{i}.rs")}),
        );
        let row = 100 + 2 * i;
        messages.push(json!({"id": row, "role": "assistant", "content": "", "display_kind": "hidden",
            "tool_calls": [{"id": id, "function": {"name": "read_file", "arguments": args.to_string()}}]}));
        messages.push(
            json!({"id": row + 1, "role": "tool", "tool_name": "read_file",
            "tool_call_id": id, "content": "{\"content\":\"1|x\"}"}),
        );
        let call = json!({"tool_id": id, "name": "read_file", "context": format!("f{i}.rs"), "args": args});
        let mut done = call.clone();
        done["result"] = "{\"content\":\"1|x\"}".into();
        done["duration_s"] = json!(0.05);
        events.push(json!({"type": "tool.start", "payload": call}));
        events.push(json!({"type": "tool.complete", "payload": done}));
    }
    (messages, events)
}

fn reconnect(c: &mut Client, rx: &mut UnboundedReceiver<Command>, count: usize) {
    c.event(Event::Disconnected("Gateway stopped responding".into()));
    c.reconnect();
    c.event(Event::Connecting("again".into()));
    c.event(Event::Connected);
    let id = take_rpc(rx, "session.events.since");
    let gap = json!({"events": [], "snapshot_required": true, "replay_epoch": "ep-1"});
    c.event(Event::Result {
        id,
        result: Ok(gap),
    });
    resume(c, rx, 5_000, count);
}

#[test]
fn a_page_of_a_live_turn_takes_nothing_from_its_rows() {
    for n in [1, 19] {
        let (messages, events) = long_turn(n);
        let store = Store::start(&messages[..2]);
        let (mut c, mut rx) = modern_client(&store.base, "default");
        open(&mut c, &mut rx, 1, 2);
        live(&mut c, &events, 0);
        let want = shown(&c.chat.rows);
        assert_eq!(
            (want.len(), &want[3]),
            (n + 3, &json!(["tool", "Read f0.rs", "50ms"]))
        );
        let keys = keys(&c);

        let count = messages.len();
        *store.rows.lock().unwrap() = messages;
        let before = store.asked();
        reconnect(&mut c, &mut rx, count);
        assert_eq!(shown(&c.chat.rows), want, "{n} calls");
        assert_eq!(self::keys(&c), keys, "{n} calls: no row is a new one");
        assert!(store.asked() - before <= 2);
    }
}

#[test]
fn a_page_that_starts_inside_a_long_live_turn_doubles_no_row() {
    for hidden in [true, false] {
        let (mut messages, events) = long_turn(300);
        for m in messages[3..].iter_mut().filter(|_| !hidden) {
            m.as_object_mut().unwrap().remove("display_kind");
        }
        let store = Store::start(&messages[..2]);
        let (mut c, mut rx) = modern_client(&store.base, "default");
        open(&mut c, &mut rx, 1, 2);
        live(&mut c, &events, 0);
        let (want, all_keys) = (shown(&c.chat.rows), keys(&c));

        let count = messages.len();
        *store.rows.lock().unwrap() = messages;
        let before = store.asked();
        reconnect(&mut c, &mut rx, count);
        assert_eq!(store.asked() - before, 2, "no request per call");
        let from = want.len() - c.chat.rows.len();
        assert!(from < want.len() - 30);
        assert_eq!(shown(&c.chat.rows), want[from..]);
        assert_eq!(keys(&c), all_keys[from..]);

        // The next call goes on below, and the older pages bring the rest once.
        let mut next = events[events.len() - 2].clone();
        next["payload"]["tool_id"] = "next".into();
        send(&mut c, 5_001, "tool.start", &next["payload"]);
        for _ in 0..20 {
            let (view, binding) = (c.view_id, c.binding);
            c.history_click(view, binding);
            settle(&mut c);
        }
        let titles = |rows: &[Value]| rows.iter().map(|r| r[1].clone()).collect::<Vec<_>>();
        let mut want = titles(&want);
        want.push("Reading f299.rs".into());
        assert_eq!(titles(&shown(&c.chat.rows)), want, "hidden: {hidden}");
    }
}

fn keys(c: &Client) -> Vec<u64> {
    c.chat.rows.iter().map(|r| r.key).collect()
}

#[test]
fn a_failed_page_leaves_a_chat_that_fills_in_on_retry() {
    let f = fixture();
    let store = Store::start(&list(&f["messages"]));
    let (mut c, mut rx) = modern_client(&store.base, "default");
    store.down.store(true, std::sync::atomic::Ordering::SeqCst);
    open(&mut c, &mut rx, 60, 29);
    assert!(c.chat.rows.is_empty() && c.history.failed.is_some());
    store.down.store(false, std::sync::atomic::Ordering::SeqCst);
    let (view, binding) = (c.view_id, c.binding);
    c.history_click(view, binding);
    settle(&mut c);
    assert_eq!(shown(&c.chat.rows), list(&f["stored"]));
}

#[test]
fn a_held_turn_keeps_its_rows_when_it_ends_and_its_messages_are_shown() {
    let f = fixture();
    let mut messages = list(&f["messages"]);
    let store = Store::start(&messages);
    let (mut c, mut rx) = modern_client(&store.base, "default");
    open(&mut c, &mut rx, 60, 29);
    let keys = keys(&c);
    for m in &mut messages {
        m.as_object_mut()
            .unwrap()
            .retain(|k, v| k != "display_kind" || v != "hidden");
    }
    messages.push(json!({"id": 30, "role": "assistant", "content": "The review holds."}));
    *store.rows.lock().unwrap() = messages;
    let done = json!({"text": "The review holds.", "turn_id": "turn-2", "status": "complete"});
    send(&mut c, 61, "message.complete", &done);
    settle(&mut c);
    let work: Vec<_> = shown(&c.chat.rows)
        .into_iter()
        .filter(|r| r[0] != "text")
        .collect();
    let want: Vec<_> = list(&f["stored"])
        .into_iter()
        .filter(|r| r[0] != "text")
        .collect();
    assert_eq!(work, want);
    assert_eq!(c.chat.rows.last().unwrap().text, "The review holds.");
    let now = self::keys(&c);
    assert!(keys.iter().all(|k| now.contains(k)), "{keys:?} {now:?}");
}

#[test]
fn a_call_joined_while_it_runs_gets_one_full_row_from_its_live_result() {
    let f = fixture();
    let (messages, events) = (list(&f["messages"]), list(&f["events"]));
    let last = messages.len() - 1;
    let store = Store::start(&messages[..last]);
    let (mut c, mut rx) = modern_client(&store.base, "default");
    open(&mut c, &mut rx, 60, last);
    let before = keys(&c);
    let done = &events[events.len() - 1]["payload"];
    send(&mut c, 61, "tool.complete", done);
    assert_eq!(keys(&c)[..before.len()], before);
    let rows = shown(&c.chat.rows);
    assert_eq!(rows.len(), list(&f["stored"]).len());
    assert_eq!(rows.last(), list(&f["live"]).last());
    assert_eq!(store.asked(), 1);
}

/// Calls `gone` of a long turn finished while the connection was down, the first of them already
/// running, with a thought before each later one.
fn missed(messages: &mut [Value], gone: std::ops::Range<usize>) {
    for i in gone.rev() {
        let row = 3 + 2 * i;
        messages[row]["reasoning"] = json!(format!("Thought {i}."));
        messages[row]["reasoning_content"] = json!(format!("Thought {i}."));
    }
}

#[test]
fn a_gap_in_a_long_live_turn_is_filled_in_its_place() {
    for (hidden, after) in [(true, 0), (false, 0), (true, 4), (false, 4)] {
        let n = 300;
        let gone = n - after - 10..n - after;
        let (mut messages, events) = long_turn(n);
        missed(&mut messages, gone.start + 1..gone.end);
        for m in messages[3..].iter_mut().filter(|_| !hidden) {
            m.as_object_mut().unwrap().remove("display_kind");
        }
        let store = Store::start(&messages[..2]);
        let (mut c, mut rx) = modern_client(&store.base, "default");
        open(&mut c, &mut rx, 1, 2);
        // Up to the start of the first missed call.
        live(&mut c, &events[..2 + 2 * gone.start], 0);
        let seen = keys(&c);

        let count = messages.len();
        *store.rows.lock().unwrap() = messages;
        c.event(Event::Disconnected("Gateway stopped responding".into()));
        c.reconnect();
        c.event(Event::Connecting("again".into()));
        c.event(Event::Connected);
        let id = take_rpc(&mut rx, "session.events.since");
        let gap = json!({"events": [], "snapshot_required": true, "replay_epoch": "ep-1"});
        c.event(Event::Result {
            id,
            result: Ok(gap),
        });
        let id = take_rpc(&mut rx, "session.resume");
        let v = omitted_resume("held", 5_000, 5_000, count as u64, true, pending());
        c.event(Event::Result { id, result: Ok(v) });
        // The turn goes on before its page is there.
        for (i, e) in events[1 + 2 * gone.end..].iter().enumerate() {
            send(
                &mut c,
                5_001 + i as u64,
                e["type"].as_str().unwrap(),
                &e["payload"],
            );
        }
        settle(&mut c);

        let mut want = Vec::new();
        for i in 0..n {
            if gone.contains(&i) && i > gone.start {
                want.push(json!(format!("Thought {i}.")));
            }
            want.push(json!(format!("Read f{i}.rs")));
        }
        let rows = shown(&c.chat.rows);
        let read: Vec<_> = rows.iter().skip(3).map(|r| r[1].clone()).collect();
        assert_eq!(read, want, "hidden: {hidden}, then {after} calls live");
        assert_eq!(keys(&c)[..seen.len()], seen, "no row is a new one");
        // The end of the turn changes nothing above it.
        let done = json!({"text": "All read.", "turn_id": "turn-2", "status": "complete"});
        let before = keys(&c);
        send(&mut c, 6_000, "message.complete", &done);
        settle(&mut c);
        assert_eq!(keys(&c)[..before.len()], before);
        assert_eq!(c.chat.rows.last().unwrap().text, "All read.");
        assert_eq!(c.chat.rows.len(), before.len() + 1);
    }
}
