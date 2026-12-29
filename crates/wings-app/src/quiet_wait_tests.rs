//! Regression tests for suppressing invisible `WaitRowModel` second-tick redraws
//! while keeping `TranscriptState::wait` current for the first visible frame.

use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{TestAppContext, VisualTestContext, WindowHandle, WindowVisibility, point, px, size};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::subagents::{SubagentProgress, SubagentStatus};
use wings_protocol::core::{Attachment, Chat, Phase};
use wings_shell::model::NavDestination;
use wings_transcript::WaitPhaseKind;
use wings_transcript::model::TranscriptAction;
use wings_ui::work;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::refetch_tests::harness::synth_runtime;
use crate::runtime::Wake;
use crate::subagent_glue::{tick_polls, tick_polls_at};
use crate::workspace::workspace_scroll::scroll_page_key;
use crate::{
    ConnectionMode, LoadedWorkspace, RuntimeOptions, WingsWorkspace, install_test_guards,
    register_globals,
};

struct Harness {
    win: WindowHandle<WingsWorkspace>,
    events: mpsc::Sender<Event>,
    wake: Wake,
    wire: UnboundedReceiver<Command>,
}

fn ev(kind: &str, payload: Value) -> Event {
    Event::Notification {
        method: "event".into(),
        params: json!({"type": kind, "session_id": "qw", "payload": payload}),
    }
}

fn snapshot_msgs(pairs: usize) -> Value {
    let mut msgs = Vec::with_capacity(pairs * 2 + 1);
    for i in 0..pairs {
        msgs.push(json!({"role": "user", "content": format!("Station {i}")}));
        msgs.push(json!({
            "role": "assistant",
            "content": "Check the harbor wind and tide. ".repeat(1 + i % 3)
        }));
    }
    msgs.push(json!({"role": "user", "content": "Latest report?"}));
    Value::Array(msgs)
}

impl Harness {
    fn open(cx: &mut TestAppContext, pairs: usize, started_ago_s: f64) -> Self {
        install_test_guards();
        let (rt, wire, events, wake) = synth_runtime();
        let opts = RuntimeOptions {
            single_instance_enabled: false,
            ..Default::default()
        };
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let started = wall - started_ago_s;
        cx.update(|app| {
            register_globals(app, opts.clone(), Some(rt));
            let c = &mut app.global_mut::<Pcg>().0;
            c.phase = Phase::Online;
            c.tabs[0].chat = Chat::snapshot(&json!({
                "session_id": "qw",
                "stored_session_id": "qw",
                "running": true,
                "execution_generation": 1,
                "revision": 1,
                "turn_started_at": started,
                "info": {"turn_started_at": started},
                "messages": snapshot_msgs(pairs),
            }));
        });
        let win = cx.open_window(size(px(1060.), px(600.)), |_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                opts,
                cx,
            )
        });
        win.update(cx, |ws, w, c| {
            ws.sync_live_after(w, c);
            ws.start_live_pump(w, c);
            w.activate_window();
            w.focus(&ws.focus, c);
        })
        .unwrap();
        cx.run_until_parked();
        Self {
            win,
            events,
            wake,
            wire,
        }
    }

    fn send(&self, cx: &mut TestAppContext, batch: impl IntoIterator<Item = Event>) -> [u64; 2] {
        let before = work::so_far();
        for item in batch {
            self.events.send(item).unwrap();
        }
        self.wake.signal();
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        let now = work::so_far();
        [
            now.window_builds - before.window_builds,
            now.chat_builds - before.chat_builds,
        ]
    }

    /// The requests of this kind since the last look.
    fn asked(&mut self, name: &str) -> Vec<u64> {
        let mut asked = Vec::new();
        while let Ok(command) = self.wire.try_recv() {
            if let Command::Rpc { id, method, .. } = command
                && method == name
            {
                asked.push(id);
            }
        }
        asked
    }

    /// Asks which branches the subagents work on, and drops the drawings so far.
    fn ask_branches(&mut self, cx: &mut TestAppContext) -> u64 {
        cx.update(|cx| {
            let client = &mut cx.global_mut::<Pcg>().0;
            assert!(client.refresh_session_worktrees(client.view_id, Instant::now()));
        });
        self.asked("session.worktrees")[0]
    }

    fn hold(&self, cx: &mut TestAppContext) {
        for _ in 0..4 {
            self.win
                .update(cx, |ws, w, c| scroll_page_key(ws, "pageup", w, c))
                .unwrap();
            cx.run_until_parked();
        }
        for _ in 0..12 {
            cx.background_executor
                .advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }
}

#[gpui::test]
fn settling_wait_tick_skips_redraw_and_keeps_offscreen_plain_stream_quiet(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let h = Harness::open(cx, 48, 20.0);
    h.send(cx, [ev("message.start", json!({}))]);
    h.send(cx, [ev("message.delta", json!({"text": "Wind:"}))]);
    h.hold(cx);
    assert_eq!(
        h.send(cx, [ev("message.delta", json!({"text": " fast"}))]),
        [0, 0]
    );

    let (started, elapsed0, t_send) = h
        .win
        .read_with(cx, |ws, cx| {
            let started = cx.global::<Pcg>().0.tabs[0].chat.turn_started().unwrap();
            assert!(ws.workspace.transcript.wait.settling);
            (
                started,
                ws.workspace.transcript.wait.elapsed_s,
                Instant::now(),
            )
        })
        .unwrap();
    // Advance just past the next whole second (< 2s TURN_QUIET after last delta so settling stays true).
    let next_sec = started + Duration::from_secs(elapsed0 + 1) + Duration::from_millis(50);
    assert!(next_sec.saturating_duration_since(t_send) < Duration::from_millis(1_800));
    let before = work::so_far();
    let drew = h
        .win
        .update(cx, |ws, _, c| {
            let d = tick_polls_at(ws, true, next_sec, 2_000, c);
            assert!(ws.workspace.transcript.wait.settling);
            assert_eq!(ws.workspace.transcript.wait.elapsed_s, elapsed0 + 1);
            d
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!drew, "settling elapsed_s-only tick must not redraw");
    assert_eq!(work::so_far().chat_builds, before.chat_builds);

    // Real tick_polls with a stale elapsed_s while settling must not set chat.due
    // or veto the next plain-text offscreen delta.
    let before_real = work::so_far();
    h.win
        .update(cx, |ws, w, c| {
            ws.workspace.transcript.wait.elapsed_s = 1;
            ws.workspace.transcript.wait.settling = true;
            tick_polls(ws, w, c);
            assert!(ws.workspace.transcript.wait.settling);
            assert!(ws.workspace.transcript.wait.elapsed_s >= 19);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(work::so_far().chat_builds, before_real.chat_builds);
    assert_eq!(
        h.send(cx, [ev("message.delta", json!({"text": " north"}))]),
        [0, 0]
    );

    // Jump to bottom and let the turn go quiet: settling -> false must redraw at once
    // with the exact elapsed time, and subsequent visible ticks must keep redrawing.
    h.win
        .update(cx, |ws, w, c| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, c);
        })
        .unwrap();
    cx.run_until_parked();
    // Deliver one more delta right before ticking at `t_quiet` so QuietClock anchors exactly there.
    cx.update(|app| {
        app.global_mut::<Pcg>().0.tabs[0]
            .chat
            .receive(&json!({"type": "message.delta", "payload": {"text": "!"}}));
    });
    let t_quiet = Instant::now() + Duration::from_secs(30);
    let _ = h
        .win
        .update(cx, |ws, _, c| {
            let d = tick_polls_at(ws, true, t_quiet, 3_000, c);
            assert!(ws.workspace.transcript.wait.settling);
            d
        })
        .unwrap();
    let drew_transition = h
        .win
        .update(cx, |ws, _, c| {
            let d = tick_polls_at(ws, true, t_quiet + Duration::from_secs(3), 6_000, c);
            assert!(!ws.workspace.transcript.wait.settling);
            assert!(ws.workspace.transcript.wait.stalled);
            assert_eq!(ws.workspace.transcript.wait.elapsed_s, 3);
            d
        })
        .unwrap();
    assert!(drew_transition);
    let drew_visible = h
        .win
        .update(cx, |ws, _, c| {
            let d = tick_polls_at(ws, true, t_quiet + Duration::from_secs(4), 7_000, c);
            assert_eq!(ws.workspace.transcript.wait.elapsed_s, 4);
            d
        })
        .unwrap();
    assert!(drew_visible);
}

#[gpui::test]
fn offscreen_wait_row_skips_redraw_until_revealed_or_a11y_active(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let h = Harness::open(cx, 48, 25.0);
    let mut vx = VisualTestContext::from_window(h.win.into(), cx);
    let t0 = Instant::now() + Duration::from_secs(40);
    // Ttft (no assistant reply yet): settling is false and the wait row is visible.
    h.win
        .read_with(&vx, |ws, _| {
            assert_eq!(ws.workspace.transcript.wait.kind, WaitPhaseKind::Ttft);
            assert!(!ws.workspace.transcript.wait.settling);
        })
        .unwrap();
    let _ = h
        .win
        .update(&mut vx, |ws, _, c| tick_polls_at(ws, true, t0, 1_000, c))
        .unwrap();
    assert!(
        h.win
            .update(&mut vx, |ws, _, c| {
                tick_polls_at(ws, true, t0 + Duration::from_secs(1), 2_000, c)
            })
            .unwrap()
    );
    assert!(vx.debug_bounds("transcript-activity-timer").is_some());

    // Partial scroll near the bottom keeps the visible wait row ticking.
    h.win
        .update(&mut vx, |ws, _, c| {
            let mut p = ws.transcript_scroll.offset();
            p.y += px(24.);
            ws.transcript_scroll.set_offset(p);
            c.notify();
        })
        .unwrap();
    vx.run_until_parked();
    assert!(
        h.win
            .update(&mut vx, |ws, _, c| {
                tick_polls_at(ws, true, t0 + Duration::from_secs(2), 3_000, c)
            })
            .unwrap()
    );

    // Scroll far above the bottom: elapsed_s keeps updating without redrawing.
    for _ in 0..4 {
        h.win
            .update(&mut vx, |ws, w, c| scroll_page_key(ws, "pageup", w, c))
            .unwrap();
        vx.run_until_parked();
    }
    let before = work::so_far();
    let want = h
        .win
        .update(&mut vx, |ws, _, c| {
            assert!(ws.transcript_pill.is_visible());
            assert!(!tick_polls_at(
                ws,
                true,
                t0 + Duration::from_secs(3),
                4_000,
                c
            ));
            assert!(!tick_polls_at(
                ws,
                true,
                t0 + Duration::from_secs(4),
                5_000,
                c
            ));
            ws.workspace.transcript.wait.elapsed_s
        })
        .unwrap();
    vx.run_until_parked();
    assert_eq!(work::so_far().chat_builds, before.chat_builds);

    // Unrendered scroll jump back to bottom must not be treated as offscreen.
    assert!(
        h.win
            .update(&mut vx, |ws, _, c| {
                let max_y = ws.transcript_scroll.max_offset().y;
                ws.transcript_scroll.set_offset(point(px(0.), -max_y));
                let d = tick_polls_at(ws, true, t0 + Duration::from_secs(5), 6_000, c);
                assert_eq!(ws.workspace.transcript.wait.elapsed_s, want + 1);
                c.notify();
                d
            })
            .unwrap()
    );
    vx.run_until_parked();
    // Scroll back up, settle, tick without redraw, then reveal via ScrollToBottom
    // and confirm the first rebuilt frame carries the fresh elapsed_s with no extra tick.
    for _ in 0..4 {
        h.win
            .update(&mut vx, |ws, w, c| scroll_page_key(ws, "pageup", w, c))
            .unwrap();
        vx.run_until_parked();
    }
    let fresh = h
        .win
        .update(&mut vx, |ws, _, c| {
            assert!(!tick_polls_at(
                ws,
                true,
                t0 + Duration::from_secs(7),
                8_000,
                c
            ));
            ws.workspace.transcript.wait.elapsed_s
        })
        .unwrap();
    assert_eq!(fresh, want + 3);
    let before_jump = work::so_far();
    h.win
        .update(&mut vx, |ws, w, c| {
            ws.handle_transcript_action_in(TranscriptAction::ScrollToBottom, w, c);
        })
        .unwrap();
    vx.run_until_parked();
    assert!(work::so_far().chat_builds > before_jump.chat_builds);
    h.win
        .read_with(&vx, |ws, _| {
            assert_eq!(ws.workspace.transcript.wait.elapsed_s, fresh);
        })
        .unwrap();
    assert!(vx.debug_bounds("transcript-activity-timer").is_some());

    // Real tick_polls stays quiet offscreen until accessibility is active.
    for _ in 0..4 {
        h.win
            .update(&mut vx, |ws, w, c| scroll_page_key(ws, "pageup", w, c))
            .unwrap();
        vx.run_until_parked();
    }
    let b_quiet = work::so_far();
    h.win
        .update(&mut vx, |ws, w, c| {
            ws.workspace.transcript.wait.elapsed_s = 1;
            tick_polls(ws, w, c);
            assert!(ws.workspace.transcript.wait.elapsed_s >= 20);
        })
        .unwrap();
    vx.run_until_parked();
    assert_eq!(work::so_far().chat_builds, b_quiet.chat_builds);

    vx.simulate_accessibility_activation();
    vx.run_until_parked();
    let b_a11y = work::so_far();
    h.win
        .update(&mut vx, |ws, w, c| {
            assert!(w.is_a11y_active());
            ws.workspace.transcript.wait.elapsed_s = 1;
            tick_polls(ws, w, c);
            assert!(ws.workspace.transcript.wait.elapsed_s >= 20);
        })
        .unwrap();
    vx.run_until_parked();
    assert!(work::so_far().chat_builds > b_a11y.chat_builds);
}

#[gpui::test]
fn visible_reasoning_and_subagent_timers_keep_ticking(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let h = Harness::open(cx, 2, 15.0);
    cx.update(|app| app.global_mut::<Pcg>().0.show_reasoning = true);
    h.send(cx, [ev("message.start", json!({}))]);
    h.send(cx, [ev("reasoning.delta", json!({"text": "Checking"}))]);
    let t0 = Instant::now();
    let th0 = h
        .win
        .read_with(cx, |ws, _| {
            assert!(ws.workspace.transcript.wait.settling);
            ws.workspace.transcript.wait.thinking_elapsed_s
        })
        .unwrap();
    // Visible reasoning timer ticks thinking_elapsed_s even while settling is true (< 2s TURN_QUIET).
    assert!(
        h.win
            .update(cx, |ws, _, c| {
                let d = tick_polls_at(ws, true, t0 + Duration::from_millis(1_100), 2_000, c);
                assert!(ws.workspace.transcript.wait.settling);
                assert!(ws.workspace.transcript.wait.thinking_elapsed_s > th0);
                d
            })
            .unwrap()
    );

    // Subagent elapsed clock keeps redrawing when expanded even during settling prose.
    h.send(cx, [ev("message.delta", json!({"text": "Answer"}))]);
    h.win
        .update(cx, |ws, _, _| {
            ws.workspace.composer.status_drawer_open = true;
            ws.workspace.composer.subagents.expanded = true;
            ws.workspace.composer.subagents.live = vec![SubagentProgress {
                id: "sa-1".into(),
                parent_id: None,
                goal: "Check".into(),
                session_id: Some("qw".into()),
                delegation_id: Some("del-1".into()),
                model: Some("model-a".into()),
                status: SubagentStatus::Running,
                task_count: 1,
                task_index: 0,
                started_at_ms: 1_000,
                updated_at_ms: 1_000,
                duration_ms: None,
                summary: None,
                current_tool: None,
                stream: vec![],
            }];
            ws.workspace.composer.subagents.now_ms = 2_000;
        })
        .unwrap();
    let t1 = t0 + Duration::from_secs(5);
    let _ = h
        .win
        .update(cx, |ws, _, c| tick_polls_at(ws, true, t1, 3_000, c))
        .unwrap();
    assert!(
        h.win
            .update(cx, |ws, _, c| {
                let d = tick_polls_at(ws, true, t1 + Duration::from_secs(1), 4_000, c);
                assert_eq!(ws.workspace.composer.subagents.now_ms, 4_000);
                d
            })
            .unwrap()
    );
}

#[gpui::test]
fn hidden_window_non_native_nav_and_empty_chat_defer_wait_redraw(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let h = Harness::open(cx, 1, 25.0);
    let t2 = Instant::now() + Duration::from_secs(10);
    let _ = h
        .win
        .update(cx, |ws, _, c| {
            ws.shell.active_nav = NavDestination::Settings;
            tick_polls_at(ws, true, t2, 1_000, c)
        })
        .unwrap();
    assert!(
        !h.win
            .update(cx, |ws, _, c| {
                let prev = ws.workspace.transcript.wait.elapsed_s;
                let d = tick_polls_at(ws, true, t2 + Duration::from_secs(1), 2_000, c);
                assert_eq!(ws.workspace.transcript.wait.elapsed_s, prev + 1);
                d
            })
            .unwrap()
    );
    h.win
        .update(cx, |ws, _, c| {
            ws.shell.active_nav = NavDestination::Chats;
            c.notify();
        })
        .unwrap();
    cx.run_until_parked();
    cx.simulate_window_visibility_change(h.win.into(), WindowVisibility::Hidden);
    cx.run_until_parked();
    let b_hidden = work::so_far();
    assert!(
        !h.win
            .update(cx, |ws, _, c| {
                let prev = ws.workspace.transcript.wait.elapsed_s;
                let d = tick_polls_at(ws, false, t2 + Duration::from_secs(2), 3_000, c);
                assert_eq!(ws.workspace.transcript.wait.elapsed_s, prev + 1);
                d
            })
            .unwrap()
    );
    cx.run_until_parked();
    assert_eq!(work::so_far().chat_builds, b_hidden.chat_builds);
    cx.simulate_window_visibility_change(h.win.into(), WindowVisibility::Visible);
    cx.run_until_parked();
    assert!(work::so_far().chat_builds > b_hidden.chat_builds);

    // Empty busy transcript never mounts a wait row, so elapsed ticks stay quiet.
    assert!(
        !h.win
            .update(cx, |ws, _, c| {
                ws.workspace.transcript.messages.clear();
                let _ = tick_polls_at(ws, true, t2 + Duration::from_secs(3), 4_000, c);
                let prev = ws.workspace.transcript.wait.elapsed_s;
                let d = tick_polls_at(ws, true, t2 + Duration::from_secs(4), 5_000, c);
                assert_eq!(ws.workspace.transcript.wait.elapsed_s, prev + 1);
                d
            })
            .unwrap()
    );
}

#[gpui::test]
fn the_same_branches_again_draw_nothing_and_new_ones_draw_once(cx: &mut TestAppContext) {
    let _pin = crate::live_project::reuse::pin_epoch_s(120);
    let mut h = Harness::open(cx, 1, 25.0);
    let start = [
        "subagent.start",
        "You are a read-only worker.\nscanId: scan_1\nattemptId: att_1",
    ];
    let child = json!({"subagent_id": "sa-1", "goal": start[1], "status": "running"});
    h.send(cx, [ev(start[0], child)]);
    h.win
        .update(cx, |ws, _, _| {
            ws.workspace.composer.status_drawer_open = true;
            ws.workspace.composer.subagents.expanded = true;
            assert_eq!(ws.workspace.composer.subagents.live.len(), 1);
        })
        .unwrap();
    let base = Instant::now();
    let mut drawn = Vec::new();
    for (round, branch) in ["main", "main", "main", "fix-login"]
        .into_iter()
        .enumerate()
    {
        let now = base + Duration::from_secs(11 * (round as u64 + 1));
        h.win
            .update(cx, |ws, _, c| tick_polls_at(ws, true, now, 5_000, c))
            .unwrap();
        cx.run_until_parked();
        let asked = h.asked("session.worktrees");
        assert_eq!(asked.len(), 1, "round {round}");
        let row = json!({"path": "/w", "repo": "/w", "subagent_id": "sa-1", "branch": branch});
        let result = Ok(json!({"worktrees": [row]}));
        // Let the clocks catch up, early in a second, so only the answer can draw.
        loop {
            let shown = h.win.read_with(cx, |ws, cx| {
                let turn = cx.global::<Pcg>().0.tabs[0].chat.turn_started().unwrap();
                let row = ws.workspace.composer.subagents.live[0].started_at_ms;
                let row = crate::subagent_glue::current_epoch_ms() - row;
                (turn.elapsed().subsec_millis(), row.rem_euclid(1_000))
            });
            if matches!(shown.unwrap(), (0..=700, 0..=700)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        h.send(cx, []);
        drawn.push(
            h.send(
                cx,
                [Event::Result {
                    id: asked[0],
                    result,
                }],
            )[1],
        );
    }
    assert_eq!(drawn[1..], [0, 0, 1], "chat drawings per answer");
}

/// An answer about branches that changes nothing.
fn same_branches(id: u64) -> Event {
    Event::Result {
        id,
        result: Ok(json!({"worktrees": []})),
    }
}

/// Drains `batch` once and says whether a window has to draw.
fn news(h: &Harness, cx: &mut TestAppContext, batch: impl IntoIterator<Item = Event>) -> bool {
    for event in batch {
        h.events.send(event).unwrap();
    }
    let drained = cx.update(crate::live_client::live_pump::drain_into_client);
    drained.expect("a client").0
}

#[gpui::test]
fn an_idle_answer_hides_no_other_event(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, 1, 25.0);
    let delta = || ev("message.delta", json!({"text": "Wind"}));
    let id = h.ask_branches(cx);
    assert!(!news(&h, cx, [same_branches(id)]), "nothing changed");

    // Counted between two drains.
    cx.update(|cx| cx.global_mut::<Pcg>().0.binding += 1);
    let id = h.ask_branches(cx);
    cx.update(|cx| cx.global_mut::<Pcg>().0.event(same_branches(id)));
    assert!(news(&h, cx, [delta()]), "the reply grew");

    // In one batch with it.
    cx.update(|cx| cx.global_mut::<Pcg>().0.binding += 1);
    let id = h.ask_branches(cx);
    assert!(news(&h, cx, [same_branches(id), delta()]));

    // A lost connection ends the open request too.
    cx.update(|cx| cx.global_mut::<Pcg>().0.binding += 1);
    h.ask_branches(cx);
    assert!(news(&h, cx, [Event::Disconnected("gone".into())]));
}

#[gpui::test]
fn a_message_that_leaves_beside_an_idle_answer_draws(cx: &mut TestAppContext) {
    use wings_protocol::core::send_gate::{Answer, Passed, SendGate};
    let mut h = Harness::open(cx, 1, 25.0);
    let id = h.ask_branches(cx);
    h.events.send(same_branches(id)).unwrap();
    // In one update, before the app looks at the files itself.
    let (before, drained, after) = cx.update(|cx| {
        let client = &mut cx.global_mut::<Pcg>().0;
        client.chat.busy = false;
        client.set_send_gate(SendGate::Ask);
        client.draft = "hello".into();
        assert!(client.send_checked());
        let seq = client.take_asks()[0].seq;
        // The plugins are done while a file is still being read; then the person stops that.
        let file = Attachment::Bytes {
            name: "a.txt".into(),
            data: vec![b'a'],
        };
        client.stage_files(client.view_id, vec![file], || {});
        let text = "hello".into();
        let passed = Passed {
            text,
            ..Passed::default()
        };
        client.answer_ask(seq, Answer::Send(passed));
        client.cancel_file_read();
        let before = client.unsent_rev();
        let drained = crate::live_client::live_pump::drain_into_client(cx);
        (before, drained, cx.global::<Pcg>().0.unsent_rev())
    });
    assert_eq!(h.asked("prompt.submit").len(), 1);
    assert_ne!(before, after, "it left during the drain");
    assert!(drained.expect("a client").0, "the message left");
}

#[gpui::test]
fn the_same_branches_leave_the_sidebar_alone_and_a_new_count_draws_it(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, 1, 25.0);
    cx.update(|cx| {
        let row = wings_protocol::core::Session {
            id: "qw".into(),
            title: "Harbor".into(),
            detail: String::new(),
            active_at: 100.0,
            busy: true,
        };
        cx.global_mut::<Pcg>().0.sessions.push(row);
    });
    let child = |id: &str, status: &str| {
        let kind = match status {
            "running" => "subagent.start",
            _ => "subagent.complete",
        };
        ev(
            kind,
            json!({"subagent_id": id, "goal": "Check", "status": status}),
        )
    };
    h.send(cx, [child("a", "running"), child("b", "running")]);
    let count = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let client = &cx.global::<Pcg>().0;
            client.tab_subagents(&client.tabs[0]).count
        })
    };
    assert_eq!(count(cx), 2);
    h.send(cx, []);

    let id = h.ask_branches(cx);
    let before = work::so_far();
    h.send(cx, [same_branches(id)]);
    assert_eq!(work::so_far().sidebar_builds, before.sidebar_builds);
    assert_eq!(count(cx), 2);

    // In one batch with an answer that changes nothing.
    cx.update(|cx| cx.global_mut::<Pcg>().0.binding += 1);
    let id = h.ask_branches(cx);
    let before = work::so_far();
    h.send(cx, [child("a", "completed"), same_branches(id)]);
    assert_eq!(count(cx), 1);
    assert!(work::so_far().sidebar_builds > before.sidebar_builds);
}
