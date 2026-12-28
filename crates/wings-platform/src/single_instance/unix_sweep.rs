use super::unix_lock::{companion_lock_path, open_lock_file, same_inode};
#[cfg(test)]
use std::sync::Mutex;
use std::{
    fs::File,
    io::{self, Read},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

/// How long the sweep waits for a socket to answer; a holder that does not answer in time
/// (a full backlog, a wedged process) counts as alive and is kept.
pub const SWEEP_CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
/// Total connect-probing budget for one sweep; sockets not probed in time count as alive
/// and are kept so the folder lock is not held for N * [`SWEEP_CONNECT_TIMEOUT`].
pub const SWEEP_TOTAL_BUDGET: Duration = Duration::from_secs(1);
/// Maximum number of probe threads parked in blocking `connect(2)` calls at once.
pub const MAX_SWEEP_PROBE_THREADS: usize = 8;

static ACTIVE_PROBE_THREADS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn active_probe_threads() -> usize {
    ACTIVE_PROBE_THREADS.load(Ordering::Acquire)
}

#[cfg(target_os = "macos")]
const OPEN_DIR_NOFOLLOW: i32 = 0x0010_0000 | 0x0100;
#[cfg(target_os = "macos")]
const OPEN_CLOEXEC: i32 = 0x0100_0000;
#[cfg(target_os = "macos")]
const AT_REMOVEDIR: std::ffi::c_int = 0x0080;

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k",
    )
))]
const OPEN_DIR_NOFOLLOW: i32 = 0x4000 | 0x8000;
#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k",
    ))
))]
const OPEN_DIR_NOFOLLOW: i32 = 0x0001_0000 | 0x0002_0000;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "sparc", target_arch = "sparc64")
))]
const OPEN_CLOEXEC: i32 = 0x0040_0000;
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "sparc", target_arch = "sparc64"))
))]
const OPEN_CLOEXEC: i32 = 0x0008_0000;
#[cfg(target_os = "linux")]
const AT_REMOVEDIR: std::ffi::c_int = 0x0200;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn open_dir_nofollow(dir: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let normalized: PathBuf = dir.components().collect();
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_DIR_NOFOLLOW | OPEN_CLOEXEC)
        .open(normalized)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn open_dir_nofollow(dir: &Path) -> io::Result<File> {
    let _ = dir;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "O_DIRECTORY|O_NOFOLLOW unavailable",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_subdir_nofollow(parent: &File, name: &std::ffi::CStr) -> io::Result<File> {
    use std::ffi::{c_char, c_int};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: Declaration matches POSIX variadic `openat(2)` (no `mode` arg without `O_CREAT`).
    unsafe extern "C" {
        fn openat(dirfd: c_int, path: *const c_char, oflag: c_int, ...) -> c_int;
    }
    // SAFETY: `parent` is an open dirfd, `name` is NUL-terminated, `O_CREAT` is unset.
    let fd = unsafe {
        openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            OPEN_DIR_NOFOLLOW | OPEN_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned file descriptor.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_subdir_nofollow(parent: &File, name: &std::ffi::CStr) -> io::Result<File> {
    let _ = (parent, name);
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "openat unavailable",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unlink_in_dir(parent: &File, name: &std::ffi::CStr, is_dir: bool) -> io::Result<()> {
    use std::ffi::{c_char, c_int};
    use std::os::fd::AsRawFd;
    // SAFETY: Declaration matches POSIX `unlinkat(2)`.
    unsafe extern "C" {
        fn unlinkat(dirfd: c_int, path: *const c_char, flag: c_int) -> c_int;
    }
    let flag = if is_dir { AT_REMOVEDIR } else { 0 };
    // SAFETY: `parent` is an open dirfd and `name` is a valid NUL-terminated C string.
    if unsafe { unlinkat(parent.as_raw_fd(), name.as_ptr(), flag) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn unlink_in_dir(parent: &File, name: &std::ffi::CStr, is_dir: bool) -> io::Result<()> {
    let _ = (parent, name, is_dir);
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unlinkat unavailable",
    ))
}

/// Safely unlink a stale in-place socket using `O_DIRECTORY | O_NOFOLLOW` + `unlinkat`
/// after verifying its parent is owned by `uid` and not group/world-writable.
pub(super) fn unlink_stale_socket(path: &Path, uid: u32) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if crate::app_log::is_invalid_file_tail(path) {
        return false;
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let parent_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let normalized_parent: PathBuf = parent_dir.components().collect();
    let Ok(dir_fd) = open_dir_nofollow(&normalized_parent) else {
        return false;
    };
    let Ok(dir_meta) = dir_fd.metadata() else {
        return false;
    };
    if dir_meta.uid() != uid || dir_meta.mode() & 0o022 != 0 {
        return false;
    }
    let Ok(c_name) = CString::new(name.as_bytes()) else {
        return false;
    };
    let same_parent = std::fs::symlink_metadata(&normalized_parent)
        .is_ok_and(|m| m.dev() == dir_meta.dev() && m.ino() == dir_meta.ino());
    if !same_parent {
        return false;
    }
    if std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_socket() && meta.uid() == uid)
    {
        unlink_in_dir(&dir_fd, &c_name, false).is_ok()
    } else {
        false
    }
}

/// Remove staging folders a crashed run left in `folder` (callers hold the lock, and the
/// prefix names only this config folder's staging). Uses `O_DIRECTORY | O_NOFOLLOW` and
/// `unlinkat` so a swapped symlink is never traversed or unlinked.
pub(super) fn sweep_staging(folder: &Path, prefix: &str) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if prefix.is_empty() {
        return;
    }
    let Ok(parent) = open_dir_nofollow(folder) else {
        return;
    };
    let Ok(parent_meta) = parent.metadata() else {
        return;
    };
    if !parent_meta.file_type().is_dir() || parent_meta.mode() & 0o022 != 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let bytes = name.as_bytes();
        if bytes == b"." || bytes == b".." || !bytes.starts_with(prefix.as_bytes()) {
            continue;
        }
        let Ok(c_name) = CString::new(bytes) else {
            continue;
        };
        let Ok(staging) = open_subdir_nofollow(&parent, &c_name) else {
            continue;
        };
        if staging
            .metadata()
            .is_ok_and(|m| m.uid() == parent_meta.uid())
        {
            let _ = unlink_in_dir(&staging, c"s", false);
            drop(staging);
            let _ = unlink_in_dir(&parent, &c_name, true);
        }
    }
}

struct ProbeSlot;
impl Drop for ProbeSlot {
    fn drop(&mut self) {
        ACTIVE_PROBE_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_probe_slot() -> Option<ProbeSlot> {
    ACTIVE_PROBE_THREADS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_SWEEP_PROBE_THREADS).then_some(n + 1)
        })
        .ok()
        .map(|_| ProbeSlot)
}

/// Test seam: forces `refuses_connection` to report `ConnectionRefused` for one path.
#[cfg(test)]
pub(crate) static FORCE_REFUSED_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
fn forced_refused(path: &Path) -> bool {
    FORCE_REFUSED_PATH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(path)
}

/// Whether the socket at `path` refuses a connection. The connect runs on a helper
/// thread for at most `timeout` (std has no connect timeout for Unix sockets), because a
/// holder with a full backlog blocks `connect(2)`. At most [`MAX_SWEEP_PROBE_THREADS`]
/// probe threads may be parked at once; no answer in time or no free slot counts as alive.
fn refuses_connection(path: &Path, timeout: Duration) -> bool {
    #[cfg(test)]
    if forced_refused(path) {
        return true;
    }
    if timeout.is_zero() {
        return false;
    }
    let Some(slot) = try_acquire_probe_slot() else {
        return false;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    let probe = std::thread::Builder::new()
        .name("wings-single-instance-probe".into())
        .spawn(move || {
            let _slot = slot;
            let refused = matches!(
                UnixStream::connect(&path),
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused
            );
            let _ = tx.send(refused);
        });
    probe.is_ok() && rx.recv_timeout(timeout).unwrap_or(false)
}

fn read_socket_identity(mut file: &File) -> Option<(u64, u64)> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut buf = [0u8; 128];
    let mut len = 0usize;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    if len == buf.len() {
        return None;
    }
    let text = std::str::from_utf8(&buf[..len]).ok()?.trim();
    let mut parts = text.split_ascii_whitespace();
    let dev = parts.next()?.parse::<u64>().ok()?;
    let ino = parts.next()?.parse::<u64>().ok()?;
    parts.next().is_none().then_some((dev, ino))
}

enum SocketLiveness {
    /// Definitely alive or unsafe/ambiguous to touch.
    Alive,
    /// Companion lock matched this socket's `(dev, ino)` and was acquired.
    DeadByLock(File, PathBuf),
    /// No matching companion lock (legacy build or raw `UnixListener::bind`).
    Unknown,
}

fn companion_lock_state(
    socket_path: &Path,
    sock_meta: &std::fs::Metadata,
    uid: u32,
) -> SocketLiveness {
    let lock_path = companion_lock_path(socket_path);
    let meta = match std::fs::symlink_metadata(&lock_path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return SocketLiveness::Unknown,
        Err(_) => return SocketLiveness::Alive,
    };
    if !meta.file_type().is_file() || meta.uid() != uid {
        return SocketLiveness::Alive;
    }
    let Ok(file) = open_lock_file(&lock_path, Some(uid)) else {
        return SocketLiveness::Alive;
    };
    match file.try_lock() {
        Ok(()) => {
            if !same_inode(&lock_path, &file) {
                return SocketLiveness::Alive;
            }
            match read_socket_identity(&file) {
                Some((dev, ino)) if dev == sock_meta.dev() && ino == sock_meta.ino() => {
                    SocketLiveness::DeadByLock(file, lock_path)
                }
                // Stale/mismatched companion lock (e.g. an older build replaced the socket
                // without locking it): fall back to legacy checks without removing the lock.
                _ => SocketLiveness::Unknown,
            }
        }
        Err(std::fs::TryLockError::WouldBlock) | Err(std::fs::TryLockError::Error(_)) => {
            SocketLiveness::Alive
        }
    }
}

/// Remove an orphaned `*.sock.lock` file whose matching `*.sock` is gone and whose flock
/// is unheld.
fn sweep_orphan_companion_lock(lock_path: &Path, uid: u32) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let Some(sock_bytes) = lock_path.as_os_str().as_bytes().strip_suffix(b".lock") else {
        return;
    };
    let sock_path = Path::new(OsStr::from_bytes(sock_bytes));
    if sock_path.extension().is_none_or(|ext| ext != "sock") {
        return;
    }
    match std::fs::symlink_metadata(sock_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return,
    }
    let Ok(meta) = std::fs::symlink_metadata(lock_path) else {
        return;
    };
    if !meta.file_type().is_file() || meta.uid() != uid {
        return;
    }
    let Ok(file) = open_lock_file(lock_path, Some(uid)) else {
        return;
    };
    if file.try_lock().is_ok() && same_inode(lock_path, &file) {
        let _ = std::fs::remove_file(lock_path);
    }
}

/// macOS XNU returns `ECONNREFUSED` for both dead sockets and live sockets whose accept
/// backlog is full. Query `net.local.stream.pcblist` once per sweep to list bound
/// `AF_UNIX` stream socket paths; any error, generation mismatch, or unexpected record
/// layout returns `None` so callers treat legacy sockets as alive.
#[cfg(target_os = "macos")]
pub fn mac_bound_stream_paths() -> Option<std::collections::HashSet<Vec<u8>>> {
    use std::ffi::CStr;
    // SAFETY: Declaration matches the standard macOS libc `sysctlbyname(3)` ABI.
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const std::ffi::c_char,
            oldp: *mut std::ffi::c_void,
            oldlenp: *mut usize,
            newp: *const std::ffi::c_void,
            newlen: usize,
        ) -> std::ffi::c_int;
    }
    const NAME: &CStr = c"net.local.stream.pcblist";
    const GEN_LEN: usize = 24;
    const SUN_OFFSET: usize = 64;
    const AF_UNIX: u8 = 1;

    for _ in 0..3 {
        let mut needed: usize = 0;
        // SAFETY: null `oldp` asks the kernel only for the required buffer size.
        let size_rc = unsafe {
            sysctlbyname(
                NAME.as_ptr(),
                std::ptr::null_mut(),
                &mut needed,
                std::ptr::null(),
                0,
            )
        };
        if size_rc != 0 || needed < GEN_LEN * 2 {
            return None;
        }
        let cap = needed.checked_add(16 * 1024)?;
        let mut buf = vec![0u8; cap];
        let mut actual = cap;
        // SAFETY: `buf` is writable for `actual` bytes and `newp` is null.
        let rc = unsafe {
            sysctlbyname(
                NAME.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut actual,
                std::ptr::null(),
                0,
            )
        };
        if rc != 0 || actual < GEN_LEN * 2 || actual > buf.len() {
            continue;
        }
        let raw = &buf[..actual];
        let hlen = u32::from_ne_bytes(raw[0..4].try_into().ok()?) as usize;
        let hgen = u64::from_ne_bytes(raw[8..16].try_into().ok()?);
        if hlen != GEN_LEN || hlen >= raw.len() {
            return None;
        }
        let mut paths = std::collections::HashSet::new();
        let mut off = hlen;
        let mut gen_matched = false;
        let mut valid = true;
        while off + 4 <= raw.len() {
            let rlen = u32::from_ne_bytes(raw[off..off + 4].try_into().ok()?) as usize;
            if rlen == 0 || off + rlen > raw.len() {
                valid = false;
                break;
            }
            let rec = &raw[off..off + rlen];
            if off + rlen == raw.len() {
                if rlen == GEN_LEN {
                    let tgen = u64::from_ne_bytes(rec[8..16].try_into().ok()?);
                    gen_matched = tgen == hgen;
                } else {
                    valid = false;
                }
                off += rlen;
                break;
            }
            if rlen < SUN_OFFSET + 2 {
                valid = false;
                break;
            }
            let sun_len = rec[SUN_OFFSET] as usize;
            let sun_family = rec[SUN_OFFSET + 1];
            if sun_len == 0 && sun_family == 0 {
                // Unbound PCB.
            } else if sun_family == AF_UNIX && sun_len >= 2 && SUN_OFFSET + sun_len <= rlen {
                let raw_path = &rec[SUN_OFFSET + 2..SUN_OFFSET + sun_len];
                let end = raw_path
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(raw_path.len());
                if end > 0 {
                    paths.insert(raw_path[..end].to_vec());
                }
            } else {
                valid = false;
                break;
            }
            off += rlen;
        }
        if valid && gen_matched && off == raw.len() {
            return Some(paths);
        }
    }
    None
}

/// True if `bound_paths` contains `path`, one of its `/private` aliases, or a staging
/// socket path (`.si-<stem>-*/s`, plus `.<stem>*/s` under `cfg(test)`) bound by an older
/// build before renaming to `<stem>.sock`.
#[cfg(target_os = "macos")]
pub fn mac_path_is_live(
    bound_paths: &std::collections::HashSet<Vec<u8>>,
    folder: &Path,
    path: &Path,
) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(file_name) = path.file_name() else {
        return true;
    };
    let mut folders = vec![folder.to_path_buf()];
    if let Ok(canon) = std::fs::canonicalize(folder)
        && canon != folder
    {
        folders.push(canon);
    }
    let mut expanded = Vec::with_capacity(folders.len() * 2);
    for f in folders {
        let bytes = f.as_os_str().as_bytes();
        expanded.push(f.clone());
        if let Some(rest) = bytes.strip_prefix(b"/private/") {
            if rest.starts_with(b"var/") || rest.starts_with(b"tmp/") {
                let mut p = Vec::with_capacity(1 + rest.len());
                p.push(b'/');
                p.extend_from_slice(rest);
                expanded.push(PathBuf::from(std::ffi::OsStr::from_bytes(&p)));
            }
        } else if bytes.starts_with(b"/var/") || bytes.starts_with(b"/tmp/") {
            let mut p = Vec::with_capacity(b"/private".len() + bytes.len());
            p.extend_from_slice(b"/private");
            p.extend_from_slice(bytes);
            expanded.push(PathBuf::from(std::ffi::OsStr::from_bytes(&p)));
        }
    }
    let stem = path.file_stem().map(|s| s.as_bytes());
    for f in &expanded {
        if bound_paths.contains(f.join(file_name).as_os_str().as_bytes()) {
            return true;
        }
        if let Some(stem) = stem {
            let mut prod_prefix = f.as_os_str().as_bytes().to_vec();
            prod_prefix.extend_from_slice(b"/.si-");
            prod_prefix.extend_from_slice(stem);
            prod_prefix.push(b'-');
            #[cfg(test)]
            let test_prefix = {
                let mut p = f.as_os_str().as_bytes().to_vec();
                p.extend_from_slice(b"/.");
                p.extend_from_slice(stem);
                p
            };
            for bp in bound_paths {
                if bp.ends_with(b"/s") && bp.starts_with(&prod_prefix) {
                    return true;
                }
                #[cfg(test)]
                if bp.ends_with(b"/s") && bp.starts_with(&test_prefix) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
pub(crate) type SweepUnlinkHook = (PathBuf, Box<dyn FnOnce() + Send>);

/// Test seam: runs once between the sweep's inode re-check and its unlink of `path`.
#[cfg(test)]
pub(crate) static SWEEP_UNLINK_HOOK: Mutex<Option<SweepUnlinkHook>> = Mutex::new(None);

#[cfg(test)]
fn before_sweep_unlink(path: &Path) {
    let hook = {
        let mut slot = SWEEP_UNLINK_HOOK.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(p, _)| p == path) {
            slot.take()
        } else {
            None
        }
    };
    if let Some((_, hook)) = hook {
        hook();
    }
}

/// Remove dead `*.sock` sockets that crashed runs left in a runtime folder. Callers hold
/// the folder's `FOLDER_LOCK_NAME` lock, which every instance sharing the folder
/// (whatever its config folder) also takes before renaming its socket into place, so no
/// live socket can replace a dead one between the re-check and the unlink. Only sockets
/// owned by `uid`, judged by `lstat` so a symlink is never followed or removed, and only
/// while the name still holds the same inode.
///
/// `ECONNREFUSED` alone is never proof of death (macOS XNU returns it for live sockets
/// with a full accept backlog): a held companion lock `<name>.sock.lock` keeps the socket
/// without probing; on macOS, sockets without a matching companion lock are also checked
/// against `net.local.stream.pcblist` (and kept if the snapshot fails or lists them).
pub fn sweep_dead_sockets(folder: &Path, uid: u32) {
    // Drop trailing separators and `.` so POSIX `lstat` checks `folder` itself, not a target.
    let normalized: PathBuf = folder.components().collect();
    if super::unix_places::check_runtime_folder(&normalized, uid, false).is_err() {
        return;
    }
    let folder = normalized.as_path();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let deadline = Instant::now() + SWEEP_TOTAL_BUDGET;
    #[cfg(target_os = "macos")]
    let mut mac_pcbs: Option<Option<std::collections::HashSet<Vec<u8>>>> = None;
    for entry in entries.flatten() {
        let Some(budget_left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            break;
        };
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "lock") {
            sweep_orphan_companion_lock(&path, uid);
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "sock") {
            continue;
        }
        let Ok(before) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !before.file_type().is_socket() || before.uid() != uid {
            continue;
        }
        let lock_state = companion_lock_state(&path, &before, uid);
        let dead_lock = match lock_state {
            SocketLiveness::Alive => continue,
            SocketLiveness::DeadByLock(file, lock_path) => Some((file, lock_path)),
            SocketLiveness::Unknown => None,
        };
        #[cfg(target_os = "macos")]
        if dead_lock.is_none() {
            let bound = mac_pcbs.get_or_insert_with(mac_bound_stream_paths);
            match bound {
                Some(paths) if !mac_path_is_live(paths, folder, &path) => {}
                _ => continue,
            }
        }
        let timeout = SWEEP_CONNECT_TIMEOUT.min(budget_left);
        if refuses_connection(&path, timeout)
            && std::fs::symlink_metadata(&path).is_ok_and(|m| {
                m.file_type().is_socket() && m.dev() == before.dev() && m.ino() == before.ino()
            })
        {
            #[cfg(test)]
            before_sweep_unlink(&path);
            let _ = std::fs::remove_file(&path);
            if let Some((lock_file, lock_path)) = dead_lock
                && same_inode(&lock_path, &lock_file)
            {
                let _ = std::fs::remove_file(&lock_path);
            }
        }
    }
}

#[cfg(test)]
mod unix_sweep_tests {
    use super::*;
    use crate::single_instance::unix_places::effective_uid;
    use std::fs;
    use std::os::unix::{
        fs::{DirBuilderExt, PermissionsExt, symlink},
        net::UnixListener,
    };

    fn fresh_private(tag: &str) -> PathBuf {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("us{tag}{}", &id[..6]));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        dir
    }

    #[test]
    fn sweep_staging_uses_nofollow_and_unlinkat() {
        let root = fresh_private("stg");
        let dir = root.join("d");
        let victim = root.join("victim");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&victim).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(victim.join(".si-trap"))
            .unwrap();
        fs::write(victim.join(".si-trap/s"), b"keep").unwrap();
        fs::write(victim.join("s"), b"keep").unwrap();
        let real_stage = dir.join(".si-dead");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&real_stage)
            .unwrap();
        fs::write(real_stage.join("s"), b"gone").unwrap();
        symlink(&victim, dir.join(".si-link")).unwrap();
        let dir_link = root.join("dlink");
        symlink(&victim, &dir_link).unwrap();
        let mut dir_link_slash = dir_link.as_os_str().to_os_string();
        dir_link_slash.push("/");
        sweep_staging(Path::new(&dir_link_slash), ".si-");

        sweep_staging(&dir, ".si-");
        assert!(!real_stage.exists());
        assert!(victim.join(".si-trap/s").is_file());
        assert!(victim.join("s").is_file());
        assert!(
            fs::symlink_metadata(dir.join(".si-link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unlink_stale_socket_rejects_symlink_and_writable_parent() {
        let uid = effective_uid();
        let root = fresh_private("uss");
        let dir = root.join("d");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let sock = dir.join("a.sock");
        drop(UnixListener::bind(&sock).unwrap());
        let link = root.join("ln");
        symlink(&dir, &link).unwrap();
        assert!(!unlink_stale_socket(&link.join("a.sock"), uid));
        assert!(fs::symlink_metadata(&sock).is_ok());

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(!unlink_stale_socket(&sock, uid));
        assert!(fs::symlink_metadata(&sock).is_ok());

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!unlink_stale_socket(&sock, uid.wrapping_add(1)));
        assert!(unlink_stale_socket(&sock, uid));
        assert!(fs::symlink_metadata(&sock).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
