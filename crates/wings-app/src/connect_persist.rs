//! Serialized background persistence for `Phase::Online` gateway credentials
//! and `wings-last-connection.json`.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::symlink_metadata as lstat;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender, bounded};
use wings_protocol::api::Connection;
use wings_protocol::credentials::{CredentialStore, POLICY_FILE};

use crate::runtime::open_credential_store;
use crate::upstream::connection_store;

use super::{LastConnection, clean_url, isolated, persist_connection_to};

const WORKER_THREAD_NAME: &str = "wings-connect-persist";
const PERSIST_PANIC_NOTE: &str = "hermes-wings: background connection persistence failed";
const MAX_QUEUED_PERSISTS: usize = 16;
const PERSIST_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

type PersistJobFn = Box<dyn FnOnce() -> Option<LastConnection> + Send + 'static>;
type WorkerShared = (Mutex<WorkerState>, Condvar);

static LATEST_SEQ: AtomicU64 = AtomicU64::new(0);
static WORKER: OnceLock<Option<PersistWorker>> = OnceLock::new();
#[cfg(test)]
static TEST_WORKER_OVERRIDE: Mutex<Option<Arc<WorkerShared>>> = Mutex::new(None);

thread_local! {
    static IN_PERSIST_WORKER: Cell<bool> = const { Cell::new(false) };
}

struct InWorkerGuard(bool);

impl InWorkerGuard {
    fn enter() -> Self {
        Self(IN_PERSIST_WORKER.replace(true))
    }
}

impl Drop for InWorkerGuard {
    fn drop(&mut self) {
        IN_PERSIST_WORKER.set(self.0);
    }
}

struct PersistTask {
    run: PersistJobFn,
    reply: Sender<Option<LastConnection>>,
}

#[derive(Default)]
struct WorkerState {
    pending: VecDeque<PersistTask>,
    running: bool,
    #[cfg(test)]
    stopped: bool,
    #[cfg(test)]
    waiters: usize,
    #[cfg(test)]
    wait_calls: usize,
}

struct PersistWorker {
    shared: Arc<WorkerShared>,
    #[cfg(test)]
    handle: Option<std::thread::JoinHandle<()>>,
}

struct RunningGuard<'a> {
    shared: &'a WorkerShared,
    active: bool,
}

impl<'a> RunningGuard<'a> {
    fn enter(shared: &'a WorkerShared, state: &mut WorkerState) -> Self {
        state.running = true;
        Self {
            shared,
            active: true,
        }
    }

    fn finish(mut self) -> MutexGuard<'a, WorkerState> {
        self.active = false;
        let mut state = lock_state(&self.shared.0);
        state.running = false;
        self.shared.1.notify_all();
        state
    }
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            lock_state(&self.shared.0).running = false;
            self.shared.1.notify_all();
        }
    }
}

fn lock_state(mutex: &Mutex<WorkerState>) -> MutexGuard<'_, WorkerState> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn next_seq() -> u64 {
    LATEST_SEQ.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

fn is_stopped(state: &WorkerState) -> bool {
    #[cfg(test)]
    let out = state.stopped;
    #[cfg(not(test))]
    let out = {
        let _ = state;
        false
    };
    out
}

fn run_task_safely(run: PersistJobFn) -> Option<LastConnection> {
    run_task_safely_with(run, |note| eprintln!("{note}"))
}

fn run_task_safely_with(run: PersistJobFn, log: impl FnOnce(&str)) -> Option<LastConnection> {
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(result) => result,
        Err(payload) => {
            let _ = catch_unwind(AssertUnwindSafe(|| drop(payload)));
            let _ = catch_unwind(AssertUnwindSafe(|| log(PERSIST_PANIC_NOTE)));
            None
        }
    }
}

fn worker_loop(shared: &WorkerShared) {
    let _in_worker = InWorkerGuard::enter();
    let (mut state, cv) = (lock_state(&shared.0), &shared.1);
    loop {
        while state.pending.is_empty() {
            if is_stopped(&state) {
                return;
            }
            state = cv.wait(state).unwrap_or_else(|err| err.into_inner());
        }
        let Some(task) = state.pending.pop_front() else {
            continue;
        };
        let running = RunningGuard::enter(shared, &mut state);
        drop(state);

        let result = run_task_safely(task.run);
        let _ = task.reply.try_send(result);

        state = running.finish();
    }
}

fn flush_shared(shared: &WorkerShared, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut state = lock_state(&shared.0);
    #[cfg(test)]
    let counted = !state.pending.is_empty() || state.running;
    #[cfg(test)]
    if counted {
        state.waiters += 1;
        state.wait_calls += 1;
        shared.1.notify_all();
    }
    while !state.pending.is_empty() || state.running {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        state = shared
            .1
            .wait_timeout(state, remaining)
            .unwrap_or_else(|err| err.into_inner())
            .0;
    }
    #[cfg(test)]
    if counted {
        state.waiters = state.waiters.saturating_sub(1);
    }
    state.pending.is_empty() && !state.running
}

impl PersistWorker {
    fn spawn() -> io::Result<Self> {
        let shared = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
        let bg = Arc::clone(&shared);
        let builder = std::thread::Builder::new().name(WORKER_THREAD_NAME.into());
        let handle = builder.spawn(move || worker_loop(&bg))?;
        let _ = &handle;
        Ok(Self {
            shared,
            #[cfg(test)]
            handle: Some(handle),
        })
    }

    fn enqueue(&self, run: PersistJobFn) -> (u64, Receiver<Option<LastConnection>>) {
        let (reply, rx) = bounded(1);
        let mut state = lock_state(&self.shared.0);
        let seq = next_seq();
        if state.pending.len() >= MAX_QUEUED_PERSISTS {
            drop(state.pending.pop_front());
        }
        state.pending.push_back(PersistTask { run, reply });
        self.shared.1.notify_all();
        (seq, rx)
    }

    fn flush(&self, timeout: Duration) -> bool {
        flush_shared(&self.shared, timeout)
    }
}

#[cfg(test)]
impl Drop for PersistWorker {
    fn drop(&mut self) {
        lock_state(&self.shared.0).stopped = true;
        self.shared.1.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Synchronously pre-creates the `0o600` credential policy file (rejecting
/// relative or symlinked paths) and persists `conn` into the store returned by
/// `open` plus optional `last_path`.
pub(crate) fn persist_online_in_sync<F: FnOnce(PathBuf) -> CredentialStore>(
    dir: PathBuf,
    last_path: Option<&Path>,
    conn: &Connection,
    open: F,
) -> Option<LastConnection> {
    (!clean_url(&conn.url).is_empty()).then_some(())?;
    if !conn.token.trim().is_empty() {
        let dp = dir.components().as_path();
        let bad = !dp.is_absolute() || lstat(dp).is_ok_and(|m| !m.file_type().is_dir());
        let pol = (!bad).then(|| dp.join(POLICY_FILE))?;
        let init = br#"{"on":true,"migrated":true}"#;
        match lstat(&pol) {
            Ok(m) if m.file_type().is_file() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                connection_store::atomic_write_0600(&pol, init).ok()?;
            }
            _ => return None,
        }
    }
    persist_connection_to(&mut open(dir), last_path, conn)
}

pub(super) fn is_latest_seq(seq: u64) -> bool {
    LATEST_SEQ.load(Ordering::Acquire) == seq
}

fn next_seq_serialized() -> u64 {
    if let Some(Some(worker)) = WORKER.get() {
        let _state = lock_state(&worker.shared.0);
        next_seq()
    } else {
        next_seq()
    }
}

pub(super) fn enqueue_online_persist(
    dir: PathBuf,
    last_path: Option<PathBuf>,
    conn: Connection,
) -> (u64, Receiver<Option<LastConnection>>) {
    if isolated() {
        let (tx, rx) = bounded(1);
        let _ = tx.try_send(None);
        return (next_seq_serialized(), rx);
    }
    let job: PersistJobFn = Box::new(move || {
        if isolated() {
            return None;
        }
        persist_online_in_sync(dir, last_path.as_deref(), &conn, |d| {
            open_credential_store(Some(d))
        })
    });
    match WORKER.get_or_init(|| PersistWorker::spawn().ok()) {
        Some(worker) => worker.enqueue(job),
        None => {
            let seq = next_seq();
            let (tx, rx) = bounded(1);
            let _ = tx.try_send(run_task_safely(job));
            (seq, rx)
        }
    }
}

/// Waits for any queued or in-flight background `Phase::Online` connection
/// persistence job to finish, bounded by two seconds.
///
/// No-op when the persistence worker has not been started, is idle, or when
/// called re-entrantly from inside the persistence worker thread.
pub fn flush_pending_persists() {
    if IN_PERSIST_WORKER.get() {
        return;
    }
    #[cfg(test)]
    if let Some(shared) = TEST_WORKER_OVERRIDE
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
    {
        let _ = flush_shared(&shared, PERSIST_FLUSH_TIMEOUT);
        return;
    }
    if let Some(Some(worker)) = WORKER.get() {
        let _ = worker.flush(PERSIST_FLUSH_TIMEOUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect_card::{LAST_CONNECTION_FILE, load_last_connection_from};
    use crate::install_test_guards;
    use std::fs;
    use std::sync::mpsc;
    use wings_protocol::credentials::RecordingKeychain;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "wings-connect-persist-{label}-{}-{n}",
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

    fn mk_conn(url: &str, token: &str) -> Connection {
        Connection {
            url: url.into(),
            token: token.into(),
            oauth: false,
            profile: "default".into(),
        }
    }

    #[test]
    fn worker_serializes_rapid_persists_fifo_and_last_write_wins() {
        // Hold the last reply until the real flush has registered as a waiter.
        // The watchdog only prevents a broken flush from hanging the worker join.
        fn wait_for_flush((state, cv): &WorkerShared) {
            let (state, _) = cv
                .wait_timeout_while(lock_state(state), Duration::from_secs(15), |s| {
                    s.waiters == 0
                })
                .unwrap();
            assert!(state.waiters > 0, "flush never waited for the last reply");
        }

        install_test_guards();
        let tmp = TempDir::new("order");
        let dir = tmp.path().join("cfg");
        let lp = tmp.path().join(LAST_CONNECTION_FILE);
        let kc = Arc::new(RecordingKeychain::default());
        let worker = PersistWorker::spawn().expect("spawn worker");
        let order = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
        let (started_tx, started_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let main_id = std::thread::current().id();
        let worker_ids = Arc::new(Mutex::new(Vec::new()));

        let push = |label: &'static str, url: &str, tok: &str| {
            let (d, l, c) = (dir.clone(), lp.clone(), mk_conn(url, tok));
            let (kc, order, ids) = (Arc::clone(&kc), Arc::clone(&order), Arc::clone(&worker_ids));
            (d, l, c, kc, order, ids, label)
        };

        let (d1, l1, c1, kc1, o1, ids1, lbl1) = push("first", "https://one.example.test", "t1");
        let stx1 = started_tx.clone();
        let (_, rx1) = worker.enqueue(Box::new(move || {
            stx1.send(()).expect("signal started");
            gate_rx.recv().expect("release gate");
            let cur = std::thread::current();
            ids1.lock().unwrap().push(cur.id());
            o1.lock()
                .unwrap()
                .push((lbl1, cur.name().unwrap_or("").to_owned()));
            persist_online_in_sync(d1, Some(&l1), &c1, |d| {
                CredentialStore::with_keychain(d, kc1)
            })
        }));
        started_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("first job started");

        let mut rxs = vec![rx1];
        let (written_tx, written_rx) = mpsc::channel();
        let last = Some((written_tx, Arc::clone(&worker.shared)));
        for (lbl, url, tok, barrier) in [
            ("second", "https://two.example.test", "t2", None),
            ("third", "https://three.example.test", "t3", last),
        ] {
            let (d, l, c, k, o, ids, label) = push(lbl, url, tok);
            rxs.push(
                worker
                    .enqueue(Box::new(move || {
                        let cur = std::thread::current();
                        ids.lock().unwrap().push(cur.id());
                        o.lock()
                            .unwrap()
                            .push((label, cur.name().unwrap_or("").to_owned()));
                        let result = persist_online_in_sync(d, Some(&l), &c, |d| {
                            CredentialStore::with_keychain(d, k)
                        });
                        if let Some((written, shared)) = barrier {
                            written.send(()).unwrap();
                            wait_for_flush(&shared);
                        }
                        result
                    }))
                    .1,
            );
        }

        assert!(!worker.flush(Duration::ZERO), "first job is still gated");
        gate_tx.send(()).expect("unblock first job");
        // Wait for the real file syncs outside the flush budget. Flush must
        // then wait for the in-flight job and leave every reply ready.
        written_rx.recv().expect("third persist completed");
        assert!(worker.flush(PERSIST_FLUSH_TIMEOUT));
        for rx in rxs {
            assert!(rx.try_recv().expect("reply ready at flush").is_some());
        }

        let recorded = order.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ("first", WORKER_THREAD_NAME.to_owned()),
                ("second", WORKER_THREAD_NAME.to_owned()),
                ("third", WORKER_THREAD_NAME.to_owned()),
            ]
        );
        let ids = worker_ids.lock().unwrap().clone();
        assert!(ids.iter().all(|id| *id != main_id && *id == ids[0]));
        assert_eq!(
            load_last_connection_from(&lp),
            Some(LastConnection {
                url: "https://three.example.test".into(),
                oauth: false,
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(POLICY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let store = CredentialStore::with_keychain(dir, kc);
        assert_eq!(
            store
                .load_session_token("https://three.example.test")
                .as_deref(),
            Some("t3")
        );
    }

    #[test]
    fn worker_evicts_oldest_on_overflow_and_recovers_from_panic() {
        install_test_guards();
        let worker = PersistWorker::spawn().expect("spawn worker");
        let (started_tx, started_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let seen = Arc::new(Mutex::new(Vec::<usize>::new()));

        let (_, rx_block) = worker.enqueue(Box::new(move || {
            started_tx.send(()).expect("started");
            gate_rx.recv().expect("gate");
            None
        }));
        started_rx.recv_timeout(Duration::from_secs(15)).unwrap();

        let mut queued = Vec::new();
        for idx in 0..(MAX_QUEUED_PERSISTS + 2) {
            let s = Arc::clone(&seen);
            queued.push(
                worker
                    .enqueue(Box::new(move || {
                        s.lock().unwrap().push(idx);
                        Some(LastConnection {
                            url: format!("https://gw-{idx}.example.test"),
                            oauth: false,
                        })
                    }))
                    .1,
            );
        }

        gate_tx.send(()).unwrap();
        assert!(worker.flush(Duration::from_secs(2)));
        assert_eq!(rx_block.recv_blocking().unwrap(), None);
        assert!(queued[0].recv_blocking().is_err());
        assert!(queued[1].recv_blocking().is_err());
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            (2..(MAX_QUEUED_PERSISTS + 2))
                .collect::<Vec<_>>()
                .as_slice()
        );
        assert_eq!(
            queued.last().unwrap().recv_blocking().unwrap(),
            Some(LastConnection {
                url: format!("https://gw-{}.example.test", MAX_QUEUED_PERSISTS + 1),
                oauth: false,
            })
        );

        let (_, rx_panic) = worker.enqueue(Box::new(|| {
            panic!("secret-payload-must-not-propagate");
        }));
        let (_, rx_after) = worker.enqueue(Box::new(|| {
            Some(LastConnection {
                url: "https://recovered.example.test".into(),
                oauth: true,
            })
        }));
        assert_eq!(rx_panic.recv_blocking().unwrap(), None);
        assert_eq!(
            rx_after.recv_blocking().unwrap(),
            Some(LastConnection {
                url: "https://recovered.example.test".into(),
                oauth: true,
            })
        );
    }

    #[test]
    fn enqueue_respects_isolation_guards_and_sequence_monotonicity() {
        install_test_guards();
        let tmp = TempDir::new("isolated");
        let dir = tmp.path().join("cfg");
        let lp = tmp.path().join(LAST_CONNECTION_FILE);
        flush_pending_persists();

        let (seq1, rx1) = enqueue_online_persist(
            dir.clone(),
            Some(lp.clone()),
            mk_conn("https://one.example.test", "tok-iso-1"),
        );
        assert!(is_latest_seq(seq1));
        assert_eq!(rx1.recv_blocking().unwrap(), None);
        assert!(!dir.exists() && !lp.exists());
        assert!(WORKER.get().is_none());

        let (seq2, rx2) = enqueue_online_persist(
            dir,
            Some(lp),
            mk_conn("https://two.example.test", "tok-iso-2"),
        );
        assert_eq!(rx2.recv_blocking().unwrap(), None);
        assert!(!is_latest_seq(seq1));
        assert!(is_latest_seq(seq2));
        assert!(WORKER.get().is_none());

        let no = |_: PathBuf| panic!("store should not open");
        assert!(
            persist_online_in_sync(
                PathBuf::from("rel/cfg"),
                None,
                &mk_conn("https://x.test", "t"),
                no
            )
            .is_none()
        );
        assert!(
            persist_online_in_sync(tmp.path().join("ok"), None, &mk_conn("   ", "t"), no).is_none()
        );
    }
}

#[cfg(test)]
#[path = "connect_persist_tests.rs"]
mod followup_tests;
