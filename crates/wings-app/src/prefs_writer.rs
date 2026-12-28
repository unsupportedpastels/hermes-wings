//! Single coalesced background writer, in-memory read overlay, and write-rate guard
//! for `wings-prefs.json` and atomic config writes.
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use super::UiPrefs;

pub(crate) const SAVE_DEBOUNCE: Duration = Duration::from_millis(250);
pub(super) const SAVE_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CACHED_PATHS: usize = 8;
const MAX_RATE_BUCKETS: usize = 64;
const WRITE_RATE_LIMIT: usize = 30;
const WRITE_RATE_WINDOW: Duration = Duration::from_secs(60);

pub(super) type PatchFn = Arc<dyn Fn(&mut Map<String, Value>) + Send + Sync>;
type WriteFn =
    Box<dyn Fn(&Path, Option<&UiPrefs>, &[Patch]) -> io::Result<Option<Map<String, Value>>> + Send>;

#[derive(Clone)]
pub(super) struct Patch {
    seq: u64,
    due: Instant,
    pub(super) apply: PatchFn,
}

#[derive(Default)]
pub(super) struct SaverState {
    pending: Option<(PathBuf, UiPrefs, Instant)>,
    pub(super) last: Option<(PathBuf, UiPrefs)>,
    patches: HashMap<PathBuf, BTreeMap<String, Patch>>,
    inflight_ui: Option<(PathBuf, UiPrefs)>,
    inflight_patches: Option<(PathBuf, Vec<Patch>)>,
    cache: HashMap<PathBuf, Map<String, Value>>,
    next_seq: u64,
    pub(super) epoch: u64,
    pub(super) flush: usize,
    writing: bool,
    #[cfg(test)]
    stopped: bool,
    #[cfg(test)]
    pub(super) wait_notifies: usize,
}

impl SaverState {
    fn is_idle(&self) -> bool {
        self.pending.is_none() && self.patches.is_empty() && !self.writing
    }

    fn has_pending_work(&self) -> bool {
        self.pending.is_some() || !self.patches.is_empty()
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        let ui = self.pending.as_ref().map(|(_, _, dl)| *dl);
        let patch = self
            .patches
            .values()
            .flat_map(|m| m.values().map(|p| p.due))
            .min();
        match (ui, patch) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn store_cache(&mut self, path: PathBuf, obj: Map<String, Value>) {
        if !self.cache.contains_key(&path) && self.cache.len() >= MAX_CACHED_PATHS {
            self.cache.clear();
        }
        self.cache.insert(path, obj);
    }

    fn take_due_patches(&mut self, path: &Path, now: Instant, force: bool) -> Vec<Patch> {
        let Some(entries) = self.patches.get_mut(path) else {
            return Vec::new();
        };
        let mut taken = Vec::new();
        if force {
            taken.extend(entries.values().cloned());
            entries.clear();
        } else {
            let keys: Vec<String> = entries
                .iter()
                .filter(|(_, p)| p.due <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                if let Some(patch) = entries.remove(&key) {
                    taken.push(patch);
                }
            }
        }
        if entries.is_empty() {
            self.patches.remove(path);
        }
        taken.sort_by_key(|p| p.seq);
        taken
    }

    fn next_patch_path(&self, now: Instant, force: bool) -> Option<PathBuf> {
        self.patches
            .iter()
            .filter_map(|(path, entries)| {
                let due = entries.values().map(|p| p.due).min()?;
                (force || due <= now).then_some((due, path))
            })
            .min_by_key(|(due, _)| *due)
            .map(|(_, path)| path.clone())
    }
}

pub(super) struct CoalescedSaver {
    pub(super) shared: Arc<(Mutex<SaverState>, Condvar)>,
    delay: Duration,
    #[cfg(test)]
    handle: Option<std::thread::JoinHandle<()>>,
}

pub(super) fn lock_saver(m: &Mutex<SaverState>) -> MutexGuard<'_, SaverState> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn wait_cv<'a>(
    cv: &Condvar,
    st: MutexGuard<'a, SaverState>,
    d: Duration,
) -> MutexGuard<'a, SaverState> {
    cv.wait_timeout(st, d).unwrap_or_else(|e| e.into_inner()).0
}

impl CoalescedSaver {
    #[cfg(test)]
    pub(super) fn spawn<F: Fn(&Path, &UiPrefs) -> io::Result<()> + Send + 'static>(
        delay: Duration,
        write: F,
    ) -> io::Result<Self> {
        Self::spawn_combined(delay, move |path, ui, patches| {
            if let Some(prefs) = ui {
                write(path, prefs)?;
            }
            if !patches.is_empty() {
                return super::apply_ui_and_patches_locked(path, None, patches).map(Some);
            }
            Ok(None)
        })
    }

    pub(super) fn spawn_combined<F>(delay: Duration, write: F) -> io::Result<Self>
    where
        F: Fn(&Path, Option<&UiPrefs>, &[Patch]) -> io::Result<Option<Map<String, Value>>>
            + Send
            + 'static,
    {
        let shared = Arc::new((Mutex::new(SaverState::default()), Condvar::new()));
        let bg = Arc::clone(&shared);
        let write: WriteFn = Box::new(write);
        let b = std::thread::Builder::new().name("wings-prefs-save".into());
        let h = b.spawn(move || saver_loop(&bg, write))?;
        let _ = &h;
        Ok(Self {
            shared,
            delay,
            #[cfg(test)]
            handle: Some(h),
        })
    }

    pub(super) fn enqueue(&self, path: PathBuf, prefs: UiPrefs) {
        let mut st = lock_saver(&self.shared.0);
        let eq = |p: &PathBuf, u: &UiPrefs| *p == path && *u == prefs;
        if st.pending.as_ref().is_some_and(|(p, u, _)| eq(p, u)) {
            return;
        }
        if !st.writing && st.last.as_ref().is_some_and(|(p, u)| eq(p, u)) {
            st.pending = None;
            return;
        }
        st.pending = Some((path, prefs, Instant::now() + self.delay));
        self.shared.1.notify_all();
    }

    pub(super) fn enqueue_patch(
        &self,
        path: PathBuf,
        key: String,
        delay: Duration,
        apply: PatchFn,
    ) {
        let mut st = lock_saver(&self.shared.0);
        st.next_seq = st.next_seq.wrapping_add(1);
        let patch = Patch {
            seq: st.next_seq,
            due: Instant::now() + delay,
            apply,
        };
        st.patches.entry(path).or_default().insert(key, patch);
        self.shared.1.notify_all();
    }

    pub(super) fn overlay_disk(
        &self,
        path: &Path,
        disk: Option<Map<String, Value>>,
    ) -> Option<Map<String, Value>> {
        let (inflight_ui, pending_ui, patches) = {
            let st = lock_saver(&self.shared.0);
            let i_ui = st
                .inflight_ui
                .as_ref()
                .filter(|(p, _)| p == path)
                .map(|(_, u)| u.clone());
            let p_ui = st
                .pending
                .as_ref()
                .filter(|(p, _, _)| p == path)
                .map(|(_, u, _)| u.clone());
            let mut patches = Vec::new();
            if let Some((p, list)) = &st.inflight_patches
                && p == path
            {
                patches.extend(list.iter().cloned());
            }
            if let Some(map) = st.patches.get(path) {
                patches.extend(map.values().cloned());
            }
            if i_ui.is_none() && p_ui.is_none() && patches.is_empty() {
                return disk;
            }
            patches.sort_by_key(|p| p.seq);
            (i_ui, p_ui, patches)
        };
        let mut obj = disk.unwrap_or_default();
        if let Some(ui) = pending_ui.or(inflight_ui) {
            obj = super::build_ui_prefs_object(Some(&obj), &ui);
        }
        for patch in &patches {
            (patch.apply)(&mut obj);
        }
        Some(obj)
    }

    pub(super) fn read_cached(&self, path: &Path) -> Option<Option<Map<String, Value>>> {
        let cached = lock_saver(&self.shared.0).cache.get(path).cloned()?;
        Some(self.overlay_disk(path, Some(cached)))
    }

    pub(super) fn seed_cache(&self, path: &Path, obj: &Map<String, Value>) {
        let mut st = lock_saver(&self.shared.0);
        if !st.cache.contains_key(path) {
            st.store_cache(path.to_path_buf(), obj.clone());
        }
    }

    pub(super) fn invalidate_last(&self) {
        let mut st = lock_saver(&self.shared.0);
        st.epoch = st.epoch.wrapping_add(1);
        st.last = None;
        st.cache.clear();
    }

    pub(super) fn wait(&self, timeout: Duration, flush: bool) -> bool {
        let (mut st, dl) = (lock_saver(&self.shared.0), Instant::now() + timeout);
        if st.is_idle() {
            return true;
        }
        if flush {
            st.flush += 1;
            if st.has_pending_work() {
                #[cfg(test)]
                {
                    st.wait_notifies += 1;
                }
                self.shared.1.notify_all();
            }
        }
        while !st.is_idle() {
            let Some(rem) = dl.checked_duration_since(Instant::now()) else {
                break;
            };
            st = wait_cv(&self.shared.1, st, rem);
        }
        if flush {
            st.flush -= 1;
        }
        st.is_idle()
    }

    #[cfg(test)]
    pub(super) fn wait_idle(&self, timeout: Duration) -> bool {
        self.wait(timeout, false)
    }
}

#[cfg(test)]
impl Drop for CoalescedSaver {
    fn drop(&mut self) {
        lock_saver(&self.shared.0).stopped = true;
        self.shared.1.notify_all();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn is_stopped(st: &SaverState) -> bool {
    #[cfg(test)]
    let out = st.stopped;
    #[cfg(not(test))]
    let out = {
        let _ = st;
        false
    };
    out
}

fn saver_loop(shared: &(Mutex<SaverState>, Condvar), write: WriteFn) {
    let (mut st, cv) = (lock_saver(&shared.0), &shared.1);
    loop {
        while !st.has_pending_work() {
            if is_stopped(&st) {
                return;
            }
            st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        let Some(dl) = st.earliest_deadline() else {
            continue;
        };
        let now = Instant::now();
        let force = st.flush > 0 || is_stopped(&st);
        if !force && dl > now {
            st = wait_cv(cv, st, dl.saturating_duration_since(now));
            continue;
        }
        let ui_due = st
            .pending
            .as_ref()
            .is_some_and(|(_, _, t)| force || *t <= now);
        let (path, ui, patches) = if ui_due {
            let Some((path, prefs, _)) = st.pending.take() else {
                continue;
            };
            let patches = st.take_due_patches(&path, now, force);
            (path, Some(prefs), patches)
        } else if let Some(path) = st.next_patch_path(now, force) {
            let patches = st.take_due_patches(&path, now, force);
            if patches.is_empty() {
                continue;
            }
            (path, None, patches)
        } else {
            continue;
        };
        let epoch = st.epoch;
        st.inflight_ui = ui.as_ref().map(|u| (path.clone(), u.clone()));
        st.inflight_patches = (!patches.is_empty()).then(|| (path.clone(), patches.clone()));
        st.writing = true;
        drop(st);
        let res = write(&path, ui.as_ref(), &patches);
        st = lock_saver(&shared.0);
        st.inflight_ui = None;
        st.inflight_patches = None;
        st.writing = false;
        match res {
            Ok(written) if st.epoch == epoch => {
                if let Some(prefs) = ui {
                    st.last = Some((path.clone(), prefs));
                } else if !patches.is_empty() {
                    st.epoch = st.epoch.wrapping_add(1);
                    st.last = None;
                }
                if let Some(obj) = written {
                    st.store_cache(path, obj);
                }
            }
            Ok(_) => {}
            Err(e) => eprintln!("hermes-wings: failed to save UI preferences: {e}"),
        }
        cv.notify_all();
    }
}

struct RateBucket {
    started: Instant,
    count: usize,
    logged: bool,
}

static RATE_GUARD: OnceLock<Mutex<HashMap<PathBuf, RateBucket>>> = OnceLock::new();

#[cfg(test)]
static TEST_WRITES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn test_write_count() -> usize {
    TEST_WRITES.load(Ordering::Acquire)
}

#[cfg(test)]
pub(super) fn reset_rate_guard() {
    if let Some(m) = RATE_GUARD.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

pub(super) fn record_write_at(path: &Path, now: Instant) -> bool {
    let map = RATE_GUARD.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.contains_key(path) && guard.len() >= MAX_RATE_BUCKETS {
        guard.retain(|_, b| now.saturating_duration_since(b.started) < WRITE_RATE_WINDOW);
        if guard.len() >= MAX_RATE_BUCKETS {
            guard.clear();
        }
    }
    let bucket = guard.entry(path.to_path_buf()).or_insert(RateBucket {
        started: now,
        count: 0,
        logged: false,
    });
    if now.saturating_duration_since(bucket.started) >= WRITE_RATE_WINDOW {
        bucket.started = now;
        bucket.count = 0;
        bucket.logged = false;
    }
    bucket.count += 1;
    if bucket.count > WRITE_RATE_LIMIT && !bucket.logged {
        bucket.logged = true;
        return true;
    }
    false
}

/// Enqueues `updates` into `shared_ui_prefs` on the single writer (coalesced per key).
pub(crate) fn schedule_shared_ui_prefs_update(
    path: &Path,
    updates: &BTreeMap<String, Option<String>>,
) -> io::Result<()> {
    use super::prefs_aux::prefs_shared::{
        apply_shared_updates, parse_shared_ui_prefs, write_shared_field,
    };
    for (k, v) in updates {
        let single = BTreeMap::from([(k.clone(), v.clone())]);
        super::enqueue_update(path, format!("shared\0{k}"), SAVE_DEBOUNCE, move |obj| {
            let mut cur = parse_shared_ui_prefs(obj);
            if apply_shared_updates(&mut cur, &single) {
                write_shared_field(obj, &cur);
            }
        })?;
    }
    Ok(())
}

/// Records an atomic write and logs one line per minute when a file exceeds 30 writes/min.
pub(crate) fn record_write(path: &Path) {
    #[cfg(test)]
    TEST_WRITES.fetch_add(1, Ordering::AcqRel);
    if record_write_at(path, Instant::now()) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        eprintln!("hermes-wings: {name} written more than {WRITE_RATE_LIMIT} times in 60s");
    }
}

#[cfg(test)]
#[path = "large_chat_tests.rs"]
mod large_chat_tests;
