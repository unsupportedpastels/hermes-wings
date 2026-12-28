use std::sync::atomic::AtomicUsize;

use tokio::sync::oneshot;
use wings_i18n::generated::strings as i18n;
use wings_protocol::api::{Connection, Event};
use wings_protocol::core::status::local_hardware::LocalHardware;

use super::*;

const GIB: u64 = 1 << 30;

fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("current-thread tokio runtime")
}

fn spawn_pending(
    rt: &tokio::runtime::Runtime,
    active: &Arc<AtomicUsize>,
) -> (JoinHandle<()>, oneshot::Receiver<()>) {
    struct ActiveGuard {
        active: Arc<AtomicUsize>,
        _done: oneshot::Sender<()>,
    }
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let (done_tx, done_rx) = oneshot::channel();
    active.fetch_add(1, Ordering::SeqCst);
    let guard = ActiveGuard {
        active: Arc::clone(active),
        _done: done_tx,
    };
    let handle = rt.spawn(async move {
        let _guard = guard;
        std::future::pending::<()>().await;
    });
    (handle, done_rx)
}

fn await_aborted(rt: &tokio::runtime::Runtime, rx: oneshot::Receiver<()>) {
    let outcome = rt
        .block_on(async { tokio::time::timeout(Duration::from_secs(1), rx).await })
        .expect("aborted task should drop within timeout");
    assert!(outcome.is_err(), "pending task must be dropped, not sent");
}

fn sample_gpu(util: f64, vram_used_gib: u64) -> LocalHardware {
    LocalHardware {
        gpu_name: Some("Synthetic GPU".into()),
        gpu_util_percent: Some(util),
        vram_used_bytes: Some(vram_used_gib * GIB),
        vram_total_bytes: 32 * GIB,
        ram_total_bytes: 64 * GIB,
        ram_available_bytes: 40 * GIB,
        ..LocalHardware::default()
    }
}

fn online_client(
    url: &str,
    token: &str,
) -> (
    Client,
    tokio::sync::mpsc::UnboundedReceiver<wings_protocol::api::Command>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = Client::new(tx);
    client.connect(Connection {
        url: url.into(),
        token: token.into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    assert_eq!(client.phase, Phase::Online);
    (client, rx)
}

fn finish_poll(
    st: &mut PollSlotState,
    generation: u64,
    request_id: u64,
    outcome: LocalHardwareOutcome,
) {
    st.request_id = request_id;
    st.in_flight = true;
    assert!(st.apply_outcome(generation, request_id, outcome));
}

#[test]
fn should_poll_enforces_every_gate_and_the_cadence() {
    let t0 = Instant::now();
    let ok = PollGate {
        connected: true,
        status_bar_open: true,
        item_hidden: false,
        window_visible: true,
        in_flight: false,
        unsupported: false,
        last_poll: None,
        now: t0,
    };
    assert!(should_poll(&ok));
    assert!(!should_poll(&PollGate {
        connected: false,
        ..ok
    }));
    assert!(!should_poll(&PollGate {
        status_bar_open: false,
        ..ok
    }));
    assert!(!should_poll(&PollGate {
        item_hidden: true,
        ..ok
    }));
    assert!(!should_poll(&PollGate {
        window_visible: false,
        ..ok
    }));
    assert!(!should_poll(&PollGate {
        in_flight: true,
        ..ok
    }));
    assert!(!should_poll(&PollGate {
        unsupported: true,
        ..ok
    }));
    assert!(!should_poll(&PollGate {
        last_poll: Some(t0),
        now: t0 + Duration::from_secs(29),
        ..ok
    }));
    assert!(should_poll(&PollGate {
        last_poll: Some(t0),
        now: t0 + SYSTEM_RESOURCES_POLL_INTERVAL,
        ..ok
    }));
}

#[test]
fn slot_state_handles_ready_unsupported_unavailable_and_generation_reset() {
    let mut st = PollSlotState {
        generation: 1,
        request_id: 2,
        in_flight: true,
        ..PollSlotState::default()
    };
    let gpu = sample_gpu(34.0, 18);
    // Stale generation and stale request_id are ignored without clearing in_flight.
    assert!(!st.apply_outcome(0, 2, LocalHardwareOutcome::Ready(gpu.clone())));
    assert!(!st.apply_outcome(1, 1, LocalHardwareOutcome::Ready(gpu.clone())));
    assert!(st.in_flight && st.label.is_none());

    assert!(st.apply_outcome(1, 2, LocalHardwareOutcome::Ready(gpu)));
    assert!(!st.in_flight && !st.unsupported);
    assert_eq!(st.label.as_deref(), Some("GPU 34% · 18G/32G"));

    // One transient failure keeps the last reading and does not mark unsupported.
    finish_poll(&mut st, 1, 3, LocalHardwareOutcome::Unavailable);
    assert!(!st.in_flight && !st.unsupported);
    assert_eq!(st.label.as_deref(), Some("GPU 34% · 18G/32G"));
    assert!(st.hardware.is_some());

    // Unsupported removes the chip and stops polling until generation advances.
    finish_poll(&mut st, 1, 4, LocalHardwareOutcome::Unsupported);
    assert!(!st.in_flight && st.unsupported && st.label.is_none());

    assert!(st.reset_for(2, None));
    assert_eq!(st.generation, 2);
    assert_eq!(st.request_id, 0);
    assert!(!st.unsupported && !st.in_flight && st.last_poll.is_none());
}

#[test]
fn failure_between_two_good_answers_changes_nothing() {
    let mut st = PollSlotState {
        generation: 1,
        ..PollSlotState::default()
    };
    let first = sample_gpu(34.0, 18);
    let second = sample_gpu(61.0, 22);
    finish_poll(&mut st, 1, 1, LocalHardwareOutcome::Ready(first.clone()));
    assert_eq!(st.label.as_deref(), Some("GPU 34% · 18G/32G"));

    // One and two failures in a row keep the exact previous label and hardware.
    finish_poll(&mut st, 1, 2, LocalHardwareOutcome::Unavailable);
    assert_eq!(st.label.as_deref(), Some("GPU 34% · 18G/32G"));
    assert_eq!(st.hardware.as_ref(), Some(&first));

    finish_poll(&mut st, 1, 3, LocalHardwareOutcome::Unavailable);
    assert_eq!(st.label.as_deref(), Some("GPU 34% · 18G/32G"));
    assert_eq!(st.hardware.as_ref(), Some(&first));

    // A good answer replaces it and resets the failure streak.
    finish_poll(&mut st, 1, 4, LocalHardwareOutcome::Ready(second.clone()));
    assert_eq!(st.label.as_deref(), Some("GPU 61% · 22G/32G"));
    assert_eq!(st.hardware.as_ref(), Some(&second));

    finish_poll(&mut st, 1, 5, LocalHardwareOutcome::Unavailable);
    assert_eq!(st.label.as_deref(), Some("GPU 61% · 22G/32G"));
    assert_eq!(st.hardware.as_ref(), Some(&second));
}

#[test]
fn three_failures_show_loading_and_before_first_answer_stays_hidden() {
    let mut st = PollSlotState {
        generation: 1,
        ..PollSlotState::default()
    };
    // Before any good answer, failures keep the chip absent (no loading placeholder).
    for id in 1..=4 {
        finish_poll(&mut st, 1, id, LocalHardwareOutcome::Unavailable);
        assert_eq!(st.label, None);
        assert_eq!(st.hardware, None);
    }

    let gpu = sample_gpu(25.0, 8);
    finish_poll(&mut st, 1, 5, LocalHardwareOutcome::Ready(gpu.clone()));
    assert_eq!(st.label.as_deref(), Some("GPU 25% · 8G/32G"));

    finish_poll(&mut st, 1, 6, LocalHardwareOutcome::Unavailable);
    finish_poll(&mut st, 1, 7, LocalHardwareOutcome::Unavailable);
    assert_eq!(st.label.as_deref(), Some("GPU 25% · 8G/32G"));
    assert_eq!(st.hardware.as_ref(), Some(&gpu));

    // Third consecutive failure switches to the loading text and clears stale hardware.
    finish_poll(&mut st, 1, 8, LocalHardwareOutcome::Unavailable);
    assert_eq!(
        st.label.as_deref(),
        Some(i18n::SHELL_STATUSBAR_SYSTEM_RESOURCES_LOADING)
    );
    assert_eq!(st.hardware, None);
    assert!(!st.unsupported);

    // Further failures keep the loading label; a later Ready restores live numbers.
    finish_poll(&mut st, 1, 9, LocalHardwareOutcome::Unavailable);
    assert_eq!(
        st.label.as_deref(),
        Some(i18n::SHELL_STATUSBAR_SYSTEM_RESOURCES_LOADING)
    );
    finish_poll(&mut st, 1, 10, LocalHardwareOutcome::Ready(gpu));
    assert_eq!(st.label.as_deref(), Some("GPU 25% · 8G/32G"));
}

#[test]
fn reconnect_of_same_connection_keeps_reading_and_aborts_in_flight() {
    let rt = test_runtime();
    let active = Arc::new(AtomicUsize::new(0));
    let proxy: SharedHttpProxy = Arc::new(RwLock::new(None));
    let (mut client, _rx) = online_client("https://host-a.example.test", "tok-1");
    let key = client_key(&client);
    let t0 = Instant::now();
    let gpu = sample_gpu(40.0, 16);

    let (lbl, can_poll) = prepare_slot(key, &proxy, 1, target_of(&client), t0, true);
    assert!(lbl.is_none() && can_poll);
    let (h1, _rx1) = spawn_pending(&rt, &active);
    let id1 = launch_poll(key, 1, t0, || h1).expect("poll 1");
    assert_eq!(
        record_outcome(key, 1, id1, LocalHardwareOutcome::Ready(gpu.clone())),
        Some(Some("GPU 40% · 16G/32G".to_owned()))
    );

    // Start a second poll, then drop the socket into Lost -> Connecting with a generation bump.
    let t1 = t0 + SYSTEM_RESOURCES_POLL_INTERVAL;
    assert!(prepare_slot(key, &proxy, 1, target_of(&client), t1, true).1);
    let (h2, rx2) = spawn_pending(&rt, &active);
    let id2 = launch_poll(key, 1, t1, || h2).expect("poll 2");
    rt.block_on(tokio::task::yield_now());

    client.lost("dropped".into());
    assert_eq!(
        label_for_client(&client, false, Some("GPU 40% · 16G/32G".into())).as_deref(),
        Some("GPU 40% · 16G/32G")
    );
    await_aborted(&rt, rx2);
    assert_eq!(
        suspend_or_clear(&client, &proxy).as_deref(),
        Some("GPU 40% · 16G/32G")
    );
    abort_for_proxy(&proxy);

    // Reconnect on a new generation: cached label and hardware stay, stale poll is dropped,
    // and a fresh poll is allowed immediately.
    client.event(Event::Connecting(String::new()));
    assert_eq!(
        suspend_or_clear(&client, &proxy).as_deref(),
        Some("GPU 40% · 16G/32G")
    );
    client.event(Event::Connected);
    let (kept, repoll) = prepare_slot(key, &proxy, 2, target_of(&client), t1, true);
    assert_eq!(kept.as_deref(), Some("GPU 40% · 16G/32G"));
    assert!(repoll);
    assert_eq!(cached_label(&client).as_deref(), Some("GPU 40% · 16G/32G"));
    assert_eq!(cached_hardware(&client).as_ref(), Some(&gpu));
    assert_eq!(
        record_outcome(key, 1, id2, LocalHardwareOutcome::Unsupported),
        None
    );

    clear_for_proxy(&proxy);
}

#[test]
fn another_machine_or_account_shows_nothing_old() {
    let rt = test_runtime();
    let active = Arc::new(AtomicUsize::new(0));
    let proxy: SharedHttpProxy = Arc::new(RwLock::new(None));
    let (mut client, _rx) = online_client("https://host-a.example.test", "tok-1");
    let key = client_key(&client);
    let t0 = Instant::now();

    let (_, can_poll) = prepare_slot(key, &proxy, 1, target_of(&client), t0, true);
    assert!(can_poll);
    let (h1, _rx1) = spawn_pending(&rt, &active);
    let id1 = launch_poll(key, 1, t0, || h1).expect("poll 1");
    assert!(
        record_outcome(
            key,
            1,
            id1,
            LocalHardwareOutcome::Ready(sample_gpu(77.0, 20))
        )
        .is_some()
    );

    // Switching to another machine via disconnect + connect clears immediately.
    client.disconnect();
    assert_eq!(client.phase, Phase::Setup);
    assert_eq!(cached_label(&client), None);
    assert_eq!(
        label_for_client(&client, false, Some("GPU 77% · 20G/32G".into())),
        None
    );

    client.connect(Connection {
        url: "https://host-b.example.test".into(),
        token: "tok-1".into(),
        profile: "default".into(),
        oauth: false,
    });
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    let (lbl_b, can_b) = prepare_slot(key, &proxy, 2, target_of(&client), t0, true);
    assert!(lbl_b.is_none() && can_b);

    // Seed host-b, then reauthenticate with a different account token on the same URL.
    let (h2, _rx2) = spawn_pending(&rt, &active);
    let id2 = launch_poll(key, 2, t0, || h2).expect("poll 2");
    assert!(
        record_outcome(
            key,
            2,
            id2,
            LocalHardwareOutcome::Ready(sample_gpu(55.0, 10))
        )
        .is_some()
    );
    assert!(client.reauthenticate("tok-2".into()).is_some());
    client.event(Event::Connecting(String::new()));
    client.event(Event::Connected);
    assert_eq!(cached_label(&client), None);
    assert_eq!(cached_hardware(&client), None);
    let (lbl_tok2, can_tok2) = prepare_slot(key, &proxy, 3, target_of(&client), t0, true);
    assert!(lbl_tok2.is_none() && can_tok2);

    // Seed host-b again, then retarget to host-c: cleared even before Connected.
    let (h3, _rx3) = spawn_pending(&rt, &active);
    let id3 = launch_poll(key, 3, t0, || h3).expect("poll 3");
    assert!(
        record_outcome(
            key,
            3,
            id3,
            LocalHardwareOutcome::Ready(sample_gpu(12.0, 4))
        )
        .is_some()
    );
    assert!(
        client
            .retarget("https://host-c.example.test".into(), "tok-2".into(), false)
            .is_some()
    );
    assert_eq!(cached_label(&client), None);
    assert_eq!(suspend_or_clear(&client, &proxy), None);

    clear_for_proxy(&proxy);
}

#[test]
fn clear_for_proxy_removes_only_matching_entry() {
    let proxy_a: SharedHttpProxy = Arc::new(RwLock::new(None));
    let proxy_b: SharedHttpProxy = Arc::new(RwLock::new(None));
    let key_a = Arc::as_ptr(&proxy_a) as usize;
    let key_b = Arc::as_ptr(&proxy_b) as usize;
    with_slots(|map| {
        for (k, p, lbl) in [(key_a, &proxy_a, "GPU 1%"), (key_b, &proxy_b, "RAM 1G/2G")] {
            map.insert(
                k,
                PollSlot {
                    proxy: Arc::downgrade(p),
                    state: PollSlotState {
                        label: Some(lbl.to_owned()),
                        ..PollSlotState::default()
                    },
                    handle: None,
                },
            );
        }
    });
    clear_for_proxy(&proxy_a);
    with_slots(|map| {
        assert!(!map.contains_key(&key_a));
        assert_eq!(
            map.get(&key_b).and_then(|s| s.state.label.as_deref()),
            Some("RAM 1G/2G")
        );
        map.remove(&key_b);
    });
}

#[test]
fn clear_for_proxy_and_clear_client_abort_in_flight_handles() {
    let rt = test_runtime();
    let active_a = Arc::new(AtomicUsize::new(0));
    let active_b = Arc::new(AtomicUsize::new(0));
    let active_drop = Arc::new(AtomicUsize::new(0));
    let proxy_a: SharedHttpProxy = Arc::new(RwLock::new(None));
    let proxy_b: SharedHttpProxy = Arc::new(RwLock::new(None));
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let client_b = Client::new(cmd_tx);
    let key_a = Arc::as_ptr(&proxy_a) as usize;
    let key_b = client_key(&client_b);
    let now = Instant::now();

    assert!(prepare_slot(key_a, &proxy_a, 1, None, now, true).1);
    assert!(prepare_slot(key_b, &proxy_b, 1, None, now, true).1);
    let (h_a, rx_a) = spawn_pending(&rt, &active_a);
    let (h_b, mut rx_b) = spawn_pending(&rt, &active_b);
    assert!(launch_poll(key_a, 1, now, || h_a).is_some());
    assert!(launch_poll(key_b, 1, now, || h_b).is_some());
    rt.block_on(tokio::task::yield_now());
    assert_eq!(active_a.load(Ordering::SeqCst), 1);
    assert_eq!(active_b.load(Ordering::SeqCst), 1);

    clear_for_proxy(&proxy_a);
    await_aborted(&rt, rx_a);
    assert_eq!(active_a.load(Ordering::SeqCst), 0);
    assert!(matches!(
        rx_b.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(active_b.load(Ordering::SeqCst), 1);

    clear_client(&client_b);
    await_aborted(&rt, rx_b);
    assert_eq!(active_b.load(Ordering::SeqCst), 0);

    // Dropping a PollSlot directly (including on weak-proxy expiry) aborts its task.
    let (h_drop, rx_drop) = spawn_pending(&rt, &active_drop);
    let slot = PollSlot {
        proxy: Arc::downgrade(&proxy_a),
        state: PollSlotState::default(),
        handle: Some(h_drop),
    };
    drop(slot);
    await_aborted(&rt, rx_drop);
    assert_eq!(active_drop.load(Ordering::SeqCst), 0);
}

#[test]
fn stale_completion_after_clear_and_repoll_is_dropped() {
    let rt = test_runtime();
    let active = Arc::new(AtomicUsize::new(0));
    let proxy: SharedHttpProxy = Arc::new(RwLock::new(None));
    let key = Arc::as_ptr(&proxy) as usize;
    let t0 = Instant::now();
    let generation = 7;

    assert!(prepare_slot(key, &proxy, generation, None, t0, true).1);
    let (h1, rx1) = spawn_pending(&rt, &active);
    let id1 = launch_poll(key, generation, t0, || h1).expect("first request id");

    // Simulate Online -> Lost -> Online with the same connection_generation.
    clear_for_proxy(&proxy);
    await_aborted(&rt, rx1);

    assert!(prepare_slot(key, &proxy, generation, None, t0, true).1);
    let (h2, mut rx2) = spawn_pending(&rt, &active);
    let h2_abort = h2.abort_handle();
    let id2 = launch_poll(key, generation, t0, || h2).expect("second request id");
    assert!(id1 > 0 && id2 > id1);

    // Stale request #1 arriving as Ready, Unsupported, or channel-close clear is dropped.
    assert_eq!(
        record_outcome(
            key,
            generation,
            id1,
            LocalHardwareOutcome::Ready(sample_gpu(99.0, 30)),
        ),
        None
    );
    assert_eq!(
        record_outcome(key, generation, id1, LocalHardwareOutcome::Unsupported),
        None
    );
    clear_in_flight(key, generation, id1);
    with_slots(|map| {
        let slot = map.get(&key).expect("active slot");
        assert!(slot.state.in_flight);
        assert!(!slot.state.unsupported);
        assert_eq!(slot.state.label, None);
        assert_eq!(slot.state.request_id, id2);
        assert!(slot.handle.is_some());
    });
    assert!(matches!(
        rx2.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    // Current request #2 updates the slot; subsequent stale #1 or duplicate #2 is ignored.
    let fresh = sample_gpu(42.0, 12);
    let expected = format_system_resources(&fresh);
    assert_eq!(
        record_outcome(key, generation, id2, LocalHardwareOutcome::Ready(fresh)),
        Some(Some(expected.clone()))
    );
    assert_eq!(
        record_outcome(key, generation, id1, LocalHardwareOutcome::Unsupported),
        None
    );
    assert_eq!(
        record_outcome(key, generation, id2, LocalHardwareOutcome::Unsupported),
        None
    );
    with_slots(|map| {
        let slot = map.get(&key).expect("completed slot");
        assert!(!slot.state.in_flight);
        assert!(!slot.state.unsupported);
        assert_eq!(slot.state.label.as_deref(), Some(expected.as_str()));
        assert!(slot.handle.is_none());
    });

    clear_for_proxy(&proxy);
    h2_abort.abort();
    await_aborted(&rt, rx2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[test]
fn visibility_toggle_off_on_does_not_leave_overlapping_polls() {
    let rt = test_runtime();
    let active = Arc::new(AtomicUsize::new(0));
    let proxy: SharedHttpProxy = Arc::new(RwLock::new(None));
    let key = Arc::as_ptr(&proxy) as usize;
    let t0 = Instant::now();

    assert!(prepare_slot(key, &proxy, 1, None, t0, true).1);
    let (h1, rx1) = spawn_pending(&rt, &active);
    let id1 = launch_poll(key, 1, t0, || h1).expect("poll 1");
    assert_eq!(active.load(Ordering::SeqCst), 1);

    // Staying visible while in flight never schedules an overlapping poll.
    assert!(!prepare_slot(key, &proxy, 1, None, t0, true).1);

    // Toggle visibility off -> on (clears & aborts poll 1 before spawning poll 2).
    clear_for_proxy(&proxy);
    await_aborted(&rt, rx1);
    assert_eq!(active.load(Ordering::SeqCst), 0);

    assert!(prepare_slot(key, &proxy, 1, None, t0, true).1);
    let (h2, rx2) = spawn_pending(&rt, &active);
    let id2 = launch_poll(key, 1, t0, || h2).expect("poll 2");
    assert!(id2 > id1);
    assert_eq!(active.load(Ordering::SeqCst), 1);

    // Replacing an in-flight poll directly aborts the previous handle before spawning.
    let mut rx3 = None;
    let id3 = launch_poll(key, 1, t0, || {
        let (h3, done) = spawn_pending(&rt, &active);
        rx3 = Some(done);
        h3
    })
    .expect("poll 3");
    assert!(id3 > id2);
    await_aborted(&rt, rx2);
    assert_eq!(active.load(Ordering::SeqCst), 1);

    // Advancing generation also aborts the in-flight handle before re-polling.
    assert!(prepare_slot(key, &proxy, 2, None, t0, true).1);
    await_aborted(&rt, rx3.expect("poll 3 receiver"));
    clear_for_proxy(&proxy);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}
