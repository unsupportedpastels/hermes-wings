use super::*;
use crate::install_test_guards;
use std::fs;
use std::sync::mpsc;

static TEST_HOOK_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wings-connect-persist-fu-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("mkdir temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Gate(Mutex<bool>, Condvar);

impl Gate {
    fn open(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.1.notify_all();
    }

    fn wait(&self) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*g {
            g = self.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

struct ScopedTestWorker<'a> {
    _lock: MutexGuard<'a, ()>,
}

impl<'a> ScopedTestWorker<'a> {
    fn install(worker: &PersistWorker) -> Self {
        let _lock = TEST_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *TEST_WORKER_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&worker.shared));
        Self { _lock }
    }
}

impl Drop for ScopedTestWorker<'_> {
    fn drop(&mut self) {
        *TEST_WORKER_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn wait_for_waiter(shared: &WorkerShared) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut s = lock_state(&shared.0);
    while s.waiters == 0 {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        s = shared
            .1
            .wait_timeout(s, rem)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    true
}

fn enqueue_gated(
    worker: &PersistWorker,
    events: &Arc<Mutex<Vec<&'static str>>>,
) -> (Arc<Gate>, OpenOnDrop, Receiver<Option<LastConnection>>) {
    let (started, release) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let (st, rel, ev) = (
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(events),
    );
    let (_, rx) = worker.enqueue(Box::new(move || {
        ev.lock().unwrap().push("persist_start");
        st.open();
        rel.wait();
        ev.lock().unwrap().push("persist_end");
        None
    }));
    started.wait();
    let guard = OpenOnDrop(Arc::clone(&release));
    (release, guard, rx)
}

#[test]
fn token_ops_wait_for_inflight_persist_before_completing() {
    install_test_guards();
    let tmp = TempDir::new("token-wait");
    let worker = PersistWorker::spawn().expect("spawn worker");
    let _override = ScopedTestWorker::install(&worker);
    for is_store in [false, true] {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (release, _open, rx) = enqueue_gated(&worker, &events);
        let (dir, ev) = (tmp.path().to_path_buf(), Arc::clone(&events));
        let caller = std::thread::spawn(move || {
            if is_store {
                let res = connection_store::store_token_in(
                    Some(&dir),
                    "https://gw.example.test",
                    false,
                    "tok-order-1",
                );
                assert_eq!(res, Ok(()));
            } else {
                connection_store::delete_token_in(Some(&dir), "https://gw.example.test", false);
            }
            ev.lock().unwrap().push("op_done");
        });
        let saw = wait_for_waiter(&worker.shared);
        let mid = events.lock().unwrap().clone();
        release.open();
        caller.join().expect("join caller");
        assert_eq!(rx.recv_blocking().unwrap(), None);
        assert!(saw, "expected token op to block inside flush");
        assert_eq!(mid, vec!["persist_start"]);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["persist_start", "persist_end", "op_done"]
        );
    }
}

#[gpui::test]
fn restore_saved_connection_waits_for_inflight_persist(cx: &mut gpui::TestAppContext) {
    use crate::{RuntimeOptions, WingsWorkspace, globals::register_globals, runtime};
    use tokio::sync::mpsc::unbounded_channel;
    install_test_guards();
    let ((wtx, _wrx), (_etx, erx)) = (unbounded_channel(), mpsc::channel());
    let ((dtx, _drx), (_detx, derx)) = (unbounded_channel(), mpsc::channel());
    let (_, _, broker) = wings_platform::services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready) = runtime::Inbox::from_channel(erx);
    let rt = runtime::RuntimeHandle::from_parts(wtx, inbox, ready, broker);
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), Some(rt)));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));

    let worker = PersistWorker::spawn().expect("spawn worker");
    let _override = ScopedTestWorker::install(&worker);
    let events = Arc::new(Mutex::new(Vec::new()));
    let (release, _open, rx) = enqueue_gated(&worker, &events);
    let (shared, rel, ev) = (Arc::clone(&worker.shared), release, Arc::clone(&events));
    let releaser = std::thread::spawn(move || {
        let saw = wait_for_waiter(&shared);
        let mid = ev.lock().unwrap().clone();
        rel.open();
        (saw, mid)
    });
    let restored = win
        .update(cx, |ws, _, cx| ws.restore_saved_connection(cx))
        .unwrap();
    events.lock().unwrap().push("restore_done");
    let (saw, mid) = releaser.join().expect("join releaser");
    assert_eq!(rx.recv_blocking().unwrap(), None);
    assert!(restored.is_none());
    assert!(
        saw,
        "expected restore_saved_connection to block inside flush"
    );
    assert_eq!(mid, vec!["persist_start"]);
    assert_eq!(
        *events.lock().unwrap(),
        vec!["persist_start", "persist_end", "restore_done"]
    );
}

#[test]
fn flush_from_inside_worker_returns_immediately_without_waiting() {
    install_test_guards();
    assert!(!IN_PERSIST_WORKER.get());
    let worker = PersistWorker::spawn().expect("spawn worker");
    let _override = ScopedTestWorker::install(&worker);
    let (started, release) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let _open = OpenOnDrop(Arc::clone(&release));
    let events = Arc::new(Mutex::new(Vec::new()));
    let (st, rel, ev, sh) = (
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&events),
        Arc::clone(&worker.shared),
    );
    let (_, rx1) = worker.enqueue(Box::new(move || {
        st.open();
        rel.wait();
        assert!(IN_PERSIST_WORKER.get());
        flush_pending_persists();
        assert_eq!(lock_state(&sh.0).wait_calls, 0);
        ev.lock().unwrap().push("job1_after_flush");
        None
    }));
    started.wait();
    let ev2 = Arc::clone(&events);
    let (_, rx2) = worker.enqueue(Box::new(move || {
        ev2.lock().unwrap().push("job2_ran");
        None
    }));
    release.open();
    assert_eq!(rx1.recv_blocking().unwrap(), None);
    assert_eq!(rx2.recv_blocking().unwrap(), None);
    assert!(!IN_PERSIST_WORKER.get());
    assert_eq!(
        *events.lock().unwrap(),
        vec!["job1_after_flush", "job2_ran"]
    );
}

#[test]
fn panic_and_unwind_reset_running_wake_waiters_and_hide_secret() {
    struct PanicOnDrop(&'static str);
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("drop-{}", self.0);
        }
    }
    install_test_guards();
    let mut logged = Vec::new();
    let secret = "top-secret-tok-991";
    let out = run_task_safely_with(Box::new(move || panic!("{secret}")), |note| {
        logged.push(note.to_owned());
    });
    assert!(out.is_none());
    assert_eq!(logged, vec![PERSIST_PANIC_NOTE]);
    assert!(!logged[0].contains(secret));
    assert!(
        run_task_safely_with(Box::new(|| panic!("tok-x")), |_| panic!("broken-stderr")).is_none()
    );

    let worker = PersistWorker::spawn().expect("spawn worker");
    let (started, release) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let _open = OpenOnDrop(Arc::clone(&release));
    let (st, rel) = (Arc::clone(&started), Arc::clone(&release));
    let (_, rx_panic) = worker.enqueue(Box::new(move || {
        st.open();
        rel.wait();
        std::panic::panic_any(PanicOnDrop(secret));
    }));
    started.wait();
    let sh = Arc::clone(&worker.shared);
    let waiter = std::thread::spawn(move || flush_shared(&sh, Duration::from_secs(2)));
    let saw = wait_for_waiter(&worker.shared);
    release.open();
    assert!(saw);
    assert!(waiter.join().expect("join waiter"));
    assert_eq!(rx_panic.recv_blocking().unwrap(), None);
    assert!(!worker.shared.0.is_poisoned() && !lock_state(&worker.shared.0).running);
    let (_, rx_next) = worker.enqueue(Box::new(|| {
        Some(LastConnection {
            url: "https://after.example.test".into(),
            oauth: false,
        })
    }));
    assert!(rx_next.recv_blocking().unwrap().is_some());

    let raw: Arc<WorkerShared> = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
    let guard = RunningGuard::enter(&raw, &mut lock_state(&raw.0));
    let raw_w = Arc::clone(&raw);
    let u_waiter = std::thread::spawn(move || flush_shared(&raw_w, Duration::from_secs(2)));
    let saw_u = wait_for_waiter(&raw);
    assert!(
        catch_unwind(AssertUnwindSafe(move || {
            let _held = guard;
            panic!("simulated-unwind");
        }))
        .is_err()
    );
    assert!(saw_u && u_waiter.join().expect("join unwind waiter"));
    assert!(!raw.0.is_poisoned() && !lock_state(&raw.0).running);
}

#[test]
fn latest_seq_is_strictly_monotonic_and_matches_fifo_under_contention() {
    install_test_guards();
    let worker = Arc::new(PersistWorker::spawn().expect("spawn worker"));
    let (started, release) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let _open = OpenOnDrop(Arc::clone(&release));
    let (st, rel) = (Arc::clone(&started), Arc::clone(&release));
    let (_, rx_gate) = worker.enqueue(Box::new(move || {
        st.open();
        rel.wait();
        None
    }));
    started.wait();

    let go = Arc::new(Gate::default());
    let assigned = Arc::new(Mutex::new(Vec::<(u64, usize)>::new()));
    let executed = Arc::new(Mutex::new(Vec::<usize>::new()));
    let mut threads = Vec::new();
    for t in 0..8usize {
        let (w, g, a, e) = (
            Arc::clone(&worker),
            Arc::clone(&go),
            Arc::clone(&assigned),
            Arc::clone(&executed),
        );
        threads.push(std::thread::spawn(move || {
            g.wait();
            for i in 0..2usize {
                let id = t * 2 + i;
                let ex = Arc::clone(&e);
                let (seq, _) = w.enqueue(Box::new(move || {
                    ex.lock().unwrap().push(id);
                    None
                }));
                a.lock().unwrap().push((seq, id));
            }
        }));
    }
    go.open();
    for th in threads {
        th.join().expect("join producer");
    }
    release.open();
    assert!(worker.flush(Duration::from_secs(2)));
    assert_eq!(rx_gate.recv_blocking().unwrap(), None);

    let mut pairs = assigned.lock().unwrap().clone();
    pairs.sort_by_key(|&(seq, _)| seq);
    assert_eq!(pairs.len(), MAX_QUEUED_PERSISTS);
    assert!(pairs.windows(2).all(|w| w[0].0 < w[1].0));
    let last_seq = pairs.last().unwrap().0;
    assert!(is_latest_seq(last_seq));
    assert!(
        pairs[..pairs.len() - 1]
            .iter()
            .all(|&(s, _)| !is_latest_seq(s))
    );
    let by_seq: Vec<usize> = pairs.iter().map(|&(_, id)| id).collect();
    assert_eq!(by_seq, *executed.lock().unwrap());
    assert!(WORKER.get().is_none());
}
