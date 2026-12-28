use super::{
    HANDOFF_QUEUE, Handoff, LOCK_FILE_NAME, SOCKET_FILE_NAME,
    unix_accept::{AcceptServer, join_if_other_thread},
    unix_places::{
        STAGING_PREFIX, SocketPlace, canonical_config_dir, check_config_folder, check_place,
        check_runtime_folder, effective_uid, env_candidates, send_any, socket_paths, socket_places,
        tighten_config_folder,
    },
    unix_sweep::{sweep_dead_sockets, sweep_staging, unlink_stale_socket},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Folder-wide lock of a shared runtime folder, taken around the dead-socket sweep and the
/// rename into place by every instance that uses the folder, whatever its config folder.
pub const FOLDER_LOCK_NAME: &str = ".lock";
/// How long a launch waits for another instance's sweep and rename in the runtime folder.
const FOLDER_LOCK_WAIT: Duration = Duration::from_secs(3);
const FOLDER_LOCK_POLL: Duration = Duration::from_millis(10);
/// Initial delay before a socketless primary retries binding in the background.
pub const BIND_RETRY_INITIAL: Duration = Duration::from_secs(1);
/// Maximum delay between background bind retries.
pub const BIND_RETRY_MAX: Duration = Duration::from_secs(30);
/// Maximum retries when a lock file is unlinked or replaced between open and `flock`.
const LOCK_OPEN_ATTEMPTS: usize = 8;

/// `desktop.log` line for a second launch whose handoff got no ack, so a GUI launch that
/// vanishes stays explainable.
pub const UNDELIVERED_LOG_LINE: &str = "[second-instance] handoff not delivered: another Hermes Wings holds this config folder but did not answer; exiting";

pub fn next_retry_delay(current: Duration) -> Duration {
    current.saturating_mul(2).min(BIND_RETRY_MAX)
}

/// The outcome of claiming the config folder.
pub enum Launch {
    Primary(Primary),
    /// Another process holds the lock; `delivered` says whether it acked the handoff.
    Secondary {
        delivered: bool,
    },
}

/// A bound handoff socket plus its optional runtime-folder companion lock.
pub struct BoundSocket {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
    /// Held for the lifetime of a runtime-folder socket so `sweep_dead_sockets` never
    /// mistakes a live owner (even one whose full backlog returns `ECONNREFUSED` on
    /// macOS) for a dead socket.
    companion_lock: Option<File>,
}

/// Companion flock path for a runtime socket (`<name>.sock.lock`).
pub fn companion_lock_path(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// The lock holder. Dropping it wakes and joins the accept thread, stops any background bind
/// retry, removes its socket (if still ours), and releases the lock.
pub struct Primary {
    _lock: File,
    dir: PathBuf,
    uid: u32,
    listener: Option<UnixListener>,
    socket: Arc<Mutex<Option<BoundSocket>>>,
    accept: Arc<AcceptServer>,
    stop: Option<std::sync::mpsc::Sender<()>>,
    retry: Option<std::thread::JoinHandle<()>>,
}

fn remove_socket_if_ours(bound: &BoundSocket) {
    if std::fs::symlink_metadata(&bound.path)
        .is_ok_and(|m| m.file_type().is_socket() && m.dev() == bound.dev && m.ino() == bound.ino)
    {
        let _ = std::fs::remove_file(&bound.path);
    }
    if let Some(lock) = &bound.companion_lock {
        let lock_path = companion_lock_path(&bound.path);
        if same_inode(&lock_path, lock) {
            let _ = std::fs::remove_file(&lock_path);
        }
    }
}

fn retry_bind_loop(
    dir: PathBuf,
    uid: u32,
    socket: Arc<Mutex<Option<BoundSocket>>>,
    accept: Arc<AcceptServer>,
    tx: async_channel::Sender<Handoff>,
    stop_rx: std::sync::mpsc::Receiver<()>,
) {
    let mut delay = BIND_RETRY_INITIAL;
    loop {
        if tx.is_closed() {
            break;
        }
        match stop_rx.recv_timeout(delay) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if tx.is_closed() {
            break;
        }
        match bind_socket(&dir, uid) {
            Ok((listener, info)) => {
                if tx.is_closed()
                    || matches!(
                        stop_rx.try_recv(),
                        Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected)
                    )
                {
                    remove_socket_if_ours(&info);
                    break;
                }
                if accept.start(listener, tx) {
                    *socket.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
                    eprintln!("[hermes] single-instance socket bound on retry");
                } else {
                    remove_socket_if_ours(&info);
                }
                break;
            }
            Err(e) => {
                eprintln!("[hermes] single-instance socket retry failed: {e}");
                delay = next_retry_delay(delay);
            }
        }
    }
}

impl Primary {
    /// Accept handoffs on a helper thread and forward each parsed one to `tx`.
    /// If the initial bind failed (no socket yet), retry binding in the background with
    /// exponential backoff until it succeeds or this guard is dropped.
    /// Returns the guard that keeps the lock and socket for as long as it lives.
    pub fn serve(mut self, tx: async_channel::Sender<Handoff>) -> Self {
        if let Some(listener) = self.listener.take() {
            let _ = self.accept.start(listener, tx);
        } else if self
            .socket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            let (stop_tx, stop_rx) = std::sync::mpsc::channel();
            let dir = self.dir.clone();
            let uid = self.uid;
            let socket = Arc::clone(&self.socket);
            let accept = Arc::clone(&self.accept);
            if let Ok(handle) = std::thread::Builder::new()
                .name("wings-single-instance-retry".into())
                .spawn(move || retry_bind_loop(dir, uid, socket, accept, tx, stop_rx))
            {
                self.stop = Some(stop_tx);
                self.retry = Some(handle);
            }
        }
        self
    }

    pub fn listening(&self) -> bool {
        self.socket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    #[cfg(test)]
    pub(crate) fn lock_inode(&self) -> u64 {
        self._lock.metadata().unwrap().ino()
    }

    /// The holder with no working listener, as when the socket cannot bind.
    #[cfg(test)]
    pub(crate) fn without_listener(mut self) -> Self {
        self.listener = None;
        self
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        // Wake any running accept loop without holding any mutex it touches.
        self.accept.request_stop();
        // Stop any background bind retry before joining/cleanup so it cannot bind or start
        // a new accept thread afterward.
        self.stop.take();
        if let Some(retry) = self.retry.take() {
            join_if_other_thread(retry);
        }
        // Close any unserved listener and join the accept thread (including one started just
        // before retry exited) before removing our socket.
        self.listener.take();
        self.accept.stop_and_join();
        // Remove the socket only while the name still points at the one this process bound.
        if let Some(info) = self.socket.lock().unwrap_or_else(|e| e.into_inner()).take() {
            remove_socket_if_ours(&info);
        }
    }
}

/// The bounded queue between the accept thread and the app.
pub fn handoff_channel() -> (
    async_channel::Sender<Handoff>,
    async_channel::Receiver<Handoff>,
) {
    async_channel::bounded(HANDOFF_QUEUE)
}

/// Start serving handoffs on a bounded channel and return the lock guard paired with the receiver.
///
/// The caller must store the returned [`Primary`] for the lifetime of the app (independent of the
/// receive task) so the lock stays held even if there is no socket and `rx` closes immediately.
pub fn listen(primary: Primary) -> (Primary, async_channel::Receiver<Handoff>) {
    let (tx, rx) = handoff_channel();
    (primary.serve(tx), rx)
}

/// True when `path` still names the same regular file inode as `file` (`lstat` vs `fstat`).
pub(super) fn same_inode(path: &Path, file: &File) -> bool {
    let Ok(opened) = file.metadata() else {
        return false;
    };
    std::fs::symlink_metadata(path).is_ok_and(|current| {
        current.file_type().is_file()
            && current.dev() == opened.dev()
            && current.ino() == opened.ino()
    })
}

#[cfg(test)]
pub(crate) type LockBeforeFlockHook = (PathBuf, Box<dyn FnOnce() + Send>);

/// Test seam: runs once between opening a lock file and calling `try_lock` on it.
#[cfg(test)]
pub(crate) static LOCK_BEFORE_FLOCK_HOOK: Mutex<Option<LockBeforeFlockHook>> = Mutex::new(None);
/// Test seam: runs once between `symlink_metadata` and opening an existing lock file.
#[cfg(test)]
pub(crate) static LOCK_BEFORE_OPEN_HOOK: Mutex<Option<LockBeforeFlockHook>> = Mutex::new(None);

#[cfg(test)]
fn run_lock_hook(slot: &Mutex<Option<LockBeforeFlockHook>>, path: &Path) {
    let hook = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|(p, _)| p == path) {
            guard.take()
        } else {
            None
        }
    };
    if let Some((_, hook)) = hook {
        hook();
    }
}

#[cfg(test)]
fn before_flock(path: &Path) {
    run_lock_hook(&LOCK_BEFORE_FLOCK_HOOK, path);
}

/// Take the folder-wide [`FOLDER_LOCK_NAME`] lock of a runtime folder, waiting at most
/// `FOLDER_LOCK_WAIT`. The file is created `0600` with `O_EXCL`, or must be an existing
/// regular file owned by `uid` (see [`open_lock_file`]). After locking, verifies `path`
/// still names the same inode and retries (bounded) if it was unlinked or replaced.
pub fn lock_runtime_folder(folder: &Path, uid: u32) -> io::Result<File> {
    let folder: PathBuf = folder.components().collect();
    check_runtime_folder(&folder, uid, false)?;
    let path = folder.join(FOLDER_LOCK_NAME);
    let deadline = Instant::now() + FOLDER_LOCK_WAIT;
    for _ in 0..LOCK_OPEN_ATTEMPTS {
        let file = open_lock_file(&path, Some(uid))?;
        #[cfg(test)]
        before_flock(&path);
        loop {
            match file.try_lock() {
                Ok(()) => {
                    if same_inode(&path, &file) {
                        return Ok(file);
                    }
                    // Unlinked or replaced between open and flock: drop this fd and retry.
                    drop(file);
                    break;
                }
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(FOLDER_LOCK_POLL);
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "instance runtime folder is busy",
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }
    Err(io::Error::other(
        "instance runtime folder lock kept changing",
    ))
}

/// Open and exclusively lock a per-socket companion lock file without waiting.
fn lock_companion_file(path: &Path, uid: u32) -> io::Result<File> {
    for _ in 0..LOCK_OPEN_ATTEMPTS {
        let file = open_lock_file(path, Some(uid))?;
        #[cfg(test)]
        before_flock(path);
        match file.try_lock() {
            Ok(()) => {
                if same_inode(path, &file) {
                    return Ok(file);
                }
                drop(file);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "instance socket lock is held",
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(io::Error::other("instance socket lock kept changing"))
}

fn write_socket_identity(mut file: &File, dev: u64, ino: u64) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    writeln!(file, "{dev} {ino}")?;
    file.flush()
}

/// Create `dir` `0700` when missing; narrow an existing owned, non-symlink folder with
/// `mode & 0o022` to `0700` via `fchmod`, leaving symlinks to [`check_config_folder`].
fn ensure_dir(dir: &Path, expected_uid: u32) -> io::Result<()> {
    if matches!(std::fs::symlink_metadata(dir), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    tighten_config_folder(dir, expected_uid)
}

/// Open (or create `0600`) the lock file without ever following a symlink or blocking on a FIFO.
/// When `expected_uid` is given, owner is checked before any mode change so a planted
/// hard link's permissions are never modified, and a newly created file with an unexpected
/// owner is unlinked instead of left behind.
pub fn open_lock_file(path: &Path, expected_uid: Option<u32>) -> io::Result<File> {
    if crate::app_log::is_invalid_file_tail(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "instance lock path is invalid",
        ));
    }
    for _ in 0..LOCK_OPEN_ATTEMPTS {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK)
            .open(path)
        {
            Ok(file) => {
                if let Some(uid) = expected_uid
                    && file.metadata()?.uid() != uid
                {
                    if same_inode(path, &file) {
                        let _ = std::fs::remove_file(path);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "instance lock is owned by another user",
                    ));
                }
                return Ok(file);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let before = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !before.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "instance lock is not a regular file",
            ));
        }
        #[cfg(test)]
        run_lock_hook(&LOCK_BEFORE_OPEN_HOOK, path);
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let opened = file.metadata()?;
        if !opened.file_type().is_file()
            || opened.dev() != before.dev()
            || opened.ino() != before.ino()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "instance lock changed while opening",
            ));
        }
        if let Some(uid) = expected_uid
            && opened.uid() != uid
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "instance lock is owned by another user",
            ));
        }
        if opened.permissions().mode() & 0o7777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        return Ok(file);
    }
    Err(io::Error::other("instance lock changed while opening"))
}

/// Safely unlink a stale in-place [`SOCKET_FILE_NAME`] after the caller has acquired
/// [`LOCK_FILE_NAME`]. Uses `symlink_metadata` so symlinks, non-socket entries, and
/// foreign-owned sockets are refused without following or removing them.
pub(super) fn remove_stale_socket(path: &Path, uid: u32) -> bool {
    unlink_stale_socket(path, uid)
}

fn bind_first_place(
    places: Vec<(SocketPlace, Option<PathBuf>)>,
) -> io::Result<(UnixListener, BoundSocket)> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no instance socket folder");
    for (place, base) in places {
        if let Err(e) = check_place(&place, base.as_deref(), true) {
            last = e;
            continue;
        }
        match bind_at(&place) {
            Ok(bound) => return Ok(bound),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Bind the handoff socket `0600` and move it into place, replacing a stale entry.
pub fn bind_socket(dir: &Path, uid: u32) -> io::Result<(UnixListener, BoundSocket)> {
    if let Some(real) = canonical_config_dir(dir, uid) {
        sweep_staging(&real, STAGING_PREFIX);
    }
    bind_first_place(socket_places(dir, &env_candidates(uid), uid)?)
}

/// Bind at `place`, staging next to it so the rename stays on one filesystem.
/// In a shared runtime folder the folder-wide lock is held from the sweep through the
/// rename, so instances of other config folders never race either step, and a companion
/// `<name>.sock.lock` flock recording the socket's `(dev, ino)` is returned to be held
/// for the owner's lifetime.
pub fn bind_at(place: &SocketPlace) -> io::Result<(UnixListener, BoundSocket)> {
    let (_folder_lock, companion_lock) = match &place.runtime {
        Some(runtime) => {
            let runtime: PathBuf = runtime.components().collect();
            check_runtime_folder(&runtime, place.uid, true)?;
            let lock = lock_runtime_folder(&runtime, place.uid)?;
            sweep_staging(&runtime, &place.staging_prefix);
            sweep_dead_sockets(&runtime, place.uid);
            let sock_lock = lock_companion_file(&companion_lock_path(&place.path), place.uid)?;
            (Some(lock), Some(sock_lock))
        }
        None => (None, None),
    };
    let folder = place.folder();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let staging = folder.join(format!("{}{}", place.staging_prefix, &id[..8]));
    let bound_meta = (|| {
        std::fs::DirBuilder::new().mode(0o700).create(&staging)?;
        let tmp = staging.join("s");
        let listener = UnixListener::bind(&tmp)?;
        // Inside the fresh 0700 folder nobody else can reach it before this narrows it.
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        // Capture `(dev, ino)` before rename(2) publishes the socket (POSIX rename preserves
        // both), closing any post-rename replacement window on `place.path`.
        let meta = std::fs::symlink_metadata(&tmp)?;
        let path = place.path.clone();
        std::fs::rename(&tmp, &path)?;
        Ok::<_, io::Error>((listener, path, meta.dev(), meta.ino()))
    })();
    let _ = std::fs::remove_file(staging.join("s"));
    let _ = std::fs::remove_dir(&staging);
    let (listener, path, dev, ino) = match bound_meta {
        Ok(v) => v,
        Err(e) => {
            if let Some(lock_file) = companion_lock {
                let lock_path = companion_lock_path(&place.path);
                if same_inode(&lock_path, &lock_file)
                    && matches!(
                        std::fs::symlink_metadata(&place.path),
                        Err(err) if err.kind() == io::ErrorKind::NotFound
                    )
                {
                    let _ = std::fs::remove_file(&lock_path);
                }
            }
            return Err(e);
        }
    };
    let bound = BoundSocket {
        path,
        dev,
        ino,
        companion_lock,
    };
    if let Some(sock_lock) = bound.companion_lock.as_ref()
        && let Err(e) = write_socket_identity(sock_lock, bound.dev, bound.ino)
    {
        remove_socket_if_ours(&bound);
        return Err(e);
    }
    Ok((listener, bound))
}

/// Claim `dir` for this process, or hand `handoff` to the process that holds it.
pub fn acquire(dir: &Path, handoff: &Handoff) -> io::Result<Launch> {
    acquire_with_uid(dir, handoff, effective_uid())
}

/// [`acquire`] verified against `expected_uid` (production passes [`effective_uid`];
/// tests inject a different uid to prove foreign-owner refusal).
pub fn acquire_with_uid(dir: &Path, handoff: &Handoff, expected_uid: u32) -> io::Result<Launch> {
    // Drop trailing separators and `.` so POSIX `lstat` checks `dir` itself, not a symlink target.
    let dir: PathBuf = dir.components().collect();
    let dir = dir.as_path();
    ensure_dir(dir, expected_uid)?;
    check_config_folder(dir, expected_uid)?;
    let lock_path = dir.join(LOCK_FILE_NAME);
    let (lock, uid) = 'claim: {
        for _ in 0..LOCK_OPEN_ATTEMPTS {
            let lock = open_lock_file(&lock_path, Some(expected_uid))?;
            #[cfg(test)]
            before_flock(&lock_path);
            let uid = expected_uid;
            match lock.try_lock() {
                Ok(()) => {
                    if same_inode(&lock_path, &lock) {
                        break 'claim (lock, uid);
                    }
                    continue;
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    let delivered = socket_paths(dir, uid)
                        .and_then(|p| send_any(&p, handoff))
                        .is_ok();
                    if delivered {
                        return Ok(Launch::Secondary { delivered });
                    }
                    // The holder may have just quit: try the lock once more before giving up.
                    if lock.try_lock().is_err() {
                        return Ok(Launch::Secondary { delivered });
                    }
                    if same_inode(&lock_path, &lock) {
                        break 'claim (lock, uid);
                    }
                    continue;
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        return Err(io::Error::other("instance lock kept changing"));
    };
    if let Some(real) = canonical_config_dir(dir, uid) {
        remove_stale_socket(&real.join(SOCKET_FILE_NAME), uid);
    }
    let (listener, socket) = match bind_socket(dir, uid) {
        Ok((listener, socket)) => (Some(listener), Some(socket)),
        Err(e) => {
            eprintln!("[hermes] single-instance socket unavailable: {e}");
            (None, None)
        }
    };
    Ok(Launch::Primary(Primary {
        _lock: lock,
        dir: dir.to_path_buf(),
        uid,
        listener,
        socket: Arc::new(Mutex::new(socket)),
        accept: Arc::new(AcceptServer::new()),
        stop: None,
        retry: None,
    }))
}

/// Startup gate used by `main`: returns the lock holder, or exits 0 after a handoff matching
/// Hermes Desktop's losing launch behavior. A folder that cannot be locked (I/O error, planted
/// symlink) runs unlocked rather than refusing to start.
pub fn startup(dir: &Path, handoff: &Handoff) -> Option<Primary> {
    match acquire(dir, handoff) {
        Ok(Launch::Primary(primary)) => Some(primary),
        Ok(Launch::Secondary { delivered }) => {
            eprintln!("[hermes] Hermes Wings is already running (handoff delivered={delivered})");
            if !delivered {
                let _ = crate::app_log::append_line_in(dir, UNDELIVERED_LOG_LINE);
            }
            std::process::exit(0)
        }
        Err(e) => {
            eprintln!("[hermes] single-instance lock unavailable: {e}");
            None
        }
    }
}

#[cfg(test)]
mod unix_lock_tests {
    use super::*;
    use std::{fs, io::ErrorKind, os::unix::fs::symlink};
    fn fresh(tag: &str) -> PathBuf {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("ul{tag}{}", &id[..6]));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
    #[test]
    fn lock_runtime_folder_validates_normalized_folder_before_opening_lock() {
        let (uid, root) = (effective_uid(), fresh("lrf"));
        let (real, link) = (root.join("rt"), root.join("ln"));
        fs::DirBuilder::new().mode(0o700).create(&real).unwrap();
        symlink(&real, &link).unwrap();
        let mut link_slash = link.as_os_str().to_os_string();
        link_slash.push("/");
        let denied = |p: &Path, u| {
            assert_eq!(
                lock_runtime_folder(p, u).unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
            assert!(!real.join(FOLDER_LOCK_NAME).exists());
        };
        for alias in [link.clone(), PathBuf::from(link_slash), link.join(".")] {
            denied(&alias, uid);
        }
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
        denied(&real, uid);
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
        denied(&real, uid + 1);
        let mut real_slash = real.as_os_str().to_os_string();
        real_slash.push("/");
        drop(lock_runtime_folder(Path::new(&real_slash), uid).unwrap());
        drop(lock_runtime_folder(&real.join("."), uid).unwrap());
        assert!(real.join(FOLDER_LOCK_NAME).is_file());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn open_lock_strips_special_bits_and_rejects_invalid_tails_and_bind_records_inode() {
        let uid = effective_uid();
        let root = fresh("olk");
        let lock = root.join("x.lock");
        fs::write(&lock, b"").unwrap();
        for special in [0o1600u32, 0o2600u32] {
            if fs::set_permissions(&lock, fs::Permissions::from_mode(special)).is_ok()
                && fs::symlink_metadata(&lock).unwrap().mode() & 0o7777 == special
            {
                let f = open_lock_file(&lock, Some(uid)).unwrap();
                assert_eq!(f.metadata().unwrap().mode() & 0o7777, 0o600, "{special:#o}");
                drop(f);
            }
        }
        for bad in ["", ".", "..", "/", "a/", "a\\", "a/.", "a\\.", "a\0b"] {
            let err = open_lock_file(Path::new(bad), Some(uid)).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{bad:?}");
        }
        let place = SocketPlace {
            path: root.join("s.sock"),
            staging_prefix: ".a".into(),
            runtime: None,
            uid,
        };
        let (listener, bound) = bind_at(&place).unwrap();
        let meta = fs::symlink_metadata(&place.path).unwrap();
        assert_eq!((bound.dev, bound.ino), (meta.dev(), meta.ino()));
        drop(listener);
        remove_socket_if_ours(&bound);
        assert!(fs::symlink_metadata(&place.path).is_err());
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn bind_first_place_falls_through_on_bind_at_error() {
        let (uid, root) = (effective_uid(), fresh("bfp"));
        let (r1, r2) = (root.join("r1"), root.join("r2"));
        fs::DirBuilder::new().mode(0o700).create(&r1).unwrap();
        fs::create_dir(r1.join(FOLDER_LOCK_NAME)).unwrap();
        let mk = |r: &Path| {
            let path = r.join("a.sock");
            let runtime = Some(r.to_path_buf());
            let sp = SocketPlace {
                path,
                staging_prefix: ".a".into(),
                runtime,
                uid,
            };
            (sp, None)
        };
        let (listener, bound) = bind_first_place(vec![mk(&r1), mk(&r2)]).unwrap();
        assert_eq!(bound.path, r2.join("a.sock"));
        drop(listener);
        remove_socket_if_ours(&bound);
        fs::set_permissions(&r2, fs::Permissions::from_mode(0o755)).unwrap();
        let err = bind_first_place(vec![mk(&r1), mk(&r2)]).err().unwrap();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        let _ = fs::remove_dir_all(root);
    }
}
