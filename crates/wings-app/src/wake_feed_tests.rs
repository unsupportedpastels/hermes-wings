use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::{Client, Phase};
use wings_sidebar::model::SidebarAction;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::direct_conn;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

type Ws = WingsWorkspace;
type Rx = UnboundedReceiver<Command>;

struct FakeStream {
    tx: async_channel::Sender<FrameItem>,
    dropped: Arc<AtomicBool>,
}

struct FakeOpenerState {
    opens: AtomicUsize,
    next_error: Mutex<VecDeque<AudioInError>>,
    streams: Mutex<Vec<FakeStream>>,
}

impl FakeOpenerState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            opens: AtomicUsize::new(0),
            next_error: Mutex::new(VecDeque::new()),
            streams: Mutex::new(Vec::new()),
        })
    }

    fn opener(self: &Arc<Self>) -> TestOpenerFn {
        let state = Arc::clone(self);
        Arc::new(move || {
            state.opens.fetch_add(1, Ordering::AcqRel);
            let (ready_tx, ready_rx) = async_channel::bounded(1);
            if let Some(err) = state.next_error.lock().unwrap().pop_front() {
                let _ = ready_tx.try_send(Err(err));
                return ready_rx;
            }
            let (tx, rx) = async_channel::bounded(256);
            let stop = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(AtomicBool::new(false));
            let dropped_hook = Arc::clone(&dropped);
            let stream = CaptureStream::with_drop_hook(rx, stop, move || {
                dropped_hook.store(true, Ordering::Release);
            });
            state
                .streams
                .lock()
                .unwrap()
                .push(FakeStream { tx, dropped });
            let _ = ready_tx.try_send(Ok(stream));
            ready_rx
        })
    }

    fn latest_tx(&self) -> async_channel::Sender<FrameItem> {
        self.streams.lock().unwrap().last().unwrap().tx.clone()
    }

    fn is_dropped(&self, idx: usize) -> bool {
        self.streams.lock().unwrap()[idx]
            .dropped
            .load(Ordering::Acquire)
    }

    fn open_count(&self) -> usize {
        self.opens.load(Ordering::Acquire)
    }
}

fn tagged_frame(tag: i16, peak: i16) -> Vec<i16> {
    let mut frame = vec![0i16; DEFAULT_FRAME];
    // Encode `tag` in base-20 digits (0..19) so quiet-frame tags stay strictly below QUIET_PEAK (33).
    frame[0] = (tag / 400) % 20;
    frame[1] = (tag / 20) % 20;
    frame[2] = tag % 20;
    frame[3] = peak;
    frame
}

fn quiet_frame(tag: i16) -> Vec<i16> {
    tagged_frame(tag, 5)
}

fn loud_frame(tag: i16) -> Vec<i16> {
    tagged_frame(tag, 500)
}

fn zero_frame() -> Vec<i16> {
    vec![0i16; DEFAULT_FRAME]
}

fn decode_b64_samples(b64: &str) -> Vec<i16> {
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u8;
    for byte in b64.bytes() {
        if byte == b'=' {
            break;
        }
        let val = table.iter().position(|&c| c == byte).unwrap() as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    let (pairs, rem) = out.as_chunks::<2>();
    assert!(rem.is_empty());
    pairs.iter().copied().map(i16::from_le_bytes).collect()
}

fn add_live_window(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    cx.add_window(|_, cx| {
        Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            RuntimeOptions::default(),
            cx,
        )
    })
}

fn open_app(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<Ws>,
    VisualTestContext,
    Rx,
    Arc<FakeOpenerState>,
) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    let (tx, mut rx) = unbounded_channel();
    let opener = FakeOpenerState::new();
    cx.update(|cx| {
        register_globals(cx, opts.clone(), None);
        let mut client = Client::new(tx);
        client.connect(direct_conn(
            "http://127.0.0.1:9".into(),
            "tok-secret-42".into(),
        ));
        client.phase = Phase::Online;
        cx.set_global(Pcg(client));
        set_test_opener(cx, opener.opener());
    });
    while rx.try_recv().is_ok() {}
    let base = LoadedWorkspace::empty(None);
    let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx, opener)
}

fn wake_call(rx: &mut Rx) -> Option<(u64, String, Value)> {
    std::iter::from_fn(|| rx.try_recv().ok()).find_map(|c| match c {
        Command::Rpc { id, method, params } if method.starts_with("wake.") => {
            Some((id, method, params))
        }
        _ => None,
    })
}

fn reply_ok(vcx: &mut VisualTestContext, id: u64, body: Value) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Ok(body),
            });
        });
    });
    vcx.run_until_parked();
}

fn reply_err(vcx: &mut VisualTestContext, id: u64, msg: &str) {
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.event(Event::Result {
                id,
                result: Err(msg.to_owned()),
            });
        });
    });
    vcx.run_until_parked();
}

fn answer(vcx: &mut VisualTestContext, rx: &mut Rx, method: &str, body: Value) -> Value {
    vcx.run_until_parked();
    let (id, got, params) = wake_call(rx).expect(method);
    assert_eq!(got, method);
    reply_ok(vcx, id, body);
    params
}

fn arm_client(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, rx: &mut Rx) {
    win.update(vcx, |ws, _, cx| ws.toggle_wake_word(cx))
        .unwrap();
    answer(
        vcx,
        rx,
        "wake.status",
        json!({"listening": false, "available": true, "enabled": false, "capture": "client"}),
    );
    let params = answer(
        vcx,
        rx,
        "wake.start",
        json!({"started": true, "capture": "client", "enabled_persisted": true, "sample_rate": 16000}),
    );
    assert_eq!(params["client_capture"], json!(true));
    assert_eq!(params["persist"], json!(true));
    vcx.run_until_parked();
    win.read_with(vcx, |ws, cx| {
        assert!(ws.workspace.composer.wake_word_enabled);
        assert!(is_streaming(cx));
    })
    .unwrap();
}

fn drain_feed_calls(rx: &mut Rx) -> Vec<(u64, Vec<i16>)> {
    let mut out = Vec::new();
    while let Some((id, method, params)) = wake_call(rx) {
        assert_eq!(method, "wake.feed");
        assert_eq!(params["sample_rate"], json!(TARGET_RATE));
        let pcm = decode_b64_samples(params["pcm"].as_str().unwrap());
        assert!(pcm.len() * 2 <= MAX_FEED_BYTES);
        out.push((id, pcm));
    }
    out
}

fn batch_tags(samples: &[i16]) -> Vec<i16> {
    let (frames, rem) = samples.as_chunks::<DEFAULT_FRAME>();
    assert!(rem.is_empty());
    frames
        .iter()
        .map(|c| c[0] * 400 + c[1] * 20 + c[2])
        .collect()
}

#[test]
fn gate_quiet_pre_roll_and_tail_keep_only_window_around_speech() {
    let mut gate = WakeFeedGate::default();
    // 20 quiet frames (amplitude 5 < QUIET_PEAK threshold 33): nothing sent, 13 retained (1040 ms >= 1000 ms).
    for tag in 0..20 {
        gate.push_frame(quiet_frame(tag)).unwrap();
        assert!(gate.next_batch().is_none());
    }
    // Loud frame flushes the 13 newest pre-roll frames (tags 7..20) plus itself (tag 100).
    gate.push_frame(loud_frame(100)).unwrap();
    let batch = gate.next_batch().expect("pre-roll + speech batch");
    let mut expected: Vec<i16> = (7..20).collect();
    expected.push(100);
    assert_eq!(batch_tags(&batch), expected);
    gate.on_feed_result(true).unwrap();

    // 25 quiet tail frames (2000 ms exact) are forwarded; final partial frame flushes when tail ends.
    let mut tail_sent = Vec::new();
    for i in 0..25 {
        gate.push_frame(quiet_frame(200 + i)).unwrap();
        while let Some(b) = gate.next_batch() {
            tail_sent.extend(batch_tags(&b));
            gate.on_feed_result(true).unwrap();
        }
    }
    let want_tail: Vec<i16> = (200..225).collect();
    assert_eq!(tail_sent, want_tail);

    // Subsequent quiet frames stay muted until speech returns.
    for i in 0..10 {
        gate.push_frame(quiet_frame(300 + i)).unwrap();
        assert!(gate.next_batch().is_none());
    }
}

#[test]
fn gate_deaf_watchdog_and_backlog_cap_and_failure_limit() {
    let mut gate = WakeFeedGate::default();
    // 99 exact-zero frames + 1 quiet non-zero frame resets the counter.
    for _ in 0..(SILENCE_ZERO_FRAMES - 1) {
        gate.push_frame(zero_frame()).unwrap();
    }
    gate.push_frame(tagged_frame(0, 1)).unwrap();
    for _ in 0..(SILENCE_ZERO_FRAMES - 1) {
        gate.push_frame(zero_frame()).unwrap();
    }
    assert_eq!(gate.push_frame(zero_frame()), Err(FeedFault::Deaf));

    // Backlog cap (6000 ms = 75 frames) drops oldest frames when MAX_IN_FLIGHT = 3 is saturated.
    let mut gate = WakeFeedGate::default();
    for n in 0..(MIN_FRAMES_PER_FEED * MAX_IN_FLIGHT) {
        gate.push_frame(loud_frame(n as i16)).unwrap();
        let _ = gate.next_batch();
    }
    assert!(gate.next_batch().is_none());
    for tag in 0..100i16 {
        gate.push_frame(loud_frame(1_000 + tag)).unwrap();
    }
    assert!(gate.next_batch().is_none());

    // Drain by acknowledging each in-flight call: only tags 1025..1100 remain, each batch <= 64 KB.
    let mut delivered = Vec::new();
    for _ in 0..MAX_IN_FLIGHT {
        gate.on_feed_result(true).unwrap();
    }
    loop {
        let mut progressed = false;
        while let Some(b) = gate.next_batch() {
            assert!(b.len() <= MAX_FEED_SAMPLES);
            delivered.extend(batch_tags(&b));
            progressed = true;
        }
        if !progressed {
            break;
        }
        for _ in 0..MAX_IN_FLIGHT {
            gate.on_feed_result(true).unwrap();
        }
    }
    let want: Vec<i16> = (1_025..1_100).collect();
    assert_eq!(delivered, want);

    // 4 consecutive failures followed by 1 success resets; 5 consecutive failures trip FeedRejected.
    let mut gate = WakeFeedGate::default();
    for _ in 0..4 {
        assert_eq!(gate.on_feed_result(false), Ok(()));
    }
    assert_eq!(gate.on_feed_result(true), Ok(()));
    for _ in 0..4 {
        assert_eq!(gate.on_feed_result(false), Ok(()));
    }
    assert_eq!(gate.on_feed_result(false), Err(FeedFault::FeedRejected));
}

#[test]
fn real_audio_in_denied_blocks_default_opener() {
    install_test_guards();
    assert!(real_audio_in_denied());
    let rx = open_real_stream();
    assert!(matches!(rx.recv_blocking(), Ok(Err(AudioInError::Denied))));
}

#[gpui::test]
fn client_feed_pipelines_and_escalates_after_five_refusals(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, opener) = open_app(cx);
    arm_client(win, &mut vcx, &mut rx);
    let tx = opener.latest_tx();

    // Send 3 loud frames (below MIN_FRAMES_PER_FEED = 4): nothing sent yet.
    for tag in 0..3 {
        tx.try_send(Ok(loud_frame(tag))).unwrap();
    }
    vcx.run_until_parked();
    assert!(drain_feed_calls(&mut rx).is_empty());

    // 4th frame triggers first batch.
    tx.try_send(Ok(loud_frame(3))).unwrap();
    vcx.run_until_parked();
    let calls = drain_feed_calls(&mut rx);
    assert_eq!(calls.len(), 1);
    assert_eq!(batch_tags(&calls[0].1), vec![0, 1, 2, 3]);
    reply_ok(&mut vcx, calls[0].0, json!({"fed": true}));

    // 4 consecutive fed:false stay armed, 5th (RPC error) disarms and sends wake.stop.
    for i in 0..5 {
        for j in 0..4 {
            tx.try_send(Ok(loud_frame(10 + i * 4 + j))).unwrap();
        }
        vcx.run_until_parked();
        let calls = drain_feed_calls(&mut rx);
        assert_eq!(calls.len(), 1);
        if i < 4 {
            reply_ok(
                &mut vcx,
                calls[0].0,
                json!({"fed": false, "reason": "busy"}),
            );
            win.read_with(&vcx, |ws, cx| {
                assert!(ws.workspace.composer.wake_word_enabled);
                assert!(is_streaming(cx));
            })
            .unwrap();
        } else {
            reply_err(&mut vcx, calls[0].0, "rejected");
        }
    }
    let (_, method, params) = wake_call(&mut rx).expect("wake.stop on fault");
    assert_eq!(method, "wake.stop");
    assert!(params.get("persist").is_none());
    assert!(opener.is_dropped(0));
    win.read_with(&vcx, |ws, cx| {
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!is_streaming(cx));
        assert!(!ws.shell.toasts.is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn deaf_and_stall_watchdogs_disarm_and_drop_stream(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, opener) = open_app(cx);
    arm_client(win, &mut vcx, &mut rx);
    let tx = opener.latest_tx();
    for _ in 0..SILENCE_ZERO_FRAMES {
        tx.try_send(Ok(zero_frame())).unwrap();
    }
    vcx.run_until_parked();
    let (_, method, _) = wake_call(&mut rx).expect("wake.stop on deaf");
    assert_eq!(method, "wake.stop");
    assert!(opener.is_dropped(0));
    win.update(&mut vcx, |ws, _, cx| {
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!is_streaming(cx));
        ws.shell.toasts.clear();
    })
    .unwrap();

    // Re-arm and verify stall watchdog resets on a frame and trips at 3000 ms of silence.
    arm_client(win, &mut vcx, &mut rx);
    let tx2 = opener.latest_tx();
    vcx.executor()
        .advance_clock(STALL_TIMEOUT - Duration::from_millis(1));
    vcx.run_until_parked();
    assert!(!opener.is_dropped(1));
    tx2.try_send(Ok(quiet_frame(1))).unwrap();
    vcx.run_until_parked();
    vcx.executor()
        .advance_clock(STALL_TIMEOUT - Duration::from_millis(1));
    vcx.run_until_parked();
    assert!(!opener.is_dropped(1));
    vcx.executor().advance_clock(Duration::from_millis(1));
    vcx.run_until_parked();
    let (_, method, _) = wake_call(&mut rx).expect("wake.stop on stall");
    assert_eq!(method, "wake.stop");
    assert!(opener.is_dropped(1));
    win.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!ws.shell.toasts.is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn stops_on_wake_detected_toggle_off_disconnect_and_window_close(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, opener) = open_app(cx);
    arm_client(win, &mut vcx, &mut rx);
    // Toggle off drops stream immediately before wake.stop reply returns.
    win.update(&mut vcx, |ws, _, cx| ws.toggle_wake_word(cx))
        .unwrap();
    assert!(opener.is_dropped(0));
    answer(
        &mut vcx,
        &mut rx,
        "wake.stop",
        json!({"stopped": true, "disabled_persisted": true}),
    );

    // wake.detected stops feed synchronously before deliver runs.
    arm_client(win, &mut vcx, &mut rx);
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.wake_word_event(
                "event",
                &json!({"type": "wake.detected", "payload": {"phrase": "hey hermes", "profile": null, "start_new_session": false}}),
            );
        });
        ws.sync_wake_word(cx);
        assert!(opener.is_dropped(1));
    })
    .unwrap();
    // Voice toggle fails under test guard, triggering wake.resume -> reopens stream #2.
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    assert_eq!(opener.open_count(), 3);
    assert!(!opener.is_dropped(2));

    // Disconnect drops stream #2.
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.disconnect());
        ws.connection_mode = ConnectionMode::Disconnected;
        ws.sync_wake_word(cx);
    })
    .unwrap();
    vcx.run_until_parked();
    while rx.try_recv().is_ok() {}
    assert!(opener.is_dropped(2));

    // Reconnect, open second window; closing first keeps stream alive, closing last drops it.
    win.update(&mut vcx, |ws, _, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.connect(direct_conn("http://127.0.0.1:9".into(), "tok".into()));
            g.0.phase = Phase::Online;
        });
        ws.connection_mode = ConnectionMode::Connected;
    })
    .unwrap();
    while rx.try_recv().is_ok() {}
    let win2 = add_live_window(cx);
    arm_client(win, &mut vcx, &mut rx);
    assert_eq!(opener.open_count(), 4);
    win.update(&mut vcx, |_, window, _| window.remove_window())
        .unwrap();
    vcx.run_until_parked();
    assert!(!opener.is_dropped(3));
    win2.update(&mut vcx, |_, window, _| window.remove_window())
        .unwrap();
    vcx.run_until_parked();
    assert!(opener.is_dropped(3));
    let (_, method, _) = wake_call(&mut rx).expect("wake.stop on last window close");
    assert_eq!(method, "wake.stop");
}

#[gpui::test]
fn dictation_in_other_window_pauses_and_resumes_feed(cx: &mut TestAppContext) {
    let (w1, mut vcx, mut rx, opener) = open_app(cx);
    let w2 = add_live_window(cx);
    arm_client(w1, &mut vcx, &mut rx);
    let tx0 = opener.latest_tx();

    // W2 starts dictating (active_dictation_count == 1).
    w2.update(&mut vcx, |ws, _, cx| {
        crate::voice_ctrl::begin_test_dictation(ws, cx);
    })
    .unwrap();
    // Sending loud frames while W2 dictates drops the stream without emitting wake.feed.
    for tag in 0..4 {
        let _ = tx0.try_send(Ok(loud_frame(tag)));
    }
    vcx.run_until_parked();
    assert!(opener.is_dropped(0));
    assert!(drain_feed_calls(&mut rx).is_empty());
    assert!(vcx.update(|_, cx| is_waiting_for_dictation(cx)));

    // Canceling W2's dictation and syncing resumes client capture with a new stream.
    w2.update(&mut vcx, |ws, _, _| crate::voice_ctrl::cancel_voice(ws))
        .unwrap();
    w1.update(&mut vcx, |ws, _, cx| ws.sync_wake_word(cx))
        .unwrap();
    vcx.run_until_parked();
    assert_eq!(opener.open_count(), 2);
    assert!(!opener.is_dropped(1));
    assert!(vcx.update(|_, cx| is_streaming(cx)));
}

#[gpui::test]
fn open_failure_undoes_persisted_start_and_stale_replies_are_ignored(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, opener) = open_app(cx);
    opener
        .next_error
        .lock()
        .unwrap()
        .push_back(AudioInError::Unavailable);
    win.update(&mut vcx, |ws, _, cx| ws.toggle_wake_word(cx))
        .unwrap();
    answer(
        &mut vcx,
        &mut rx,
        "wake.status",
        json!({"listening": false, "available": true, "enabled": false, "capture": "client"}),
    );
    answer(
        &mut vcx,
        &mut rx,
        "wake.start",
        json!({"started": true, "capture": "client", "enabled_persisted": true}),
    );
    let (_, method, params) = wake_call(&mut rx).expect("undo wake.stop");
    assert_eq!(
        (method.as_str(), &params["persist"]),
        ("wake.stop", &json!(true))
    );
    win.update(&mut vcx, |ws, _, cx| {
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!is_streaming(cx));
        assert!(!ws.shell.toasts.is_empty());
        ws.shell.toasts.clear();
    })
    .unwrap();

    // Arm, send 1 batch, pause/resume (bumping generation), then fail the old batch reply 100%:
    // new generation stays armed and keeps consecutive_failures == 0.
    arm_client(win, &mut vcx, &mut rx);
    let gen1 = vcx.update(|_, cx| current_generation(cx));
    let tx1 = opener.latest_tx();
    for tag in 0..12 {
        tx1.try_send(Ok(loud_frame(tag))).unwrap();
    }
    vcx.run_until_parked();
    let stale_calls = drain_feed_calls(&mut rx);
    assert!(!stale_calls.is_empty());

    win.update(&mut vcx, |_, _, cx| crate::wake_glue::pause_for_voice(cx))
        .unwrap();
    answer(&mut vcx, &mut rx, "wake.pause", json!({"paused": true}));
    win.update(&mut vcx, |ws, _, cx| {
        crate::wake_glue::resume_after_voice(ws, cx);
    })
    .unwrap();
    answer(&mut vcx, &mut rx, "wake.resume", json!({"resumed": true}));
    let gen2 = vcx.update(|_, cx| current_generation(cx));
    assert_ne!(gen1, gen2);
    for (id, _) in stale_calls {
        reply_ok(&mut vcx, id, json!({"fed": false, "reason": "stale"}));
    }
    win.read_with(&vcx, |ws, cx| {
        assert!(ws.workspace.composer.wake_word_enabled);
        assert!(is_streaming(cx));
    })
    .unwrap();

    // Switching to another agent keeps wake.feed routed to the parked home socket.
    vcx.update(|_, cx| cx.update_global::<Pcg, _>(|g, _| g.0.refresh_agents()));
    let list_id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
            _ => None,
        })
        .unwrap();
    let row = |n: &str| json!({"name": n, "canonical_session": null, "worker_session": null, "last_session": null});
    reply_ok(
        &mut vcx,
        list_id,
        json!({"profiles": [row("default"), row("ops")]}),
    );
    win.update(&mut vcx, |ws, window, cx| {
        ws.handle_sidebar_action(SidebarAction::NewChatForAgent("ops".into()), window, cx);
        ws.sync_wake_word(cx);
    })
    .unwrap();
    vcx.run_until_parked();
    let tx2 = opener.latest_tx();
    for tag in 0..4 {
        tx2.try_send(Ok(loud_frame(50 + tag))).unwrap();
    }
    vcx.run_until_parked();
    let calls = drain_feed_calls(&mut rx);
    assert_eq!(calls.len(), 1);
}

#[gpui::test]
fn unsupported_sample_rate_is_refused_before_start(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, _opener) = open_app(cx);
    win.update(&mut vcx, |ws, _, cx| ws.toggle_wake_word(cx))
        .unwrap();
    answer(
        &mut vcx,
        &mut rx,
        "wake.status",
        json!({"listening": false, "available": true, "enabled": false, "capture": "client", "sample_rate": 48000}),
    );
    assert!(wake_call(&mut rx).is_none());
    win.read_with(&vcx, |ws, cx| {
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!is_streaming(cx));
        assert!(!ws.shell.toasts.is_empty());
    })
    .unwrap();
}

#[gpui::test]
fn w1_failed_and_timed_out_stop_disarm_locally_and_warn(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, opener) = open_app(cx);
    let win2 = add_live_window(cx);
    arm_client(win, &mut vcx, &mut rx);
    vcx.update(|_, cx| crate::wake_glue::set_test_probed(cx, Some(0)));
    win2.update(&mut vcx, |ws, _, cx| ws.sync_wake_word(cx))
        .unwrap();
    vcx.run_until_parked();

    // Case 1: wake.stop RPC returns Err while home socket stays online.
    win.update(&mut vcx, |ws, _, cx| ws.toggle_wake_word(cx))
        .unwrap();
    assert!(opener.is_dropped(0));
    let (id, method, _) = wake_call(&mut rx).expect("wake.stop");
    assert_eq!(method, "wake.stop");
    reply_err(&mut vcx, id, "stop rejected");
    win.update(&mut vcx, |ws, _, cx| {
        assert_eq!(
            crate::wake_glue::test_state(cx),
            (false, false, false, false)
        );
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!is_streaming(cx));
        let toast = ws.shell.toasts.last().expect("warning toast");
        assert_eq!(toast.tone, wings_shell::model::ToastTone::Warning);
        assert!(toast.message.as_deref().unwrap().contains("stop rejected"));
        ws.shell.toasts.clear();
    })
    .unwrap();
    win2.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.composer.wake_word_enabled);
    })
    .unwrap();

    // Case 2: wake.stop RPC times out after stream was dropped.
    arm_client(win, &mut vcx, &mut rx);
    vcx.update(|_, cx| crate::wake_glue::set_test_probed(cx, Some(0)));
    win.update(&mut vcx, |ws, _, cx| ws.toggle_wake_word(cx))
        .unwrap();
    assert!(opener.is_dropped(1));
    let _ = wake_call(&mut rx).expect("wake.stop");
    vcx.executor()
        .advance_clock(crate::wake_glue::TOGGLE_TIMEOUT + Duration::from_secs(1));
    vcx.run_until_parked();
    win.read_with(&vcx, |ws, cx| {
        assert_eq!(
            crate::wake_glue::test_state(cx),
            (false, false, false, false)
        );
        assert!(!ws.workspace.composer.wake_word_enabled);
        assert!(!is_streaming(cx));
        let toast = ws.shell.toasts.last().expect("timeout toast");
        assert_eq!(toast.tone, wings_shell::model::ToastTone::Warning);
        assert!(toast.message.as_deref().unwrap().contains("stop"));
    })
    .unwrap();
    win2.read_with(&vcx, |ws, _| {
        assert!(!ws.workspace.composer.wake_word_enabled);
    })
    .unwrap();
}

#[gpui::test]
fn w2_closing_dictation_window_during_resume_restarts_feed_in_survivor(cx: &mut TestAppContext) {
    let (w1, mut vcx, mut rx, opener) = open_app(cx);
    let w2 = add_live_window(cx);
    let mut vcx2 = VisualTestContext::from_window(w2.into(), cx);
    arm_client(w1, &mut vcx, &mut rx);
    assert_eq!(opener.open_count(), 1);

    // Pause in w1, then start wake.resume and close w1 before the gateway replies.
    w1.update(&mut vcx, |_, _, cx| crate::wake_glue::pause_for_voice(cx))
        .unwrap();
    assert!(opener.is_dropped(0));
    answer(&mut vcx, &mut rx, "wake.pause", json!({"paused": true}));
    w1.update(&mut vcx, |ws, _, cx| {
        crate::wake_glue::resume_after_voice(ws, cx);
    })
    .unwrap();
    let (resume_id, method, _) = wake_call(&mut rx).expect("wake.resume");
    assert_eq!(method, "wake.resume");
    w1.update(&mut vcx, |_, window, _| window.remove_window())
        .unwrap();
    vcx2.run_until_parked();
    assert!(!vcx2.update(|_, cx| is_streaming(cx)));

    // Reply succeeds: App-scoped completion restarts wake_feed and refreshes surviving w2.
    reply_ok(&mut vcx2, resume_id, json!({"resumed": true}));
    assert_eq!(opener.open_count(), 2);
    assert!(!opener.is_dropped(1));
    w2.read_with(&vcx2, |ws, cx| {
        assert!(is_streaming(cx));
        assert!(ws.workspace.composer.wake_word_enabled);
    })
    .unwrap();

    // If the survivor is dictating when a closing window's resume lands, wait instead of opening.
    let w3 = add_live_window(cx);
    w3.update(&mut vcx2, |_, _, cx| crate::wake_glue::pause_for_voice(cx))
        .unwrap();
    answer(&mut vcx2, &mut rx, "wake.pause", json!({"paused": true}));
    w2.update(&mut vcx2, |ws, _, cx| {
        crate::voice_ctrl::begin_test_dictation(ws, cx);
    })
    .unwrap();
    w3.update(&mut vcx2, |ws, _, cx| {
        crate::wake_glue::resume_after_voice(ws, cx);
    })
    .unwrap();
    let (resume_id2, _, _) = wake_call(&mut rx).expect("wake.resume 2");
    w3.update(&mut vcx2, |_, window, _| window.remove_window())
        .unwrap();
    vcx2.run_until_parked();
    reply_ok(&mut vcx2, resume_id2, json!({"resumed": true}));
    assert!(!vcx2.update(|_, cx| is_streaming(cx)));
    assert!(vcx2.update(|_, cx| is_waiting_for_dictation(cx)));
    w2.update(&mut vcx2, |ws, _, _| crate::voice_ctrl::cancel_voice(ws))
        .unwrap();
    vcx2.executor().advance_clock(DICTATION_POLL_INTERVAL);
    vcx2.run_until_parked();
    assert!(vcx2.update(|_, cx| is_streaming(cx)));
}
