//! Ordered, single-thread background writer for [`super::LibraryIndex`] so
//! `save_saved_library` (redaction + atomic file write) never blocks the
//! 2-thread `wings-http-proxy` Tokio runtime.
//!
//! Invariants:
//! - Lazily spawns one `"wings-library-persist"` OS thread on the first job
//!   (zero threads at boot when Library is never opened).
//! - All writes and deletes run in strict FIFO order on that single thread.
//! - Consecutive queued `Save` jobs for the same `(dir, scope)` with no
//!   intervening `Forget` coalesce so only the newest snapshot is written.
//! - `ForgetLibrary` / `ForgetGateway` discard any older queued `Save` for the
//!   matching `(dir, base_url)` and execute strictly after any in-flight write,
//!   so a stale write can never resurrect a removed connection.
//! - `flush_all` / `wait_seq` bound quit waits (`FLUSH_TIMEOUT`) and return
//!   immediately without spawning a thread when no job was ever queued.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use wings_protocol::api::Connection;
use wings_protocol::core::{forget_saved_gateway_in, forget_saved_library, save_saved_library};
use wings_protocol::credentials::normalize_base_url;

use super::LibraryIndex;
use super::store::LIBRARY_SLOT;

pub(super) const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

enum Job {
    Save {
        seq: u64,
        dir: Option<PathBuf>,
        scope: String,
        base_url: String,
        conn: Connection,
        bytes: Vec<u8>,
        owner: Option<(Weak<LibraryIndex>, u64)>,
    },
    ForgetLibrary {
        seq: u64,
        dir: Option<PathBuf>,
        base_url: String,
        conn: Connection,
    },
    ForgetGateway {
        seq: u64,
        dir: Option<PathBuf>,
        base_url: String,
        url: String,
    },
    #[cfg(test)]
    Hook {
        seq: u64,
        dir: Option<PathBuf>,
        run: Box<dyn FnOnce() + Send>,
    },
}

impl Job {
    fn seq(&self) -> u64 {
        match self {
            Self::Save { seq, .. }
            | Self::ForgetLibrary { seq, .. }
            | Self::ForgetGateway { seq, .. } => *seq,
            #[cfg(test)]
            Self::Hook { seq, .. } => *seq,
        }
    }

    fn dir(&self) -> &Option<PathBuf> {
        match self {
            Self::Save { dir, .. }
            | Self::ForgetLibrary { dir, .. }
            | Self::ForgetGateway { dir, .. } => dir,
            #[cfg(test)]
            Self::Hook { dir, .. } => dir,
        }
    }
}

#[derive(Default)]
struct State {
    next_seq: u64,
    completed_seq: u64,
    active: Option<(u64, Option<PathBuf>)>,
    queue: VecDeque<Job>,
}

struct PersistQueue {
    state: Mutex<State>,
    work: Condvar,
    done: Condvar,
}

static QUEUE: OnceLock<Arc<PersistQueue>> = OnceLock::new();

fn queue() -> &'static Arc<PersistQueue> {
    QUEUE.get_or_init(|| {
        let q = Arc::new(PersistQueue {
            state: Mutex::new(State::default()),
            work: Condvar::new(),
            done: Condvar::new(),
        });
        let worker = Arc::clone(&q);
        let _ = std::thread::Builder::new()
            .name("wings-library-persist".into())
            .spawn(move || run_worker(worker));
        q
    })
}

fn run_worker(q: Arc<PersistQueue>) {
    loop {
        let job = {
            let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
            while st.queue.is_empty() {
                st = q.work.wait(st).unwrap_or_else(|p| p.into_inner());
            }
            let job = st.queue.pop_front().expect("checked non-empty");
            st.active = Some((job.seq(), job.dir().clone()));
            job
        };
        let seq = job.seq();
        match job {
            Job::Save {
                dir,
                conn,
                bytes,
                owner,
                ..
            } => {
                save_saved_library(&conn, LIBRARY_SLOT, &bytes, dir.as_deref());
                if let Some((weak, epoch)) = owner
                    && let Some(idx) = weak.upgrade()
                {
                    idx.note_persist_finished(epoch);
                }
            }
            Job::ForgetLibrary { dir, conn, .. } => {
                forget_saved_library(&conn, LIBRARY_SLOT, dir.as_deref());
            }
            Job::ForgetGateway { dir, url, .. } => {
                forget_saved_gateway_in(&url, dir.as_deref());
            }
            #[cfg(test)]
            Job::Hook { run, .. } => run(),
        }
        let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
        st.active = None;
        st.completed_seq = st.completed_seq.max(seq);
        q.done.notify_all();
    }
}

pub(super) fn enqueue_save(
    dir: Option<PathBuf>,
    scope: String,
    conn: Connection,
    bytes: Vec<u8>,
    owner: Option<(Weak<LibraryIndex>, u64)>,
) -> u64 {
    let q = queue();
    let base_url = normalize_base_url(&conn.url);
    let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
    st.next_seq = st.next_seq.wrapping_add(1).max(1);
    let seq = st.next_seq;
    // Coalesce with any trailing queued Save for the same (dir, scope) as long
    // as no Forget barrier sits between them.
    let mut replace_idx = None;
    for (i, existing) in st.queue.iter().enumerate().rev() {
        match existing {
            Job::Save {
                dir: ed, scope: es, ..
            } if *ed == dir && *es == scope => {
                replace_idx = Some(i);
                break;
            }
            Job::ForgetLibrary {
                dir: ed,
                base_url: eb,
                ..
            }
            | Job::ForgetGateway {
                dir: ed,
                base_url: eb,
                ..
            } if *ed == dir && *eb == base_url => break,
            _ => {}
        }
    }
    if let Some(i) = replace_idx {
        st.queue.remove(i);
    }
    st.queue.push_back(Job::Save {
        seq,
        dir,
        scope,
        base_url,
        conn,
        bytes,
        owner,
    });
    q.work.notify_one();
    seq
}

fn drop_queued_saves(queue: &mut VecDeque<Job>, dir: &Option<PathBuf>, base_url: &str) {
    queue.retain(|job| {
        !matches!(
            job,
            Job::Save { dir: ed, base_url: eb, .. } if ed == dir && eb == base_url
        )
    });
}

pub(super) fn enqueue_forget_library(dir: Option<PathBuf>, conn: Connection) -> u64 {
    let q = queue();
    let base_url = normalize_base_url(&conn.url);
    let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
    drop_queued_saves(&mut st.queue, &dir, &base_url);
    st.next_seq = st.next_seq.wrapping_add(1).max(1);
    let seq = st.next_seq;
    st.queue.push_back(Job::ForgetLibrary {
        seq,
        dir,
        base_url,
        conn,
    });
    q.work.notify_one();
    seq
}

pub(super) fn enqueue_forget_gateway(dir: Option<PathBuf>, url: String) -> u64 {
    let q = queue();
    let base_url = normalize_base_url(&url);
    let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
    drop_queued_saves(&mut st.queue, &dir, &base_url);
    st.next_seq = st.next_seq.wrapping_add(1).max(1);
    let seq = st.next_seq;
    st.queue.push_back(Job::ForgetGateway {
        seq,
        dir,
        base_url,
        url,
    });
    q.work.notify_one();
    seq
}

pub(super) fn wait_seq(target: u64, timeout: Duration) -> bool {
    let Some(q) = QUEUE.get() else {
        return true;
    };
    let deadline = Instant::now() + timeout;
    let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
    while st.completed_seq < target {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        if left.is_zero() {
            return false;
        }
        let (guard, res) = q
            .done
            .wait_timeout(st, left)
            .unwrap_or_else(|p| p.into_inner());
        st = guard;
        if res.timed_out() {
            return st.completed_seq >= target;
        }
    }
    true
}

/// Waits for any queued or active write targeting `dir` (no-op if none).
pub(super) fn flush_dir(dir: &Option<PathBuf>, timeout: Duration) -> bool {
    let Some(q) = QUEUE.get() else {
        return true;
    };
    let target = {
        let st = q.state.lock().unwrap_or_else(|p| p.into_inner());
        let queued = st
            .queue
            .iter()
            .filter(|j| j.dir() == dir)
            .map(Job::seq)
            .max();
        match (queued, st.active.as_ref().filter(|(_, d)| d == dir)) {
            (Some(s), _) => Some(s),
            (None, Some((s, _))) => Some(*s),
            (None, None) => None,
        }
    };
    target.is_none_or(|seq| wait_seq(seq, timeout))
}

pub(super) fn flush_all(timeout: Duration) -> bool {
    let Some(q) = QUEUE.get() else {
        return true;
    };
    let target = q.state.lock().unwrap_or_else(|p| p.into_inner()).next_seq;
    wait_seq(target, timeout)
}

pub(super) async fn wait_async(seq: u64) {
    let _ = tokio::task::spawn_blocking(move || wait_seq(seq, FLUSH_TIMEOUT)).await;
}

pub(super) fn flush_indices(live: Vec<Arc<LibraryIndex>>) {
    for idx in live {
        let dir = idx.dir();
        let job = {
            let mut g = super::lock(&idx.inner);
            if !g.dirty {
                None
            } else if let (Some(conn), Some(scope)) = (g.connection.clone(), g.scope_key.clone()) {
                g.dirty = false;
                g.persist_in_flight = true;
                Some((scope, conn, g.data.to_disk_bytes(), g.epoch))
            } else {
                None
            }
        };
        if let Some((scope, conn, bytes, epoch)) = job {
            let seq = enqueue_save(dir, scope, conn, bytes, Some((Arc::downgrade(&idx), epoch)));
            super::lock(&idx.inner).last_persist_seq = Some(seq);
        }
    }
    let _ = flush_all(FLUSH_TIMEOUT);
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;
    use wings_protocol::core::load_saved_library;

    fn enqueue_hook(dir: Option<PathBuf>, run: impl FnOnce() + Send + 'static) -> u64 {
        let q = queue();
        let mut st = q.state.lock().unwrap_or_else(|p| p.into_inner());
        st.next_seq = st.next_seq.wrapping_add(1).max(1);
        let seq = st.next_seq;
        st.queue.push_back(Job::Hook {
            seq,
            dir,
            run: Box::new(run),
        });
        q.work.notify_one();
        seq
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wings-lib-persist-{tag}-{}-{}",
            std::process::id(),
            super::super::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn conn(tag: &str) -> Connection {
        Connection {
            url: format!("http://127.0.0.1:9/{tag}"),
            token: "tok".into(),
            ..Default::default()
        }
    }

    #[test]
    fn background_worker_preserves_order_coalesces_and_orders_forget() {
        let dir = temp_dir("order");
        let c = conn("order");
        let scope = "scope-order".to_owned();
        let caller = std::thread::current().id();
        let worker_name = Arc::new(Mutex::new(String::new()));
        let worker_id = Arc::new(Mutex::new(None));
        let enter = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let (wn, wi, e, r) = (
            Arc::clone(&worker_name),
            Arc::clone(&worker_id),
            Arc::clone(&enter),
            Arc::clone(&release),
        );
        enqueue_hook(Some(dir.clone()), move || {
            *wn.lock().unwrap() = std::thread::current().name().unwrap_or("").to_owned();
            *wi.lock().unwrap() = Some(std::thread::current().id());
            e.wait();
            r.wait();
        });
        enter.wait();

        // While worker is blocked, enqueue v1, v2, v3 -> v1/v2 coalesce into v3.
        enqueue_save(
            Some(dir.clone()),
            scope.clone(),
            c.clone(),
            br#"{"v":1}"#.to_vec(),
            None,
        );
        enqueue_save(
            Some(dir.clone()),
            scope.clone(),
            c.clone(),
            br#"{"v":2}"#.to_vec(),
            None,
        );
        let s3 = enqueue_save(
            Some(dir.clone()),
            scope.clone(),
            c.clone(),
            br#"{"v":3}"#.to_vec(),
            None,
        );
        {
            let st = queue().state.lock().unwrap();
            let saves_for_dir = st
                .queue
                .iter()
                .filter(|j| matches!(j, Job::Save { dir: d, .. } if d.as_ref() == Some(&dir)))
                .count();
            assert_eq!(saves_for_dir, 1, "consecutive saves should coalesce");
        }
        release.wait();
        assert!(wait_seq(s3, FLUSH_TIMEOUT));
        assert_eq!(*worker_name.lock().unwrap(), "wings-library-persist");
        assert_ne!(*worker_id.lock().unwrap(), Some(caller));
        assert_eq!(
            load_saved_library(&c, LIBRARY_SLOT, Some(&dir)).as_deref(),
            Some(&br#"{"v":3}"#[..])
        );

        // ForgetLibrary drops any queued Save and removes the file on disk.
        let enter2 = Arc::new(Barrier::new(2));
        let release2 = Arc::new(Barrier::new(2));
        let (e2, r2) = (Arc::clone(&enter2), Arc::clone(&release2));
        enqueue_hook(Some(dir.clone()), move || {
            e2.wait();
            r2.wait();
        });
        enter2.wait();
        enqueue_save(
            Some(dir.clone()),
            scope,
            c.clone(),
            br#"{"v":4}"#.to_vec(),
            None,
        );
        let sf = enqueue_forget_library(Some(dir.clone()), c.clone());
        release2.wait();
        assert!(wait_seq(sf, FLUSH_TIMEOUT));
        assert!(load_saved_library(&c, LIBRARY_SLOT, Some(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quit_returns_while_a_library_disk_read_still_holds_the_index() {
        let idx = LibraryIndex::for_dir(Some(temp_dir("slow-quit")));
        // ensure_loaded holds inner across a disk read. Gate it independently
        // of the writer: a timeout on the writer alone cannot release quit.
        let reading = super::super::lock(&idx.inner);
        let (done, exited) = std::sync::mpsc::channel();
        let quit = std::thread::spawn(move || {
            super::super::flush_pending_saves();
            let _ = done.send(());
        });
        let result = exited.recv_timeout(FLUSH_TIMEOUT);
        drop(reading);
        quit.join().unwrap();
        result.expect("quit waited for the disk read");
    }

    #[test]
    fn maybe_persist_is_nonblocking_and_flush_saves_dirty_index_on_quit() {
        let dir = temp_dir("quit");
        let c = conn("quit");
        let idx = LibraryIndex::for_dir(Some(dir.clone()));
        let epoch = {
            let mut g = super::super::lock(&idx.inner);
            g.scope_key = Some(super::super::scope_key_for(&c));
            g.connection = Some(c.clone());
            g.dirty = true;
            g.epoch
        };

        // Block writer and confirm maybe_persist returns immediately without waiting for I/O.
        let enter = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (e, r) = (Arc::clone(&enter), Arc::clone(&release));
        enqueue_hook(Some(dir.clone()), move || {
            e.wait();
            r.wait();
        });
        enter.wait();
        let seq = idx.maybe_persist(epoch, &c, Some(&dir), false);
        assert!(seq.is_some());
        {
            let g = super::super::lock(&idx.inner);
            assert!(!g.dirty);
            assert!(g.persist_in_flight);
            assert!(g.last_persisted_at.is_none());
        }
        release.wait();
        assert!(wait_seq(seq.unwrap(), FLUSH_TIMEOUT));
        {
            let mut g = super::super::lock(&idx.inner);
            assert!(!g.persist_in_flight);
            assert!(g.last_persisted_at.is_some());
            // Mark dirty again inside the debounce window: quit flush must still save it.
            g.data.checked_at = Some(123_456);
            g.dirty = true;
        }
        assert!(idx.maybe_persist(epoch, &c, Some(&dir), false).is_none());
        super::super::flush_pending_saves();
        let loaded = load_saved_library(&c, LIBRARY_SLOT, Some(&dir)).expect("flushed on quit");
        let parsed = super::super::store::IndexData::from_disk_bytes(&loaded).unwrap();
        assert_eq!(parsed.checked_at, Some(123_456));
        drop(idx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
