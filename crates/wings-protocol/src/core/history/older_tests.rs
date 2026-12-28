//! A chat opens with its newest messages; older ones are read on demand, once each.
use super::slow_load_tests::{modern_client, omitted_resume, read_head, take_rpc};
use super::*;
use crate::api::Event;
use sha2::{Digest, Sha256};
use std::io::Write;
type Commands = tokio::sync::mpsc::UnboundedReceiver<crate::api::Command>;
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// How many messages were asked for, and before which one.
type Asked = (usize, Option<usize>);

/// A gateway holding one chat of `total` messages, and what it was asked for.
pub(super) struct Gateway {
    pub(super) base: String,
    asked: Arc<Mutex<Vec<Asked>>>,
    pub(super) down: Arc<AtomicBool>,
    pub(super) oversized: Arc<AtomicBool>,
    pub(super) heads: Arc<Mutex<Vec<String>>>,
    /// Stored messages: how many, the id of the first, and what they say.
    pub(super) stored: Arc<Mutex<(usize, usize, &'static str)>>,
    /// No reply leaves while this is held.
    pub(super) hold: Arc<Mutex<()>>,
    /// Send an `ETag`, and `304` to who has it.
    pub(super) tags: Arc<AtomicBool>,
    /// Status and body size of each reply.
    pub(super) sent: Arc<Mutex<Vec<(u16, usize)>>>,
}

fn param(head: &str, key: &str) -> Option<String> {
    let query = head.split_whitespace().nth(1)?.split_once('?')?.1;
    let found = query.split('&').find_map(|p| p.strip_prefix(key));
    found.and_then(|v| v.strip_prefix('=')).map(str::to_owned)
}

impl Gateway {
    pub(super) fn start(total: usize) -> Self {
        Self::with_padding(total, |_| 0)
    }

    pub(super) fn with_padding(total: usize, padding: fn(usize) -> usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked: Arc<Mutex<Vec<_>>> = Arc::default();
        let down = Arc::new(AtomicBool::new(false));
        let oversized = Arc::new(AtomicBool::new(false));
        let stored = Arc::new(Mutex::new((total, 1, "message")));
        let (hold, tags, sent) = (
            Arc::<Mutex<()>>::default(),
            Arc::<AtomicBool>::default(),
            Arc::<Mutex<Vec<_>>>::default(),
        );
        let (gate, tagged, replies) = (Arc::clone(&hold), Arc::clone(&tags), Arc::clone(&sent));
        let (log, off, huge, now) = (
            Arc::clone(&asked),
            Arc::clone(&down),
            Arc::clone(&oversized),
            Arc::clone(&stored),
        );
        let heads: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&heads);
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let head = read_head(&mut stream);
                seen.lock().unwrap().push(head.clone());
                // A read that was given up leaves an empty connection.
                let Some(limit) = param(&head, "limit") else {
                    continue;
                };
                let limit: usize = limit.parse().unwrap();
                let before = param(&head, "before_cursor").map(|c| c[1..].parse().unwrap());
                log.lock().unwrap().push((limit, before));
                let (total, first, says) = *now.lock().unwrap();
                let offset = param(&head, "offset")
                    .map(|v| v.parse::<usize>().unwrap())
                    .or_else(|| {
                        param(&head, "row_id").map(|v| v.parse::<usize>().unwrap() - first)
                    });
                let end =
                    offset.map_or_else(|| before.unwrap_or(total), |i| (i + limit).min(total));
                let start = offset.unwrap_or_else(|| end.saturating_sub(limit));
                let rows: Vec<Value> = (start..end)
                    .map(|n| {
                        let role = if n % 2 == 0 { "user" } else { "assistant" };
                        let mut row = json!({"id": n + first, "role": role, "content": format!("{says} {n}"), "timestamp": 1000 + n});
                        let bytes = padding(n);
                        if bytes > 0 {
                            row["codex_reasoning_items"] = Value::String("x".repeat(bytes));
                        }
                        row
                    })
                    .collect();
                let body = json!({
                    "session_id": "a", "profile": "default", "messages": rows,
                    "pagination": {"limit": limit, "order": if offset.is_some() { "oldest" } else { "latest" },
                        "returned": end - start, "offset": start, "has_older": start > 0, "has_newer": end < total,
                        "has_more": if offset.is_some() { end < total } else { start > 0 },
                        "next_cursor": (start > 0).then(|| format!("c{start}"))}
                })
                .to_string();
                drop(gate.lock().unwrap());
                if huge.load(Ordering::SeqCst) {
                    let cap = crate::http_proxy::MAX_DOWNLOAD_BODY_BYTES + 1;
                    replies.lock().unwrap().push((200, cap));
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {cap}\r\nConnection: close\r\n\r\n"
                    );
                    continue;
                }
                let tag = format!("\"{:x}\"", Sha256::digest(&body));
                let (status, body, extra) = if total == 0 {
                    (404, body, String::new())
                } else if off.load(Ordering::SeqCst) {
                    (503, body, String::new())
                } else if !tagged.load(Ordering::SeqCst) {
                    (200, body, String::new())
                } else if head
                    .to_lowercase()
                    .contains(&format!("if-none-match: {tag}"))
                {
                    (304, String::new(), format!("ETag: {tag}\r\n"))
                } else {
                    (200, body, format!("ETag: {tag}\r\n"))
                };
                replies.lock().unwrap().push((status, body.len()));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Reply\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            base,
            asked,
            down,
            oversized,
            heads,
            stored,
            hold,
            tags,
            sent,
        }
    }

    pub(super) fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }
}

pub(super) fn open(gw: &Gateway, total: u64) -> Client {
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    let mark = c.row_read_mark();
    c.note_session_rows(
        "default",
        &[json!({"id": "a", "message_count": total})],
        mark,
    );
    open_listed(&mut c, &mut rx, total);
    c
}

/// Opens the chat the gateway says has `total` messages by now.
pub(super) fn open_listed(c: &mut Client, rx: &mut Commands, total: u64) {
    c.open_session_in_place("a");
    let id = take_rpc(rx, "session.resume");
    settle(c);
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume("a", 1, 1, total, false, Value::Null)),
    });
    settle(c);
}

/// Reads until nothing is left to read.
pub(super) fn settle(c: &mut Client) {
    for _ in 0..2_000 {
        c.poll_history(|| {});
        if !c.history.is_loading() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("still loading");
}

/// Rows in order, from which message on.
pub(super) fn loaded_from(c: &Client) -> usize {
    let first: usize = c.chat.rows[0].text["message ".len()..].parse().unwrap();
    for (i, row) in c.chat.rows.iter().enumerate() {
        assert_eq!(row.text, format!("message {}", first + i));
    }
    first
}

#[test]
fn long_chat_opens_with_its_newest_messages_and_grows_on_demand() {
    let gw = Gateway::start(2_000);
    let mut c = open(&gw, 2_000);
    assert_eq!(gw.asked(), [(30, None)]);
    assert_eq!((loaded_from(&c), c.history.has_older()), (1_970, true));

    let view = c.view_id;
    assert!(c.read_older(view));
    assert!(!c.read_older(view), "one at a time");
    settle(&mut c);
    assert_eq!(gw.asked()[1..], [(120, Some(1_970))]);
    assert_eq!(loaded_from(&c), 1_850);
    c.poll_history(|| {});
    assert!(
        !c.history.is_loading(),
        "the next page waits for the reader"
    );

    assert!(c.read_whole(view));
    assert!(c.history.is_reading_whole());
    settle(&mut c);
    let rest: Vec<_> = [1_850, 1_350, 850, 350].map(|at| (500, Some(at))).into();
    assert_eq!(gw.asked()[2..], rest);
    assert_eq!((loaded_from(&c), c.chat.rows.len()), (0, 2_000));
    assert!(!c.history.has_older() && !c.read_whole(view) && !c.read_older(view));
}

#[test]
fn short_chat_is_read_once_and_whole() {
    let gw = Gateway::start(30);
    let mut c = open(&gw, 30);
    assert_eq!(gw.asked(), [(30, None)]);
    let view = c.view_id;
    assert!(!c.history.has_older() && !c.read_older(view) && !c.read_whole(view));
}

#[test]
fn failed_older_page_rests_and_leaves_the_chat_readable() {
    let gw = Gateway::start(300);
    let mut c = open(&gw, 300);
    let view = c.view_id;
    gw.down.store(true, Ordering::SeqCst);
    assert!(c.read_whole(view));
    settle(&mut c);
    let asked = gw.asked().len();
    for _ in 0..50 {
        assert!(!c.read_older(view) && !c.read_whole(view));
        c.poll_history(|| {});
    }
    assert_eq!(
        gw.asked().len(),
        asked,
        "scrolling on does not hammer the gateway"
    );
    assert_eq!((c.chat.rows.len(), c.history.has_older()), (30, true));

    gw.down.store(false, Ordering::SeqCst);
    c.history.failed_at = None;
    assert!(c.read_whole(view));
    settle(&mut c);
    assert_eq!(loaded_from(&c), 0);
}

#[test]
fn older_page_during_a_turn_leaves_the_turn_alone() {
    let gw = Gateway::start(300);
    let mut c = open(&gw, 300);
    c.chat.busy = true;
    c.history.refresh_on_settle = true;
    let view = c.view_id;
    assert!(c.read_older(view));
    settle(&mut c);
    assert_eq!(loaded_from(&c), 150);
    assert!(c.history.refresh_on_settle, "still read again when it ends");
}

#[test]
fn early_page_is_checked_only_when_the_list_does_not_vouch_for_it() {
    // Nothing was known of the chat before it was opened.
    let gw = Gateway::start(300);
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    open_listed(&mut c, &mut rx, 300);
    assert_eq!(gw.asked(), [(30, None), (1, None)]);

    // The list said 298: two messages came, perhaps after the page was read.
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    let mark = c.row_read_mark();
    c.note_session_rows("default", &[json!({"id": "a", "message_count": 298})], mark);
    open_listed(&mut c, &mut rx, 300);
    assert_eq!(gw.asked()[2..], [(30, None), (1, None)]);
}

#[test]
fn taller_window_opens_with_more_messages() {
    let gw = Gateway::start(300);
    for (height, messages) in [(600.0, 30), (1_200.0, 30), (1_600.0, 40), (9_000.0, 120)] {
        let (mut c, mut rx) = modern_client(&gw.base, "default");
        c.set_view_height(height);
        c.open_session_in_place("a");
        take_rpc(&mut rx, "session.resume");
        settle(&mut c);
        assert_eq!(gw.asked().last(), Some(&(messages, None)));
        assert_eq!(c.chat.rows.len(), messages);
    }
}

/// The newest `method` call among the sent ones.
fn sent(rx: &mut Commands, method: &str) -> Option<(u64, Value)> {
    let calls = std::iter::from_fn(|| rx.try_recv().ok());
    let mine = calls.filter_map(|c| match c {
        crate::api::Command::Rpc {
            id,
            method: m,
            params,
        } if m == method => Some((id, params)),
        _ => None,
    });
    mine.last()
}

fn open_with_commands(gw: &Gateway, total: u64) -> (Client, Commands) {
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    open_listed(&mut c, &mut rx, total);
    let _ = sent(&mut rx, "");
    (c, rx)
}

/// Compresses the chat and returns the resume that follows.
fn compress(c: &mut Client, rx: &mut Commands) -> (u64, Value) {
    let target = c.compact_action().target.unwrap();
    assert!(c.confirm_compact(&target));
    let (id, _) = sent(rx, "session.mutate").unwrap();
    c.event(Event::Result {
        id,
        result: Ok(
            json!({"operation": "compress", "session_id": "rt:a", "profile": "default",
            "message_count": 50, "revision": 2, "execution_generation": 1}),
        ),
    });
    sent(rx, "session.resume").unwrap()
}

#[test]
fn compress_reads_one_page_and_shows_only_what_is_stored_now() {
    let gw = Gateway::start(300);
    let (mut c, mut rx) = open_with_commands(&gw, 300);
    let view = c.view_id;
    assert!(c.read_older(view));
    settle(&mut c);
    assert_eq!(c.chat.rows.len(), 150);
    let before = gw.asked().len();

    // Half of the messages on screen are gone; the rest keep their ids and say something else.
    *gw.stored.lock().unwrap() = (50, 251, "kept");
    let (id, params) = compress(&mut c, &mut rx);
    assert_eq!(params["omit_messages"], true);
    c.event(Event::Result {
        id,
        result: Ok(omitted_resume("a", 2, 1, 50, false, Value::Null)),
    });
    assert_eq!(c.chat.rows.len(), 150, "never blank while it is read");
    settle(&mut c);
    assert_eq!(
        gw.asked()[before..],
        [(150, None)],
        "as much as was on screen, once"
    );
    let shown: Vec<_> = c.chat.rows.iter().map(|r| r.text.clone()).collect();
    let stored: Vec<_> = (0..50).map(|n| format!("kept {n}")).collect();
    assert_eq!(shown, stored);
    assert!(!c.history.has_older());
}

#[test]
fn compress_on_a_gateway_without_the_option_gets_the_whole_chat() {
    let gw = Gateway::start(300);
    let (mut c, mut rx) = open_with_commands(&gw, 300);
    let before = gw.asked().len();
    let (id, _) = compress(&mut c, &mut rx);
    c.event(Event::Result {
        id,
        result: Err("invalid params: omit_messages: extra fields not permitted".into()),
    });
    assert!(c.error.is_empty(), "{}", c.error);
    let (id, params) = sent(&mut rx, "session.resume").unwrap();
    assert!(params.get("omit_messages").is_none());
    let mut whole = omitted_resume("a", 2, 1, 2, false, Value::Null);
    whole["messages_omitted"] = Value::Null;
    whole["messages"] =
        json!([{"role": "user", "content": "summary"}, {"role": "assistant", "content": "ok"}]);
    c.event(Event::Result {
        id,
        result: Ok(whole),
    });
    settle(&mut c);
    let shown: Vec<_> = c.chat.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(shown, ["summary", "ok"]);
    assert_eq!(gw.asked().len(), before);
    // It is not asked with the option a second time.
    let (_, params) = compress(&mut c, &mut rx);
    assert!(params.get("omit_messages").is_none());
}

fn open_bot(c: &mut Client, rx: &mut Commands) -> (u64, Value) {
    c.agents = vec!["default".into()];
    assert!(c.start_bot("default"));
    c.poll_bot(true);
    let (id, _) = sent(rx, "session.list").unwrap();
    c.event(Event::Result {
        id,
        result: Ok(
            json!({"scope": "stored", "sessions": [{"id": "a", "session_id": "a",
            "resolved_id": "a", "root_title": "Bot Chat", "title": ""}]}),
        ),
    });
    c.poll_bot(true);
    sent(rx, "session.resume").unwrap()
}

fn bot_resume(count: u64) -> Value {
    let mut v = omitted_resume("a", 1, 1, count, false, Value::Null);
    v["session_id"] = json!("a");
    v
}

#[test]
fn bot_chat_opens_with_its_newest_messages_only() {
    let gw = Gateway::start(300);
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    let (id, params) = open_bot(&mut c, &mut rx);
    assert_eq!(params["omit_messages"], true);
    assert!(params.get("display_projection").is_none());
    c.event(Event::Result {
        id,
        result: Ok(bot_resume(300)),
    });
    c.poll_bot(true);
    settle(&mut c);
    assert_eq!(gw.asked(), [(30, None)]);
    assert_eq!((loaded_from(&c), c.history.has_older()), (270, true));
}

#[test]
fn bot_chat_opens_on_a_gateway_without_the_option() {
    let gw = Gateway::start(300);
    let (mut c, mut rx) = modern_client(&gw.base, "default");
    let (id, _) = open_bot(&mut c, &mut rx);
    c.event(Event::Result {
        id,
        result: Err("invalid params: omit_messages: extra fields not permitted".into()),
    });
    c.poll_bot(true);
    let (id, params) = sent(&mut rx, "session.resume").unwrap();
    assert_eq!(params["display_projection"], true);
    assert!(params.get("omit_messages").is_none());
    let mut whole = bot_resume(1);
    whole["messages_omitted"] = Value::Null;
    whole["messages"] = json!([{"role": "user", "content": "Hello"}]);
    c.event(Event::Result {
        id,
        result: Ok(whole),
    });
    c.poll_bot(true);
    assert_eq!((c.chat.id.as_str(), c.chat.rows.len()), ("a", 1));
    assert!(c.error.is_empty() && gw.asked().is_empty());
}

#[test]
fn many_new_messages_never_cut_the_chat_in_two() {
    let gw = Gateway::start(300);
    let mut c = open(&gw, 300);
    let view = c.view_id;
    c.read_older(view);
    settle(&mut c);
    let before = gw.asked().len();
    // Forty came elsewhere: more than a first page.
    gw.stored.lock().unwrap().0 = 340;
    c.history.prefix = c.chat.rows.len();
    c.history.request(Kind::Tail);
    settle(&mut c);
    assert_eq!(gw.asked()[before..], [(30, None), (120, None)]);
    assert_eq!((loaded_from(&c), c.chat.rows.len()), (150, 190));

    // A few came: the small page is enough and the older messages stay.
    gw.stored.lock().unwrap().0 = 345;
    c.history.prefix = c.chat.rows.len();
    c.history.request(Kind::Tail);
    settle(&mut c);
    assert_eq!(gw.asked()[before + 2..], [(30, None)]);
    assert_eq!((loaded_from(&c), c.chat.rows.len()), (150, 195));
}

#[test]
fn pages_of_very_long_messages_are_not_asked_for_too_large_twice() {
    let gw = Gateway::start(300);
    gw.stored.lock().unwrap().2 = Box::leak("long words ".repeat(1_900).into_boxed_str());
    let mut c = open(&gw, 300);
    let view = c.view_id;
    for _ in 0..3 {
        assert!(c.read_older(view));
        settle(&mut c);
    }
    let sizes: Vec<_> = gw.asked().iter().map(|(n, _)| *n).collect();
    assert_eq!(sizes, [30, 120, 60, 30, 30, 30]);
    assert_eq!(c.chat.rows.len(), 120);
}

#[test]
fn oversized_older_page_waits_for_explicit_retry() {
    let gw = Gateway::start(300);
    let mut c = open(&gw, 300);
    let (view, binding) = (c.view_id, c.binding);
    gw.oversized.store(true, Ordering::SeqCst);
    assert!(c.read_older(view));
    settle(&mut c);
    assert_eq!(c.history.error, Some(http::LARGE));
    assert_eq!(c.history.button(), Some("Retry history"));
    assert_eq!(c.history.fits, None);
    let asked = gw.asked().len();

    // Auto-triggered reads stay resting even once the retry delay has elapsed or failed_at is cleared.
    c.history.failed_at = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(10));
    assert!(!c.read_older(view));
    assert!(!c.read_whole(view));
    assert_eq!(c.history.error, Some(http::LARGE));
    assert_eq!(gw.asked().len(), asked);

    c.history.failed_at = None;
    assert!(!c.read_older(view));
    assert!(!c.read_whole(view));
    assert_eq!(c.history.error, Some(http::LARGE));
    assert_eq!(gw.asked().len(), asked);

    // An explicit retry clears the failure and loads the remaining pages.
    gw.oversized.store(false, Ordering::SeqCst);
    c.history_click(view, binding);
    assert!(c.history.loading_older());
    assert_eq!(c.history.error, None);
    settle(&mut c);
    assert_eq!(loaded_from(&c), 0);
}
