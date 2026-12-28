//! Regression tests for pixel-scroll anchoring across folded runs, giant messages, and prepends.
use super::*;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::refetch_tests::harness::drain_rpcs;
use gpui::{InputEvent, Modifiers, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc::Receiver;
use std::time::Duration;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::Client;
use wings_ui::{scale::design, work};

type Responder = Box<dyn FnOnce(&[u8])>;

struct Pending {
    respond: Responder,
    limit: usize,
    before: Option<usize>,
    frame: usize,
}

struct PagingServer {
    listener: TcpListener,
    rows: Vec<Value>,
    split_over_limit: Option<usize>,
    cap_older: Option<usize>,
    wake: Option<Receiver<()>>,
    delivered: usize,
    oversize_rejects: usize,
}

impl PagingServer {
    fn new(rows: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            listener,
            rows,
            split_over_limit: None,
            cap_older: None,
            wake: None,
            delivered: 0,
            oversize_rejects: 0,
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.listener.local_addr().unwrap())
    }

    fn poll(&mut self, c: &mut Client) {
        if c.history.is_loading() && self.wake.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            c.poll_history(move || {
                let _ = tx.send(());
            });
            self.wake = Some(rx);
        } else {
            c.poll_history(|| {});
        }
    }

    fn accept(&self, frame: usize) -> Option<Pending> {
        let (socket, _) = self.listener.accept().ok()?;
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut head = String::new();
        reader.read_line(&mut head).ok()?;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }
        let target = head.split_whitespace().nth(1).unwrap_or("");
        if !target.starts_with("/api/sessions/fling/messages") {
            let mut s = socket;
            let _ = write!(
                s,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
            return None;
        }
        let mut limit = 120usize;
        let mut before = None;
        for pair in target.split_once('?').map_or("", |x| x.1).split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "limit" {
                    limit = v.parse().unwrap_or(limit);
                } else if k == "before_cursor" {
                    before = v.strip_prefix("idx-").and_then(|s| s.parse().ok());
                }
            }
        }
        let mut socket = socket;
        Some(Pending {
            respond: Box::new(move |bytes: &[u8]| {
                let _ = socket.write_all(bytes);
                let _ = socket.flush();
            }),
            limit,
            before,
            frame,
        })
    }

    fn serve(&mut self, req: Pending, c: &mut Client) -> bool {
        let end = req.before.unwrap_or(self.rows.len()).min(self.rows.len());
        let older = req.before.is_some();
        let want = if older {
            self.cap_older.map_or(req.limit, |cap| req.limit.min(cap))
        } else {
            req.limit
        };
        let start = end.saturating_sub(want);
        let slice = &self.rows[start..end];
        let mut body = json!({
            "session_id": "fling",
            "profile": "default",
            "messages": slice,
            "pagination": {
                "order": "latest",
                "limit": req.limit,
                "returned": slice.len(),
                "has_more": start > 0,
                "next_cursor": (start > 0).then(|| format!("idx-{start}")),
            }
        })
        .to_string();
        let oversized = older
            && self.split_over_limit.is_some_and(|lim| req.limit > lim)
            && body.len() <= 1_048_576;
        if oversized {
            body.push_str(&" ".repeat(1_200_000 - body.len()));
            self.oversize_rejects += 1;
        }
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        (req.respond)(reply.as_bytes());
        if let Some(rx) = self.wake.take() {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
        c.poll_history(|| {});
        if !oversized {
            self.delivered += 1;
        }
        !oversized
    }

    fn serve_initial(&mut self, c: &mut Client) {
        self.poll(c);
        for _ in 0..2000 {
            if let Some(req) = self.accept(0) {
                if self.serve(req, c) {
                    return;
                }
                self.poll(c);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("timed out waiting for initial history GET");
    }
}

struct Snap {
    off_y: f32,
    max_y: f32,
    vp_h: f32,
    vis_start: usize,
    leading: f32,
    pinned: bool,
    builds: u64,
    blocks: HashMap<String, (MessageRole, f32)>,
    tops: HashMap<String, f32>,
}

fn snap(ws: &WingsWorkspace) -> Snap {
    let tr = &ws.workspace.transcript;
    let view = ws.transcript_scroll.bounds();
    let vp_h = design(view.size.height);
    let (vis_start, leading) = ws
        .transcript_follow
        .window_metrics
        .active()
        .and_then(|m| m.last_slice())
        .map_or((0, 0.0), |s| (s.visible_start, s.leading));
    let mut blocks = HashMap::new();
    for (id, text, b) in tr.selection.debug_block_bounds() {
        let Some(msg) = tr.messages.get(id.msg_idx) else {
            continue;
        };
        let top = design(b.top() - view.top());
        let bot = design(b.bottom() - view.top());
        if bot > -40.0 && top < vp_h + 40.0 {
            let prefix: String = text.chars().take(28).collect();
            let key = format!("{}#{prefix}", msg.id);
            blocks
                .entry(key)
                .and_modify(|e: &mut (MessageRole, f32)| e.1 = e.1.max(top))
                .or_insert((msg.role, top));
        }
    }
    let mt = tr.message_tops.borrow();
    let tops = tr
        .messages
        .iter()
        .filter_map(|m| mt.get(&m.id).map(|y| (m.id.clone(), y)))
        .collect();
    Snap {
        off_y: design(ws.transcript_scroll.offset().y),
        max_y: design(ws.transcript_scroll.max_offset().y),
        vp_h,
        vis_start,
        leading,
        pinned: ws.transcript_follow.is_pinned(),
        builds: work::so_far().window_builds,
        blocks,
        tops,
    }
}

fn mount(cx: &mut TestAppContext, rows: Vec<Value>) -> (VisualTestContext, PagingServer) {
    install_test_guards();
    let total = rows.len();
    let mut srv = PagingServer::new(rows);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: srv.url(),
        profile: "default".into(),
        token: "test-token".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Notification {
        method: "event".into(),
        params: json!({"type":"gateway.ready","payload":{
            "session_authority":true,"resumed_handshake":true
        }}),
    });
    c.event(Event::Connected);
    c.list_settled = true;
    c.resume_last_session = Some(false);
    drain_rpcs(&mut rx);
    c.open_session_in_place("fling");
    let (id, _, _) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "session.resume")
        .unwrap();
    c.event(Event::Result {
        id,
        result: Ok(json!({
            "session_id": "rt:fling",
            "stored_session_id": "fling",
            "profile": "default",
            "subscription_id": "sub",
            "replay_epoch": "ep",
            "last_sequence": 1,
            "revision": 1,
            "execution_generation": 1,
            "message_count": total,
            "messages": [],
            "messages_omitted": true,
            "running": false
        })),
    });
    srv.serve_initial(&mut c);
    let (w, mut v) = open_ws(
        crate::LoadedWorkspace::empty(None),
        ConnectionMode::Connected,
        (1280.0, 800.0),
        cx,
    );
    cx.simulate_window_scale_factor_change(w.into(), 2.0);
    w.update(&mut v, |ws, window, cx| {
        cx.set_global(Pcg(c));
        window.activate_window();
        ws.project_client_now(cx);
        cx.notify();
    })
    .unwrap();
    for _ in 0..4 {
        v.update(|win, app| win.draw(app).clear(app));
        v.run_until_parked();
    }
    (v, srv)
}

fn step(v: &mut VisualTestContext, dy: f32, phase: Option<TouchPhase>) -> Snap {
    let out = v.update(|win, app| {
        let ws = win.root::<WingsWorkspace>().flatten().unwrap();
        if let Some(touch_phase) = phase {
            let ev = ScrollEvent {
                position: ws.read(app).transcript_scroll.bounds().center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
                modifiers: Modifiers::default(),
                touch_phase,
                source: ScrollSource::Pointer,
            };
            win.dispatch_event(ev.to_platform_input(), app);
        }
        win.draw(app).clear(app);
        snap(ws.read(app))
    });
    v.run_until_parked();
    out
}

fn deliver(v: &mut VisualTestContext, srv: &mut PagingServer, req: Pending) -> bool {
    v.update(|win, app| {
        let ok = srv.serve(req, &mut app.global_mut::<Pcg>().0);
        if ok {
            let ws = win.root::<WingsWorkspace>().flatten().unwrap();
            ws.update(app, |ws, cx| {
                ws.project_client_now(cx);
                crate::workspace::cached_panes::redraw_after_event(ws, cx);
            });
        }
        ok
    })
}

fn assert_follows(label: &str, f: usize, dy: f32, prev: &Snap, cur: &Snap) {
    assert!(
        !(!prev.pinned && cur.pinned && dy >= 0.0 && cur.off_y > -cur.max_y + 20.0),
        "{label} f={f}: unexpected repin while scrolling up"
    );
    let clamped_top = cur.off_y >= -1.01 && dy > 0.0 && cur.vis_start == 0 && cur.leading <= 0.5;
    let check = |kind: &str, key: &str, moved: f32| {
        if dy > 0.0 {
            assert!(
                moved >= -1.0,
                "{label} f={f} {kind} {key}: reversed moved={moved:.1} for dy={dy:.1} off={:.1}->{:.1}",
                prev.off_y,
                cur.off_y
            );
        }
        if clamped_top {
            assert!(
                moved <= dy + 1.0,
                "{label} f={f} {kind} {key}: overshot at top moved={moved:.1} for dy={dy:.1}"
            );
        } else {
            assert!(
                (moved - dy).abs() <= 1.0,
                "{label} f={f} {kind} {key}: drift moved={moved:.1} expected={dy:.1} off={:.1}->{:.1}",
                prev.off_y,
                cur.off_y
            );
        }
    };
    for (id, &py) in &prev.tops {
        if (5.0..=prev.vp_h - 5.0).contains(&py)
            && let Some(&cy) = cur.tops.get(id)
        {
            check("top", id, cy - py);
        }
    }
    for (key, &(role, py)) in &prev.blocks {
        if !(2.0..=prev.vp_h - 5.0).contains(&py) {
            continue;
        }
        let msg_id = key.split('#').next().unwrap_or("");
        if role == MessageRole::User && prev.tops.get(msg_id).copied().unwrap_or(0.0) <= 2.0 {
            continue;
        }
        if let Some(&(_, cy)) = cur.blocks.get(key) {
            if role == MessageRole::User && cur.tops.get(msg_id).copied().unwrap_or(0.0) <= 2.0 {
                continue;
            }
            check("block", key, cy - py);
        }
    }
}

fn push_tool_run(rows: &mut Vec<Value>, id: &mut usize, tag: &str, steps: usize) {
    for k in 0..steps {
        let cid = format!("tc-{tag}-{k}");
        rows.push(json!({
            "id": *id,
            "role": "assistant",
            "content": format!("Note {tag}-{k} inspecting step {k}."),
            "tool_calls": [{"id": cid, "type": "function", "function": {"name": "terminal", "arguments": "{\"cmd\":\"ls\"}"}}],
            "timestamp": *id as f64,
        }));
        *id += 1;
        rows.push(json!({
            "id": *id,
            "role": "tool",
            "tool_name": "terminal",
            "tool_call_id": cid,
            "content": format!("ok {tag}-{k}"),
            "timestamp": *id as f64,
        }));
        *id += 1;
    }
}

fn paragraphs(tag: &str, count: usize) -> String {
    (0..count)
        .map(|i| format!("{tag}-P{i:03} alpha beta gamma delta epsilon zeta.\n\n"))
        .collect()
}

fn uneven_folded_chat() -> Vec<Value> {
    let mut rows = Vec::new();
    let mut id = 1usize;
    rows.push(json!({"id": id, "role": "user", "content": "Start deep task.", "timestamp": 1.0}));
    id += 1;
    // Older turns separated by system completion notices (no user prompt) + folded tool runs.
    for turn in 0..4 {
        push_tool_run(&mut rows, &mut id, &format!("old{turn}"), 14);
        rows.push(json!({
            "id": id,
            "role": "assistant",
            "content": paragraphs(&format!("OA{turn}"), 6),
            "timestamp": id as f64,
        }));
        id += 1;
        rows.push(json!({
            "id": id,
            "role": "user",
            "display_kind": "async_delegation_complete",
            "display_metadata": {"display_text": "1 background agent finished", "task_count": 1},
            "content": format!("[ASYNC DELEGATION COMPLETE — t{turn}]\n") + &paragraphs(&format!("AD{turn}"), 10),
            "timestamp": id as f64,
        }));
        id += 1;
    }
    // Giant assistant reply that inflates estimated_row_height() once measured.
    rows.push(json!({
        "id": id,
        "role": "assistant",
        "content": paragraphs("GIANT", 180),
        "timestamp": id as f64,
    }));
    id += 1;
    // Newer folded turns with interim assistant prose.
    for turn in 0..3 {
        rows.push(json!({
            "id": id,
            "role": "user",
            "content": format!("Prompt {turn}: continue sweep."),
            "timestamp": id as f64,
        }));
        id += 1;
        push_tool_run(&mut rows, &mut id, &format!("new{turn}"), 12);
        rows.push(json!({
            "id": id,
            "role": "assistant",
            "content": paragraphs(&format!("NA{turn}"), 8),
            "timestamp": id as f64,
        }));
        id += 1;
    }
    rows
}

#[gpui::test]
fn upward_fling_across_folded_interim_notes_stays_locked(cx: &mut TestAppContext) {
    let (mut v, mut srv) = mount(cx, uneven_folded_chat());
    let mut prev = step(&mut v, 0.0, None);
    let mut pending: Option<Pending> = None;
    let mut frame = 1usize;
    let mut seq = 2u64;
    for fling in 0..10 {
        let mut vel = 95.0f32;
        for s in 0..24 {
            // Stream live deltas at the tail every 3rd frame to verify follow never re-pins.
            if s % 3 == 0 {
                v.update(|win, app| {
                    seq += 1;
                    app.global_mut::<Pcg>().0.event(Event::Notification {
                        method: "event".into(),
                        params: json!({
                            "type": "message.delta",
                            "session_id": "rt:fling",
                            "sequence": seq,
                            "payload": {"message_id": "live", "delta": format!(" w{fling}-{s}")}
                        }),
                    });
                    let ws = win.root::<WingsWorkspace>().flatten().unwrap();
                    ws.update(app, |ws, cx| ws.project_client_now(cx));
                });
            }
            if pending.is_none() {
                v.update(|_, app| srv.poll(&mut app.global_mut::<Pcg>().0));
                pending = srv.accept(frame);
            }
            if let Some(ref p) = pending
                && frame >= p.frame + 3
            {
                let req = pending.take().unwrap();
                let _ = deliver(&mut v, &mut srv, req);
            }
            let dy = if s == 0 { 16.0 } else { vel };
            let phase = Some(if s == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            });
            let cur = step(&mut v, dy, phase);
            assert_follows("mid-fling", frame, dy, &prev, &cur);
            prev = cur;
            frame += 1;
            vel *= 0.90;
        }
    }
    assert!(
        srv.delivered >= 2,
        "expected older pages loaded, got {}",
        srv.delivered
    );
}

#[gpui::test]
fn pushing_top_then_landing_giant_and_folded_pages_stays_locked(cx: &mut TestAppContext) {
    let (mut v, mut srv) = mount(cx, uneven_folded_chat());
    let mut prev = step(&mut v, 0.0, None);
    let mut frame = 1usize;
    for round in 0..4 {
        let mut pending: Option<Pending> = None;
        let mut pushed = 0usize;
        for s in 0..200 {
            if pending.is_none() {
                v.update(|_, app| srv.poll(&mut app.global_mut::<Pcg>().0));
                pending = srv.accept(frame);
            }
            let at_top = prev.off_y >= -0.01;
            let dy = if at_top { 65.0 } else { 240.0 };
            if at_top && pending.is_some() {
                pushed += 1;
            }
            let mut landed = false;
            if pushed == 6 {
                let req = pending.take().unwrap();
                landed = deliver(&mut v, &mut srv, req);
            }
            let send_dy = if landed && round % 2 == 0 { 0.0 } else { dy };
            let phase = (send_dy != 0.0).then_some(if s == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            });
            let cur = step(&mut v, send_dy, phase);
            assert_follows("top-push", frame, send_dy, &prev, &cur);
            prev = cur;
            frame += 1;
            if landed {
                for _ in 0..6 {
                    let cur = step(&mut v, 45.0, Some(TouchPhase::Moved));
                    assert_follows("top-after", frame, 45.0, &prev, &cur);
                    prev = cur;
                    frame += 1;
                }
                break;
            }
        }
    }
    assert!(
        srv.delivered >= 2,
        "expected older pages loaded, got {}",
        srv.delivered
    );
}

#[gpui::test]
fn all_folded_join_with_trailing_unmeasured_anchor_and_no_peel_storm(cx: &mut TestAppContext) {
    let mut rows =
        vec![json!({"id": 1, "role": "user", "content": "Run sweep.", "timestamp": 1.0})];
    let mut id = 2usize;
    push_tool_run(&mut rows, &mut id, "big", 80);
    rows.push(json!({
        "id": id,
        "role": "assistant",
        "content": paragraphs("FINAL", 45),
        "timestamp": id as f64,
    }));
    let (mut v, mut srv) = mount(cx, rows);
    let mut prev = step(&mut v, 0.0, None);
    let mut pending: Option<Pending> = None;
    let mut frame = 1usize;
    let mut max_builds = 0u64;
    for _ in 0..4 {
        let mut vel = 90.0f32;
        for s in 0..20 {
            if pending.is_none() {
                v.update(|_, app| srv.poll(&mut app.global_mut::<Pcg>().0));
                pending = srv.accept(frame);
            }
            if let Some(ref p) = pending
                && frame >= p.frame + 2
            {
                let req = pending.take().unwrap();
                let _ = deliver(&mut v, &mut srv, req);
            }
            let phase = Some(if s == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            });
            let cur = step(&mut v, vel, phase);
            max_builds = max_builds.max(cur.builds - prev.builds);
            assert_follows("all-folded", frame, vel, &prev, &cur);
            prev = cur;
            frame += 1;
            vel *= 0.91;
        }
    }
    assert!(
        srv.delivered >= 3,
        "expected all 3 pages, got {}",
        srv.delivered
    );
    assert!(max_builds <= 8, "peel cascade: max_builds={max_builds}");
}

#[gpui::test]
fn size_split_and_small_pages_stay_locked_and_uniform_control_passes(cx: &mut TestAppContext) {
    let (mut v, mut srv) = mount(cx, uneven_folded_chat());
    srv.cap_older = Some(8);
    srv.split_over_limit = Some(16);
    let mut prev = step(&mut v, 0.0, None);
    let mut frame = 1usize;
    for _ in 0..5 {
        let mut vel = 60.0f32;
        for s in 0..20 {
            v.update(|_, app| srv.poll(&mut app.global_mut::<Pcg>().0));
            if let Some(req) = srv.accept(frame) {
                let _ = deliver(&mut v, &mut srv, req);
            }
            let phase = Some(if s == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            });
            let cur = step(&mut v, vel, phase);
            assert_follows("split", frame, vel, &prev, &cur);
            prev = cur;
            frame += 1;
            vel *= 0.93;
        }
    }
    assert!(srv.oversize_rejects > 0, "expected >=1 size-split retry");
    assert!(srv.delivered >= 4, "expected split pages loaded");

    // Negative control: plain alternating user/assistant turns without folded work.
    let plain: Vec<Value> = (1..=300)
        .map(|i| {
            json!({
                "id": i,
                "role": if i % 2 == 1 { "user" } else { "assistant" },
                "content": paragraphs(&format!("U{i:03}"), 6),
                "timestamp": i as f64,
            })
        })
        .collect();
    let (mut pv, mut psrv) = mount(cx, plain);
    let mut pprev = step(&mut pv, 0.0, None);
    let mut pf = 1usize;
    for _ in 0..8 {
        for s in 0..24 {
            pv.update(|_, app| psrv.poll(&mut app.global_mut::<Pcg>().0));
            if let Some(req) = psrv.accept(pf) {
                let _ = deliver(&mut pv, &mut psrv, req);
            }
            let dy = 80.0 * 0.92f32.powi(s);
            let phase = Some(if s == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            });
            let cur = step(&mut pv, dy, phase);
            assert_follows("uniform", pf, dy, &pprev, &cur);
            pprev = cur;
            pf += 1;
        }
    }
    assert!(psrv.delivered >= 2);
}

#[gpui::test]
fn scale_change_during_folded_prepend_stays_locked(cx: &mut TestAppContext) {
    let (mut v, mut srv) = mount(cx, uneven_folded_chat());
    let handle = v.update(|win, _| win.window_handle());
    let mut prev = step(&mut v, 0.0, None);
    let mut pending: Option<Pending> = None;
    let mut frame = 1usize;
    let mut flips = 0usize;
    for _ in 0..8 {
        let mut vel = 90.0f32;
        for s in 0..24 {
            if pending.is_none() {
                v.update(|_, app| srv.poll(&mut app.global_mut::<Pcg>().0));
                pending = srv.accept(frame);
            }
            let mut flipped = false;
            if let Some(ref p) = pending
                && frame >= p.frame + 2
            {
                let req = pending.take().unwrap();
                // Flip scale right as the first folded page lands (joint), and later
                // mid-fling while estimated folded rows remain (post).
                if flips == 0 {
                    cx.simulate_window_scale_factor_change(handle, 1.0);
                    flips += 1;
                    flipped = true;
                }
                let _ = deliver(&mut v, &mut srv, req);
            } else if flips == 1 && srv.delivered >= 2 && s == 10 {
                cx.simulate_window_scale_factor_change(handle, 2.0);
                flips += 1;
                flipped = true;
            }
            let phase = Some(if s == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            });
            let cur = step(&mut v, vel, phase);
            if flipped {
                // On a DPR-flip frame, line heights snap between 0.5 px and 1.0 px grids,
                // so rows below the anchored row may shift by a few pixels while the
                // anchored row itself stays locked within 1 px and no row snaps backward.
                let anchor_ok = prev
                    .tops
                    .iter()
                    .filter(|&(_, &py)| (-400.0..=prev.vp_h - 5.0).contains(&py))
                    .filter_map(|(id, &py)| cur.tops.get(id).map(|&cy| cy - py))
                    .any(|m| (m - vel).abs() <= 1.0);
                assert!(
                    anchor_ok,
                    "dpr-fling f={frame}: no anchored row within 1 px of {vel:.1}"
                );
                for (id, &py) in &prev.tops {
                    if (5.0..=prev.vp_h - 5.0).contains(&py)
                        && let Some(&cy) = cur.tops.get(id)
                    {
                        let m = cy - py;
                        assert!(
                            m >= -1.0 && (m - vel).abs() <= 16.0,
                            "dpr-fling f={frame} {id}: m={m:.1} dy={vel:.1}"
                        );
                    }
                }
            } else {
                assert_follows("dpr-fling", frame, vel, &prev, &cur);
            }
            prev = cur;
            frame += 1;
            vel *= 0.90;
        }
    }
    assert_eq!(flips, 2);
    assert!(srv.delivered >= 2);
}

#[path = "older_gap_tests.rs"]
mod gap;
#[path = "wheel_edge_tests.rs"]
mod wheel_edge_tests;
