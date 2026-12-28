//! Safe, recoverable, cross-platform OS trash operations.
//!
//! Moves existing files, directories, and symlinks (without following symlinks)
//! into the platform trash location without spawning subprocesses and without
//! ever falling back to permanent deletion of the target entry:
//! - **Linux:** FreeDesktop.org Trash Spec v1.0 under `$XDG_DATA_HOME/Trash`
//!   (or `$HOME/.local/share/Trash`), using `0o700` `files/` and `info/`
//!   directories, `O_CREAT | O_EXCL` `.trashinfo` reservation, RFC 3986
//!   percent-encoding, and `fs::rename`.
//! - **macOS:** zero-subprocess, non-overwriting move into `$HOME/.Trash` with
//!   `O_EXCL` / `create_dir` slot reservation and `name 2`, `name 3`, ...
//!   collision suffixes.
//! - **Windows:** Win32 `IFileOperation` (`FOFX_ADDUNDORECORD |
//!   FOFX_RECYCLEONDELETE | FOF_NO_UI | FOF_NOCONFIRMATION |
//!   FOFX_EARLYFAILURE | FOF_NORECURSEREPARSE | FOF_NO_CONNECTED_ELEMENTS`),
//!   guarded by `GetDriveTypeW == DRIVE_FIXED`, an `IFileOperationProgressSink`
//!   that aborts unless `TSF_DELETE_RECYCLE_IF_POSSIBLE` is set, and strict
//!   UTF-16 path validation rejecting UNC/device/extended paths and wildcards.
//!
//! Real OS trash access is blocked whenever `cfg(test)` is active, after
//! [`deny_real_trash`], or when the shared [`crate::real_web_view_denied`] /
//! [`wings_protocol::credentials::os_keychain_denied`] guard is set.

use std::fmt;
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
use std::ffi::{OsStr, OsString};
#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
use std::fs::{DirBuilder, OpenOptions};
#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

#[cfg(any(target_os = "linux", all(unix, test)))]
use std::io::Write;

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
const MAX_COLLISION_ATTEMPTS: u32 = 10_000;

/// Maximum UTF-16 code units (excluding NUL) accepted for Windows Recycle Bin paths (`MAX_PATH - 1`).
#[cfg(any(windows, test))]
const WINDOWS_MAX_PATH_UTF16: usize = 259;

static REAL_TRASH_DENIED: AtomicBool = AtomicBool::new(false);

/// Forbids moving paths into the real OS trash for the rest of this process.
///
/// Downstream binary and integration tests should call this (or
/// [`crate::deny_real_web_view`] / [`wings_protocol::credentials::deny_os_keychain`])
/// up front because this library's `cfg(test)` flag is inactive when compiled as
/// a dependency.
pub fn deny_real_trash() {
    REAL_TRASH_DENIED.store(true, Ordering::SeqCst);
}

/// Returns `true` when moving paths into the real OS trash is forbidden in this
/// process (under `cfg(test)`, after [`deny_real_trash`], or when the shared
/// [`crate::real_web_view_denied`] / [`wings_protocol::credentials::os_keychain_denied`]
/// isolation guard is active).
pub fn real_trash_denied() -> bool {
    cfg!(test)
        || REAL_TRASH_DENIED.load(Ordering::SeqCst)
        || crate::real_web_view_denied()
        || wings_protocol::credentials::os_keychain_denied()
}

/// Errors returned when moving a filesystem entry into the OS trash.
///
/// Recoverable trash operations never fall back to permanent deletion of the
/// source path; any refusal or OS failure leaves the source entry untouched.
#[derive(Debug)]
pub enum TrashError {
    /// Path was empty, relative, contained a NUL byte or `.`/`..` segment,
    /// pointed to a filesystem root, had a trailing separator on a non-directory,
    /// or used an unsupported Windows verbatim/UNC/device syntax.
    InvalidPath(&'static str),
    /// Target path does not exist (checked without following symlinks).
    NotFound,
    /// Real OS trash operations are disabled under test or isolation guards.
    DisabledInTest,
    /// OS trash location or service is unavailable on this platform or account.
    Unavailable(String),
    /// Source and trash reside on different filesystems or volumes (`EXDEV`),
    /// so the entry cannot be moved atomically without copying.
    CrossDevice,
    /// Underlying filesystem I/O error.
    Io(io::Error),
    /// Platform trash API failed or aborted before completing.
    Platform {
        /// Platform API name (for example `"IFileOperation::PerformOperations"`).
        operation: &'static str,
        /// Raw platform status code, when returned.
        code: Option<i32>,
        /// Human-readable failure detail.
        message: String,
    },
}

impl fmt::Display for TrashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(reason) => write!(f, "invalid trash path: {reason}"),
            Self::NotFound => write!(f, "no such file or directory"),
            Self::DisabledInTest => write!(f, "OS trash is disabled in test"),
            Self::Unavailable(reason) => write!(f, "OS trash is unavailable: {reason}"),
            Self::CrossDevice => {
                write!(f, "cannot move path to trash across different filesystems")
            }
            Self::Io(err) => write!(f, "trash I/O error: {err}"),
            Self::Platform {
                operation,
                code: Some(code),
                message,
            } => write!(f, "{operation} failed ({code}): {message}"),
            Self::Platform {
                operation,
                code: None,
                message,
            } => write!(f, "{operation} failed: {message}"),
        }
    }
}

impl std::error::Error for TrashError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::InvalidPath(_)
            | Self::NotFound
            | Self::DisabledInTest
            | Self::Unavailable(_)
            | Self::CrossDevice
            | Self::Platform { .. } => None,
        }
    }
}

impl From<TrashError> for io::Error {
    fn from(err: TrashError) -> Self {
        match err {
            TrashError::InvalidPath(reason) => Self::new(ErrorKind::InvalidInput, reason),
            TrashError::NotFound => Self::new(ErrorKind::NotFound, "no such file or directory"),
            TrashError::DisabledInTest => {
                Self::new(ErrorKind::PermissionDenied, "OS trash is disabled in test")
            }
            TrashError::Unavailable(reason) => Self::new(ErrorKind::Unsupported, reason),
            TrashError::CrossDevice => Self::new(
                ErrorKind::CrossesDevices,
                "cannot move path to trash across different filesystems",
            ),
            TrashError::Io(io_err) => io_err,
            TrashError::Platform { .. } => Self::other(err),
        }
    }
}

/// Moves `path` to the user's recoverable OS trash without following symlinks.
///
/// Pre-validates `path` (non-empty, no NUL bytes, absolute, no `.`/`..` segments,
/// not `/` or a Windows drive root, and existing via `symlink_metadata`) before
/// enforcing [`real_trash_denied`]. Never falls back to permanent removal.
pub fn move_to_trash(path: &Path) -> Result<(), TrashError> {
    let (target, meta) = validate_target(path)?;
    if real_trash_denied() {
        return Err(TrashError::DisabledInTest);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = meta;
        let root = resolve_freedesktop_trash_root(
            std::env::var_os("XDG_DATA_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        )
        .ok_or_else(|| {
            TrashError::Unavailable(
                "neither XDG_DATA_HOME nor HOME is set to a valid absolute path".into(),
            )
        })?;
        move_to_trash_in_root_validated(&target, &root).map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        let dir =
            resolve_macos_trash_dir(std::env::var_os("HOME").as_deref()).ok_or_else(|| {
                TrashError::Unavailable("HOME is not set to a valid absolute path".into())
            })?;
        move_to_trash_in_dir_validated(&target, &meta, &dir).map(|_| ())
    }
    #[cfg(windows)]
    {
        let _ = meta;
        windows_impl::move_to_recycle_bin(&target)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (target, meta);
        Err(TrashError::Unavailable(format!(
            "OS trash is not supported on {}",
            std::env::consts::OS
        )))
    }
}

/// Moves `path` into an explicit FreeDesktop.org Trash directory `trash_root`.
///
/// Creates `trash_root`, `files/`, and `info/` with mode `0o700` when absent.
/// Intended for hermetic tests and callers supplying an explicit trash root;
/// unlike [`move_to_trash`], this does not consult `$XDG_DATA_HOME`, `$HOME`,
/// or [`real_trash_denied`]. Returns the unique path placed under `files/`.
#[cfg(target_os = "linux")]
pub fn move_to_trash_in_root(path: &Path, trash_root: &Path) -> Result<PathBuf, TrashError> {
    move_to_trash_in_root_impl(path, trash_root)
}

/// Moves `path` into an explicit macOS-style flat trash directory `trash_dir`.
///
/// Creates `trash_dir` with mode `0o700` when absent and resolves collisions
/// using `name 2`, `name 3`, ... suffixes without overwriting existing entries.
/// Intended for hermetic tests; unlike [`move_to_trash`], this does not consult
/// `$HOME` or [`real_trash_denied`]. Returns the unique destination path.
#[cfg(target_os = "macos")]
pub fn move_to_trash_in_dir(path: &Path, trash_dir: &Path) -> Result<PathBuf, TrashError> {
    move_to_trash_in_dir_impl(path, trash_dir)
}

fn is_windows_drive_root_bytes(raw: &[u8]) -> bool {
    let rest = raw.strip_prefix(br"\\?\").unwrap_or(raw);
    rest.len() >= 2
        && rest[0].is_ascii_alphabetic()
        && rest[1] == b':'
        && rest[2..].iter().all(|&b| b == b'\\' || b == b'/')
}

fn has_dot_or_parent_segment(raw: &[u8]) -> bool {
    if cfg!(windows) {
        raw.split(|&b| b == b'/' || b == b'\\')
            .any(|seg| seg == b"." || seg == b"..")
    } else {
        raw.split(|&b| b == b'/')
            .any(|seg| seg == b"." || seg == b"..")
    }
}

fn validate_path_syntax(path: &Path) -> Result<(PathBuf, bool), TrashError> {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty() {
        return Err(TrashError::InvalidPath("path is empty"));
    }
    if raw.contains(&0) {
        return Err(TrashError::InvalidPath("path contains a NUL byte"));
    }
    if is_windows_drive_root_bytes(raw) || raw.iter().all(|&b| b == b'/') {
        return Err(TrashError::InvalidPath("path cannot be a filesystem root"));
    }
    if !path.is_absolute() {
        return Err(TrashError::InvalidPath("path must be absolute"));
    }
    if has_dot_or_parent_segment(raw)
        || path
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(TrashError::InvalidPath(
            "path must not contain '.' or '..' segments",
        ));
    }
    let has_trailing_sep = if cfg!(windows) {
        matches!(raw.last(), Some(b'/' | b'\\'))
    } else {
        raw.last() == Some(&b'/')
    };
    let normalized = if has_trailing_sep {
        let mut out = PathBuf::new();
        for comp in path.components() {
            out.push(comp);
        }
        out
    } else {
        path.to_path_buf()
    };
    let has_name = normalized
        .file_name()
        .is_some_and(|name| !name.as_encoded_bytes().is_empty());
    if !has_name
        || !matches!(
            normalized.components().next_back(),
            Some(Component::Normal(_))
        )
    {
        return Err(TrashError::InvalidPath("path cannot be a filesystem root"));
    }
    Ok((normalized, has_trailing_sep))
}

fn validate_target(path: &Path) -> Result<(PathBuf, Metadata), TrashError> {
    let (normalized, has_trailing_sep) = validate_path_syntax(path)?;
    let meta = match fs::symlink_metadata(&normalized) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Err(TrashError::NotFound),
        Err(err) => return Err(TrashError::Io(err)),
    };
    if has_trailing_sep {
        if meta.file_type().is_symlink() {
            return Err(TrashError::InvalidPath(
                "symlink path must not end with a trailing separator",
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(TrashError::InvalidPath(
                "non-directory path must not end with a trailing separator",
            ));
        }
    }
    Ok((normalized, meta))
}

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
fn valid_env_abs_dir(raw: Option<&OsStr>) -> Option<PathBuf> {
    let value = raw.filter(|v| !v.is_empty())?;
    let bytes = value.as_encoded_bytes();
    if bytes.contains(&0) || has_dot_or_parent_segment(bytes) {
        return None;
    }
    let path = PathBuf::from(value);
    (path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir)))
    .then_some(path)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn resolve_freedesktop_trash_root(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(data_home) = valid_env_abs_dir(xdg_data_home) {
        return Some(data_home.join("Trash"));
    }
    valid_env_abs_dir(home).map(|h| h.join(".local").join("share").join("Trash"))
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn resolve_macos_trash_dir(home: Option<&OsStr>) -> Option<PathBuf> {
    valid_env_abs_dir(home).map(|h| h.join(".Trash"))
}

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
fn ensure_private_real_dir(dir: &Path) -> Result<(), TrashError> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(TrashError::Unavailable(
                "trash directory is a symlink or not a directory".into(),
            ));
        }
        return Ok(());
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(TrashError::Io)?;
    let meta = fs::symlink_metadata(dir).map_err(TrashError::Io)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(TrashError::Unavailable(
            "trash directory is a symlink or not a directory".into(),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
fn map_rename_err(err: io::Error) -> TrashError {
    match err.kind() {
        ErrorKind::CrossesDevices => TrashError::CrossDevice,
        ErrorKind::NotFound => TrashError::NotFound,
        _ => TrashError::Io(err),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
fn candidate_entry_name(base: &OsStr, attempt: u32, sep: &str) -> OsString {
    if attempt == 1 {
        base.to_os_string()
    } else {
        let mut out = base.to_os_string();
        out.push(format!("{sep}{attempt}"));
        out
    }
}

#[cfg(any(target_os = "linux", test))]
fn percent_encode_trash_path(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[(b >> 4) as usize]));
            out.push(char::from(HEX[(b & 0x0f) as usize]));
        }
    }
    out
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn format_deletion_date(now: &jiff::Zoned) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
    )
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn move_to_trash_in_root_impl(path: &Path, trash_root: &Path) -> Result<PathBuf, TrashError> {
    let (target, _meta) = validate_target(path)?;
    move_to_trash_in_root_validated(&target, trash_root)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn move_to_trash_in_root_validated(
    target: &Path,
    trash_root: &Path,
) -> Result<PathBuf, TrashError> {
    let (root, _) = validate_path_syntax(trash_root)?;
    if target == root {
        return Err(TrashError::InvalidPath(
            "cannot trash the trash root directory itself",
        ));
    }
    let files_dir = root.join("files");
    let info_dir = root.join("info");
    if target == files_dir || target == info_dir {
        return Err(TrashError::InvalidPath(
            "cannot trash a trash metadata directory",
        ));
    }
    ensure_private_real_dir(&root)?;
    ensure_private_real_dir(&files_dir)?;
    ensure_private_real_dir(&info_dir)?;

    let base_name = target
        .file_name()
        .ok_or(TrashError::InvalidPath("path has no file name"))?;
    let encoded = percent_encode_trash_path(target.as_os_str().as_encoded_bytes());
    let deleted_at = format_deletion_date(&crate::local_time::now());
    let info_body = format!("[Trash Info]\nPath={encoded}\nDeletionDate={deleted_at}\n");

    for attempt in 1..=MAX_COLLISION_ATTEMPTS {
        let name = candidate_entry_name(base_name, attempt, ".");
        let data_dest = files_dir.join(&name);
        match fs::symlink_metadata(&data_dest) {
            Ok(_) => continue,
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(TrashError::Io(err)),
        }

        let mut info_name = name;
        info_name.push(".trashinfo");
        let info_dest = info_dir.join(&info_name);
        let mut info_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_dest)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(TrashError::Io(err)),
        };

        // Re-check `data_dest` after reserving `.trashinfo` so an orphan entry in `files/`
        // created concurrently is never overwritten by `fs::rename`.
        match fs::symlink_metadata(&data_dest) {
            Ok(_) => {
                drop(info_file);
                let _ = fs::remove_file(&info_dest);
                continue;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                drop(info_file);
                let _ = fs::remove_file(&info_dest);
                return Err(TrashError::Io(err));
            }
        }

        if let Err(err) = info_file
            .write_all(info_body.as_bytes())
            .and_then(|()| info_file.flush())
        {
            drop(info_file);
            let _ = fs::remove_file(&info_dest);
            return Err(TrashError::Io(err));
        }
        drop(info_file);

        if let Err(err) = fs::rename(target, &data_dest) {
            let _ = fs::remove_file(&info_dest);
            return Err(map_rename_err(err));
        }
        return Ok(data_dest);
    }

    Err(TrashError::Unavailable(
        "could not allocate a unique trash filename".into(),
    ))
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn move_to_trash_in_dir_impl(path: &Path, trash_dir: &Path) -> Result<PathBuf, TrashError> {
    let (target, meta) = validate_target(path)?;
    move_to_trash_in_dir_validated(&target, &meta, trash_dir)
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn move_to_trash_in_dir_validated(
    target: &Path,
    meta: &Metadata,
    trash_dir: &Path,
) -> Result<PathBuf, TrashError> {
    let (dir, _) = validate_path_syntax(trash_dir)?;
    if target == dir {
        return Err(TrashError::InvalidPath(
            "cannot trash the trash directory itself",
        ));
    }
    ensure_private_real_dir(&dir)?;

    let base_name = target
        .file_name()
        .ok_or(TrashError::InvalidPath("path has no file name"))?;
    let is_dir = meta.file_type().is_dir();

    for attempt in 1..=MAX_COLLISION_ATTEMPTS {
        let name = candidate_entry_name(base_name, attempt, " ");
        let dest = dir.join(&name);
        match fs::symlink_metadata(&dest) {
            Ok(_) => continue,
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(TrashError::Io(err)),
        }

        // Reserve the destination slot exclusively before renaming so we never
        // overwrite an entry placed concurrently at the same path.
        if is_dir {
            match fs::create_dir(&dest) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(TrashError::Io(err)),
            }
            if let Err(err) = fs::rename(target, &dest) {
                let _ = fs::remove_dir(&dest);
                return Err(map_rename_err(err));
            }
        } else {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&dest)
            {
                Ok(placeholder) => drop(placeholder),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(TrashError::Io(err)),
            }
            if let Err(err) = fs::rename(target, &dest) {
                let _ = fs::remove_file(&dest);
                return Err(map_rename_err(err));
            }
        }
        return Ok(dest);
    }

    Err(TrashError::Unavailable(
        "could not allocate a unique trash filename".into(),
    ))
}

#[cfg(any(windows, test))]
fn is_ascii_letter_u16(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphabetic())
}

#[cfg(any(windows, test))]
fn is_windows_reserved_device_name(seg: &[u16]) -> bool {
    let stem = seg.split(|&u| u == u16::from(b'.')).next().unwrap_or(&[]);
    let mut upper = [0u8; 4];
    if stem.len() != 3 && stem.len() != 4 {
        return false;
    }
    for (dst, &unit) in upper.iter_mut().zip(stem.iter()) {
        let Ok(byte) = u8::try_from(unit) else {
            return false;
        };
        if !byte.is_ascii() {
            return false;
        }
        *dst = byte.to_ascii_uppercase();
    }
    match stem.len() {
        3 => matches!(&upper[..3], b"CON" | b"PRN" | b"AUX" | b"NUL"),
        4 => matches!(&upper[..3], b"COM" | b"LPT") && upper[3].is_ascii_digit(),
        _ => false,
    }
}

#[cfg(any(windows, test))]
fn validate_windows_segment(seg: &[u16], strict_verbatim: bool) -> Result<(), TrashError> {
    if seg.is_empty() || seg == [u16::from(b'.')] || seg == [u16::from(b'.'), u16::from(b'.')] {
        return Err(TrashError::InvalidPath(
            "Windows path contains an invalid segment",
        ));
    }
    if seg
        .iter()
        .any(|&u| u == u16::from(b'*') || u == u16::from(b'?') || u == u16::from(b':'))
    {
        return Err(TrashError::InvalidPath(
            "Windows path contains disallowed wildcard or drive characters",
        ));
    }
    if strict_verbatim {
        if matches!(seg.last().copied(), Some(u) if u == u16::from(b' ') || u == u16::from(b'.')) {
            return Err(TrashError::InvalidPath(
                "verbatim Windows path ending in space or dot cannot be safely normalized",
            ));
        }
        if is_windows_reserved_device_name(seg) {
            return Err(TrashError::InvalidPath(
                "verbatim Windows reserved device name cannot be safely normalized",
            ));
        }
    }
    Ok(())
}

/// Extracts the uppercase NUL-terminated Windows drive root (`[X, ':', '\\', 0]`)
/// for a NUL-free absolute drive path (including strict `\\?\<drive>:\...`).
#[cfg(any(windows, test))]
fn drive_root_for_path(units: &[u16]) -> Option<[u16; 4]> {
    const BS: u16 = b'\\' as u16;
    const FS: u16 = b'/' as u16;
    const Q: u16 = b'?' as u16;
    const COLON: u16 = b':' as u16;

    if units.contains(&0) {
        return None;
    }
    let (rest, allow_forward) = if let Some(stripped) = units.strip_prefix(&[BS, BS, Q, BS]) {
        (stripped, false)
    } else {
        (units, true)
    };
    let drive = u8::try_from(*rest.first()?).ok()?;
    if !drive.is_ascii_alphabetic() || rest.get(1).copied() != Some(COLON) {
        return None;
    }
    let sep = rest.get(2).copied()?;
    if sep != BS && !(allow_forward && sep == FS) {
        return None;
    }
    Some([u16::from(drive.to_ascii_uppercase()), COLON, BS, 0])
}

/// Validates and normalizes a Windows UTF-16 path into a single-NUL-terminated
/// buffer suitable for `SHCreateItemFromParsingName`.
///
/// Strips `\\?\` only for strict verbatim drive paths (`\\?\<drive>:\...`) whose
/// segments remain identical under Win32 normalization (no `/`, `.`, `..`, empty
/// segments, wildcards, trailing space/dot, or reserved DOS device names).
/// Rejects UNC, device (`\\.\`, `\\?\GLOBALROOT\`, `\\?\Volume{...}\`), relative,
/// drive-root, and `>= MAX_PATH` paths.
#[cfg(any(windows, test))]
fn encode_windows_trash_path(units: &[u16]) -> Result<Vec<u16>, TrashError> {
    const BS: u16 = b'\\' as u16;
    const FS: u16 = b'/' as u16;
    const Q: u16 = b'?' as u16;
    const COLON: u16 = b':' as u16;

    if units.is_empty() {
        return Err(TrashError::InvalidPath("path is empty"));
    }
    if units.contains(&0) {
        return Err(TrashError::InvalidPath("path contains a NUL byte"));
    }

    let mut out = Vec::with_capacity(units.len() + 1);
    if units.starts_with(&[BS, BS, Q, BS]) {
        if !(units.len() >= 7
            && is_ascii_letter_u16(units[4])
            && units[5] == COLON
            && units[6] == BS)
        {
            return Err(TrashError::InvalidPath(
                "unsupported Windows verbatim or extended path prefix",
            ));
        }
        let rest = &units[4..];
        if rest.contains(&FS) {
            return Err(TrashError::InvalidPath(
                "verbatim Windows path must not contain forward slashes",
            ));
        }
        let trimmed = rest.strip_suffix(&[BS]).unwrap_or(rest);
        if trimmed.len() <= 3 {
            return Err(TrashError::InvalidPath("path cannot be a filesystem root"));
        }
        out.extend_from_slice(&trimmed[..2]);
        for seg in trimmed[3..].split(|&u| u == BS) {
            validate_windows_segment(seg, true)?;
            out.push(BS);
            out.extend_from_slice(seg);
        }
    } else {
        if units.len() >= 2 && matches!(units[0], BS | FS) && matches!(units[1], BS | FS) {
            return Err(TrashError::InvalidPath(
                "UNC and device paths are not supported",
            ));
        }
        if !(units.len() >= 3
            && is_ascii_letter_u16(units[0])
            && units[1] == COLON
            && matches!(units[2], BS | FS))
        {
            return Err(TrashError::InvalidPath(
                "must be an absolute Windows drive path",
            ));
        }
        out.extend_from_slice(&units[..2]);
        let mut count = 0usize;
        for seg in units[3..].split(|&u| u == BS || u == FS) {
            if seg.is_empty() {
                continue;
            }
            validate_windows_segment(seg, false)?;
            out.push(BS);
            out.extend_from_slice(seg);
            count += 1;
        }
        if count == 0 {
            return Err(TrashError::InvalidPath("path cannot be a filesystem root"));
        }
    }

    if out.len() > WINDOWS_MAX_PATH_UTF16 {
        return Err(TrashError::InvalidPath(
            "Windows path exceeds MAX_PATH for Recycle Bin",
        ));
    }
    out.push(0);
    Ok(out)
}

#[cfg(windows)]
#[path = "trash_windows.rs"]
mod windows_impl;

#[cfg(test)]
#[path = "trash_tests.rs"]
mod tests;
