//! A reader far up in a running turn that is longer than one page keeps the place when the
//! connection drops and the gateway cannot replay what was missed.
use super::*;
use crate::workspace_actions::browser_pane::RightPaneMode;

const CALLS: usize = 300;

/// The chat's stored rows, handed out page by page.
struct Pages {
    url: String,
    rows: Arc<Mutex<Vec<Value>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Pages {
    fn start(rows: &[Value]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let pages = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            rows: Arc::new(Mutex::new(rows.to_vec())),
            asked: Arc::default(),
        };
        let (rows, asked) = (Arc::clone(&pages.rows), Arc::clone(&pages.asked));
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                let line = head.lines().next().unwrap_or_default().to_owned();
                let body = if line.contains("/sessions/big-chat/messages?") {
                    asked.lock().unwrap().push(line.clone());
                    let all = rows.lock().unwrap();
                    let limit = parse_query_usize(&line, "limit", 120);
                    let cursor = line.split("before_cursor=c").nth(1);
                    let end = cursor
                        .and_then(|r| r.split(['&', ' ']).next()?.parse().ok())
                        .unwrap_or(all.len());
                    let from = end.saturating_sub(limit);
                    json!({
                        "session_id": "big-chat", "profile": "default", "messages": all[from..end],
                        "pagination": {"limit": limit, "order": "latest", "returned": end - from,
                            "has_more": from > 0, "next_cursor": (from > 0).then(|| format!("c{from}"))}
                    })
                } else {
                    json!({})
                };
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        pages
    }
}

type Turn = (Vec<Value>, Vec<(&'static str, Value)>);

/// An earlier exchange, a prompt, and a turn of [`CALLS`] calls, as stored rows and live events.
fn turn(hidden: bool) -> Turn {
    let mut rows = vec![
        json!({"id": 1, "role": "user", "content": "Build it.", "timestamp": 1_797_900_001}),
        json!({"id": 2, "role": "assistant", "content": "Built.", "timestamp": 1_797_900_002}),
        json!({"id": 3, "role": "user", "content": "Read all.", "timestamp": 1_797_900_003}),
    ];
    let mut events = Vec::new();
    for i in 0..CALLS {
        let id = format!("c{i}");
        let args = json!({"path": format!("/srv/demo/f{i}.rs")});
        let mut call = json!({"id": 100 + 2 * i, "role": "assistant", "content": "",
            "tool_calls": [{"id": id, "function": {"name": "read_file", "arguments": args.to_string()}}]});
        if hidden {
            call["display_kind"] = json!("hidden");
        }
        rows.push(call);
        rows.push(
            json!({"id": 101 + 2 * i, "role": "tool", "tool_name": "read_file",
            "tool_call_id": id, "content": "{\"content\":\"1|x\"}"}),
        );
        let start = json!({"tool_id": id, "name": "read_file", "context": format!("f{i}.rs"), "args": args});
        let mut done = start.clone();
        done["result"] = json!("{\"content\":\"1|x\"}");
        done["duration_s"] = json!(0.05);
        events.push(("tool.start", start));
        events.push(("tool.complete", done));
    }
    (rows, events)
}

fn row_names() -> &'static [&'static str] {
    static NAMES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let name = |i| &*Box::leak(format!("tool-row-c{i}").into_boxed_str());
        (0..CALLS).map(name).collect()
    })
}

struct Rig {
    pages: Pages,
    rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
    win: gpui::WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
}

fn resume_id(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>, want: &str) -> u64 {
    let found = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|cmd| match cmd {
        Command::Rpc { id, method, .. } if method == want => Some(id),
        _ => None,
    });
    found.expect(want)
}

fn attached(seq: u64, count: usize) -> Value {
    json!({
        "session_id": "big-chat", "stored_session_id": "big-chat", "messages": [],
        "message_count": count, "messages_omitted": true, "subscription_id": "sub-1",
        "running": true, "replay_epoch": "e1", "last_sequence": seq, "live_sequence": seq,
        "execution_generation": 1,
        "pending": [{"admission_id": "adm-2", "status": "started", "text": "Read all."}]
    })
}

impl Rig {
    /// The chat has seen the whole turn live.
    fn open(cx: &mut gpui::TestAppContext, (rows, events): Turn) -> Self {
        install_test_guards();
        let pages = Pages::start(&rows[..3]);
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: pages.url.clone(),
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
        client.open_session("big-chat");
        let id = resume_id(&mut rx, "session.resume");
        client.event(Event::Result {
            id,
            result: Ok(attached(1, 3)),
        });
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.open_window(gpui::size(px(1200.0), px(700.0)), |_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(empty, ConnectionMode::Connected, opts, cx)
        });
        let v = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self { pages, rx, win, v };
        rig.settle();
        for (i, (kind, payload)) in events.into_iter().enumerate() {
            rig.send(2 + i as u64, kind, payload);
        }
        *rig.pages.rows.lock().unwrap() = rows;
        rig.settle();
        rig
    }

    fn client<R>(&mut self, act: impl FnOnce(&mut Client) -> R) -> R {
        self.v.update_global::<Pcg, _>(|g, _| act(&mut g.0))
    }

    fn send(&mut self, seq: u64, kind: &str, payload: Value) {
        self.client(|c| {
            c.event(Event::Notification {
                method: "event".into(),
                params: json!({"type": kind, "session_id": "big-chat", "subscription_id": "sub-1",
                    "replay_epoch": "e1", "seq": seq, "execution_generation": 1,
                    "admission_id": "adm-2", "payload": payload}),
            });
        });
    }

    fn frame(&mut self) {
        self.win
            .update(&mut self.v, |ws, _, cx| ws.project_client_now(cx))
            .unwrap();
        self.v.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear(cx);
        });
        self.v.run_until_parked();
    }

    /// Frames until every read has ended and been drawn.
    fn settle(&mut self) {
        let (end, mut quiet) = (Instant::now() + Duration::from_secs(15), 0);
        while quiet < 6 {
            assert!(Instant::now() < end, "a read never ended");
            let busy = self.client(|c| {
                c.poll_history(|| {});
                c.history.is_loading()
            });
            self.frame();
            quiet = if busy { 0 } else { quiet + 1 };
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The calls on screen, from the top, with their distance from it.
    fn seen(&mut self) -> Vec<(usize, f32)> {
        let view = self
            .win
            .read_with(&self.v, |ws, _| ws.transcript_scroll.bounds())
            .unwrap();
        let mut out = Vec::new();
        for (i, row) in row_names().iter().enumerate() {
            if let Some(b) = self.v.debug_bounds(row)
                && b.top() >= view.top()
                && b.bottom() <= view.bottom()
            {
                out.push((i, f32::from(b.top() - view.top())));
            }
        }
        out
    }

    /// The file of every call in the chat, in order.
    fn calls(&mut self) -> Vec<String> {
        let read = |ws: &WingsWorkspace, _: &gpui::App| {
            let messages = ws.workspace.transcript.messages.iter();
            let calls = messages.flat_map(|m| m.tool_calls.iter());
            calls.map(|t| t.tool_call_id.clone()).collect()
        };
        self.win.read_with(&self.v, read).unwrap()
    }

    fn lose_the_connection(&mut self) {
        self.client(|c| {
            c.event(Event::Disconnected("Gateway stopped responding".into()));
        });
        self.frame();
        self.client(|c| {
            c.reconnect();
            c.event(Event::Connecting("again".into()));
            c.event(Event::Connected);
        });
        self.frame();
        let id = resume_id(&mut self.rx, "session.events.since");
        let gap = json!({"events": [], "snapshot_required": true, "replay_epoch": "e1"});
        self.client(|c| {
            c.event(Event::Result {
                id,
                result: Ok(gap),
            })
        });
        self.frame();
        let id = resume_id(&mut self.rx, "session.resume");
        let count = self.pages.rows.lock().unwrap().len();
        let reply = attached(5_000, count);
        self.client(|c| {
            c.event(Event::Result {
                id,
                result: Ok(reply),
            });
        });
    }
}

#[gpui::test]
fn a_reader_far_up_in_a_long_turn_keeps_the_place_over_a_gap(cx: &mut gpui::TestAppContext) {
    for hidden in [false, true] {
        let mut rig = Rig::open(cx, turn(hidden));
        let all: Vec<_> = (0..CALLS).map(|i| format!("c{i}")).collect();
        assert_eq!(rig.calls(), all);
        // Up from the end, to about a fifth of the turn.
        rig.win
            .update(&mut rig.v, |ws, _, cx| {
                let max = ws.transcript_scroll.max_offset().y;
                ws.transcript_scroll.set_offset(point(px(0.0), -max * 0.2));
                ws.transcript_follow.unpin_for_page_up(
                    -f32::from(max) * 0.2,
                    f32::from(max),
                    false,
                );
                cx.notify();
            })
            .unwrap();
        rig.settle();
        let before = rig.seen();
        assert!(
            before.len() > 5 && before[0].0 > 20 && before[0].0 < 120,
            "{before:?}"
        );

        rig.lose_the_connection();
        rig.settle();
        assert_eq!(rig.seen(), before, "hidden: {hidden}");
        assert_eq!(rig.calls(), all, "hidden: {hidden}");
        let asked = rig.pages.asked.lock().unwrap().clone();
        assert_eq!(
            asked.len(),
            3,
            "one read to open, two after the gap: {asked:?}"
        );

        // The turn goes on below, and nothing above it moves.
        rig.send(
            5_001,
            "tool.start",
            json!({"tool_id": "next", "name": "read_file"}),
        );
        rig.settle();
        assert_eq!(rig.seen(), before, "hidden: {hidden}");
        // Its end folds the work, as after any turn. Every call is still there once.
        let done = json!({"text": "All read.", "turn_id": "turn-2", "status": "complete"});
        rig.send(5_002, "message.complete", done);
        rig.settle();
        assert_eq!(rig.calls()[..CALLS], all);
    }
}

#[gpui::test]
fn a_link_in_a_thought_stays_one_link_when_the_page_of_its_turn_arrives(
    cx: &mut gpui::TestAppContext,
) {
    const URL: &str = "https://example.test/notes";
    let (mut rows, mut events) = turn(true);
    rows.truncate(3 + 2 * 3);
    events.truncate(2 * 3);
    let thought = format!("The answer is in [the long review notes]({URL}) of the team.");
    rows[7]["reasoning"] = json!(thought);
    rows[7]["reasoning_content"] = json!(thought);
    events.insert(4, ("reasoning.delta", json!({"text": thought})));
    let mut rig = Rig::open(cx, (rows, events));
    let id = rig
        .win
        .update(&mut rig.v, |ws, w, cx| {
            let mut messages = ws.workspace.transcript.messages.iter();
            let id = messages.find(|m| m.reasoning_summary.is_some()).unwrap();
            let id = id.id.clone();
            ws.handle_transcript_action_in(TranscriptAction::ToggleReasoning(id.clone()), w, cx);
            id
        })
        .unwrap();
    rig.settle();
    let words = |rig: &Rig| {
        let read = |ws: &WingsWorkspace, _: &gpui::App| {
            ws.workspace.transcript.selection.debug_link_bounds()
        };
        rig.win.read_with(&rig.v, read).unwrap()
    };
    let before = words(&rig);
    assert_eq!(before.len(), 4, "{before:?}");
    let (first, last) = (before[0].1.center(), before[3].1.center());
    let none = gpui::Modifiers::none();
    rig.v.simulate_mouse_move(first, None, none);
    let lines = |rig: &mut Rig| rig.v.update(|w, _| w.painted_underlines().len());
    assert_eq!(lines(&mut rig), 1);

    // Its stored copy takes its place while the pointer is on it: the same row, open, in place.
    rig.lose_the_connection();
    rig.settle();
    assert_eq!(words(&rig), before);
    let shown = |ws: &WingsWorkspace, _: &gpui::App| {
        let messages = ws.workspace.transcript.messages.iter();
        let thoughts = messages.filter(|m| m.reasoning_summary.is_some());
        thoughts.map(|m| m.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(rig.win.read_with(&rig.v, shown).unwrap(), [id]);
    for word in [first, last] {
        rig.v.simulate_mouse_move(word, None, none);
        assert_eq!(lines(&mut rig), 1);
    }
    // Without a web view the pane keeps the address it was asked for.
    let pane = |rig: &mut Rig| {
        let read = |ws: &mut WingsWorkspace, _: &mut gpui::Window, _: &mut gpui::Context<_>| {
            ws.browser_pane.mode = RightPaneMode::Browser;
            ws.browser_pane.active_url()
        };
        rig.win.update(&mut rig.v, read).unwrap()
    };
    assert_eq!(pane(&mut rig), "");
    // The open pane makes the chat narrower.
    rig.settle();
    let at = words(&rig)[3].1.center();
    rig.v.simulate_click(at, none);
    assert_eq!(pane(&mut rig), URL);
}
