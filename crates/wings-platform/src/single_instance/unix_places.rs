#[cfg(test)]
use super::LOCK_FILE_NAME;
use super::{ACK, Handoff, SOCKET_FILE_NAME};
use std::{
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// How long a second launch waits for the ack: longer than the receiver's 2 s deadline, so a
/// connection ahead of it in the single accept loop (even an idle one) cannot make it give up.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Usable `sun_path` bytes, the smaller of macOS (104 - 1) and Linux (108 - 1).
pub const SUN_PATH_MAX: usize = 103;
/// Per-user runtime folder name used when the config folder path is too long.
pub const RUNTIME_FOLDER_NAME: &str = "hermes-wings";
pub(super) const STAGING_PREFIX: &str = ".si-";
const CONNECT_ATTEMPTS: u32 = 40;
const CONNECT_RETRY: Duration = Duration::from_millis(50);

/// Effective user ID of this process (`geteuid(2)`), without pulling in `libc`.
pub fn effective_uid() -> u32 {
    // SAFETY: Declaration matches the standard POSIX `geteuid(2)` ABI.
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid(2)` takes no arguments, never fails, and returns the caller's euid.
    unsafe { geteuid() }
}

/// Where the handoff socket of a config folder lives, shared by the binder and the sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketPlace {
    pub path: PathBuf,
    /// Staging folder name prefix, next to `path`.
    pub staging_prefix: String,
    /// The per-user runtime folder that must be checked (and created) before use.
    pub runtime: Option<PathBuf>,
    pub uid: u32,
}

impl SocketPlace {
    pub(super) fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("/"))
    }

    /// Both the final name and the longest staging name fit `sun_path`.
    fn fits(&self) -> bool {
        let staging = self
            .folder()
            .join(format!("{}xxxxxxxx", self.staging_prefix))
            .join("s");
        self.path.as_os_str().len() <= SUN_PATH_MAX && staging.as_os_str().len() <= SUN_PATH_MAX
    }
}

/// A per-user runtime folder that may hold the socket. `base` is the folder it lives in
/// when that one must pass the same checks (`$XDG_RUNTIME_DIR`, macOS `$TMPDIR`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub base: Option<PathBuf>,
    pub folder: PathBuf,
}

/// Runtime folders in preference order: `$XDG_RUNTIME_DIR/hermes-wings`, then on macOS
/// `$TMPDIR/hermes-wings` (launchd's per-user `0700` folder, stable across launches),
/// then `fallback`. Relative values are ignored.
pub fn runtime_candidates(
    xdg: Option<&Path>,
    tmpdir: Option<&Path>,
    macos: bool,
    fallback: PathBuf,
) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut push_base = |base: &Path| {
        if base.is_absolute() {
            // Drop a trailing slash so `lstat` checks the folder itself.
            let base: PathBuf = base.components().collect();
            out.push(Candidate {
                folder: base.join(RUNTIME_FOLDER_NAME),
                base: Some(base),
            });
        }
    };
    if let Some(xdg) = xdg {
        push_base(xdg);
    }
    if macos && let Some(tmpdir) = tmpdir {
        push_base(tmpdir);
    }
    out.push(Candidate {
        base: None,
        folder: fallback,
    });
    out
}

/// `/tmp/hermes-wings-<uid>`. Tests never write to the real `/tmp`: under `cfg(test)`
/// this is a short per-process scratch folder in the test `TMPDIR`, removed at exit.
pub fn fallback_folder(uid: u32) -> PathBuf {
    #[cfg(test)]
    {
        let _ = uid;
        test_fallback_dir().clone()
    }
    #[cfg(not(test))]
    PathBuf::from(format!("/tmp/{RUNTIME_FOLDER_NAME}-{uid}"))
}

/// Short case-insensitive-safe (base-36) folder name for a test process's fallback root.
/// Fits every Linux/macOS PID (and even `u32::MAX`) within `SUN_PATH_MAX` under a 66-byte
/// test `TMPDIR` when paired with the shorter test [`runtime_staging_prefix`].
#[cfg(test)]
pub(crate) fn test_fallback_name(pid: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut n = pid;
    let mut buf = [0u8; 7];
    let mut i = buf.len();
    if n == 0 {
        return "h0".into();
    }
    while n > 0 {
        i -= 1;
        buf[i] = DIGITS[(n % 36) as usize];
        n /= 36;
    }
    let mut s = String::with_capacity(1 + buf.len() - i);
    s.push('h');
    s.push_str(std::str::from_utf8(&buf[i..]).unwrap());
    s
}

#[cfg(test)]
fn test_fallback_dir() -> &'static PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(test_fallback_name(std::process::id()));
        // SAFETY: Declaration matches the standard C library `atexit(3)` ABI.
        unsafe extern "C" {
            fn atexit(cb: extern "C" fn()) -> std::ffi::c_int;
        }
        extern "C" fn cleanup() {
            if let Some(dir) = DIR.get()
                && std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir())
            {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        // SAFETY: `cleanup` only reads the initialized `OnceLock` and removes this
        // process's own scratch fallback directory at normal process exit.
        unsafe {
            atexit(cleanup);
        }
        dir
    })
}

/// Staging folder prefix inside a shared runtime folder. Under `cfg(test)`, drop the
/// `si-` and `-` bytes so a unique per-process fallback root fits `sun_path` even under
/// a 66-byte test `TMPDIR` and 7-digit Linux PIDs (or `u32::MAX`).
#[cfg(not(test))]
fn runtime_staging_prefix(hash: &str) -> String {
    format!("{STAGING_PREFIX}{hash}-")
}

#[cfg(test)]
pub(crate) fn runtime_staging_prefix(hash: &str) -> String {
    format!(".{hash}")
}

/// Pure helper for [`env_candidates`]: selects environment variables for the target OS
/// (`linux` vs `macos`) through `get_var` instead of reading the real process environment.
pub fn env_candidates_with(
    uid: u32,
    linux: bool,
    macos: bool,
    get_var: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<Candidate> {
    let xdg = if linux {
        get_var("XDG_RUNTIME_DIR")
    } else {
        None
    };
    let tmpdir = if macos { get_var("TMPDIR") } else { None };
    runtime_candidates(
        xdg.as_deref(),
        tmpdir.as_deref(),
        macos,
        fallback_folder(uid),
    )
}

/// [`runtime_candidates`] for this process's environment. Under `cfg(test)`, real
/// `XDG_RUNTIME_DIR` and `TMPDIR` are ignored so tests use only the scratch fallback.
pub fn env_candidates(uid: u32) -> Vec<Candidate> {
    let var = |name: &str| {
        if cfg!(test) {
            None
        } else {
            std::env::var_os(name).map(PathBuf::from)
        }
    };
    env_candidates_with(
        uid,
        cfg!(target_os = "linux"),
        cfg!(target_os = "macos"),
        var,
    )
}

/// Every place the socket of `dir` may live, in preference order, each with the base
/// folder it must also check. Pure: nothing is checked or created.
/// `<dir>/wings-instance.sock` when it and its staging path fit `sun_path`; otherwise
/// `<folder>/<16 hex of SHA-256 of the canonical dir>.sock` for each fitting candidate.
pub fn socket_places(
    dir: &Path,
    candidates: &[Candidate],
    uid: u32,
) -> io::Result<Vec<(SocketPlace, Option<PathBuf>)>> {
    // One folder, one socket, whether it is reached through a symlink or its real path.
    let dir = std::fs::canonicalize(dir)?;
    let local = SocketPlace {
        path: dir.join(SOCKET_FILE_NAME),
        staging_prefix: STAGING_PREFIX.into(),
        runtime: None,
        uid,
    };
    if local.fits() {
        return Ok(vec![(local, None)]);
    }
    use sha2::Digest;
    use std::os::unix::ffi::OsStrExt;
    let digest = sha2::Sha256::digest(dir.as_os_str().as_bytes());
    let hash: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let places: Vec<_> = candidates
        .iter()
        .map(|c| {
            let place = SocketPlace {
                path: c.folder.join(format!("{hash}.sock")),
                staging_prefix: runtime_staging_prefix(&hash),
                runtime: Some(c.folder.clone()),
                uid,
            };
            (place, c.base.clone())
        })
        .filter(|(place, _)| place.fits())
        .collect();
    if places.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no instance socket path fits sun_path",
        ));
    }
    Ok(places)
}

/// The first place whose base and runtime folder pass [`check_runtime_folder`]
/// (`create` makes a missing runtime folder, never a missing base). A candidate that is
/// missing or fails the checks falls through to the next one.
pub fn pick_place(
    places: Vec<(SocketPlace, Option<PathBuf>)>,
    create: bool,
) -> io::Result<SocketPlace> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no instance socket folder");
    for (place, base) in places {
        match check_place(&place, base.as_deref(), create) {
            Ok(()) => return Ok(place),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The base and runtime folder of `place` pass [`check_runtime_folder`].
pub(super) fn check_place(
    place: &SocketPlace,
    base: Option<&Path>,
    create: bool,
) -> io::Result<()> {
    if let Some(base) = base {
        check_runtime_folder(base, place.uid, false)?;
    }
    if let Some(folder) = &place.runtime {
        check_runtime_folder(folder, place.uid, create)?;
    }
    Ok(())
}

/// Every place whose base and runtime folder pass the checks, in preference order; nothing
/// is created. The sender tries each, so a holder that bound under another environment
/// (a different `$TMPDIR` or `$XDG_RUNTIME_DIR`) is still found where it is.
pub fn usable_places(places: Vec<(SocketPlace, Option<PathBuf>)>) -> Vec<SocketPlace> {
    places
        .into_iter()
        .filter(|(place, base)| check_place(place, base.as_deref(), false).is_ok())
        .map(|(place, _)| place)
        .collect()
}

/// Where a second launch may find the holder's socket in this process's environment.
pub fn socket_paths(dir: &Path, uid: u32) -> io::Result<Vec<SocketPlace>> {
    Ok(usable_places(socket_places(
        dir,
        &env_candidates(uid),
        uid,
    )?))
}

/// The first usable place of [`socket_paths`].
pub fn socket_path(dir: &Path, uid: u32) -> io::Result<SocketPlace> {
    pick_place(socket_places(dir, &env_candidates(uid), uid)?, false)
}

/// The runtime folder must be a real directory (never a symlink), owned by `uid`, with no
/// group or other bits. `create` makes it `0700` first when missing.
pub fn check_runtime_folder(folder: &Path, uid: u32, create: bool) -> io::Result<()> {
    // Drop trailing separators and `.` so POSIX `lstat` checks the folder itself, not a target.
    let folder: PathBuf = folder.components().collect();
    if create {
        match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let meta = std::fs::symlink_metadata(&folder)?;
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            why.to_string(),
        ))
    };
    if !meta.file_type().is_dir() {
        return refuse("instance runtime folder is not a real directory");
    }
    if meta.uid() != uid {
        return refuse("instance runtime folder is owned by another user");
    }
    if meta.mode() & 0o077 != 0 {
        return refuse("instance runtime folder is open to group or other");
    }
    Ok(())
}

/// The config folder must be a directory owned by `uid` (including its symlink entry when
/// reached through a symlink) and must not be writable by group or other (`mode & 0o022`).
pub(super) fn check_config_folder(folder: &Path, uid: u32) -> io::Result<()> {
    // Drop trailing separators and `.` so `lstat` checks `folder` itself, not a symlink target.
    let folder: PathBuf = folder.components().collect();
    let link_meta = std::fs::symlink_metadata(&folder)?;
    let dir_meta = std::fs::metadata(&folder)?;
    if link_meta.uid() != uid || dir_meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance config folder is owned by another user",
        ));
    }
    if !dir_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance config folder is not a directory",
        ));
    }
    if dir_meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance config folder is writable by group or other",
        ));
    }
    Ok(())
}

/// Narrow an existing owned, non-symlink config folder to `0700` via `fchmod` when
/// group/other-writable (`mode & 0o022`). Symlinks stay untouched for [`check_config_folder`].
pub(super) fn tighten_config_folder(folder: &Path, uid: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let folder: PathBuf = folder.components().collect();
    let entry = std::fs::symlink_metadata(&folder)?;
    if entry.file_type().is_symlink() {
        return Ok(());
    }
    if !entry.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance config folder is not a directory",
        ));
    }
    let file = match super::unix_sweep::open_dir_nofollow(&folder) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::Unsupported => return Ok(()),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance config folder is not a directory",
        ));
    }
    if meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance config folder is owned by another user",
        ));
    }
    if meta.mode() & 0o022 != 0 {
        file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Canonical path of `folder` when both `folder` (including a symlink entry) and its
/// target pass [`check_config_folder`], so `O_NOFOLLOW` helpers can operate on it safely.
pub(super) fn canonical_config_dir(folder: &Path, uid: u32) -> Option<PathBuf> {
    check_config_folder(folder, uid).ok()?;
    let real = std::fs::canonicalize(folder).ok()?;
    check_config_folder(&real, uid).ok()?;
    Some(real)
}

/// Effective UID of the peer on a connected Unix stream socket.
#[cfg(target_os = "linux")]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::ffi::{c_int, c_void};
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct UCred {
        pid: i32,
        uid: u32,
        gid: u32,
    }
    #[cfg(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64",
    ))]
    const SOL_SOCKET: c_int = 0xffff;
    #[cfg(not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64",
    )))]
    const SOL_SOCKET: c_int = 1;

    #[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
    const SO_PEERCRED: c_int = 21;
    #[cfg(any(target_arch = "mips", target_arch = "mips64"))]
    const SO_PEERCRED: c_int = 18;
    #[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
    const SO_PEERCRED: c_int = 0x0040;
    #[cfg(not(any(
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64",
    )))]
    const SO_PEERCRED: c_int = 17;

    // SAFETY: Declaration matches POSIX `getsockopt(2)` (`socklen_t` is `u32` on Linux).
    unsafe extern "C" {
        fn getsockopt(
            socket: c_int,
            level: c_int,
            option_name: c_int,
            option_value: *mut c_void,
            option_len: *mut u32,
        ) -> c_int;
    }
    let mut cred = UCred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let expected = std::mem::size_of::<UCred>() as u32;
    let mut len = expected;
    // SAFETY: `cred` is writable for `len` bytes and `stream` holds an open Unix socket fd.
    let rc = unsafe {
        getsockopt(
            stream.as_raw_fd(),
            SOL_SOCKET,
            SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short peer credential",
        ));
    }
    Ok(cred.uid)
}

/// Effective UID of the peer on a connected Unix stream socket.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
))]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::ffi::c_int;
    use std::os::fd::AsRawFd;

    // SAFETY: Declaration matches BSD/macOS `getpeereid(3)` (`uid_t`/`gid_t` are `u32`).
    unsafe extern "C" {
        fn getpeereid(socket: c_int, euid: *mut u32, egid: *mut u32) -> c_int;
    }
    let mut euid = u32::MAX;
    let mut egid = u32::MAX;
    // SAFETY: `euid` and `egid` are writable and `stream` holds an open Unix socket fd.
    if unsafe { getpeereid(stream.as_raw_fd(), &raw mut euid, &raw mut egid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(euid)
}

/// Effective UID of the peer on a connected Unix stream socket (fail-closed elsewhere).
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
)))]
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let _ = stream;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "peer credential verification is unsupported on this platform",
    ))
}

pub(crate) fn verify_peer_uid(stream: &UnixStream, expected_uid: u32) -> io::Result<()> {
    let actual = peer_uid(stream)?;
    if actual != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance socket peer is owned by another user",
        ));
    }
    Ok(())
}

/// Owner of the config folder's lock file (or of the folder itself), for the sender.
#[cfg(test)]
fn owner_uid(dir: &Path) -> io::Result<u32> {
    std::fs::symlink_metadata(dir.join(LOCK_FILE_NAME))
        .or_else(|_| std::fs::symlink_metadata(dir))
        .map(|m| m.uid())
}

/// Hand `handoff` to the lock holder's socket and wait for its ack.
#[cfg(test)]
pub(crate) fn send(dir: &Path, handoff: &Handoff) -> io::Result<()> {
    send_any(&socket_paths(dir, owner_uid(dir)?)?, handoff)
}

/// Hand `handoff` to the socket at `place` and wait for its ack.
#[cfg(test)]
pub(crate) fn send_to(place: &SocketPlace, handoff: &Handoff) -> io::Result<()> {
    send_any(std::slice::from_ref(place), handoff)
}

/// Why one delivery attempt failed.
enum Attempt {
    /// Nothing answers there yet; try again.
    Retry(io::Error),
    /// This place can never be used (unsafe folder, not a socket, foreign owner).
    Skip(io::Error),
    /// A holder answered but the handoff failed; do not try elsewhere.
    Fail(io::Error),
}

/// Try each place in order, retrying for a while (the holder may still be binding), until
/// one acks.
pub fn send_any(places: &[SocketPlace], handoff: &Handoff) -> io::Result<()> {
    let mut live: Vec<&SocketPlace> = places.iter().collect();
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no instance socket");
    for attempt in 0..CONNECT_ATTEMPTS {
        if live.is_empty() {
            break;
        }
        if attempt > 0 {
            std::thread::sleep(CONNECT_RETRY);
        }
        let mut i = 0;
        while i < live.len() {
            match send_once(live[i], handoff) {
                Ok(()) => return Ok(()),
                Err(Attempt::Retry(e)) => {
                    last = e;
                    i += 1;
                }
                Err(Attempt::Skip(e)) => {
                    last = e;
                    live.remove(i);
                }
                Err(Attempt::Fail(e)) => return Err(e),
            }
        }
    }
    Err(last)
}

/// One delivery attempt at `place`.
fn send_once(place: &SocketPlace, handoff: &Handoff) -> Result<(), Attempt> {
    match &place.runtime {
        Some(runtime) => {
            check_runtime_folder(runtime, place.uid, false).map_err(Attempt::Skip)?;
        }
        None => {
            // `acquire_with_uid` narrows an owned group/other-writable config folder to `0700`
            // before locking or sending, so secondaries pass immediately while still-writable
            // folders (e.g. loosened after startup or passed directly) remain refused.
            check_config_folder(place.folder(), place.uid).map_err(Attempt::Skip)?;
        }
    }
    let path = &place.path;
    // Never connect through a symlink, to anything but a socket, or to a socket that the
    // lock file's owner does not own.
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() && m.uid() == place.uid => {}
        Ok(m) if m.file_type().is_socket() => {
            return Err(Attempt::Skip(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "instance socket is owned by another user",
            )));
        }
        Ok(_) => {
            return Err(Attempt::Skip(io::Error::new(
                io::ErrorKind::InvalidInput,
                "instance socket is not a socket",
            )));
        }
        Err(e) => return Err(Attempt::Retry(e)),
    }
    let mut stream = UnixStream::connect(path).map_err(Attempt::Retry)?;
    verify_peer_uid(&stream, place.uid).map_err(Attempt::Skip)?;
    let exchange = (|| {
        stream.set_read_timeout(Some(SEND_TIMEOUT))?;
        stream.set_write_timeout(Some(SEND_TIMEOUT))?;
        stream.write_all(&handoff.encode())?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut ack = [0u8; 2];
        stream.read_exact(&mut ack)?;
        if &ack != ACK {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad ack"));
        }
        Ok(())
    })();
    exchange.map_err(Attempt::Fail)
}

#[cfg(test)]
mod unix_places_tests {
    use super::*;
    use std::fs;
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    fn fresh_private(tag: &str) -> PathBuf {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("up{tag}{}", &id[..6]));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        dir
    }

    #[test]
    fn check_config_folder_enforces_owner_and_no_group_other_write() {
        let uid = effective_uid();
        let dir = fresh_private("cfg");
        assert!(check_config_folder(&dir, uid).is_ok());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_config_folder(&dir, uid).is_ok());
        for bad in [0o770, 0o775, 0o777, 0o720, 0o702] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(bad)).unwrap();
            let err = check_config_folder(&dir, uid).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{bad:#o}");
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            check_config_folder(&dir, uid.wrapping_add(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let link = std::env::temp_dir().join(format!(
            "uplk{}",
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        ));
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(check_config_folder(&link, uid).is_ok());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            check_config_folder(&link, uid).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let _ = fs::remove_file(link);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn verify_peer_uid_and_send_once_guard_in_place_socket() {
        let uid = effective_uid();
        let dir = fresh_private("peer");
        let sock = dir.join(SOCKET_FILE_NAME);
        let listener = UnixListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stream = UnixStream::connect(&sock).unwrap();
        assert_eq!(peer_uid(&stream).unwrap(), uid);
        assert!(verify_peer_uid(&stream, uid).is_ok());
        assert_eq!(
            verify_peer_uid(&stream, uid.wrapping_add(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        drop(stream);
        let _ = listener.accept();

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
        let place = SocketPlace {
            path: sock,
            staging_prefix: STAGING_PREFIX.into(),
            runtime: None,
            uid,
        };
        assert_eq!(
            send_to(&place, &Handoff { argv: vec![] })
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(listener.accept().is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn canonical_config_dir_and_acquire_sweep_owned_symlink() {
        let uid = effective_uid();
        let real = fresh_private("cs");
        let link = std::env::temp_dir().join(format!(
            "upcl{}",
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        ));
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let stage = real.join(".si-dead");
        fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
        let sock = real.join(SOCKET_FILE_NAME);
        drop(UnixListener::bind(&sock).unwrap());
        let canon = canonical_config_dir(&link, uid).unwrap();
        assert_eq!(canon, fs::canonicalize(&real).unwrap());
        assert!(super::super::unix_sweep::unlink_stale_socket(
            &canon.join(SOCKET_FILE_NAME),
            uid
        ));
        assert!(fs::symlink_metadata(&sock).is_err());
        let held = super::super::unix_lock::acquire(&link, &Handoff { argv: vec![] })
            .ok()
            .unwrap();
        assert!(!stage.exists());
        drop(held);
        assert!(canonical_config_dir(&link, uid.wrapping_add(1)).is_none());
        fs::set_permissions(&real, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(canonical_config_dir(&link, uid).is_none());
        let _ = fs::remove_file(link);
        let _ = fs::remove_dir_all(real);
    }
}
