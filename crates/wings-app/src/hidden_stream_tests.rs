//! Two real workspace views, one synthetic Inbox. Only the GPUI clock advances.
use super::*;
use crate::{
    LoadedWorkspace, RuntimeOptions, globals::register_globals, install_test_guards, runtime::Wake,
    workspace::ConnectionMode,
};
use gpui::{
    TestAppContext,
    WindowVisibility::{Hidden, Visible},
};
use serde_json::json;
use std::{cell::Cell, sync::mpsc, time::Duration};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::{
    api::{Command, Event},
    core::Tab,
};

#[path = "offscreen_stream_tests.rs"]
mod offscreen_stream_tests;

type Win = WindowHandle<WingsWorkspace>;
thread_local! {static DRAINS: Cell<(usize, usize)> = const { Cell::new((0,0)) };}
pub(super) fn record_drain(len: usize) {
    let (wakes, events) = DRAINS.get();
    DRAINS.set((wakes + 1, events + len));
}

struct Pump {
    a: Win,
    b: Win,
    wire: UnboundedReceiver<Command>,
    events: mpsc::Sender<Event>,
    wake: Wake,
}
fn event(session: &str, kind: &str, payload: serde_json::Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type":kind,"session_id":session,"payload":payload}),
    }
}
fn delta(session: &str, text: &str) -> Event {
    event(session, "message.delta", json!({"text": text}))
}
fn tick(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}
fn text(win: Win, cx: &TestAppContext) -> String {
    win.read_with(cx, |ws, _| {
        ws.workspace
            .transcript
            .messages
            .last()
            .unwrap()
            .content
            .to_string()
    })
    .unwrap()
}
// The cache checks the sidebar exactly once per project_window, even on hits.
// sync_runs counts an earlier decision, *including* suppressed projections.
fn work(win: Win, cx: &TestAppContext) -> [usize; 5] {
    win.read_with(cx, |ws, _| {
        let s = ws.live.project_cache.stats;
        [
            ws.live.stream.arms,
            ws.live.stream.wakes,
            s.sync_runs + s.sync_skips,
            s.history_polls,
            s.sidebar_hits + s.sidebar_misses,
        ]
    })
    .unwrap()
}
fn since(win: Win, cx: &TestAppContext, before: [usize; 5]) -> [usize; 5] {
    let after = work(win, cx);
    std::array::from_fn(|i| after[i] - before[i])
}
impl Pump {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (rt, wire, events, wake) = tests::synthetic_runtime();
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| {
            register_globals(cx, opts.clone(), Some(rt));
            let c = &mut cx.global_mut::<Pcg>().0;
            c.phase = Phase::Online;
            c.tabs = [(11, "a"), (22, "b")]
                .map(|(view, id)| {
                    let mut t = Tab::new(view);
                    t.chat.id = id.into();
                    t.chat.stored = id.into();
                    t.chat.push("user", "Prompt".into());
                    t
                })
                .into();
        });
        let mut open = |i| {
            cx.update(|cx| cx.global_mut::<Pcg>().0.selected = i);
            let win = cx.add_window(|_, cx| {
                WingsWorkspace::from_loaded(
                    LoadedWorkspace::empty(None),
                    ConnectionMode::Connected,
                    opts.clone(),
                    cx,
                )
            });
            win.update(cx, |ws, w, cx| {
                if i == 1 {
                    crate::window_tabs::claim(22, cx);
                }
                ws.sync_live_after(w, cx);
                ws.start_live_pump(w, cx);
            })
            .unwrap();
            win
        };
        let a = open(0);
        let b = open(1);
        cx.update(|cx| cx.global_mut::<Pcg>().0.selected = 0);
        cx.run_until_parked();
        cx.simulate_window_visibility_change(b.into(), Hidden);
        Self {
            a,
            b,
            wire,
            events,
            wake,
        }
    }
    fn send(&self, cx: &mut TestAppContext, events: impl IntoIterator<Item = Event>) {
        for e in events {
            self.events.send(e).unwrap();
        }
        self.wake.signal();
        cx.run_until_parked();
    }
    fn first(&self, cx: &mut TestAppContext) {
        self.send(cx, ["a", "b"].map(|s| event(s, "message.start", json!({}))));
        self.send(cx, [delta("a", "A"), delta("b", "B")]);
        assert_eq!(text(self.a, cx), "A");
        assert_eq!(text(self.b, cx), "B");
        tick(cx, 16);
    }
}

#[gpui::test]
fn hidden_reply_takes_over_at_most_four_times_per_second(cx: &mut TestAppContext) {
    let mut p = Pump::new(cx);
    p.first(cx);
    tick(cx, 24);
    p.send(cx, [delta("a", " "), delta("b", " ")]);
    tick(cx, 20);
    let a = work(p.a, cx);
    let b = work(p.b, cx);
    while p.wire.try_recv().is_ok() {}
    DRAINS.set((0, 0));
    let mut expected = ["A ".to_owned(), "B ".to_owned()];
    for i in 0..100 {
        let pair = ["a", "b"].map(|s| format!("{s}{i},"));
        for (total, piece) in expected.iter_mut().zip(&pair) {
            total.push_str(piece);
        }
        p.send(cx, [delta("a", &pair[0]), delta("b", &pair[1])]);
        tick(cx, 10);
    }
    let aw = since(p.a, cx, a);
    let bw = since(p.b, cx, b);
    let writes: Vec<_> = std::iter::from_fn(|| p.wire.try_recv().ok())
        .map(|c| match c {
            Command::Rpc { method, .. } => method,
            _ => "non-rpc".into(),
        })
        .collect();
    eprintln!(
        "[arm, wake, takeover, history, projection] visible={aw:?} hidden={bw:?} drains/events={:?} writes={writes:?}",
        DRAINS.get()
    );
    tick(cx, 280);
    assert_eq!(DRAINS.get().1, 200);
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.selected, 0);
        for (t, want) in c.tabs.iter().zip(&expected) {
            assert_eq!(t.chat.rows.last().unwrap().text, *want);
        }
    });
    assert_eq!(text(p.a, cx), expected[0]);
    assert_ne!(text(p.b, cx), expected[1]);
    let before = work(p.b, cx);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), expected[1]);
    assert_eq!(since(p.b, cx, before)[4], 1);
    let quiet = work(p.b, cx);
    tick(cx, 500);
    assert_eq!(work(p.b, cx), quiet);
    assert!(writes.is_empty());
    assert!(
        (20..=26).contains(&aw[2]) && aw[2] == aw[3] && aw[3] == aw[4],
        "{aw:?}"
    );
    assert_eq!(bw[4], 0);
    assert!(
        (1..=4).contains(&bw[2]) && bw[1] <= 4 && bw[2] == bw[3],
        "{bw:?}"
    );
}

#[gpui::test]
fn reveal_before_deadline_catches_up_once_without_another_event(cx: &mut TestAppContext) {
    let p = Pump::new(cx);
    p.first(cx);
    let b = work(p.b, cx);
    p.send(cx, [delta("b", " tail")]);
    assert_eq!(text(p.b, cx), "B");
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), "B tail");
    tick(cx, 320);
    let counts = since(p.b, cx, b);
    assert_eq!((counts[0], counts[1], counts[4]), (1, 0, 1));
    assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.selected), 0);
}

#[gpui::test]
fn deadline_is_not_a_barrier_to_controls_or_reconnection(cx: &mut TestAppContext) {
    let p = Pump::new(cx);
    p.first(cx);
    p.send(cx, [delta("b", " more")]);
    tick(cx, 16);
    let b = work(p.b, cx);
    p.send(
        cx,
        [Event::Request {
            id: json!("ask"),
            method: "approval".into(),
            params: json!({"session_id":"b","command":"build","choices":["once","deny"]}),
        }],
    );
    assert_eq!(text(p.b, cx), "B more");
    assert_eq!(since(p.b, cx, b)[2], 1);
    assert_eq!(
        p.b.read_with(cx, |ws, _| ws.live.approval_decisions.len())
            .unwrap(),
        1
    );
    assert_eq!(
        cx.update(|cx| cx.global::<Pcg>().0.tabs[1].chat.questions.len()),
        1
    );
    p.send(
        cx,
        [event(
            "b",
            "tool.start",
            json!({"name":"terminal","tool_id":"tool"}),
        )],
    );
    assert_eq!(since(p.b, cx, b)[2], 2);
    p.send(
        cx,
        [event("b", "message.complete", json!({"text":"B more"}))],
    );
    assert_eq!(since(p.b, cx, b)[2], 3);
    assert!(!cx.update(|cx| cx.global::<Pcg>().0.tabs[1].chat.busy));
    tick(cx, 320);
    assert_eq!(since(p.b, cx, b)[1], 0);
    p.send(cx, [event("a", "message.start", json!({}))]);
    p.send(cx, [delta("a", "go")]);
    tick(cx, 16);
    p.send(cx, [delta("a", " again")]);
    tick(cx, 16);
    let b = work(p.b, cx);
    p.send(
        cx,
        [
            Event::Disconnected("restart".into()),
            Event::Connecting("dial".into()),
            Event::Connected,
        ],
    );
    assert_eq!(cx.update(|cx| cx.global::<Pcg>().0.phase), Phase::Online);
    tick(cx, 300);
    assert_eq!(since(p.b, cx, b)[1], 0);
    assert_eq!(since(p.b, cx, b)[2], 1);
    assert_eq!(
        p.b.read_with(cx, |ws, _| ws.live.last_phase).unwrap(),
        Some(Phase::Online)
    );
}

#[gpui::test]
fn an_armed_text_or_progress_deadline_survives_a_visibility_change(cx: &mut TestAppContext) {
    let p = Pump::new(cx);
    p.first(cx);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    let progress = || {
        event(
            "b",
            "subagent.progress",
            json!({"subagent_id":"job","status":"running","goal":"check"}),
        )
    };
    let b = work(p.b, cx);
    p.send(cx, [progress()]);
    assert_eq!(since(p.b, cx, b)[0], 1);
    cx.simulate_window_visibility_change(p.b.into(), Hidden);
    p.send(cx, [delta("b", " text")]);
    tick(cx, 24);
    assert_eq!(text(p.b, cx), "B text");
    assert_eq!(since(p.b, cx, b)[4], 1);
    p.send(cx, [progress(), delta("b", " mixed")]);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), "B text mixed");
    tick(cx, 16);
    p.send(cx, [delta("b", " end")]);
    cx.simulate_window_visibility_change(p.b.into(), Hidden);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), "B text mixed end");
    let after = work(p.b, cx);
    tick(cx, 300);
    assert_eq!(work(p.b, cx), after);
}

#[gpui::test]
fn foreground_and_voice_keep_the_text_floor(cx: &mut TestAppContext) {
    let p = Pump::new(cx);
    p.first(cx);
    let mut visible = gpui::VisualTestContext::from_window(p.a.into(), cx);
    visible.deactivate_window();
    p.a.update(cx, |ws, w, _| {
        assert!(w.is_visible() && !w.is_window_active());
        ws.shell.command_palette_open = true;
    })
    .unwrap();
    p.a.update(cx, |ws, _, cx| {
        crate::voice_ctrl::begin_test_dictation(ws, cx)
    })
    .unwrap();
    let b = work(p.b, cx);
    p.send(cx, [delta("a", " next"), delta("b", " next")]);
    tick(cx, 24);
    assert_eq!(text(p.a, cx), "A next");
    assert_eq!(since(p.b, cx, b)[2], 1);
    p.a.update(cx, |ws, _, cx| crate::voice_ctrl::cancel_dictation(ws, cx))
        .unwrap();
    p.a.update(cx, |ws, _, _| ws.workspace.composer.speak_replies = true)
        .unwrap();
    p.send(cx, [delta("b", " again")]);
    tick(cx, 40);
    assert_eq!(since(p.b, cx, b)[2], 2);
    // The choice may not have propagated to B when its owner closes.
    p.a.update(cx, |_, w, _| w.remove_window()).unwrap();
    cx.run_until_parked();
    p.send(cx, [delta("b", " last")]);
    tick(cx, 40);
    assert_eq!(since(p.b, cx, b)[2], 3);
}

#[gpui::test]
fn unrelated_text_does_not_dirty_a_hidden_view_or_replay_after_a_forced_sync(
    cx: &mut TestAppContext,
) {
    let p = Pump::new(cx);
    p.first(cx);
    let b = work(p.b, cx);
    p.send(cx, [delta("a", " elsewhere")]);
    tick(cx, 260);
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    cx.run_until_parked();
    assert_eq!(since(p.b, cx, b)[4], 0, "no new text here");
    cx.simulate_window_visibility_change(p.b.into(), Hidden);
    let b = work(p.b, cx);
    p.send(cx, [delta("b", " forced")]);
    p.b.update(cx, |ws, w, cx| sync_for_window(ws, w, cx, false))
        .unwrap();
    assert_eq!(text(p.b, cx), "B forced");
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    tick(cx, 300);
    let done = since(p.b, cx, b);
    assert_eq!((done[0], done[1], done[4]), (1, 0, 1));
}

#[gpui::test]
fn an_open_modal_or_settings_is_not_a_hidden_chat(cx: &mut TestAppContext) {
    use wings_shell::model::NavDestination;
    let p = Pump::new(cx);
    p.first(cx);
    p.b.update(cx, |ws, _, _| ws.shell.command_palette_open = true)
        .unwrap();
    let b = work(p.b, cx);
    p.send(cx, [delta("b", " modal")]);
    tick(cx, 24);
    assert_eq!(since(p.b, cx, b)[2], 1);
    p.b.update(cx, |ws, _, _| {
        ws.shell.command_palette_open = false;
        ws.shell.active_nav = NavDestination::Settings;
    })
    .unwrap();
    cx.simulate_window_visibility_change(p.b.into(), Visible);
    p.send(cx, [delta("b", " settings")]);
    tick(cx, 40);
    assert_eq!(since(p.b, cx, b)[2], 2);
    p.b.update(cx, |ws, _, cx| {
        ws.shell.active_nav = NavDestination::Chats;
        cx.notify();
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(text(p.b, cx), "B modal settings");
}

#[gpui::test]
fn empty_wake_polls_without_stranding_text_and_a_closed_owner_cannot_consume_it(
    cx: &mut TestAppContext,
) {
    let p = Pump::new(cx);
    p.first(cx);
    let b = work(p.b, cx);
    p.send(cx, [delta("a", " tail"), delta("b", " tail")]);
    tick(cx, 16);
    p.send(cx, []);
    assert_eq!(since(p.b, cx, b)[3], 1);
    tick(cx, 8);
    assert_eq!(text(p.a, cx), "A tail");
    p.b.update(cx, |_, w, _| w.remove_window()).unwrap();
    p.send(
        cx,
        [event(
            "a",
            "message.complete",
            json!({"text":"A tail done"}),
        )],
    );
    assert_eq!(text(p.a, cx), "A tail done");
    tick(cx, 300);
    assert_eq!(text(p.a, cx), "A tail done");
}

#[gpui::test]
fn file_wake_coalesced_with_text_does_not_wait_for_the_hidden_deadline(cx: &mut TestAppContext) {
    use wings_protocol::core::Attachment;
    let mut p = Pump::new(cx);
    p.first(cx);
    cx.simulate_window_visibility_change(p.a.into(), Hidden);
    let (sent, ready) = mpsc::channel();
    // Marshal the file worker wake onto the deterministic GPUI test thread.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.stage_files(
            22,
            vec![Attachment::Bytes {
                name: "note.txt".into(),
                data: b"note".to_vec(),
            }],
            move || {
                sent.send(()).unwrap();
            },
        );
    });
    ready.recv().unwrap();
    p.wake.signal();
    p.send(cx, [delta("b", " plus")]);
    // An unrelated projection may consume the text, but does not poll file completions.
    for win in [p.a, p.b] {
        win.update(cx, |ws, w, cx| sync_for_window(ws, w, cx, false))
            .unwrap();
    }
    tick(cx, 24);
    let uploads: Vec<_> = std::iter::from_fn(|| p.wire.try_recv().ok())
        .filter_map(|c| match c {
            Command::Rpc { id, method, params } if method == "file.attach" => {
                Some((id, params["session_id"].clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1, "b");
    p.send(
        cx,
        [Event::Result {
            id: uploads[0].0,
            result: Ok(json!({"attached":true,"ref_text":"@file:note.txt","session_id":"b"})),
        }],
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert!(!c.tabs[0].files.any());
        let f = &c.tabs[1].files.items()[0];
        assert!(!f.pre_uploading && f.upload_error.is_none());
    });
}

#[gpui::test]
fn a_peer_stream_cannot_spend_the_hidden_chats_first_token(cx: &mut TestAppContext) {
    let p = Pump::new(cx);
    p.send(cx, ["a", "b"].map(|s| event(s, "message.start", json!({}))));
    p.send(cx, [delta("a", "A")]);
    tick(cx, 16);
    p.send(cx, [delta("b", "B")]);
    tick(cx, 24);
    assert_eq!(text(p.b, cx), "B");
    // A read belonging to a different tab can wake the shared inbox too.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert!(c.gateway_url().is_none());
        c.history_around(11, 1);
        assert!(c.tabs[0].history.is_loading());
    });
    let b = work(p.b, cx);
    p.send(cx, [delta("b", " next")]);
    tick(cx, 40);
    assert_eq!(since(p.b, cx, b)[3], 1);
}

#[path = "reconnect_window_tests.rs"]
mod reconnect_window_tests;

#[path = "hidden_wake_tests.rs"]
mod wake;

#[path = "hidden_voice_tests.rs"]
mod voice;

#[path = "toolmodel_p07_app_tests.rs"]
mod toolmodel_p07_app_tests;
