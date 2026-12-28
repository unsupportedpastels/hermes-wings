//! Hardened local external-terminal launcher for resuming a Hermes session.
//!
//! Validation runs before [`crate::real_web_view_denied`] so tests verify that
//! malformed inputs fail prior to the isolation guard and valid inputs stop
//! before touching the filesystem or spawning a process.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(any(target_os = "macos", windows, all(unix, test)))]
use std::time::Duration;

const MAX_SESSION_ID_BYTES: usize = 256;
const MAX_PROFILE_ID_BYTES: usize = 64;
#[cfg(any(target_os = "macos", windows, all(unix, test)))]
const SCRIPT_SUBDIR: &str = "open-in-terminal";
#[cfg(any(target_os = "macos", windows, all(unix, test)))]
const SCRIPT_PREFIX: &str = "hermes-";
#[cfg(any(target_os = "macos", windows, all(unix, test)))]
const SCRIPT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(any(target_os = "macos", windows, all(unix, test)))]
const SCRIPT_CREATE_ATTEMPTS: usize = 8;

/// Ordered Linux terminal emulators searched on absolute `PATH` entries.
#[cfg(any(unix, test))]
const LINUX_TERMINALS: &[(&str, Option<&str>)] = &[
    ("x-terminal-emulator", Some("-e")),
    ("gnome-terminal", Some("--")),
    ("konsole", Some("-e")),
    ("xfce4-terminal", Some("-x")),
    ("tilix", Some("-e")),
    ("kitty", None),
    ("foot", None),
    ("xterm", Some("-e")),
];

/// Request parameters for resuming a local session inside an external terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenInTerminalRequest {
    pub session_id: String,
    pub profile: Option<String>,
    pub cwd: Option<String>,
}

/// Errors returned while validating or launching an external terminal session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTerminalError {
    Denied,
    InvalidSessionId,
    InvalidCwd,
    HermesNotFound,
    NoTerminalEmulator,
    ScriptWrite(String),
    Spawn(String),
}

impl fmt::Display for OpenTerminalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("external terminal launch disabled in test"),
            Self::InvalidSessionId => f.write_str("invalid session identifier"),
            Self::InvalidCwd => f.write_str("invalid working directory"),
            Self::HermesNotFound => f.write_str("Hermes is not installed yet"),
            Self::NoTerminalEmulator => f.write_str("no supported terminal emulator was found"),
            Self::ScriptWrite(msg) => write!(f, "failed to prepare launch script: {msg}"),
            Self::Spawn(msg) => write!(f, "failed to launch external terminal: {msg}"),
        }
    }
}

impl std::error::Error for OpenTerminalError {}

const fn is_disallowed_control(ch: char) -> bool {
    matches!(ch as u32, 0x00..=0x1F | 0x7F..=0x9F)
}

/// Validates and trims `raw` as a strict session identifier (`[A-Za-z0-9._:-]+`,
/// length `1..=256`, no leading `-`, no C0/C1 control characters).
pub fn validate_session_id(raw: &str) -> Result<String, OpenTerminalError> {
    if raw.chars().any(is_disallowed_control) {
        return Err(OpenTerminalError::InvalidSessionId);
    }
    let trimmed = raw.trim();
    let valid_chars = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if trimmed.is_empty()
        || trimmed.len() > MAX_SESSION_ID_BYTES
        || trimmed.starts_with('-')
        || !valid_chars
    {
        return Err(OpenTerminalError::InvalidSessionId);
    }
    Ok(trimmed.to_owned())
}

/// Normalizes and validates `profile` against `^[a-z0-9][a-z0-9_-]{0,63}$`.
///
/// Returns `None` when absent or rejected so untrusted profile values are omitted.
pub fn backend_profile_arg(profile: Option<&str>) -> Option<String> {
    let raw = profile?;
    if raw.chars().any(is_disallowed_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROFILE_ID_BYTES {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let valid_head = matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9');
    let valid_tail = bytes[1..]
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    (valid_head && valid_tail).then_some(lower)
}

/// Builds the exact `hermes` argv for resuming `session_id` in the TUI.
pub fn tui_resume_args(
    session_id: &str,
    profile: Option<&str>,
) -> Result<Vec<String>, OpenTerminalError> {
    let sid = validate_session_id(session_id)?;
    let mut args = Vec::with_capacity(5);
    if let Some(name) = backend_profile_arg(profile) {
        args.push("--profile".to_owned());
        args.push(name);
    }
    args.push("--tui".to_owned());
    args.push("--resume".to_owned());
    args.push(sid);
    Ok(args)
}

fn canonical_existing_dir(path: &Path) -> Result<PathBuf, OpenTerminalError> {
    if !path.is_absolute()
        || path
            .to_str()
            .is_none_or(|s| s.chars().any(is_disallowed_control))
    {
        return Err(OpenTerminalError::InvalidCwd);
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| OpenTerminalError::InvalidCwd)?;
    if !canonical.is_absolute()
        || !canonical.is_dir()
        || canonical
            .to_str()
            .is_none_or(|s| s.chars().any(is_disallowed_control))
    {
        return Err(OpenTerminalError::InvalidCwd);
    }
    Ok(canonical)
}

/// Validates and canonicalizes an optional working directory, falling back to `home`
/// when `raw` is absent or whitespace-only. Never falls back to `/`.
pub(crate) fn validate_terminal_cwd_with_home(
    raw: Option<&str>,
    home: Option<PathBuf>,
) -> Result<PathBuf, OpenTerminalError> {
    if let Some(value) = raw {
        if value.chars().any(is_disallowed_control) {
            return Err(OpenTerminalError::InvalidCwd);
        }
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return canonical_existing_dir(Path::new(trimmed));
        }
    }
    let fallback = home.ok_or(OpenTerminalError::InvalidCwd)?;
    canonical_existing_dir(&fallback)
}

/// Validates and canonicalizes an optional working directory, falling back to the
/// user's home directory when absent.
pub fn validate_terminal_cwd(raw: Option<&str>) -> Result<PathBuf, OpenTerminalError> {
    validate_terminal_cwd_with_home(raw, dirs::home_dir())
}

/// Returns `true` when `raw` is a clean `http(s)` / `ws(s)` URL targeting loopback.
pub fn is_local_gateway_url(raw: &str) -> bool {
    if raw.chars().any(is_disallowed_control) {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(host)) => host
            .strip_suffix('.')
            .unwrap_or(host)
            .eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.metadata().is_ok_and(|meta| meta.is_file())
}

fn find_executable_in(path_env: &OsStr, name: &str) -> Option<PathBuf> {
    if path_env.is_empty() {
        return None;
    }
    std::env::split_paths(path_env)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
}

/// Resolves the local `hermes` CLI binary from absolute directories in `path_env`.
pub fn resolve_hermes_binary(path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path_env = path_env?;
    #[cfg(windows)]
    const NAMES: &[&str] = &["hermes.exe", "hermes.cmd", "hermes"];
    #[cfg(not(windows))]
    const NAMES: &[&str] = &["hermes"];
    NAMES
        .iter()
        .find_map(|name| find_executable_in(path_env, name))
}

/// Resolves the first available Linux terminal emulator and its optional exec flag
/// from absolute directories in `path_env`.
pub fn resolve_linux_terminal(path_env: Option<&OsStr>) -> Option<(PathBuf, Option<&'static str>)> {
    #[cfg(any(unix, test))]
    {
        let path_env = path_env?;
        LINUX_TERMINALS
            .iter()
            .find_map(|&(name, flag)| find_executable_in(path_env, name).map(|bin| (bin, flag)))
    }
    #[cfg(not(any(unix, test)))]
    {
        let _ = path_env;
        None
    }
}

/// Builds a direct-argv Linux terminal command (no shell, no temporary script).
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(crate) fn build_linux_command(
    term: &Path,
    flag: Option<&str>,
    hermes_bin: &Path,
    args: &[String],
    cwd: &Path,
) -> Command {
    let mut cmd = Command::new(term);
    if let Some(exec_flag) = flag {
        cmd.arg(exec_flag);
    }
    cmd.arg(hermes_bin)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(any(target_os = "macos", windows, test))]
fn path_to_clean_str(path: &Path) -> Result<&str, OpenTerminalError> {
    let text = path
        .to_str()
        .ok_or_else(|| OpenTerminalError::ScriptWrite("path is not valid UTF-8".into()))?;
    if text.chars().any(is_disallowed_control) {
        return Err(OpenTerminalError::ScriptWrite(
            "path contains disallowed control characters".into(),
        ));
    }
    Ok(text)
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn posix_single_quote(value: &str) -> Result<String, OpenTerminalError> {
    if value.contains('\0') {
        return Err(OpenTerminalError::ScriptWrite(
            "argument contains NUL byte".into(),
        ));
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    Ok(out)
}

/// Builds a minimal macOS `.command` launcher script without exporting `PATH` or tokens.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn build_macos_command_script(
    hermes_bin: &Path,
    args: &[String],
    cwd: &Path,
) -> Result<String, OpenTerminalError> {
    let cwd_q = posix_single_quote(path_to_clean_str(cwd)?)?;
    let bin_q = posix_single_quote(path_to_clean_str(hermes_bin)?)?;
    let mut quoted_args = String::new();
    for arg in args {
        if arg.chars().any(is_disallowed_control) {
            return Err(OpenTerminalError::ScriptWrite(
                "argument contains disallowed control characters".into(),
            ));
        }
        quoted_args.push(' ');
        quoted_args.push_str(&posix_single_quote(arg)?);
    }
    Ok(format!(
        "#!/bin/sh\nset -e\ncd {cwd_q} || exit 1\nexec {bin_q}{quoted_args}\n"
    ))
}

/// Builds `/usr/bin/open <script>` without `-a` so LaunchServices selects the user's handler.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn build_macos_open_command(script_path: &Path) -> Result<Command, OpenTerminalError> {
    let clean = path_to_clean_str(script_path)?;
    if !script_path.is_absolute() {
        return Err(OpenTerminalError::ScriptWrite(
            "script path must be absolute".into(),
        ));
    }
    let mut cmd = Command::new("/usr/bin/open");
    cmd.arg(clean)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(cmd)
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn ensure_private_unix_dir(dir: &Path) -> Result<(), OpenTerminalError> {
    use std::fs::{self, DirBuilder, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    if !dir.is_absolute() {
        return Err(OpenTerminalError::ScriptWrite(
            "script directory must be absolute".into(),
        ));
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(OpenTerminalError::ScriptWrite(
                    "script directory is not a regular directory".into(),
                ));
            }
            fs::set_permissions(dir, Permissions::from_mode(0o700))
                .map_err(|err| OpenTerminalError::ScriptWrite(err.to_string()))?;
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder
                .create(dir)
                .map_err(|e| OpenTerminalError::ScriptWrite(e.to_string()))?;
            let meta = fs::symlink_metadata(dir)
                .map_err(|e| OpenTerminalError::ScriptWrite(e.to_string()))?;
            if !meta.file_type().is_dir() {
                return Err(OpenTerminalError::ScriptWrite(
                    "script directory is not a regular directory".into(),
                ));
            }
        }
        Err(err) => return Err(OpenTerminalError::ScriptWrite(err.to_string())),
    }
    Ok(())
}

#[cfg(any(target_os = "macos", windows, all(unix, test)))]
fn prune_old_scripts(dir: &Path, suffix: &str, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(SCRIPT_PREFIX) || !name_str.ends_with(suffix) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let expired = meta
            .modified()
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age > max_age);
        if expired {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(any(target_os = "macos", windows, all(unix, test)))]
fn unique_script_name(suffix: &str) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("{SCRIPT_PREFIX}{}{suffix}", &raw[..12])
}

/// Writes a `0o700` `.command` script using `O_CREAT | O_EXCL | O_NOFOLLOW`.
#[cfg(any(target_os = "macos", all(unix, test)))]
pub(crate) fn write_macos_command_script_in(
    dir: &Path,
    content: &str,
    max_age: Duration,
) -> Result<PathBuf, OpenTerminalError> {
    use std::fs::{OpenOptions, Permissions};
    use std::io::{ErrorKind, Write};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    ensure_private_unix_dir(dir)?;
    prune_old_scripts(dir, ".command", max_age);
    for _ in 0..SCRIPT_CREATE_ATTEMPTS {
        let candidate = dir.join(unique_script_name(".command"));
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .mode(0o700)
            .custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK);
        match opts.open(&candidate) {
            Ok(mut file) => {
                let meta = file
                    .metadata()
                    .map_err(|err| OpenTerminalError::ScriptWrite(err.to_string()))?;
                if !meta.is_file() {
                    let _ = std::fs::remove_file(&candidate);
                    return Err(OpenTerminalError::ScriptWrite(
                        "script path is not a regular file".into(),
                    ));
                }
                file.set_permissions(Permissions::from_mode(0o700))
                    .and_then(|()| file.write_all(content.as_bytes()))
                    .and_then(|()| file.sync_all())
                    .map_err(|err| {
                        let _ = std::fs::remove_file(&candidate);
                        OpenTerminalError::ScriptWrite(err.to_string())
                    })?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(OpenTerminalError::ScriptWrite(err.to_string())),
        }
    }
    Err(OpenTerminalError::ScriptWrite(
        "could not allocate unique script name".into(),
    ))
}

#[cfg(any(windows, test))]
pub(crate) fn escape_windows_cmd_quoted(value: &str) -> Result<String, OpenTerminalError> {
    if value.chars().any(is_disallowed_control) {
        return Err(OpenTerminalError::ScriptWrite(
            "argument contains disallowed control characters".into(),
        ));
    }
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\"\""),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    Ok(out)
}

/// Builds a Windows `.cmd` launcher script with `DisableDelayedExpansion` and quoting.
#[cfg(any(windows, test))]
pub(crate) fn build_windows_cmd_script(
    hermes_bin: &Path,
    args: &[String],
    cwd: &Path,
) -> Result<String, OpenTerminalError> {
    let cwd_e = escape_windows_cmd_quoted(path_to_clean_str(cwd)?)?;
    let bin_e = escape_windows_cmd_quoted(path_to_clean_str(hermes_bin)?)?;
    let mut arg_line = String::new();
    for arg in args {
        let escaped = escape_windows_cmd_quoted(arg)?;
        arg_line.push_str(" \"");
        arg_line.push_str(&escaped);
        arg_line.push('"');
    }
    Ok(format!(
        "@echo off\r\nsetlocal DisableDelayedExpansion\r\ncd /d \"{cwd_e}\" || exit /b 1\r\n\"{bin_e}\"{arg_line}\r\n"
    ))
}

#[cfg(windows)]
fn write_windows_cmd_script_in(
    dir: &Path,
    content: &str,
    max_age: Duration,
) -> Result<PathBuf, OpenTerminalError> {
    use std::fs::{self, OpenOptions};
    use std::io::{ErrorKind, Write};

    if !dir.is_absolute() {
        return Err(OpenTerminalError::ScriptWrite(
            "script directory must be absolute".into(),
        ));
    }
    if matches!(fs::symlink_metadata(dir), Err(e) if e.kind() == ErrorKind::NotFound) {
        fs::create_dir_all(dir).map_err(|err| OpenTerminalError::ScriptWrite(err.to_string()))?;
    }
    let meta =
        fs::symlink_metadata(dir).map_err(|err| OpenTerminalError::ScriptWrite(err.to_string()))?;
    if !meta.file_type().is_dir() {
        return Err(OpenTerminalError::ScriptWrite(
            "script directory is not a regular directory".into(),
        ));
    }
    prune_old_scripts(dir, ".cmd", max_age);
    for _ in 0..SCRIPT_CREATE_ATTEMPTS {
        let candidate = dir.join(unique_script_name(".cmd"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(content.as_bytes())
                    .and_then(|()| file.sync_all())
                    .map_err(|err| {
                        let _ = fs::remove_file(&candidate);
                        OpenTerminalError::ScriptWrite(err.to_string())
                    })?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(OpenTerminalError::ScriptWrite(err.to_string())),
        }
    }
    Err(OpenTerminalError::ScriptWrite(
        "could not allocate unique script name".into(),
    ))
}

#[cfg(windows)]
fn resolve_windows_cmd_exe() -> Result<PathBuf, OpenTerminalError> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(OpenTerminalError::NoTerminalEmulator)?;
    let cmd = root.join("System32").join("cmd.exe");
    is_executable_file(&cmd)
        .then_some(cmd)
        .ok_or(OpenTerminalError::NoTerminalEmulator)
}

#[cfg(any(unix, windows))]
pub(crate) fn spawn_reaped(mut cmd: Command) -> Result<(), OpenTerminalError> {
    let mut child = cmd
        .spawn()
        .map_err(|err| OpenTerminalError::Spawn(err.to_string()))?;
    // Return once the child process exists; reap its exit status asynchronously so
    // launch failures surface to the caller without blocking until the terminal closes.
    let _ = std::thread::Builder::new()
        .name("wings-open-terminal-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Validates `req` and launches a local external terminal resuming the session.
///
/// All request validation runs before [`crate::real_web_view_denied`] is checked.
pub fn open_session_in_terminal(req: &OpenInTerminalRequest) -> Result<(), OpenTerminalError> {
    let args = tui_resume_args(&req.session_id, req.profile.as_deref())?;
    let cwd = validate_terminal_cwd(req.cwd.as_deref())?;
    if crate::real_web_view_denied() {
        return Err(OpenTerminalError::Denied);
    }
    let path_env = std::env::var_os("PATH");
    let hermes_bin =
        resolve_hermes_binary(path_env.as_deref()).ok_or(OpenTerminalError::HermesNotFound)?;

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let (term, flag) = resolve_linux_terminal(path_env.as_deref())
            .ok_or(OpenTerminalError::NoTerminalEmulator)?;
        let cmd = build_linux_command(&term, flag, &hermes_bin, &args, &cwd);
        spawn_reaped(cmd)
    }
    #[cfg(target_os = "macos")]
    {
        let dir = crate::app_log::config_dir()
            .ok_or_else(|| OpenTerminalError::ScriptWrite("config directory unavailable".into()))?
            .join(SCRIPT_SUBDIR);
        let content = build_macos_command_script(&hermes_bin, &args, &cwd)?;
        let script = write_macos_command_script_in(&dir, &content, SCRIPT_TTL)?;
        let cmd = build_macos_open_command(&script)?;
        spawn_reaped(cmd)
    }
    #[cfg(windows)]
    {
        let dir = crate::app_log::config_dir()
            .ok_or_else(|| OpenTerminalError::ScriptWrite("config directory unavailable".into()))?
            .join(SCRIPT_SUBDIR);
        let content = build_windows_cmd_script(&hermes_bin, &args, &cwd)?;
        let script = write_windows_cmd_script_in(&dir, &content, SCRIPT_TTL)?;
        let cmd_exe = resolve_windows_cmd_exe()?;
        let mut cmd = if let Some(wt) = path_env
            .as_deref()
            .and_then(|p| find_executable_in(p, "wt.exe"))
        {
            let mut c = Command::new(wt);
            c.arg(&cmd_exe).arg("/k").arg(&script);
            c
        } else {
            let mut c = Command::new(&cmd_exe);
            c.args(["/c", "start", ""])
                .arg(&cmd_exe)
                .arg("/k")
                .arg(&script);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        spawn_reaped(cmd)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (args, cwd, hermes_bin);
        Err(OpenTerminalError::NoTerminalEmulator)
    }
}

#[cfg(test)]
#[path = "external_terminal_tests.rs"]
mod tests;
