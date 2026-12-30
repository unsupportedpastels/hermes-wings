use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::direct_conn;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::json;
use std::time::Duration;
use tokio::sync::mpsc::unbounded_channel;
use wings_protocol::core::{Client, Phase};

struct Spoken {
    job: SpeakJob,
    cancel: Arc<AtomicBool>,
    done: async_channel::Sender<Out>,
}

#[derive(Default)]
struct LeaseLog {
    leases: Vec<bool>,
    calls: Vec<(String, String, bool)>,
}

#[derive(Default)]
struct Log {
    spoken: Vec<Spoken>,
    /// Kept behind its own `Arc` so the `wings-tts-lease` OS thread can never drop `Spoken`
    /// channels (and wake GPUI `TestScheduler` local tasks) from the wrong thread.
    leases: Arc<Mutex<LeaseLog>>,
}
type Shared = Arc<Mutex<Log>>;

fn lease_log(log: &Shared) -> Arc<Mutex<LeaseLog>> {
    Arc::clone(&log.lock().unwrap().leases)
}

impl Drop for SpeakController {
    fn drop(&mut self) {
        for handle in self.lease_threads.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Records speech and lease calls. Each speech lasts until [`end`] reports it.
fn fake_io(log: &Shared) -> SpeechIo {
    let l1 = Arc::clone(log);
    let leases = lease_log(log);
    SpeechIo {
        available: || true,
        speak: Arc::new(move |job, cancel| {
            let (done, rx) = async_channel::bounded(1);
            l1.lock().unwrap().spoken.push(Spoken { job, cancel, done });
            rx
        }),
        lease: Arc::new(move |conn, profile, active| {
            let mut g = leases.lock().unwrap();
            g.leases.push(active);
            g.calls.push((conn.url.clone(), profile.to_owned(), active));
        }),
    }
}

/// Ends the newest speech with `out`.
fn end(log: &Shared, vcx: &mut VisualTestContext, out: Out) {
    let done = log.lock().unwrap().spoken.last().unwrap().done.clone();
    done.try_send(out).unwrap();
    vcx.run_until_parked();
}

fn open(cx: &mut TestAppContext) -> (WindowHandle<Ws>, VisualTestContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(unbounded_channel().0);
        client.phase = Phase::Online;
        let mut tab = Tab::new(1);
        (tab.chat.id, tab.chat.stored) = ("sess-1".into(), "sess-1".into());
        client.tabs = vec![tab];
        cx.set_global(Pcg(client));
    });
    let base = LoadedWorkspace::empty(None);
    let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(cx, |ws, _, _| {
        let conn = direct_conn("http://127.0.0.1:9".into(), "tok-secret-42".into());
        ws.secondary.upstream().set_connection(Some(conn));
    })
    .unwrap();
    (win, vcx)
}

/// Runs one live turn that settles `text`, syncing as the client does.
fn turn(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, text: &str) {
    win.update(vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
        on_sync(ws, cx);
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            chat.receive(&json!({"type": "message.complete", "payload": {"text": text}}));
            chat.busy = false;
        });
        on_sync(ws, cx);
    })
    .unwrap();
}

/// Lease calls run on their own thread, outside the test scheduler.
fn wait_leases(log: &Shared, want: &[bool]) {
    let leases = lease_log(log);
    for _ in 0..15_000 {
        if leases.lock().unwrap().leases == want {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("lease calls never matched {want:?}");
}

fn spoken(log: &Shared) -> Vec<String> {
    let log = log.lock().unwrap();
    log.spoken.iter().map(|s| s.job.text.clone()).collect()
}

#[gpui::test]
fn toggle_on_skips_old_replies_speaks_new_ones_and_off_cuts_speech(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let log = Shared::default();
    turn(win, &mut vcx, "Old reply");
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_default_global::<SpeakController, _>(|c, _| c.io = fake_io(&log));
        toggle_speak_replies(ws, cx);
        assert!(ws.workspace.composer.speak_replies && ws.shell.toasts.is_empty());
        on_sync(ws, cx);
    })
    .unwrap();
    wait_leases(&log, &[true]);
    assert!(spoken(&log).is_empty());

    turn(win, &mut vcx, "First");
    assert_eq!(spoken(&log), ["First"]);
    assert_eq!(log.lock().unwrap().spoken[0].job.profile, "default");
    // Two replies land during playback: only the newest waits, and it follows the first.
    turn(win, &mut vcx, "Second");
    turn(win, &mut vcx, "Third");
    vcx.run_until_parked();
    assert_eq!(spoken(&log), ["First"]);
    end(&log, &mut vcx, Ok(()));
    assert_eq!(spoken(&log), ["First", "Third"]);
    end(&log, &mut vcx, Ok(()));

    turn(win, &mut vcx, "Fourth");
    assert_eq!(spoken(&log).len(), 3);
    win.update(&mut vcx, |ws, _, cx| {
        toggle_speak_replies(ws, cx);
        assert!(!ws.workspace.composer.speak_replies);
    })
    .unwrap();
    assert!(log.lock().unwrap().spoken[2].cancel.load(Ordering::Acquire));
    // A late failure from speech that was cut is not reported.
    end(&log, &mut vcx, Err("late".into()));
    wait_leases(&log, &[true, false]);
    turn(win, &mut vcx, "Fifth");
    vcx.run_until_parked();
    assert_eq!(spoken(&log).len(), 3);
    win.read_with(&vcx, |ws, _| assert!(ws.shell.toasts.is_empty()))
        .unwrap();
}

#[gpui::test]
fn failures_toast_without_secrets_and_the_guarded_default_never_plays(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let log = Shared::default();
    win.update(&mut vcx, |ws, _, cx| {
        // Test guards deny real output, so the default controller refuses to turn on.
        toggle_speak_replies(ws, cx);
        assert!(!ws.workspace.composer.speak_replies);
        let toast = ws.shell.toasts.pop().unwrap();
        assert_eq!(toast.message.as_deref(), Some(NO_OUTPUT_MSG));
        let job = SpeakJob {
            conn: crate::voice_ctrl::active_conn(ws).unwrap(),
            profile: "default".into(),
            text: "hi".into(),
            started: None,
        };
        let out = start_speaking(job, Arc::default()).recv_blocking();
        assert_eq!(out, Ok(Err(NO_OUTPUT_MSG.to_owned())));
        cx.update_global::<SpeakController, _>(|c, _| c.io = fake_io(&log));
        toggle_speak_replies(ws, cx);
    })
    .unwrap();
    turn(win, &mut vcx, "Hello");
    end(&log, &mut vcx, Err("key tok-secret-42 rejected".into()));
    win.update(&mut vcx, |ws, _, cx| {
        let msg = ws.shell.toasts[0].message.clone().unwrap();
        assert!(msg.contains("rejected") && !msg.contains("tok-secret-42"));
        // Recording cuts speech through the same stop.
        cx.update_global::<SpeakController, _>(|c, _| assert!(c.active.is_none()));
        stop_speaking(cx);
    })
    .unwrap();
}

#[gpui::test]
fn offline_toggle_is_refused_and_sync_projects_the_shared_setting(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    win.update(&mut vcx, |ws, _, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        toggle_speak_replies(ws, cx);
        assert!(!ws.workspace.composer.speak_replies);
        let toast = ws.shell.toasts.pop().unwrap();
        assert_eq!(toast.message.as_deref(), Some(OFFLINE_MSG));
        assert_eq!(toast.tone, ToastTone::Neutral);
        // Another window turned it on: this one follows at its next sync.
        cx.update_global::<SpeakController, _>(|c, _| c.enabled = Some(true));
        on_sync(ws, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.workspace.composer.speak_replies);
        // Turning it off never needs a connection.
        toggle_speak_replies(ws, cx);
        assert!(!ws.workspace.composer.speak_replies);
    })
    .unwrap();
}

#[test]
fn turn_tracking_ignores_history_errors_and_duplicate_windows() {
    let mut c = SpeakController::default();
    let (w1, w2) = (EntityId::from(1u64), EntityId::from(2u64));
    let at = |running, reply_key| Watched {
        connection_id: "http://127.0.0.1:9".into(),
        profile: "default".into(),
        view_id: 1,
        binding: 0,
        session_id: "s".into(),
        running,
        reply_key,
        outcome: TurnOutcomeEpoch::default(),
    };
    assert!(!c.turn_finished(w1, at(false, Some(3)), false));
    // Older messages paged in while idle are not a new reply.
    assert!(!c.turn_finished(w1, at(false, Some(9)), false));
    assert!(!c.turn_finished(w1, at(true, Some(9)), false));
    assert!(!c.turn_finished(w2, at(true, Some(9)), false));
    // The reply settles one sync before the turn ends.
    assert!(!c.turn_finished(w1, at(true, Some(10)), false));
    assert!(c.turn_finished(w1, at(false, Some(10)), false));
    assert!(!c.turn_finished(w2, at(false, Some(10)), false));
    assert!(!c.turn_finished(w1, at(true, Some(10)), false));
    assert!(!c.turn_finished(w1, at(false, Some(11)), true));
    let mut tab = Tab::new(1);
    assert_eq!(latest_reply(&tab), None);
    tab.chat
        .receive(&json!({"type": "message.complete", "payload": {"text": " Hi. "}}));
    assert_eq!(latest_reply(&tab).as_deref(), Some("Hi."));
}

fn enable_with(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, log: &Shared) {
    win.update(vcx, |ws, _, cx| {
        cx.update_default_global::<SpeakController, _>(|c, _| c.io = fake_io(log));
        toggle_speak_replies(ws, cx);
    })
    .unwrap();
}

fn attach_window(cx: &mut TestAppContext, url: &str) -> WindowHandle<Ws> {
    let base = LoadedWorkspace::empty(None);
    let win = cx.add_window(|_, cx| {
        Ws::from_loaded(
            base,
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    });
    win.update(cx, |ws, _, _| {
        ws.secondary
            .upstream()
            .set_connection(Some(direct_conn(url.into(), "tok-secret-42".into())));
    })
    .unwrap();
    win
}

fn wait_lease_calls(log: &Shared, pred: impl Fn(&[(String, String, bool)]) -> bool) {
    let leases = lease_log(log);
    for _ in 0..15_000 {
        if pred(&leases.lock().unwrap().calls) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!(
        "lease calls never satisfied predicate: {:?}",
        leases.lock().unwrap().calls
    );
}

#[gpui::test]
fn b3_stop_and_interrupted_completions_never_speak_partial_output(cx: &mut TestAppContext) {
    let (win, mut vcx) = open(cx);
    let log = Shared::default();
    enable_with(win, &mut vcx, &log);
    wait_leases(&log, &[true]);

    // Stop receipt calls chat.finish() after a streamed fragment: zero jobs launched.
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let chat = &mut g.0.tabs[0].chat;
            chat.receive(&json!({"type": "message.delta", "payload": {"text": "Partial"}}));
        });
        on_sync(ws, cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.finish());
        on_sync(ws, cx);
    })
    .unwrap();
    assert!(spoken(&log).is_empty());

    // Interrupted/errored message.complete also launches zero jobs.
    for payload in [
        json!({"text": "Cut", "status": "interrupted"}),
        json!({"text": "Cut2", "outcome": "cancelled"}),
        json!({"text": "Err", "status": "error", "error": "boom"}),
    ] {
        win.update(&mut vcx, |ws, _, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
            on_sync(ws, cx);
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.tabs[0]
                    .chat
                    .receive(&json!({"type": "message.complete", "payload": payload}));
            });
            on_sync(ws, cx);
        })
        .unwrap();
    }
    assert!(spoken(&log).is_empty());

    // Epoch guard suppresses paused interrupted completion without a Stopped row.
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
        on_sync(ws, cx);
        wings_protocol::tts::note_turn_interrupted(1);
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0].chat.receive(&json!({
                "type": "message.complete",
                "payload": {"text": "Paused", "status": "interrupted", "paused": true}
            }));
        });
        on_sync(ws, cx);
    })
    .unwrap();
    assert!(spoken(&log).is_empty());

    // A subsequent normal completion still speaks.
    turn(win, &mut vcx, "Complete");
    assert_eq!(spoken(&log), ["Complete"]);
}

#[gpui::test]
fn b4_two_windows_with_different_generations_share_one_playback_and_lease(cx: &mut TestAppContext) {
    let (w1, mut vcx) = open(cx);
    let log = Shared::default();
    w1.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 3)
        .unwrap();
    let w2 = attach_window(cx, "http://127.0.0.1:9");
    w2.update(&mut vcx, |ws, _, _| ws.live.connection_generation = 0)
        .unwrap();
    enable_with(w1, &mut vcx, &log);
    wait_leases(&log, &[true]);

    // Alternating syncs across different local generations do not re-acquire the lease.
    for _ in 0..3 {
        w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
        w1.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    }
    w1.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].chat.busy = true);
        on_sync(ws, cx);
    })
    .unwrap();
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[0]
                .chat
                .receive(&json!({"type": "message.complete", "payload": {"text": "Once"}}));
        });
    });
    w1.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    vcx.run_until_parked();
    assert_eq!(spoken(&log), ["Once"]);
    end(&log, &mut vcx, Ok(()));
    assert_eq!(spoken(&log), ["Once"]);
    assert_eq!(lease_log(&log).lock().unwrap().calls.len(), 1);

    // Interleaving a different session never lets a third window replay an already-spoken reply.
    let w3 = attach_window(cx, "http://127.0.0.1:9");
    let (e1, e2, e3) = (
        w1.entity(&vcx).unwrap().entity_id(),
        w2.entity(&vcx).unwrap().entity_id(),
        w3.entity(&vcx).unwrap().entity_id(),
    );
    vcx.update(|_, cx| {
        cx.update_global::<SpeakController, _>(|c, _| {
            let mk = |sid: &str, rk: u64, run: bool| Watched {
                connection_id: "http://127.0.0.1:9".into(),
                profile: "default".into(),
                view_id: if sid == "s1" { 1 } else { 2 },
                binding: 0,
                session_id: sid.into(),
                running: run,
                reply_key: Some(rk),
                outcome: TurnOutcomeEpoch::default(),
            };
            c.watched.clear();
            assert!(!c.turn_finished(e1, mk("s1", 10, true), false));
            assert!(!c.turn_finished(e2, mk("s2", 20, true), false));
            assert!(!c.turn_finished(e3, mk("s1", 10, true), false));
            assert!(c.turn_finished(e1, mk("s1", 11, false), false));
            assert!(c.turn_finished(e2, mk("s2", 21, false), false));
            assert!(!c.turn_finished(e3, mk("s1", 11, false), false));
        });
    });
}

#[gpui::test]
fn b5_lease_release_targets_acquiring_owner_after_switch_and_cleared_upstream(
    cx: &mut TestAppContext,
) {
    let (win, mut vcx) = open(cx);
    let log = Shared::default();
    enable_with(win, &mut vcx, &log);
    let url_a = "http://127.0.0.1:9".to_owned();
    let url_b = "http://127.0.0.1:10".to_owned();
    wait_lease_calls(&log, |c| c == [(url_a.clone(), "default".into(), true)]);

    // Switch to B without syncing, then disable: release goes to A, never B.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.active_profile = "ops".into();
        ws.secondary
            .upstream()
            .set_connection(Some(direct_conn(url_b.clone(), "tok-b".into())));
        toggle_speak_replies(ws, cx);
    })
    .unwrap();
    wait_lease_calls(&log, |c| {
        c == [
            (url_a.clone(), "default".into(), true),
            (url_a.clone(), "default".into(), false),
        ]
    });

    // Re-enable on A, replace with B via sync (releases A, acquires B), clear upstream, disable.
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.active_profile = "default".into();
        ws.secondary
            .upstream()
            .set_connection(Some(direct_conn(url_a.clone(), "tok-a".into())));
        toggle_speak_replies(ws, cx);
    })
    .unwrap();
    wait_lease_calls(&log, |c| c.len() == 3);
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.tabs[0].profile = "ops".into());
        ws.workspace.active_profile = "ops".into();
        ws.secondary
            .upstream()
            .set_connection(Some(direct_conn(url_b.clone(), "tok-b".into())));
        on_sync(ws, cx);
    })
    .unwrap();
    wait_lease_calls(&log, |c| c.len() == 5);
    win.update(&mut vcx, |ws, _, cx| {
        ws.secondary.upstream().set_connection(None);
        toggle_speak_replies(ws, cx);
    })
    .unwrap();
    wait_lease_calls(&log, |c| c.len() == 6);
    let calls = lease_log(&log).lock().unwrap().calls.clone();
    let a_seq: Vec<bool> = calls
        .iter()
        .filter(|(u, p, _)| u == &url_a && p == "default")
        .map(|x| x.2)
        .collect();
    let b_seq: Vec<bool> = calls
        .iter()
        .filter(|(u, p, _)| u == &url_b && p == "ops")
        .map(|x| x.2)
        .collect();
    assert_eq!(a_seq, [true, false, true, false]);
    assert_eq!(b_seq, [true, false]);
}

#[gpui::test]
fn b6_stale_jobs_cancel_on_tab_change_and_errors_toast_owning_window(cx: &mut TestAppContext) {
    let (w1, mut vcx) = open(cx);
    let w2 = attach_window(cx, "http://127.0.0.1:9");
    let log = Shared::default();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            let mut t2 = Tab::new(2);
            (t2.chat.id, t2.chat.stored) = ("sess-2".into(), "sess-2".into());
            g.0.tabs.push(t2);
            let mut t3 = Tab::new(3);
            (t3.chat.id, t3.chat.stored) = ("sess-3".into(), "sess-3".into());
            g.0.tabs.push(t3);
        });
    });
    w1.update(&mut vcx, |ws, _, _| {
        ws.live.last_timeline_rev = Some((1, 0, 0))
    })
    .unwrap();
    w2.update(&mut vcx, |ws, _, _| {
        ws.live.last_timeline_rev = Some((2, 0, 0))
    })
    .unwrap();
    enable_with(w1, &mut vcx, &log);
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();

    // W1 starts speaking A; W2 queues B behind it.
    turn(w1, &mut vcx, "From-1");
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.tabs[1].chat.busy = true));
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[1]
                .chat
                .receive(&json!({"type": "message.complete", "payload": {"text": "From-2"}}));
        });
    });
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    assert_eq!(spoken(&log), ["From-1"]);

    // W1 finishes; W2's queued job runs and fails -> toast lands in W2, NOT W1.
    end(&log, &mut vcx, Ok(()));
    assert_eq!(spoken(&log), ["From-1", "From-2"]);
    end(&log, &mut vcx, Err("boom".into()));
    w1.read_with(&vcx, |ws, _| assert!(ws.shell.toasts.is_empty()))
        .unwrap();
    w2.read_with(&vcx, |ws, _| assert_eq!(ws.shell.toasts.len(), 1))
        .unwrap();

    // Waiting job on W2 is dropped when W2 leaves its tab before W1 finishes.
    turn(w1, &mut vcx, "Hold-1");
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.tabs[1].chat.busy = true));
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.tabs[1]
                .chat
                .receive(&json!({"type": "message.complete", "payload": {"text": "Stale-2"}}));
        });
    });
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();
    w2.update(&mut vcx, |ws, _, cx| {
        ws.live.last_timeline_rev = Some((3, 0, 0));
        on_sync(ws, cx);
    })
    .unwrap();
    end(&log, &mut vcx, Ok(()));
    assert_eq!(spoken(&log), ["From-1", "From-2", "Hold-1"]);

    // Active job on W1 is canceled when W1 switches away from its tab.
    turn(w1, &mut vcx, "Active-1");
    assert_eq!(spoken(&log).len(), 4);
    w1.update(&mut vcx, |ws, _, cx| {
        ws.live.last_timeline_rev = Some((3, 0, 0));
        on_sync(ws, cx);
    })
    .unwrap();
    assert!(log.lock().unwrap().spoken[3].cancel.load(Ordering::Acquire));
    end(&log, &mut vcx, Err("late-after-switch".into()));
    w1.read_with(&vcx, |ws, _| assert!(ws.shell.toasts.is_empty()))
        .unwrap();
}

#[gpui::test]
fn b7_dictation_in_another_window_suppresses_speech_until_canceled_or_dropped(
    cx: &mut TestAppContext,
) {
    let (w1, mut vcx) = open(cx);
    let w2 = attach_window(cx, "http://127.0.0.1:9");
    let log = Shared::default();
    enable_with(w1, &mut vcx, &log);
    w2.update(&mut vcx, |ws, _, cx| on_sync(ws, cx)).unwrap();

    // W2 starts dictating; a reply finishing in W1 is suppressed.
    w2.update(&mut vcx, |ws, _, cx| {
        crate::voice_ctrl::begin_test_dictation(ws, cx);
        assert_eq!(crate::voice_ctrl::active_dictation_count(cx), 1);
    })
    .unwrap();
    turn(w1, &mut vcx, "Muted");
    assert!(spoken(&log).is_empty());

    // Canceling W2's dictation decrements the global count and re-enables speech in W1.
    w2.update(&mut vcx, |ws, _, cx| {
        crate::voice_ctrl::cancel_voice(ws);
        assert_eq!(crate::voice_ctrl::active_dictation_count(cx), 0);
    })
    .unwrap();
    turn(w1, &mut vcx, "Audible");
    assert_eq!(spoken(&log), ["Audible"]);
    end(&log, &mut vcx, Ok(()));

    // A failed start_capture_with also decrements the count back to 0.
    let (tx, rx) = std::sync::mpsc::channel();
    w2.update(&mut vcx, |ws, _, cx| {
        crate::voice_ctrl::start_capture_failing(ws, move || _ = rx.recv(), cx);
        assert_eq!(crate::voice_ctrl::active_dictation_count(cx), 1);
    })
    .unwrap();
    turn(w1, &mut vcx, "Muted-2");
    assert_eq!(spoken(&log), ["Audible"]);
    tx.send(()).unwrap();
    vcx.run_until_parked();
    w2.read_with(&vcx, |_, cx| {
        assert_eq!(crate::voice_ctrl::active_dictation_count(cx), 0);
    })
    .unwrap();

    // Closing a dictating window drops its VoiceController and decrements the count to 0.
    w2.update(&mut vcx, |ws, window, cx| {
        crate::voice_ctrl::begin_test_dictation(ws, cx);
        assert_eq!(crate::voice_ctrl::active_dictation_count(cx), 1);
        window.remove_window();
    })
    .unwrap();
    vcx.run_until_parked();
    w1.read_with(&vcx, |_, cx| {
        assert_eq!(crate::voice_ctrl::active_dictation_count(cx), 0);
    })
    .unwrap();
}

#[gpui::test]
fn the_button_reads_one_reply_and_a_second_click_stops(cx: &mut TestAppContext) {
    use wings_transcript::model::{MessageRole, TranscriptMessage};
    use wings_transcript::turn_facts::ReadAloud;
    let (win, mut vcx) = open(cx);
    let log = Shared::default();
    let reply = |id: &str, text: &str| TranscriptMessage {
        id: id.into(),
        role: MessageRole::Assistant,
        content: text.into(),
        ..TranscriptMessage::default()
    };
    let press = |vcx: &mut VisualTestContext, id: &str, full: bool| {
        win.update(vcx, |ws, _, cx| manual::toggle(ws, id, full, cx))
            .unwrap();
        vcx.run_until_parked();
    };
    let shown = |vcx: &mut VisualTestContext| {
        let state = win.update(vcx, |ws, _, cx| manual::state(ws, cx.entity_id(), cx));
        state.unwrap()
    };
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_default_global::<SpeakController, _>(|c, _| c.io = fake_io(&log));
        ws.workspace.transcript.messages = vec![reply("a", "One."), reply("b", "Two.")].into();
    })
    .unwrap();
    press(&mut vcx, "b", false);
    assert_eq!(
        shown(&mut vcx),
        (true, Some(("b".into(), ReadAloud::Preparing)))
    );
    // Only one voice: another reply waits for its own click.
    press(&mut vcx, "a", false);
    assert_eq!(spoken(&log), ["Two."]);
    let started = log.lock().unwrap().spoken[0].job.started.clone().unwrap();
    started.try_send(()).unwrap();
    vcx.run_until_parked();
    assert_eq!(shown(&mut vcx).1, Some(("b".into(), ReadAloud::Speaking)));
    press(&mut vcx, "b", false);
    assert!(log.lock().unwrap().spoken[0].cancel.load(Ordering::Acquire));
    assert_eq!(shown(&mut vcx), (false, None));
    // Shift reads the whole response. A voice conversation keeps the voice to itself.
    press(&mut vcx, "b", true);
    assert_eq!(spoken(&log), ["Two.", "One.\n\nTwo."]);
    end(&log, &mut vcx, Ok(()));
    win.update(&mut vcx, |ws, _, _| {
        ws.workspace.composer.voice_active = true
    })
    .unwrap();
    press(&mut vcx, "a", false);
    assert_eq!(spoken(&log).len(), 2);
}
#[path = "speech_exit_tests.rs"]
mod exit_tests;
