//! Zero-dependency, bounded `std::fs` snapshot poller for desktop plugin
//! directories and `plugin.js` files.
//!
//! Uses a single lazily spawned worker thread (0 threads while 0 watches are
//! active), trailing-edge debounce (150 ms default), 500 ms file polling, and
//! 2000 ms directory polling. Detects mtime, length, file identity, and
//! directory entry-set changes (including atomic folder/file replacement) and
//! stops cleanly on [`Drop`].

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::fs;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// Default trailing-edge debounce delay before emitting a change event.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(150);
/// Default poll interval for watched files.
pub const DEFAULT_FILE_POLL: Duration = Duration::from_millis(500);
/// Default poll interval for watched directories.
pub const DEFAULT_DIR_POLL: Duration = Duration::from_millis(2_000);
/// Maximum concurrent watches per [`PluginWatcherRegistry`].
pub const MAX_WATCHES: usize = 64;
/// Maximum directory entries hashed into a single directory snapshot.
const MAX_DIR_ENTRIES_SNAPSHOT: usize = 4_096;

/// Polling and capacity configuration for [`PluginWatcherRegistry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatcherConfig {
    pub debounce: Duration,
    pub file_poll: Duration,
    pub dir_poll: Duration,
    pub max_watches: usize,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE,
            file_poll: DEFAULT_FILE_POLL,
            dir_poll: DEFAULT_DIR_POLL,
            max_watches: MAX_WATCHES,
        }
    }
}

/// Handle returned when a file or directory watch is registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchHandle {
    pub id: String,
    pub path: String,
}

/// Event emitted when a watched file or directory changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchChangeEvent {
    pub id: String,
    pub path: String,
    pub url: String,
}

/// Callback invoked off-thread whenever a watch fires (never holds registry lock).
pub type WatchCallback = Arc<dyn Fn(WatchChangeEvent) + Send + Sync + 'static>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileSnapshot {
    exists: bool,
    is_file: bool,
    len: u64,
    modified: Option<SystemTime>,
    identity: Option<wings_platform::FileIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DirEntrySnap {
    name: OsString,
    is_dir: bool,
    is_symlink: bool,
    #[cfg(unix)]
    ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirSnapshot {
    exists: bool,
    entries: Vec<DirEntrySnap>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WatchSnapshot {
    File(FileSnapshot),
    Dir(DirSnapshot),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchKind {
    File,
    Dir,
}

struct WatchEntry {
    id: String,
    path: PathBuf,
    display_path: String,
    url: String,
    kind: WatchKind,
    baseline: WatchSnapshot,
    next_poll: Instant,
    pending_since: Option<Instant>,
}

struct RegistryState {
    watches: HashMap<String, WatchEntry>,
    callback: WatchCallback,
    shutdown: bool,
    worker_running: bool,
}

/// Bounded registry of active directory and file snapshot watchers.
pub struct PluginWatcherRegistry {
    inner: Arc<Mutex<RegistryState>>,
    wake: Arc<Condvar>,
    worker: Mutex<Option<JoinHandle<()>>>,
    config: WatcherConfig,
}

impl std::fmt::Debug for PluginWatcherRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginWatcherRegistry")
            .field("config", &self.config)
            .field("active_watches", &self.len())
            .finish()
    }
}

/// Returns the process-wide shared watcher registry used by plugin bridge ops.
pub fn shared_watcher() -> &'static PluginWatcherRegistry {
    static SHARED: OnceLock<PluginWatcherRegistry> = OnceLock::new();
    SHARED.get_or_init(|| PluginWatcherRegistry::new(Arc::new(|_| {})))
}

impl PluginWatcherRegistry {
    /// Creates a registry with default timing and capacity limits.
    pub fn new(on_change: WatchCallback) -> Self {
        Self::with_config(WatcherConfig::default(), on_change)
    }

    /// Creates a registry with explicit polling intervals and capacity.
    pub fn with_config(config: WatcherConfig, on_change: WatchCallback) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryState {
                watches: HashMap::new(),
                callback: on_change,
                shutdown: false,
                worker_running: false,
            })),
            wake: Arc::new(Condvar::new()),
            worker: Mutex::new(None),
            config,
        }
    }

    /// Replaces the change callback (used when attaching the webview host emitter).
    pub fn set_callback(&self, on_change: WatchCallback) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .callback = on_change;
    }

    /// Returns the number of currently active watches.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watches
            .len()
    }

    /// Returns `true` when no watches are active.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Starts watching an existing directory for entry-set or inode changes.
    pub fn watch_directory(&self, dir: &Path) -> Result<WatchHandle, String> {
        let meta = fs::metadata(dir).map_err(|_| format!("Not a directory: {}", dir.display()))?;
        if !meta.is_dir() {
            return Err(format!("Not a directory: {}", dir.display()));
        }
        let baseline = WatchSnapshot::Dir(snapshot_dir(dir));
        self.insert_watch(dir, WatchKind::Dir, baseline, self.config.dir_poll)
    }

    /// Starts watching an existing file for mtime, size, or inode changes.
    pub fn watch_file(&self, file: &Path) -> Result<WatchHandle, String> {
        let meta = fs::metadata(file).map_err(|_| format!("File not found: {}", file.display()))?;
        if !meta.is_file() {
            return Err(format!("Not a regular file: {}", file.display()));
        }
        let baseline = WatchSnapshot::File(snapshot_file(file));
        self.insert_watch(file, WatchKind::File, baseline, self.config.file_poll)
    }

    /// Stops a single watch by identifier; returns `true` if it was active.
    pub fn stop(&self, id: &str) -> bool {
        let removed = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watches
            .remove(id)
            .is_some();
        if removed {
            self.wake.notify_all();
        }
        removed
    }

    /// Stops all active watches.
    pub fn stop_all(&self) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !state.watches.is_empty() {
            state.watches.clear();
            self.wake.notify_all();
        }
    }

    fn insert_watch(
        &self,
        path: &Path,
        kind: WatchKind,
        baseline: WatchSnapshot,
        poll_interval: Duration,
    ) -> Result<WatchHandle, String> {
        let id = next_watch_id();
        let display_path = path.to_string_lossy().into_owned();
        let url = path_to_file_url(path);
        let now = Instant::now();
        let entry = WatchEntry {
            id: id.clone(),
            path: path.to_path_buf(),
            display_path: display_path.clone(),
            url,
            kind,
            baseline,
            next_poll: now + poll_interval,
            pending_since: None,
        };
        let mut worker_guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let need_spawn = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return Err("Watcher registry is shut down.".to_owned());
            }
            if state.watches.len() >= self.config.max_watches {
                return Err("Maximum number of plugin watchers reached.".to_owned());
            }
            state.watches.insert(id.clone(), entry);
            let spawn = !state.worker_running;
            if spawn {
                state.worker_running = true;
            }
            spawn
        };
        let prev_worker = if need_spawn {
            let inner = Arc::clone(&self.inner);
            let wake = Arc::clone(&self.wake);
            let config = self.config;
            match thread::Builder::new()
                .name("wings-plugin-watcher".to_owned())
                .spawn(move || run_worker(inner, wake, config))
            {
                Ok(handle) => worker_guard.replace(handle),
                Err(err) => {
                    let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    state.watches.remove(&id);
                    state.worker_running = false;
                    return Err(format!("Failed to start watcher thread: {err}"));
                }
            }
        } else {
            self.wake.notify_all();
            None
        };
        drop(worker_guard);
        if let Some(old) = prev_worker
            && old.thread().id() != thread::current().id()
        {
            let _ = old.join();
        }
        Ok(WatchHandle {
            id,
            path: display_path,
        })
    }
}

impl Drop for PluginWatcherRegistry {
    fn drop(&mut self) {
        {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            state.watches.clear();
            self.wake.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

fn run_worker(inner: Arc<Mutex<RegistryState>>, wake: Arc<Condvar>, config: WatcherConfig) {
    loop {
        let (due_polls, due_events, callback) = {
            let mut state = inner.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.shutdown || state.watches.is_empty() {
                    state.worker_running = false;
                    return;
                }
                let now = Instant::now();
                let mut earliest: Option<Instant> = None;
                let mut any_ready = false;
                for watch in state.watches.values() {
                    if watch.next_poll <= now {
                        any_ready = true;
                        break;
                    }
                    earliest = Some(earliest.map_or(watch.next_poll, |e| e.min(watch.next_poll)));
                    if let Some(since) = watch.pending_since {
                        let fire_at = since + config.debounce;
                        if fire_at <= now {
                            any_ready = true;
                            break;
                        }
                        earliest = Some(earliest.map_or(fire_at, |e| e.min(fire_at)));
                    }
                }
                if any_ready {
                    break;
                }
                let wait_dur = earliest
                    .map(|t| t.saturating_duration_since(now))
                    .unwrap_or_else(|| Duration::from_millis(50));
                let (next_state, _) = wake
                    .wait_timeout(state, wait_dur)
                    .unwrap_or_else(|e| e.into_inner());
                state = next_state;
            }
            let now = Instant::now();
            let mut polls = Vec::new();
            let mut events = Vec::new();
            for watch in state.watches.values_mut() {
                if watch.next_poll <= now {
                    let interval = match watch.kind {
                        WatchKind::File => config.file_poll,
                        WatchKind::Dir => config.dir_poll,
                    };
                    watch.next_poll = now + interval;
                    polls.push((watch.id.clone(), watch.kind, watch.path.clone()));
                }
                if let Some(since) = watch.pending_since
                    && now.duration_since(since) >= config.debounce
                {
                    watch.pending_since = None;
                    let emit = match &watch.baseline {
                        WatchSnapshot::File(snap) => snap.exists,
                        WatchSnapshot::Dir(_) => true,
                    };
                    if emit {
                        events.push(WatchChangeEvent {
                            id: watch.id.clone(),
                            path: watch.display_path.clone(),
                            url: watch.url.clone(),
                        });
                    }
                }
            }
            (polls, events, Arc::clone(&state.callback))
        };

        for event in due_events {
            callback(event);
        }

        if due_polls.is_empty() {
            continue;
        }
        let samples: Vec<(String, WatchSnapshot)> = due_polls
            .into_iter()
            .map(|(id, kind, path)| {
                let snap = match kind {
                    WatchKind::File => WatchSnapshot::File(snapshot_file(&path)),
                    WatchKind::Dir => WatchSnapshot::Dir(snapshot_dir(&path)),
                };
                (id, snap)
            })
            .collect();

        let sampled_at = Instant::now();
        let immediate_events = {
            let mut state = inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut immediate = Vec::new();
            for (id, snap) in samples {
                let Some(watch) = state.watches.get_mut(&id) else {
                    continue;
                };
                if watch.baseline != snap {
                    watch.baseline = snap;
                    if config.debounce.is_zero() {
                        let emit = match &watch.baseline {
                            WatchSnapshot::File(s) => s.exists,
                            WatchSnapshot::Dir(_) => true,
                        };
                        if emit {
                            immediate.push(WatchChangeEvent {
                                id: watch.id.clone(),
                                path: watch.display_path.clone(),
                                url: watch.url.clone(),
                            });
                        }
                    } else {
                        watch.pending_since = Some(sampled_at);
                    }
                }
            }
            immediate
        };
        for event in immediate_events {
            callback(event);
        }
    }
}

fn snapshot_file(path: &Path) -> FileSnapshot {
    match fs::metadata(path) {
        Ok(meta) => FileSnapshot {
            exists: true,
            is_file: meta.is_file(),
            len: meta.len(),
            modified: meta.modified().ok(),
            identity: wings_platform::file_identity(path),
        },
        Err(_) => FileSnapshot {
            exists: false,
            is_file: false,
            len: 0,
            modified: None,
            identity: None,
        },
    }
}

fn snapshot_dir(dir: &Path) -> DirSnapshot {
    let Ok(read) = fs::read_dir(dir) else {
        return DirSnapshot {
            exists: false,
            entries: Vec::new(),
        };
    };
    let mut entries = Vec::new();
    for entry in read.flatten().take(MAX_DIR_ENTRIES_SNAPSHOT) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::DirEntryExt;
            entry.ino()
        };
        entries.push(DirEntrySnap {
            name: entry.file_name(),
            is_dir: ft.is_dir(),
            is_symlink: ft.is_symlink(),
            #[cfg(unix)]
            ino,
        });
    }
    entries.sort();
    DirSnapshot {
        exists: true,
        entries,
    }
}

fn next_watch_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mix = RandomState::new().hash_one((std::process::id(), seq, SystemTime::now()));
    format!("w-{seq}-{mix:012x}")
}

/// Converts a plain absolute path or local `file://` URL into a [`PathBuf`].
pub fn parse_watch_target(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Watch path is invalid.".to_owned());
    }
    let lowered = trimmed.to_ascii_lowercase();
    if let Some(after_scheme) = lowered
        .starts_with("file://")
        .then(|| &trimmed["file://".len()..])
    {
        let stripped = if let Some(rest) = after_scheme
            .get(..9)
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
            .then(|| &after_scheme[9..])
        {
            if !rest.starts_with('/') {
                return Err("Unsupported remote file URL.".to_owned());
            }
            rest
        } else if after_scheme.starts_with('/') {
            after_scheme
        } else {
            return Err("Unsupported remote file URL.".to_owned());
        };
        let path_part = stripped.split(['?', '#']).next().unwrap_or("");
        let decoded = percent_decode_path(path_part)
            .ok_or_else(|| "Invalid percent-encoding in file URL.".to_owned())?;
        if decoded.contains('\0') {
            return Err("Watch path contains NUL byte.".to_owned());
        }
        #[cfg(windows)]
        let decoded = {
            let b = decoded.as_bytes();
            if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
                decoded[1..].replace('/', "\\")
            } else {
                decoded.replace('/', "\\")
            }
        };
        Ok(PathBuf::from(decoded))
    } else if lowered.contains("://") {
        Err("Only local file paths and file:// URLs may be watched.".to_owned())
    } else {
        Ok(PathBuf::from(trimmed))
    }
}

fn percent_decode_path(raw: &str) -> Option<String> {
    if !raw.contains('%') {
        return Some(raw.to_owned());
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (bytes.get(i + 1)?).to_ascii_lowercase();
            let lo = (bytes.get(i + 2)?).to_ascii_lowercase();
            let nib = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                _ => None,
            };
            out.push((nib(hi)? << 4) | nib(lo)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Formats `path` as a `file://` URL matching `node:url`'s `pathToFileURL`.
pub fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !raw.starts_with('/') {
        out.push('/');
    }
    for byte in raw.as_bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if keep {
            out.push(*byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn fresh_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wings-pwatch-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plugin_watcher_detects_file_and_dir_changes_and_stops() {
        let dir = fresh_dir("events");
        let file = dir.join("plugin.js");
        fs::write(&file, "export default { id: 'a' };\n").unwrap();

        let (tx, rx) = mpsc::channel();
        let cfg = WatcherConfig {
            debounce: Duration::from_millis(20),
            file_poll: Duration::from_millis(15),
            dir_poll: Duration::from_millis(15),
            max_watches: 4,
        };
        let registry = PluginWatcherRegistry::with_config(
            cfg,
            Arc::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );

        let dir_handle = registry.watch_directory(&dir).unwrap();
        let file_handle = registry.watch_file(&file).unwrap();
        assert_eq!(registry.len(), 2);

        // Missing path rejected.
        assert!(registry.watch_file(&dir.join("missing.js")).is_err());
        assert!(registry.watch_directory(&dir.join("missing-dir")).is_err());

        // Atomic file replacement triggers file watch (even with identical length when file identity changes).
        let tmp = dir.join("plugin.js.tmp");
        fs::write(&tmp, "export default { id: 'b' };\n").unwrap();
        fs::rename(&tmp, &file).unwrap();

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut saw_file = false;
        while Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200))
                && ev.id == file_handle.id
            {
                assert!(ev.url.starts_with("file:///"));
                saw_file = true;
                break;
            }
        }
        assert!(saw_file, "expected file watch event after atomic rename");

        // Adding a folder triggers directory watch.
        fs::create_dir(dir.join("sub-plugin")).unwrap();
        let mut saw_dir = false;
        while Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200))
                && ev.id == dir_handle.id
            {
                saw_dir = true;
                break;
            }
        }
        assert!(saw_dir, "expected directory watch event after mkdir");

        // Stopping removes watches cleanly; second stop returns false.
        assert!(registry.stop(&file_handle.id));
        assert!(!registry.stop(&file_handle.id));
        assert!(registry.stop(&dir_handle.id));
        assert!(registry.is_empty());

        drop(registry);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn plugin_watcher_parses_file_urls_and_enforces_cap() {
        let dir = fresh_dir("cap");
        let parsed = parse_watch_target("file:///tmp/my%20plugin/plugin.js").unwrap();
        assert!(
            parsed.to_string_lossy().ends_with("my plugin/plugin.js")
                || parsed.to_string_lossy().ends_with(r"my plugin\plugin.js")
        );
        assert!(parse_watch_target("https://example.test/a.js").is_err());
        assert!(parse_watch_target("file://evil.test/etc/passwd").is_err());
        assert!(parse_watch_target("file:///tmp/%ZZ").is_err());

        let cfg = WatcherConfig {
            debounce: Duration::from_millis(20),
            file_poll: Duration::from_millis(50),
            dir_poll: Duration::from_millis(50),
            max_watches: 1,
        };
        let registry = PluginWatcherRegistry::with_config(cfg, Arc::new(|_| {}));
        let _first = registry.watch_directory(&dir).unwrap();
        assert!(registry.watch_directory(&dir).is_err());
        drop(registry);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn plugin_watcher_concurrent_watch_stop_keeps_live_worker() {
        let dir = fresh_dir("race");
        let file = dir.join("plugin.js");
        fs::write(&file, "export default 1;\n").unwrap();
        let cfg = WatcherConfig {
            debounce: Duration::from_millis(10),
            file_poll: Duration::from_millis(10),
            dir_poll: Duration::from_millis(10),
            max_watches: 32,
        };
        let (done_tx, done_rx) = mpsc::channel();
        let file_for_run = file.clone();
        let runner = thread::spawn(move || {
            let reg = Arc::new(PluginWatcherRegistry::with_config(cfg, Arc::new(|_| {})));
            let barrier = Arc::new(std::sync::Barrier::new(6));
            let handles: Vec<_> = (0..6)
                .map(|_| {
                    let (r, b, f) = (Arc::clone(&reg), Arc::clone(&barrier), file_for_run.clone());
                    thread::spawn(move || {
                        for _ in 0..25 {
                            b.wait();
                            let h = r.watch_file(&f).unwrap();
                            thread::yield_now();
                            assert!(r.stop(&h.id));
                            b.wait();
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
            let live = reg.watch_file(&file_for_run).unwrap();
            let tid = reg.worker.lock().unwrap().as_ref().map(|w| w.thread().id());
            let extra = reg.watch_file(&file_for_run).unwrap();
            assert!(reg.stop(&extra.id));
            let guard = reg.worker.lock().unwrap();
            let w = guard.as_ref().expect("live worker handle missing");
            assert!(!w.is_finished() && Some(w.thread().id()) == tid);
            drop(guard);
            assert!(reg.stop(&live.id));
            let _ = done_tx.send(());
        });
        assert!(done_rx.recv_timeout(Duration::from_secs(10)).is_ok());
        runner.join().unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn file_snapshot_differs_when_only_identity_changes() {
        let modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        let base = FileSnapshot {
            exists: true,
            is_file: true,
            len: 29,
            modified,
            identity: Some(wings_platform::FileIdentity::from_windows_parts(1, 0, 10)),
        };
        let diff_index = FileSnapshot {
            identity: Some(wings_platform::FileIdentity::from_windows_parts(1, 0, 11)),
            ..base.clone()
        };
        let diff_volume = FileSnapshot {
            identity: Some(wings_platform::FileIdentity::from_windows_parts(2, 0, 10)),
            ..base.clone()
        };
        let missing_id = FileSnapshot {
            identity: None,
            ..base.clone()
        };
        assert_eq!(base, base.clone());
        assert_ne!(base, diff_index);
        assert_ne!(base, diff_volume);
        assert_ne!(base, missing_id);
    }

    #[test]
    fn stop_all_clears_active_watches() {
        let dir = std::env::temp_dir().join(format!("wings-pw-all-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.js");
        fs::write(&file, "1").unwrap();
        let reg = PluginWatcherRegistry::new(Arc::new(|_| {}));
        assert!(reg.watch_directory(&dir).is_ok() && reg.watch_file(&file).is_ok());
        reg.stop_all();
        assert!(reg.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
