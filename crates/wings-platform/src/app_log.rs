//! Shared `hermes-wings` config and `desktop.log` path/writing helpers.
//!
//! Writes go through [`append_line_in`] (serialized via a process mutex): files are `0o600`
//! (created/narrowed), symlinks and non-regular files are refused, new folders are `0o700`,
//! logs rotate at 10 MiB (keeping `.1`..`.3`, staging live first so backups survive rename
//! errors) and discard past 40 MiB. [`connection_line_for_disk`] keeps only static reasons.
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};
pub const CONFIG_FOLDER_NAME: &str = "hermes-wings";
pub const LOG_FILE_NAME: &str = "desktop.log";
pub const KEYCHAIN_SERVICE_NAME: &str = wings_protocol::credentials::KEYCHAIN_SERVICE;
/// Size bound for `desktop.log`; at this size it rotates.
pub const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
/// Rotated backups kept: `desktop.log.1` .. `desktop.log.3`.
pub const LOG_BACKUP_COUNT: u32 = 3;
/// Past this size a runaway log and its backups are deleted instead of rotated.
pub const DISCARD_LOG_BYTES: u64 = MAX_LOG_BYTES * 4;
/// The single `hermes-wings` config directory for state, credentials, and `desktop.log`.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        config_dir_with(cfg!(target_os = "macos"), |name| std::env::var_os(name))
    }
    #[cfg(windows)]
    {
        windows_config_dir_with(std::env::var_os("APPDATA").as_deref(), dirs::config_dir)
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        validate_config_root(dirs::config_dir().as_deref().map(Path::as_os_str), false)
            .map(|p| p.join(CONFIG_FOLDER_NAME))
    }
}
#[cfg(any(not(unix), test))]
fn has_parent_dir_component(path: &Path, windows: bool) -> bool {
    use std::path::Component;
    let b = path.as_os_str().as_encoded_bytes();
    path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || (windows && matches!(c, Component::Normal(s) if s == ".."))
    }) || (windows && b.split(|&x| matches!(x, b'/' | b'\\')).any(|s| s == b".."))
}
#[cfg(any(not(unix), test))]
fn is_unc_or_device_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    if let Some(Component::Prefix(p)) = path.components().next() {
        return !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
    }
    let b = path.as_os_str().as_encoded_bytes();
    let vdisk = b.starts_with(br"\\?\")
        && b.get(4).is_some_and(u8::is_ascii_alphabetic)
        && b.get(5) == Some(&b':');
    matches!(b, [b'\\' | b'/', b'\\' | b'/', ..]) && !vdisk
}
#[cfg(any(not(unix), test))]
fn validate_config_root(raw: Option<&std::ffi::OsStr>, windows: bool) -> Option<PathBuf> {
    let p = PathBuf::from(raw.filter(|v| !v.is_empty())?);
    (p.is_absolute()
        && !has_parent_dir_component(&p, windows)
        && (!windows || !is_unc_or_device_path(&p)))
    .then_some(p)
}
#[cfg(any(windows, test))]
fn windows_config_dir_with(
    appdata: Option<&std::ffi::OsStr>,
    fallback: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = validate_config_root(appdata, cfg!(windows)) {
        return Some(dir.join(CONFIG_FOLDER_NAME));
    }
    let dir = fallback();
    validate_config_root(dir.as_deref().map(Path::as_os_str), cfg!(windows))
        .map(|p| p.join(CONFIG_FOLDER_NAME))
}
/// Resolve the Unix `hermes-wings` config directory from an injected env lookup.
/// Empty, relative, or parent-traversing values are rejected instead of falling
/// back to `getpwuid` (`~`) or returning a CWD-relative path.
#[cfg(unix)]
fn config_dir_with(
    macos: bool,
    get_var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    use std::path::Component;
    let abs = |name: &str| {
        get_var(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && !p.components().any(|c| c == Component::ParentDir))
    };
    if !macos && let Some(xdg) = abs("XDG_CONFIG_HOME") {
        return Some(xdg.join(CONFIG_FOLDER_NAME));
    }
    let home = abs("HOME")?;
    let base = if macos {
        home.join("Library/Application Support")
    } else {
        home.join(".config")
    };
    Some(base.join(CONFIG_FOLDER_NAME))
}
/// The directory that holds `desktop.log` and is revealed by "Open logs".
pub fn log_dir() -> Option<PathBuf> {
    config_dir()
}
pub fn log_path_in(dir: &Path) -> PathBuf {
    dir.join(LOG_FILE_NAME)
}
pub fn rotated_log_path_in(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("{LOG_FILE_NAME}.{n}"))
}
/// `O_NOFOLLOW | O_NONBLOCK` for `custom_flags` (without `libc`); `0` on unlisted Unix targets.
#[cfg(target_os = "macos")]
pub(crate) const OPEN_NOFOLLOW_NONBLOCK: i32 = 0x0100 | 0x0004;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    )
))]
pub(crate) const OPEN_NOFOLLOW_NONBLOCK: i32 = 0o100000 | 0o4000;
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "s390x"
    )
))]
pub(crate) const OPEN_NOFOLLOW_NONBLOCK: i32 = 0o400000 | 0o4000;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(
                target_arch = "aarch64",
                target_arch = "arm",
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "loongarch64",
                target_arch = "s390x"
            )
        )
    ))
))]
pub(crate) const OPEN_NOFOLLOW_NONBLOCK: i32 = 0;
/// Maximum retries if `desktop.log` is rotated or unlinked between `create_new` and `open`.
const LOG_OPEN_ATTEMPTS: usize = 4;
/// Maximum byte length of a single line written to `desktop.log` (excluding the trailing `'\n'`).
const MAX_LOG_LINE_BYTES: usize = 8 * 1024;
/// Reject a symlinked or non-directory final path component.
fn is_real_dir_meta(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_dir()
}
fn inv_input(msg: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, msg)
}
/// Create `dir` (and missing parents) owner-only, refusing a symlinked or non-directory
/// target. Existing real folders keep their permissions.
pub(crate) fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    let normalized = dir.components().as_path();
    match std::fs::symlink_metadata(normalized) {
        Ok(meta) if is_real_dir_meta(&meta) => return Ok(()),
        Ok(_) => return Err(inv_input("directory path is not a regular directory")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(normalized)?;
    let meta = std::fs::symlink_metadata(normalized)?;
    if !is_real_dir_meta(&meta) {
        return Err(inv_input("directory path is not a regular directory"));
    }
    Ok(())
}
/// Read a regular file at `path` up to `max_bytes` without following symlinks or FIFOs.
pub(crate) fn read_regular_limited(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{ErrorKind, Read};
    let not_reg = || inv_input("path is not a regular file");
    let too_big = || std::io::Error::new(ErrorKind::InvalidData, "file exceeds size limit");
    if is_invalid_file_tail(path) {
        return Err(not_reg());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        verify_real_parent(parent)?;
    }
    let before = std::fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(not_reg());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(OPEN_NOFOLLOW_NONBLOCK);
    }
    let file = opts.open(path)?;
    let opened = file.metadata()?;
    if !opened.file_type().is_file() {
        return Err(not_reg());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev() || opened.ino() != before.ino() {
            return Err(inv_input("path changed while opening"));
        }
    }
    if opened.len() > max_bytes {
        return Err(too_big());
    }
    let cap = usize::try_from(opened.len()).unwrap_or(0).min(64 * 1024);
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(too_big());
    }
    Ok(buf)
}
/// Reject empty paths, embedded NULs, trailing `/` or `\` separators, trailing `/.`
/// or `\.` aliases, and paths without a final file name (such as `/`, `.`, or `..`).
pub(crate) fn is_invalid_file_tail(path: &Path) -> bool {
    let raw = path.as_os_str().as_encoded_bytes();
    raw.is_empty()
        || raw.contains(&b'\0')
        || matches!(raw.last(), Some(b'/' | b'\\'))
        || raw.ends_with(b"/.")
        || raw.ends_with(b"\\.")
        || path.file_name().is_none()
}
/// Verify that `parent` (normalized to strip trailing separators) is a real directory.
pub(crate) fn verify_real_parent(parent: &Path) -> std::io::Result<()> {
    let normalized = parent.components().as_path();
    if !is_real_dir_meta(&std::fs::symlink_metadata(normalized)?) {
        return Err(inv_input("parent directory is not a regular directory"));
    }
    Ok(())
}
/// Verify that `path` is absent or a regular file (never a symlink, FIFO, or directory).
fn verify_regular_or_absent(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err(inv_input("destination is not a regular file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}
/// Re-verify `parent` and `path` immediately before renaming `tmp` into place, cleaning up
/// `tmp` on any verification or rename failure.
fn rename_verified(tmp: &Path, path: &Path, parent: Option<&Path>) -> std::io::Result<()> {
    let res = (|| {
        if let Some(parent) = parent {
            verify_real_parent(parent)?;
        }
        verify_regular_or_absent(path)?;
        std::fs::rename(tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    res
}
/// Atomically write `data` to `path` via a unique owner-only (`0o600`) sibling file,
/// never following a symlink at the temp path or destination. Missing parent folders
/// are created owner-only (`0o700`); existing folders keep their permissions.
pub(crate) fn atomic_write_0600(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if is_invalid_file_tail(path) {
        return Err(inv_input("destination path is invalid"));
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        ensure_dir(parent)?;
    }
    verify_regular_or_absent(path)?;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let tmp = PathBuf::from(tmp);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(OPEN_NOFOLLOW_NONBLOCK);
    }
    let mut file = opts.open(&tmp)?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    rename_verified(&tmp, path, parent)
}
/// Bound `desktop.log` before an append; stages live first so backups survive rename errors.
fn rotate_if_needed(dir: &Path, path: &Path, mv: impl Fn(&Path, &Path) -> std::io::Result<()>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !meta.file_type().is_file() || meta.len() < MAX_LOG_BYTES {
        return;
    }
    let rot = |n| rotated_log_path_in(dir, n);
    if meta.len() > DISCARD_LOG_BYTES {
        if std::fs::remove_file(path).is_ok() {
            (1..=LOG_BACKUP_COUNT).for_each(|n| drop(std::fs::remove_file(rot(n))));
        }
        return;
    }
    let id = uuid::Uuid::new_v4().simple();
    let staged = dir.join(format!("{LOG_FILE_NAME}.{id}.rot"));
    if mv(path, &staged).is_err() {
        return;
    }
    let _ = std::fs::remove_file(rot(LOG_BACKUP_COUNT));
    for n in (1..LOG_BACKUP_COUNT).rev() {
        let dst = rot(n + 1);
        if mv(&rot(n), &dst).is_ok() {
            set_owner_only(&dst);
        }
    }
    let first = rot(1);
    if mv(&staged, &first).is_ok() {
        set_owner_only(&first);
    } else {
        let _ = mv(&staged, path);
    }
}
#[cfg(unix)]
fn set_owner_only(path: &Path) {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let Ok(before) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !before.file_type().is_file() || before.permissions().mode() & 0o7777 == 0o600 {
        return;
    }
    if let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_NOFOLLOW_NONBLOCK)
        .open(path)
        && let Ok(opened) = file.metadata()
        && opened.file_type().is_file()
        && opened.dev() == before.dev()
        && opened.ino() == before.ino()
        && opened.permissions().mode() & 0o7777 != 0o600
    {
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
}
#[cfg(not(unix))]
fn set_owner_only(_path: &Path) {}
/// Open (or create `0o600`) `desktop.log` for append without following symlinks or FIFOs.
fn open_log_file(path: &Path) -> std::io::Result<std::fs::File> {
    for _ in 0..LOG_OPEN_ATTEMPTS {
        let mut create = OpenOptions::new();
        create.append(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Applied by open(2) itself, so a new file is never visible with a wider mode;
            // O_CREAT | O_EXCL also never follows a live or dangling symlink.
            create.mode(0o600);
        }
        match create.open(path) {
            Ok(file) => return Ok(file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let before = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !before.file_type().is_file() {
            return Err(inv_input("desktop.log is not a regular file"));
        }
        let mut opts = OpenOptions::new();
        opts.append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(OPEN_NOFOLLOW_NONBLOCK);
        }
        let file = match opts.open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let opened = file.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if !opened.file_type().is_file()
                || opened.dev() != before.dev()
                || opened.ino() != before.ino()
            {
                continue;
            }
            // A file left by an older build (or created under another umask) is narrowed
            // before anything is written to it.
            if opened.permissions().mode() & 0o7777 != 0o600 {
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
        }
        #[cfg(not(unix))]
        if !opened.file_type().is_file() {
            return Err(inv_input("desktop.log is not a regular file"));
        }
        return Ok(file);
    }
    Err(std::io::Error::other("desktop.log changed while opening"))
}
/// Flatten `line` to one `\n`-terminated record `<= MAX_LOG_LINE_BYTES`, replacing controls.
fn sanitize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len().min(MAX_LOG_LINE_BYTES) + 1);
    for ch in line.chars() {
        let bad = ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}');
        let mapped = if bad { ' ' } else { ch };
        if out.len() + mapped.len_utf8() > MAX_LOG_LINE_BYTES {
            break;
        }
        out.push(mapped);
    }
    out.push('\n');
    out
}
/// Append a single log line to `desktop.log` inside `dir`, creating `dir` if needed.
pub fn append_line_in(dir: &Path, line: &str) -> std::io::Result<PathBuf> {
    use std::sync::{Mutex, OnceLock};
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let payload = sanitize_line(line);
    let _guard = LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    ensure_dir(dir)?;
    let path = log_path_in(dir);
    rotate_if_needed(dir, &path, |a, b| std::fs::rename(a, b));
    open_log_file(&path)?.write_all(payload.as_bytes())?;
    Ok(path)
}
/// Write a startup log entry into `dir/desktop.log`.
pub fn record_startup_in(dir: &Path) -> std::io::Result<PathBuf> {
    let (v, os) = (env!("CARGO_PKG_VERSION"), std::env::consts::OS);
    append_line_in(dir, &format!("[hermes] desktop started (v{v}, {os})"))
}
const CONNECTING_PREFIX: &str = "[gateway] connecting";
const CONNECTED_LINE: &str = "[gateway] connected";
const DISCONNECTED_PREFIX: &str = "[gateway] disconnected";
const CLOSE_CODE_PREFIX: &str = "Gateway closed the connection (code ";
/// Written in place of a reason that is not one of the transport's own static strings.
pub const WITHHELD_REASON: &str = "reason not recorded";
/// Static reasons emitted by transport, broker, and connect UI (no URLs/tokens/text).
const STATIC_REASONS: &[&str] = &[
    "Connecting to Hermes gateway",
    "Disconnected",
    "Gateway connection ended without a close frame",
    "Gateway connection reset by peer",
    "Gateway network connection interrupted",
    "Cannot reach the gateway; check the address and port",
    "The gateway is temporarily unavailable. Try reconnecting shortly.",
    "Gateway connection timed out",
    "Timed out initializing the gateway",
    "Gateway write timed out",
    "Gateway stopped responding",
    "Invalid gateway UTF-8",
    "Gateway WebSocket protocol error",
    "Gateway socket I/O error",
    "Gateway TLS error",
    "Gateway frame exceeds the size limit",
    "Gateway closed the connection",
    "Gateway write buffer full",
    "Gateway WebSocket error",
    "Could not start network runtime",
    "Could not start local service broker",
    "Unexpected raw WebSocket frame",
    "Invalid gateway JSON",
    "Not a Hermes JSON-RPC connection",
    "Invalid gateway JSON-RPC envelope",
    "This endpoint is not a canonical Hermes gateway",
    "Invalid client.hello response",
    "Gateway rejected the client handshake",
    "Invalid gateway URL",
    "Use a gateway URL without credentials or fragments",
    "Use HTTPS or WSS for a remote gateway",
    "Use an HTTP(S) or WS(S) gateway URL",
    "Invalid gateway scheme",
    "Invalid gateway query",
    "Use one gateway ticket or a separate session token",
    "Cannot initialize HTTPS",
    "Cannot reach gateway for sign-in",
    "Your sign-in expired or was declined. Sign in again.",
    "Too many connections. Wait a moment, then reconnect.",
    "The gateway couldn't open chat. Check the address and reconnect.",
    "Invalid gateway ticket response",
    "Missing or invalid gateway ticket",
    "Sign in again to connect",
    "Invalid gateway ticket",
    "Missing gateway port",
    "Missing gateway host",
    "Gateway address lookup or connection failed",
    "Gateway denied access; check the token or obtain a fresh ticket",
    "WebSocket upgrade refused; check the gateway URL",
    "Secure connection failed; check the gateway and TLS certificate",
    "Gateway WebSocket handshake failed",
    "Gateway did not negotiate hermes-gateway-v1",
    "Transport unavailable. Restart Hermes.",
    "The connection closed before your response was sent.",
    "Reconnecting to Hermes…",
    "Disconnected from gateway.",
    "Could not reach the gateway.",
    "This server requires an access token.",
    "Gateway probe did not complete.",
    "Could not start gateway probe worker.",
    "Could not start browser sign-in worker.",
    "Enter a valid http(s) gateway URL.",
    "Use HTTPS for remote gateways (HTTP is only supported on loopback).",
    "Could not initialize HTTP client.",
    "Gateway returned invalid status JSON.",
    "Request timed out.",
    "The server address is missing or invalid. Extract the entire package.",
    "Sign-in did not match this server.",
    "The server did not return one account.",
    "Could not open the system browser for sign-in.",
    "Sign-in canceled.",
    "Could not initialize HTTPS for sign-in.",
    "Cannot open a loopback port for browser sign-in.",
    "Cannot configure the sign-in listener.",
    "Cannot determine the sign-in port.",
    "This server did not confirm your Nous account. Please sign in again.",
    "This gateway does not require browser sign-in. Use its normal connection method.",
    "This gateway does not advertise native_pkce. Cookie-only sign-in is not supported.",
    "This gateway has no interactive sign-in provider.",
    "Nous sign-in is not available on this server. Choose Other connections.",
    "Secure randomness unavailable for sign-in.",
    "Cannot accept browser sign-in callback.",
    "Cannot read browser sign-in callback.",
    "Browser sign-in timed out. Start sign-in again.",
    "Browser sign-in was canceled.",
    "The browser did not return a valid authorization code.",
    "Enter a session token for this server, without spaces.",
    "The server denied access. Check its session token.",
    "The server did not return a valid gateway status.",
    "Could not open Hermes chat. Check the server and session token.",
    "The server did not respond in time. Check the port and retry.",
    "Connection cancelled.",
    "This server requires sign-in, not a session token.",
];
/// `Gateway closed the connection (code N)` with a numeric WebSocket close code.
fn is_close_code_reason(reason: &str) -> bool {
    let ok = |c: &str| {
        !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()) && c.parse::<u16>().is_ok()
    };
    reason
        .strip_prefix(CLOSE_CODE_PREFIX)
        .and_then(|r| r.strip_suffix(')'))
        .is_some_and(ok)
}
fn safe_reason(reason: &str) -> &str {
    let r = reason.trim();
    let proxy = wings_protocol::net_proxy::MESSAGES.contains(&r);
    if proxy || STATIC_REASONS.contains(&r) || is_close_code_reason(r) {
        r
    } else {
        WITHHELD_REASON
    }
}
/// The on-disk form of a `[gateway] …` connection line, or `None` for any other line.
/// Only the event kind, the transport's static reason strings and numeric close codes survive.
pub fn connection_line_for_disk(line: &str) -> Option<String> {
    let line = line.trim();
    if line == CONNECTED_LINE {
        return Some(CONNECTED_LINE.to_owned());
    }
    for prefix in [CONNECTING_PREFIX, DISCONNECTED_PREFIX] {
        if let Some(rest) = line.strip_prefix(prefix) {
            let detail = match rest.strip_prefix(':') {
                Some(detail) => detail.trim(),
                None if rest.is_empty() => "",
                None => continue,
            };
            return Some(if detail.is_empty() {
                prefix.to_owned()
            } else {
                format!("{prefix}: {}", safe_reason(detail))
            });
        }
    }
    None
}
/// Append one connection line to `dir/desktop.log` in its on-disk form. Lines that are not
/// connection events are dropped, never written raw.
pub fn append_connection_line_in(dir: &Path, line: &str) -> std::io::Result<Option<PathBuf>> {
    match connection_line_for_disk(line) {
        Some(safe) => append_line_in(dir, &safe).map(Some),
        None => Ok(None),
    }
}
#[cfg(test)]
mod tests;
#[cfg(test)]
mod atomic_write_tests {
    use super::*;
    use std::{fs, io::ErrorKind};
    fn fresh(tag: &str) -> PathBuf {
        let id = uuid::Uuid::new_v4().simple();
        let d = std::env::temp_dir().join(format!("wings-aw-{tag}-{id}"));
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn has_tmp(dir: &Path) -> bool {
        let ends = |e: std::io::Result<fs::DirEntry>| {
            e.unwrap().file_name().as_encoded_bytes().ends_with(b".tmp")
        };
        fs::read_dir(dir).unwrap().any(ends)
    }
    fn assert_inv(res: std::io::Result<()>, label: &str) {
        assert_eq!(res.unwrap_err().kind(), ErrorKind::InvalidInput, "{label}");
    }
    #[test]
    fn rejects_trailing_separators_nul_and_dir_targets_without_leaving_tmp() {
        let (root, w) = (fresh("bad"), |p: &Path| atomic_write_0600(p, b"x"));
        for bad in "|/|/tmp/a/|/tmp/a\\|/tmp/a\0b|a/|a\\|\0".split('|') {
            assert_inv(w(Path::new(bad)), bad);
        }
        let dir_target = root.join("existing-dir");
        fs::create_dir(&dir_target).unwrap();
        assert_inv(w(&dir_target), "dir");
        let (f, reg) = (root.join("file"), root.join("state.json"));
        let staged = root.join("staged.tmp");
        for s in ["/", "\\"] {
            assert_inv(w(&PathBuf::from(format!("{}{s}", f.display()))), s);
        }
        assert!(!f.exists() && !has_tmp(&root));
        atomic_write_0600(&reg, b"one").unwrap();
        atomic_write_0600(&reg, b"two").unwrap();
        assert!(fs::read(&reg).unwrap() == b"two" && !has_tmp(&root));
        fs::write(&staged, b"tmp").unwrap();
        assert_inv(rename_verified(&staged, &dir_target, Some(&root)), "dir");
        assert!(!staged.exists());
        let _ = fs::remove_dir_all(root);
    }
    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_fifos_and_non_utf8_trailing_sep_and_cleans_tmp() {
        use std::ffi::OsStr;
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let root = fresh("unix");
        let victim = root.join("victim.txt");
        fs::write(&victim, b"keep").unwrap();
        let (live, missing, dang) = (root.join("live"), root.join("missing"), root.join("dang"));
        symlink(&victim, &live).unwrap();
        symlink(&missing, &dang).unwrap();
        for p in [&live, &dang] {
            assert_inv(atomic_write_0600(p, b"bad"), "symlink");
        }
        assert!(fs::read(&victim).unwrap() == b"keep" && !missing.exists() && !has_tmp(&root));
        let fifo = root.join("pipe.json");
        let mk = std::process::Command::new("mkfifo").arg(&fifo).status();
        if mk.is_ok_and(|s| s.success()) {
            assert_inv(atomic_write_0600(&fifo, b"bad"), "fifo");
            assert!(!has_tmp(&root));
        }
        let (real_dir, link_dir) = (root.join("real"), root.join("link-dir"));
        fs::create_dir(&real_dir).unwrap();
        symlink(&real_dir, &link_dir).unwrap();
        let mut link_slash = link_dir.as_os_str().to_os_string();
        link_slash.push("/");
        let (staged, dst) = (root.join("staged.tmp"), link_dir.join("out.json"));
        fs::write(&staged, b"tmp").unwrap();
        assert_inv(
            rename_verified(&staged, &dst, Some(Path::new(&link_slash))),
            "link",
        );
        assert!(!staged.exists() && !real_dir.join("out.json").exists());
        fs::write(&staged, b"tmp").unwrap();
        assert_inv(rename_verified(&staged, &live, Some(&root)), "link target");
        assert!(!staged.exists() && fs::read(&victim).unwrap() == b"keep");
        for bad in [b"raw_\xff/".as_slice(), b"raw_\xff\\", b"raw_\xff\0x"] {
            assert_inv(
                atomic_write_0600(&root.join(OsStr::from_bytes(bad)), b"x"),
                "raw",
            );
        }
        #[cfg(target_os = "linux")]
        {
            let p = root.join(OsStr::from_bytes(b"state_\xff.json"));
            atomic_write_0600(&p, b"ok").unwrap();
            assert_eq!(fs::read(&p).unwrap(), b"ok");
        }
        let _ = fs::remove_dir_all(root);
    }
    #[cfg(unix)]
    #[test]
    fn config_dir_with_rejects_parent_dir() {
        use std::ffi::OsString;
        let cfg = |m, x: Option<&str>, h: Option<&str>| {
            config_dir_with(m, |k| match k {
                "XDG_CONFIG_HOME" => x.map(OsString::from),
                "HOME" => h.map(OsString::from),
                _ => None,
            })
        };
        let fb = Some(PathBuf::from("/tmp/h/.config/hermes-wings"));
        assert_eq!(cfg(false, Some("/tmp/../x"), Some("/tmp/h")), fb);
        assert_eq!(cfg(false, None, Some("/tmp/a/../b")), None);
        assert_eq!(cfg(true, None, Some("/tmp/..")), None);
    }
    #[test]
    fn windows_config_dir_prefers_valid_appdata_and_falls_back() {
        use std::ffi::OsStr;
        let w = cfg!(windows);
        let root = ["/tmp/app", r"C:\app"][w as usize];
        let fb = ["/tmp/fb", r"C:\fb"][w as usize];
        let trav = ["/tmp/a/../b", r"C:\a\..\b"][w as usize];
        let (mut called, want) = (false, Some(PathBuf::from(fb).join(CONFIG_FOLDER_NAME)));
        let got = windows_config_dir_with(Some(OsStr::new(root)), || {
            called = true;
            Some(fb.into())
        });
        assert!(!called && got == Some(PathBuf::from(root).join(CONFIG_FOLDER_NAME)));
        let run = |a: Option<&str>| windows_config_dir_with(a.map(OsStr::new), || Some(fb.into()));
        for bad in [None, Some(""), Some("rel/dir"), Some(trav)] {
            assert_eq!(run(bad), want, "appdata={bad:?}");
        }
        for bad_fb in [None, Some("rel"), Some(trav)] {
            assert!(windows_config_dir_with(None, || bad_fb.map(Into::into)).is_none());
        }
        for t in [r"\\?\C:\a\..\b", r"\\?\C:\a/../b", r"\\?\C:\a/..\b"] {
            assert!(has_parent_dir_component(Path::new(t), true), "{t:?}");
        }
        assert!(!has_parent_dir_component(Path::new(r"\\?\C:\a\x..y"), true));
        let uncs = r"\\s\sh|//s/sh|\/s\sh|\\?\UNC\s\sh|\\.\pipe\x|//?/C:/a";
        for unc in uncs.split('|') {
            assert!(is_unc_or_device_path(Path::new(unc)), "{unc:?}");
        }
        for ok in [r"C:\app", r"\\?\C:\app"] {
            assert!(!is_unc_or_device_path(Path::new(ok)), "{ok:?}");
        }
        assert!(validate_config_root(Some(OsStr::new("//s/sh")), true).is_none());
        #[cfg(windows)]
        for bad in r"\\?\C:\a/../b|C:rel|\root-rel|\\s\sh|\\?\UNC\s\sh|\\.\C:\a".split('|') {
            assert_eq!(run(Some(bad)), want, "appdata={bad:?}");
        }
    }
    #[test]
    fn rotation_preserves_backups_on_rename_error_and_serializes_threads() {
        let dir = fresh("rot-err");
        let (path, rot) = (log_path_in(&dir), |n| rotated_log_path_in(&dir, n));
        let f = fs::File::create(&path).unwrap();
        f.set_len(MAX_LOG_BYTES).unwrap();
        drop(f);
        for n in 1..=LOG_BACKUP_COUNT {
            fs::write(rot(n), format!("b{n}")).unwrap();
        }
        let busy = || std::io::Error::new(ErrorKind::PermissionDenied, "busy");
        rotate_if_needed(&dir, &path, |s, d| {
            if s == path {
                Err(busy())
            } else {
                fs::rename(s, d)
            }
        });
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_LOG_BYTES);
        for n in 1..=LOG_BACKUP_COUNT {
            assert_eq!(fs::read_to_string(rot(n)).unwrap(), format!("b{n}"));
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        std::thread::scope(|s| {
            for i in 0..4 {
                let d = &dir;
                s.spawn(move || append_line_in(d, &format!("line-{i}")).unwrap());
            }
        });
        assert_eq!(fs::metadata(rot(1)).unwrap().len(), MAX_LOG_BYTES);
        assert_eq!(fs::read_to_string(rot(2)).unwrap(), "b1");
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 4);
        let _ = fs::remove_dir_all(dir);
    }
}
