//! Synthetic large-chat regression test matching the reported 3,269-message shape
//! (1,577 tool results, 1,300 replies, 392 prompts, 2,976 pre-compaction, ~16.5 MB corpus,
//! 263 KB tool-call arguments, 94 KB assistant reply, `ws_orphan_reap`, pinned, child chat).
//!
//! Asserts deterministic request and write counts (no flaky wall-clock assertions) and prints
//! median/worst main-thread durations across 3 runs plus Linux RSS delta for inspection.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui::{VisualTestContext, point, px};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::{Client, Session};
use wings_transcript::model::TranscriptAction;

use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

const TOTAL_MESSAGES: usize = 3_269;
const TOOL_RESULTS: usize = 1_577;
const REPLIES: usize = 1_300;
const PROMPTS: usize = 392;
const COMPACTED_BEFORE: usize = 2_976;
const BIG_ARGS_BYTES: usize = 263 * 1024;
const BIG_REPLY_BYTES: usize = 94 * 1024;
const PREVIEW_CHARS: usize = 2_048;

struct SyntheticCorpus {
    rows: Vec<Value>,
    big_tool_row_id: u64,
    total_bytes: usize,
}

fn build_corpus() -> SyntheticCorpus {
    assert_eq!(TOOL_RESULTS + REPLIES + PROMPTS, TOTAL_MESSAGES);
    // Distribute roles evenly across 1..=TOTAL_MESSAGES, ending with the newest big rows
    // inside the final 120-row tail window.
    let (mut rem_u, mut rem_a, mut rem_t) = (PROMPTS - 1, REPLIES - 2, TOOL_RESULTS - 1);
    let mut rows = Vec::with_capacity(TOTAL_MESSAGES);
    let pad_tool = "x".repeat(4_800);
    let pad_reply = "y".repeat(4_800);
    let pad_user = "z".repeat(4_800);
    let mut total_bytes = 0usize;
    let mut next_id = 1u64;

    while next_id as usize <= TOTAL_MESSAGES - 4 {
        let compacted = (next_id as usize) <= COMPACTED_BEFORE;
        let pick = if rem_t >= rem_a && rem_t >= rem_u && rem_t > 0 {
            rem_t -= 1;
            json!({"id": next_id, "session_id": "big-chat", "role": "tool",
                   "tool_name": "terminal", "tool_call_id": format!("tc-{next_id}"),
                   "content": pad_tool, "compacted": compacted})
        } else if rem_a >= rem_u && rem_a > 0 {
            rem_a -= 1;
            json!({"id": next_id, "session_id": "big-chat", "role": "assistant",
                   "content": pad_reply, "compacted": compacted})
        } else {
            rem_u -= 1;
            json!({"id": next_id, "session_id": "big-chat", "role": "user",
                   "content": pad_user, "compacted": compacted})
        };
        total_bytes += pick.to_string().len();
        rows.push(pick);
        next_id += 1;
    }
    assert_eq!((rem_u, rem_a, rem_t), (0, 0, 0));

    // Final 4 rows in the tail: prompt, assistant with 263 KB tool-call args,
    // big tool result (previewed to 2048 chars on list, full on detail), 94 KB reply.
    let big_args = "a".repeat(BIG_ARGS_BYTES);
    let big_tool_out = "o".repeat(180 * 1024);
    let big_reply = "word ".repeat(BIG_REPLY_BYTES / 5);
    let r_user = json!({"id": next_id, "session_id": "big-chat", "role": "user",
                        "content": "Summarize the full build log."});
    let r_call = json!({"id": next_id + 1, "session_id": "big-chat", "role": "assistant",
                        "content": "", "tool_calls": [{"id": "tc-big", "function": {
                            "name": "write_file", "arguments": {"path": "out.txt", "content": big_args}}}]});
    let big_tool_row_id = next_id + 2;
    let r_tool = json!({"id": big_tool_row_id, "session_id": "big-chat", "role": "tool",
                        "tool_name": "write_file", "tool_call_id": "tc-big",
                        "content": big_tool_out});
    let r_reply = json!({"id": next_id + 3, "session_id": "big-chat", "role": "assistant",
                         "content": big_reply});
    for r in [r_user, r_call, r_tool, r_reply] {
        total_bytes += r.to_string().len();
        rows.push(r);
    }
    assert_eq!(rows.len(), TOTAL_MESSAGES);
    SyntheticCorpus {
        rows,
        big_tool_row_id,
        total_bytes,
    }
}

fn preview_row(row: &Value) -> Value {
    let mut out = row.clone();
    if out["role"] == "tool"
        && let Some(s) = out["content"].as_str()
        && s.len() > PREVIEW_CHARS
    {
        out["content"] = json!(&s[..PREVIEW_CHARS]);
        out["content_truncated"] = json!(true);
    }
    out
}

fn parse_query_usize(req_line: &str, key: &str, default: usize) -> usize {
    let needle = format!("{key}=");
    req_line
        .split_whitespace()
        .nth(1)
        .and_then(|u| u.split_once('?').map(|(_, q)| q))
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix(&needle)))
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct MockServer {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn start_server(corpus: Arc<SyntheticCorpus>) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reqs_bg = Arc::clone(&requests);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..n]);
            let first = head.lines().next().unwrap_or("").to_owned();
            let target = first.split_whitespace().nth(1).unwrap_or("");
            let path = target.split('?').next().unwrap_or("");
            if path.starts_with("/api/sessions/big-chat/messages") {
                reqs_bg.lock().unwrap().push(target.to_owned());
            }
            let detail_prefix = "/api/sessions/big-chat/messages/";
            let body = if path == "/api/profiles/sessions" {
                json!({"sessions": [], "total": 0}).to_string()
            } else if let Some(raw_id) = path.strip_prefix(detail_prefix)
                && let Ok(row_id) = raw_id.parse::<u64>()
                && let Some(row) = corpus.rows.iter().find(|r| r["id"] == row_id)
            {
                json!({"session_id": "big-chat", "profile": "default", "message": row}).to_string()
            } else if path == "/api/sessions/big-chat/messages" {
                let limit = parse_query_usize(&first, "limit", 120);
                let slice: Vec<Value> = corpus
                    .rows
                    .iter()
                    .rev()
                    .take(limit)
                    .rev()
                    .map(preview_row)
                    .collect();
                json!({
                    "session_id": "big-chat",
                    "profile": "default",
                    "messages": slice,
                    "pagination": {
                        "limit": limit,
                        "order": "latest",
                        "returned": slice.len(),
                        "has_more": slice.len() < corpus.rows.len(),
                        "next_cursor": "cursor-older-1"
                    }
                })
                .to_string()
            } else {
                json!({}).to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        }
    });
    MockServer {
        url,
        requests,
        stop,
        handle: Some(handle),
    }
}

fn rss_kib() -> Option<u64> {
    let raw = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = raw.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4)
}

fn median_worst(mut xs: Vec<f64>) -> (f64, f64) {
    xs.sort_by(f64::total_cmp);
    (xs[xs.len() / 2], *xs.last().unwrap_or(&0.0))
}

fn wait_history(client: &mut Client) -> f64 {
    let (tx, rx) = mpsc::channel();
    client.poll_history(move || {
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(15)).expect("history");
    let t0 = Instant::now();
    client.poll_history(|| {});
    t0.elapsed().as_secs_f64() * 1_000.0
}

#[gpui::test]
fn large_chat_opens_only_tail_120_without_auto_older_reads(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let corpus = Arc::new(build_corpus());
    let server = start_server(Arc::clone(&corpus));
    let rss_before = rss_kib();
    let (mut apply_ms, mut project_ms, mut draw_ms, mut scroll_ms, mut expand_ms) =
        (vec![], vec![], vec![], vec![], vec![]);

    for run in 0..3 {
        server.requests.lock().unwrap().clear();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: server.url.clone(),
            token: "synthetic".into(),
            profile: "default".into(),
            oauth: false,
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Notification {
            method: "event".into(),
            params: json!({"type": "gateway.ready", "payload": {"session_authority": true, "resumed_handshake": true}}),
        });
        client.event(Event::Connected);
        client.list_settled = true;
        client.resume_last_session = Some(false);
        client.sessions = vec![
            Session {
                id: "big-chat".into(),
                title: "Big".into(),
                detail: String::new(),
                active_at: 2.0,
                busy: false,
            },
            Session {
                id: "other-chat".into(),
                title: "Other".into(),
                detail: String::new(),
                active_at: 1.0,
                busy: false,
            },
        ];
        while rx.try_recv().is_ok() {}

        client.open_session("big-chat");
        let mut resume_id = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, params } = cmd
                && method == "session.resume"
            {
                assert_eq!(params["omit_messages"], json!(true));
                resume_id = Some(id);
            }
        }
        client.event(Event::Result {
            id: resume_id.expect("session.resume"),
            result: Ok(json!({
                "session_id": "big-chat",
                "stored_session_id": "big-chat",
                "parent_session_id": "parent-0",
                "pinned": true,
                "end_reason": "ws_orphan_reap",
                "messages": [],
                "message_count": TOTAL_MESSAGES,
                "messages_omitted": true,
                "subscription_id": "sub-1",
                "running": false,
                "replay_epoch": "e1",
                "last_sequence": 1
            })),
        });
        apply_ms.push(wait_history(&mut client));
        let loaded_rows = client.rows().len();
        assert!((1..=30).contains(&loaded_rows), "loaded_rows={loaded_rows}");

        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let w1 = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        });
        let _w2 = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts.clone(),
                cx,
            )
        });

        let t_proj = Instant::now();
        w1.update(cx, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        project_ms.push(t_proj.elapsed().as_secs_f64() * 1_000.0);

        let mut vcx = VisualTestContext::from_window(w1.into(), cx);
        let t_draw = Instant::now();
        w1.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
        vcx.refresh().unwrap();
        draw_ms.push(t_draw.elapsed().as_secs_f64() * 1_000.0);

        // Actual scroll-up redraw (400 px above bottom, after first draw completed;
        // GPUI ScrollHandle uses 0 at top and -max_offset.y at bottom).
        let t_scroll = Instant::now();
        w1.update(&mut vcx, |ws, _, cx| {
            let max_y = ws.transcript_scroll.max_offset().y;
            let y = (-max_y + px(400.0)).min(px(0.0));
            ws.transcript_scroll.set_offset(point(px(0.0), y));
            cx.notify();
        })
        .unwrap();
        vcx.refresh().unwrap();
        scroll_ms.push(t_scroll.elapsed().as_secs_f64() * 1_000.0);

        // Before clicking expand: exactly 1 tail page (FIRST_PAGE=30),
        // 0 before_cursor reads.
        let reqs_open = server.requests.lock().unwrap().clone();
        assert_eq!(reqs_open.len(), 1, "run {run}: {reqs_open:?}");
        assert!(reqs_open[0].contains("limit=30"), "reqs_open={reqs_open:?}");
        assert!(!reqs_open[0].contains("before_cursor"));
        assert!(
            !reqs_open.iter().any(|r| r.contains("before_cursor")),
            "unexpected auto-read of older rows: {reqs_open:?}"
        );

        // Expand the big tool call (fetches Kind::Detail for the 180 KB tool result).
        let expanded_ms = vcx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            let row = c
                .rows()
                .iter()
                .find(|r| r.tool.as_ref().is_some_and(|t| t.tool_call_id == "tc-big"))
                .expect("tc-big row")
                .snapshot()
                .clone();
            let view = c.view_id;
            c.expand_history(view, &row);
            wait_history(c)
        });
        let t_exp_draw = Instant::now();
        w1.update(&mut vcx, |ws, w, cx| {
            ws.project_client_now(cx);
            ws.handle_transcript_action_in(TranscriptAction::ToggleTool("tc-big".into()), w, cx);
        })
        .unwrap();
        vcx.refresh().unwrap();
        expand_ms.push(expanded_ms + t_exp_draw.elapsed().as_secs_f64() * 1_000.0);

        let reqs_after = server.requests.lock().unwrap().clone();
        assert_eq!(reqs_after.len(), 2, "run {run}: {reqs_after:?}");
        assert!(
            reqs_after[1].contains(&format!("/messages/{}", corpus.big_tool_row_id)),
            "run {run}: expected /messages/{}, got {reqs_after:?}",
            corpus.big_tool_row_id
        );
        let _ = w1.update(&mut vcx, |_, w, _| w.remove_window());
        let _ = _w2.update(&mut vcx, |_, w, _| w.remove_window());
    }

    let rss_after = rss_kib();
    eprintln!(
        "LARGE_CHAT_BENCH corpus_bytes={} rows={} apply_ms={:?} project_ms={:?} draw_ms={:?} scroll_ms={:?} expand_ms={:?} rss_kib={:?}->{:?}",
        corpus.total_bytes,
        TOTAL_MESSAGES,
        median_worst(apply_ms),
        median_worst(project_ms),
        median_worst(draw_ms),
        median_worst(scroll_ms),
        median_worst(expand_ms),
        rss_before,
        rss_after,
    );

    // Single-window empty-chat syncs and repeated identical saves never rewrite prefs.
    let dir = std::env::temp_dir().join(format!("wings-1win-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join(crate::prefs::PREFS_FILE_NAME);
    let before = super::TEST_WRITES.load(Ordering::Acquire);
    for _ in 0..25 {
        assert!(crate::prefs::last_chat::schedule(
            Some(&path),
            "http://a default",
            "s-1"
        ));
    }
    crate::prefs::flush_pending_saves();
    let delta = super::TEST_WRITES.load(Ordering::Acquire) - before;
    assert!(
        delta <= 1,
        "expected <=1 write for 25 identical saves, got {delta}"
    );
    // Second batch after flushing must write 0 times (unchanged-content skip).
    let before2 = super::TEST_WRITES.load(Ordering::Acquire);
    for _ in 0..25 {
        assert!(crate::prefs::last_chat::schedule(
            Some(&path),
            "http://a default",
            "s-1"
        ));
    }
    crate::prefs::flush_pending_saves();
    assert_eq!(super::TEST_WRITES.load(Ordering::Acquire) - before2, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[path = "held_turn_app_tests.rs"]
mod held_turn;
#[path = "long_turn_place_tests.rs"]
mod long_turn_place;
