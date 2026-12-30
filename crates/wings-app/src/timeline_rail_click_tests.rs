//! Real pointer presses on the timeline rail: where does the reader end up?
use super::sticky_jump::{frames, open_live_with_agents};
use super::*;
use crate::live_client::{live_pump, stream_gate::Batch};
use gpui::{MouseButton, Pixels, Point};
use wings_ui::scale::design;

/// `count` prompts, each with `tools` calls (stored as two rows) and an answer.
fn turns(count: u64, tools: u64) -> Vec<Value> {
    let mut id = 1000;
    let mut next = || {
        id += 1;
        id
    };
    let mut rows = Vec::new();
    for turn in 0..count {
        rows.push(
            json!({"id":next(),"role":"user","content":format!("ask {turn}"),
            "timestamp":1_790_000_000.5 + turn as f64}),
        );
        for tool in 0..tools {
            let call = format!("call-{turn}-{tool}");
            rows.push(
                json!({"id":next(),"role":"assistant","content":"","tool_calls":[{"id":call,
                "type":"function","function":{"name":"terminal","arguments":"{\"cmd\":\"ls\"}"}}]}),
            );
            rows.push(json!({"id":next(),"role":"tool","tool_call_id":call,"content":"listing"}));
        }
        let lines = 2 + turn % 5;
        let answer = (0..lines)
            .map(|p| format!("answer {turn} paragraph {p} with some synthetic words"))
            .collect::<Vec<_>>()
            .join("\n\n");
        rows.push(json!({"id":next(),"role":"assistant","content":answer}));
    }
    rows
}

/// `chat` after a compaction: every row from `from` on is stored again under a higher one.
fn compacted(mut chat: Vec<Value>, from: usize) -> Vec<Value> {
    for row in &mut chat[from..] {
        row["id"] = (row["id"].as_u64().unwrap() + 50_000).into();
    }
    chat
}

/// A gateway that answers history reads of one stored chat, each on its own time.
#[derive(Clone, Default)]
struct Answers(std::sync::Arc<std::sync::Mutex<Script>>);

#[derive(Default)]
struct Script {
    asked: Vec<String>,
    /// Holds reads of a page around a prompt back this long.
    slow: Duration,
    /// Status of the next reads around a prompt instead of an answer.
    refuse: Option<u16>,
    /// Holds pages of the prompt index back this long.
    slow_index: Duration,
    /// Chat id, agent and rows of a second chat on this machine.
    peer: Option<(String, String, Vec<Value>)>,
    /// The chat as a rewrite left it.
    rewritten: Option<Vec<Value>>,
}

fn serve(listener: TcpListener, chat: Vec<Value>, answers: Answers) {
    listener.set_nonblocking(false).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (Ok(mut stream), chat, answers) = (stream, chat.clone(), answers.clone()) else {
                return;
            };
            std::thread::spawn(move || {
                let mut lines = BufReader::new(&mut stream).lines();
                let Some(Ok(first)) = lines.next() else {
                    return;
                };
                while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                drop(lines);
                let arg = |name: &str| {
                    let (_, rest) = first.split_once(&format!("{name}="))?;
                    rest.split(['&', ' ']).next().map(str::to_owned)
                };
                let num = |name: &str| arg(name).and_then(|n| n.parse::<usize>().ok());
                let (slow, refuse, rewritten, slow_index) = {
                    let mut script = answers.0.lock().unwrap();
                    script.asked.push(first.clone());
                    (
                        script.slow,
                        script.refuse,
                        script.rewritten.clone(),
                        script.slow_index,
                    )
                };
                let session = first.split('/').nth(3).unwrap().to_owned();
                let peer = answers.0.lock().unwrap().peer.clone();
                let peer = peer.filter(|p| p.0 == session && Some(&p.1) == arg("profile").as_ref());
                let chat = peer.map(|p| p.2).or(rewritten).unwrap_or(chat);
                let limit = num("limit").unwrap_or(500);
                let mut body = json!({"session_id":session,"profile":arg("profile")});
                if first.contains("/timeline?") {
                    std::thread::sleep(slow_index);
                    let mut entries: Vec<_> = chat
                        .iter()
                        .filter(|r| r["role"] == "user")
                        .map(|r| json!({"row_id":r["id"],"timestamp":r["timestamp"],"preview":r["content"]}))
                        .collect();
                    if let Some(after) = num("after_row_id") {
                        let at = entries.iter().position(|e| e["row_id"] == after).unwrap();
                        entries.drain(..=at);
                    }
                    let more = entries.len() > limit;
                    entries.truncate(limit);
                    let next = more.then(|| entries[limit - 1]["row_id"].clone());
                    body["pagination"] = json!({"has_more":more,"next_cursor":next});
                    body["entries"] = entries.into();
                } else if first.contains("/messages/around?") {
                    std::thread::sleep(slow);
                    if let Some(status) = refuse {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status} No\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                        );
                        return;
                    }
                    let row = num("row_id").unwrap() as u64;
                    let Some(at) = chat.iter().position(|r| r["id"] == row) else {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 404 No\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                        );
                        return;
                    };
                    let page: Vec<_> = chat[at..].iter().take(limit).cloned().collect();
                    body["pagination"] = json!({"offset":at,"returned":page.len(),
                        "has_older":at > 0,"has_newer":at + page.len() < chat.len()});

                    body["messages"] = page.into();
                } else {
                    let end = match arg("before_cursor").as_deref() {
                        Some("before") => chat.len() - TAIL,
                        Some(at) => at.trim_start_matches("off-").parse().unwrap(),
                        None => chat.len(),
                    };
                    let from = end.saturating_sub(limit);
                    body["messages"] = chat[from..end].to_vec().into();
                    body["pagination"] = json!({"limit":limit,"returned":end - from,"order":"latest",
                        "has_more":from > 0,"next_cursor":(from > 0).then(|| format!("off-{from}"))});
                }
                // The reader may have moved on.
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
}

/// Stored rows of the first page.
const TAIL: usize = 30;

struct Rig {
    answers: Answers,
    win: Win,
    v: VisualTestContext,
    rx: Commands,
    seq: u64,
    kept: Vec<Commands>,
}

impl Rig {
    fn new(cx: &mut TestAppContext, chat: Vec<Value>) -> Self {
        Self::new_idle(cx, chat, 20)
    }

    fn new_idle(cx: &mut TestAppContext, chat: Vec<Value>, idle: usize) -> Self {
        Self::with_agents(cx, chat, idle, None)
    }

    fn with_agents(
        cx: &mut TestAppContext,
        chat: Vec<Value>,
        idle: usize,
        agents: Option<Value>,
    ) -> Self {
        let tail = chat[chat.len() - TAIL..].to_vec();
        let (listener, win, v, rx) =
            open_live_with_agents(cx, tail, chat.len() as u64, (1280., 720.), agents);
        let answers = Answers::default();
        serve(listener, chat, answers.clone());
        let mut rig = Self {
            answers,
            win,
            v,
            rx,
            seq: 1,
            kept: vec![],
        };
        rig.idle(idle);
        rig
    }

    /// Lets time pass without forcing a redraw: a view that nobody told stays as it was.
    fn idle(&mut self, frames: usize) {
        for _ in 0..frames {
            self.v.executor().advance_clock(Duration::from_millis(16));
            std::thread::sleep(Duration::from_millis(2));
            self.win
                .update(&mut self.v, |ws, w, cx| {
                    let c = &mut cx.global_mut::<Pcg>().0;
                    let seen =
                        |c: &Client| (c.rows().len(), c.tabs[c.selected].history.has_older());
                    let before = seen(c);
                    c.poll_history(|| {});
                    if seen(c) != before {
                        ws.project_client_now(cx);
                        cx.notify();
                    }
                    live_pump::apply_drained(ws, false, None, true, false, w, cx);
                })
                .unwrap();
            self.v.run_until_parked();
        }
    }

    fn receive(&mut self, kind: &str, payload: Value) {
        self.seq += 1;
        let event = Event::Notification {
            method: "event".into(),
            params: json!({"type":kind,"session_id":"rt:chat-history","subscription_id":"sub",
                "replay_epoch":"ep","seq":self.seq,"payload":payload}),
        };
        self.win
            .update(&mut self.v, |ws, w, cx| {
                ws.live.stream.batch = Batch::of(std::slice::from_ref(&event));
                cx.global_mut::<Pcg>().0.event(event);
                live_pump::apply_drained(ws, true, None, false, false, w, cx);
            })
            .unwrap();
        self.v.run_until_parked();
    }

    fn stream(&mut self, n: usize) {
        for i in 0..n {
            self.receive(
                "message.delta",
                json!({"text":format!("streamed words {i}\n\n")}),
            );
            self.idle(3);
        }
    }

    /// Middle of tick `tick`. The ticks are whole pixels of the screen high.
    fn tick(&mut self, tick: usize) -> Point<Pixels> {
        frames(&mut self.v, 1); // a kept pane does not report its bounds again
        let rail = self.v.debug_bounds("thread-timeline").expect("rail");
        let scale = self.v.update(|w, _| w.scale_factor());
        let pitch = (7. * scale - 0.5).ceil() / scale;
        point(
            rail.right() - px(12.),
            rail.origin.y + px(pitch * (tick as f32 + 0.5)),
        )
    }

    /// Wheels the rail so that `tick` is on it, and answers where it is.
    fn bring(&mut self, tick: usize) -> Point<Pixels> {
        frames(&mut self.v, 1);
        let rail = self.v.debug_bounds("thread-timeline").expect("rail");
        let scrolled = |rig: &mut Self| {
            let ws = rig.win.read_with(&rig.v, |ws, _| {
                ws.workspace.transcript.timeline.rail_scroll().offset().y
            });
            design(ws.unwrap())
        };
        let (prefix, loaded) = self.ticks();
        let (height, all) = (f32::from(rail.size.height), (prefix + loaded) as f32 * 7.);
        let to = (tick as f32 * 7. - height / 2.).clamp(0., (all - height).max(0.));
        let position = point(rail.right() - px(12.), rail.center().y);
        self.v
            .simulate_mouse_move(position, None, Modifiers::none());
        // No further than the rail goes: the rest would scroll the chat.
        let dy = -to.floor() - scrolled(self);
        if dy != 0. {
            self.v.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(dy))),
                modifiers: Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
            frames(&mut self.v, 1);
        }
        let top = tick as f32 * 7. + 3.5 + scrolled(self);
        point(position.x, rail.origin.y + px(top))
    }

    /// Hover, press, a small movement, release.
    fn press(&mut self, at: Point<Pixels>, held: impl FnOnce(&mut Self)) {
        self.v.simulate_mouse_move(at, None, Modifiers::none());
        self.idle(4);
        self.v
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        self.v.run_until_parked();
        held(self);
        let near = at + point(px(1.), px(0.6));
        self.v
            .simulate_mouse_move(near, Some(MouseButton::Left), Modifiers::none());
        self.v
            .simulate_mouse_up(near, MouseButton::Left, Modifiers::none());
        self.v.run_until_parked();
    }

    /// `(distance of the prompt from the top, at the end of the chat, following)`.
    fn place(&mut self, prompt: &str) -> (Option<f32>, bool, bool) {
        frames(&mut self.v, 1);
        self.win
            .read_with(&self.v, |ws, _| {
                let tr = &ws.workspace.transcript;
                let top = tr
                    .messages
                    .iter()
                    .find(|m| m.content == prompt)
                    .and_then(|m| tr.message_tops.borrow().get(&m.id));
                let (at, max) = (
                    design(ws.transcript_scroll.offset().y),
                    design(ws.transcript_scroll.max_offset().y),
                );
                (
                    top,
                    (at + max).abs() < 1.,
                    ws.transcript_follow.is_following_bottom(),
                )
            })
            .unwrap()
    }
}

/// Below the top edge by 8 px, or as near as the first or the last screen allows.
fn there(place: (Option<f32>, bool, bool)) -> bool {
    match place {
        (Some(top), end, false) => (-0.5..=9.).contains(&top) || (end && top > 8.),
        _ => false,
    }
}

impl Rig {
    fn client<R>(&mut self, f: impl FnOnce(&mut Client) -> R) -> R {
        self.v.update(|_, cx| f(&mut cx.global_mut::<Pcg>().0))
    }

    /// Reads every older page, as a search in the chat does.
    fn whole(&mut self) {
        let view = self.client(|c| c.view_id);
        assert!(self.client(|c| c.read_whole(view)));
        for _ in 0..200 {
            self.idle(2);
            if !self.client(|c| c.tabs[c.selected].history.has_older()) {
                break;
            }
        }
        self.idle(20);
    }

    fn ticks(&mut self) -> (usize, usize) {
        self.win
            .read_with(&self.v, |ws, _| {
                (
                    ws.timeline.navigation.prefix.len(),
                    wings_transcript::TimelineEntries::of(navigation::live(ws)).len(),
                )
            })
            .unwrap()
    }

    fn toast(&mut self) -> Option<String> {
        self.win
            .read_with(&self.v, |ws, _| {
                ws.shell.toasts.last().map(|t| t.title.clone())
            })
            .unwrap()
    }

    fn loading(&mut self) -> Option<String> {
        self.win
            .read_with(&self.v, |ws, _| ws.workspace.transcript.timeline.loading())
            .unwrap()
    }

    fn script(&self, change: impl FnOnce(&mut Script)) {
        change(&mut self.answers.0.lock().unwrap());
    }

    /// The tick of prompt `turn` out of `count`, clicked.
    #[track_caller]
    fn click(&mut self, turn: usize, count: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let (mut prefix, mut loaded) = self.ticks();
        while prefix + loaded < count && std::time::Instant::now() < deadline {
            self.idle(5);
            (prefix, loaded) = self.ticks();
        }
        assert!(
            prefix + loaded >= count,
            "prompt index did not reach {count} ticks before click({turn}, {count}): \
             prefix={prefix} loaded={loaded} toast={:?} tab={:?} asked={:?}",
            self.toast(),
            self.client(|c| {
                let t = &c.tabs[c.selected];
                (
                    c.selected,
                    t.chat.stored.clone(),
                    t.rows().len(),
                    t.history.has_older(),
                    t.profile.clone(),
                )
            }),
            self.answers.0.lock().unwrap().asked,
        );
        let at = self.bring(turn + prefix + loaded - count);
        self.press(at, |_| {});
    }

    #[track_caller]
    fn at(&mut self, cell: &str, turn: usize) {
        self.idle(60);
        drain_rpcs(&mut self.rx);
        let place = self.place(&format!("ask {turn}"));
        assert!(
            there(place),
            "{cell}, turn {turn}: {place:?} {:?}",
            self.toast()
        );
        assert_eq!(self.toast(), None, "{cell}, turn {turn}");
        assert_eq!(self.loading(), None, "{cell}, turn {turn}");
    }

    /// The next chat of the test gets its own client, which this window would use too.
    fn close(mut self) {
        self.win
            .update(&mut self.v, |_, w, _| w.remove_window())
            .unwrap();
        self.v.run_until_parked();
    }
}

/// Every state a chat can be in when a tick is clicked, on every scale.
#[gpui::test]
fn click_reaches_the_message_idle_and_streaming_on_every_scale(cx: &mut TestAppContext) {
    for (count, tools) in [(16, 1), (16, 6), (16, 20)] {
        for scale in [1.0, 1.25, 1.5] {
            for streaming in [false, true] {
                for turn in [0, 7, 12, 15] {
                    if scale != 1.0 && (tools != 6 || turn == 12) {
                        continue;
                    }
                    let mut rig = Rig::new(cx, turns(count, tools));
                    rig.v.simulate_scale_factor_change(scale);
                    rig.idle(40);
                    if streaming {
                        rig.receive("message.start", json!({}));
                        rig.stream(4);
                    }
                    let (prefix, loaded) = rig.ticks();
                    assert_eq!(prefix + loaded, 16);
                    let at = rig.tick(turn);
                    rig.press(at, |rig| {
                        if streaming {
                            rig.stream(2);
                        }
                    });
                    let cell = format!("{tools} tools, scale {scale}, streaming {streaming}");
                    rig.at(&cell, turn);
                    let before = rig.place(&format!("ask {turn}")).0;
                    if streaming {
                        rig.stream(6);
                        rig.idle(20);
                        assert_eq!(rig.place(&format!("ask {turn}")).0, before, "{cell}");
                    }
                    rig.close();
                }
            }
        }
    }
}

#[gpui::test]
fn click_on_a_message_that_was_loaded_but_never_drawn_lands_exactly(cx: &mut TestAppContext) {
    for turn in [3, 11, 15] {
        let mut rig = Rig::new(cx, turns(40, 1));
        rig.whole();
        assert_eq!(rig.ticks(), (0, 40));
        rig.click(turn, 40);
        rig.at("never drawn", turn);
        rig.close();
    }
}

#[gpui::test]
fn click_works_while_the_whole_chat_is_read(cx: &mut TestAppContext) {
    for turn in [2, 12] {
        let mut rig = Rig::new(cx, turns(40, 1));
        let view = rig.client(|c| c.view_id);
        assert!(rig.client(|c| c.read_whole(view)));
        rig.click(turn, 40);
        rig.at("whole read", turn);
        rig.close();
    }
}

#[gpui::test]
fn click_survives_ticks_that_move_under_the_pointer(cx: &mut TestAppContext) {
    let mut rig = Rig::new_idle(cx, turns(16, 1), 2);
    assert_eq!(rig.ticks(), (1, 7), "the index is not read yet");
    let at = rig.tick(4);
    rig.v.simulate_mouse_move(at, None, Modifiers::none());
    rig.v
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    rig.idle(40);
    assert_eq!(rig.ticks(), (9, 7));
    rig.v
        .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    rig.at("index arrives", 12);
    rig.close();
}

#[gpui::test]
fn click_survives_a_new_connection_and_a_window_without_focus(cx: &mut TestAppContext) {
    for turn in [5, 12] {
        for held in [true, false] {
            let mut rig = Rig::new(cx, turns(16, 1));
            rig.script(|s| s.slow = Duration::from_millis(60));
            let rebind = |rig: &mut Rig| {
                rig.client(|c| {
                    let i = c.selected;
                    c.tabs[i].binding += 1;
                });
                rig.win.update(&mut rig.v, |_, _, cx| cx.notify()).unwrap();
                rig.v.run_until_parked();
            };
            let at = rig.tick(turn);
            rig.press(at, |rig| {
                if held {
                    rebind(rig);
                }
            });
            if !held {
                rig.idle(4);
                rebind(&mut rig);
            }
            rig.at(&format!("new connection, held {held}"), turn);
            assert_eq!(
                rig.ticks(),
                (if turn == 5 { 10 } else { 9 }, 7),
                "the index is back"
            );
            rig.close();
        }
    }
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.script(|s| s.slow = Duration::from_millis(80));
    rig.click(5, 16);
    rig.v.deactivate_window();
    frames(&mut rig.v, 2);
    rig.idle(4);
    rig.at("no focus", 5);
    rig.close();
}

#[gpui::test]
fn click_finds_a_prompt_that_a_compaction_stored_again(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.script(|s| s.rewritten = Some(compacted(turns(16, 6), 0)));
    rig.click(5, 16);
    rig.at("compaction", 5);
    rig.close();
}

#[gpui::test]
fn click_that_cannot_be_served_says_so_and_the_next_one_works(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.script(|s| s.refuse = Some(500));
    rig.click(5, 16);
    rig.idle(60);
    assert_eq!(rig.toast().as_deref(), Some("Couldn't go to that message"));
    assert_eq!(rig.loading(), None);
    let (_, end, following) = rig.place("ask 15");
    assert!(end && following, "the reader stays where he was");
    rig.script(|s| s.refuse = None);
    rig.win
        .update(&mut rig.v, |ws, _, _| ws.shell.toasts.clear())
        .unwrap();
    rig.click(5, 16);
    rig.at("after a refusal", 5);
    rig.close();
}

#[gpui::test]
fn a_slow_jump_shows_its_tick_and_ends_in_time(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.script(|s| s.slow = Duration::from_secs(20));
    rig.click(5, 16);
    rig.idle(3);
    assert!(
        rig.loading()
            .is_some_and(|id| id.starts_with("timeline:prompt:"))
    );
    rig.v.executor().advance_clock(Duration::from_secs(16));
    rig.idle(3);
    assert_eq!(rig.loading(), None, "{:?}", rig.place("ask 5"));
    assert_eq!(rig.toast().as_deref(), Some("Couldn't go to that message"));
    rig.close();
}

#[gpui::test]
fn the_next_click_replaces_a_pending_one(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.script(|s| s.slow = Duration::from_millis(100));
    rig.click(3, 16);
    rig.idle(2);
    rig.click(9, 16);
    rig.at("second click", 9);
    rig.close();
}

#[gpui::test]
fn the_way_back_works_after_a_jump_and_during_one(cx: &mut TestAppContext) {
    for pending in [false, true] {
        let mut rig = Rig::new(cx, turns(16, 6));
        rig.script(|s| s.slow = Duration::from_millis(60));
        rig.click(5, 16);
        if !pending {
            rig.at("before going back", 5);
            let active = rig
                .win
                .read_with(&rig.v, |ws, _| {
                    ws.workspace.transcript.timeline.active_index()
                })
                .unwrap();
            assert_eq!(active, 1 + 5, "active tick, after 'Show earlier'");
        }
        rig.win
            .update(&mut rig.v, |ws, _, cx| {
                super::super::super::super::hold::scroll_to_bottom(ws);
                cx.notify();
            })
            .unwrap();
        rig.idle(80);
        let (_, end, following) = rig.place("ask 15");
        assert!(end && following, "pending {pending}");
        assert_eq!((rig.loading(), rig.toast()), (None, None));
        rig.close();
    }
}

#[gpui::test]
fn a_click_leaves_the_focus_in_the_message_field(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 1));
    let at = rig.tick(12);
    let focus = |rig: &mut Rig| rig.v.update(|w, cx| w.focused(cx));
    let before = focus(&mut rig);
    rig.press(at, |_| {});
    assert_eq!(focus(&mut rig), before, "a click leaves the focus alone");
    rig.close();
}

#[gpui::test]
fn click_works_from_an_older_page_to_every_other_place(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, turns(16, 6));
    rig.click(3, 16);
    rig.at("older page", 3);
    // "Show earlier" comes first, except on the first page; "Show newer" before the loaded ones.
    for (turn, tick) in [(9, 10), (0, 1), (15, 16)] {
        let at = rig.tick(tick);
        rig.press(at, |_| {});
        rig.at("from an older page", turn);
    }
    rig.close();
}

#[path = "timeline_keyboard_tests.rs"]
mod keyboard;
#[path = "timeline_owner_tests.rs"]
mod owners;
#[path = "timeline_rewrite_tests.rs"]
mod rewrite;
