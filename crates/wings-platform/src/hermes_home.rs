//! Desktop `HERMES_HOME` and `desktop-plugins` root resolution.
//!
//! Mirrors `apps/desktop/electron/data-paths.mjs` and `windows-user-env.ts` so
//! desktop plugins remain app-level (never profile-scoped) across macOS,
//! Windows, and Linux:
//!
//! 1. `HERMES_HOME` (if set and non-empty), normalized via
//!    [`normalize_hermes_home_root`] to strip a trailing `profiles/<name>`.
//! 2. `HERMES_DESKTOP_USER_DATA_DIR` (if set and non-empty) -> `<dir>/hermes-home`.
//! 3. Windows only when `HERMES_HOME` is unset (an explicit empty string opts
//!    out): `HKCU\Environment\HERMES_HOME` via `reg.exe query` (with
//!    `CREATE_NO_WINDOW`) and `%VAR%` expansion.
//! 4. Platform default (`%LOCALAPPDATA%\hermes` on Windows, or
//!    `%USERPROFILE%\AppData\Local\hermes`; `~/.hermes` on macOS/Linux) plus
//!    optional `HERMES_DATA_DIR_SUFFIX`.
//! 5. Windows legacy fallback (only when `HERMES_DATA_DIR_SUFFIX` is unset or
//!    empty): `<home>\.hermes` when the default directory does not exist and
//!    the legacy directory does.

use std::path::{Path, PathBuf};

/// Subdirectory under `HERMES_HOME` storing app-level desktop plugins.
pub const DESKTOP_PLUGINS_DIR: &str = "desktop-plugins";

const DEFAULT_HERMES_DIR_POSIX: &str = ".hermes";
const DEFAULT_HERMES_DIR_WIN: &str = "hermes";
const USER_DATA_SUBDIR: &str = "hermes-home";
const PROFILES_DIR: &str = "profiles";

const REG_VALUE_TYPES: &[&str] = &[
    "REG_SZ",
    "REG_EXPAND_SZ",
    "REG_MULTI_SZ",
    "REG_DWORD",
    "REG_QWORD",
    "REG_BINARY",
    "REG_NONE",
];

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const REG_QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Target OS path/resolution conventions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformKind {
    MacOs,
    Windows,
    Linux,
}

impl PlatformKind {
    /// Returns the compile-time host platform.
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }

    /// Returns `true` for Windows conventions.
    pub const fn is_windows(self) -> bool {
        matches!(self, Self::Windows)
    }
}

/// Injectable environment and filesystem lookup for deterministic resolution.
pub trait HermesHomeEnv {
    /// Reads an environment variable (`None` = unset, `Some("")` = explicitly empty).
    fn var(&self, name: &str) -> Option<String>;

    /// Returns the user's home directory, if known.
    fn home_dir(&self) -> Option<String>;

    /// Returns `true` when `path` exists as a directory.
    fn directory_exists(&self, path: &str) -> bool {
        Path::new(path).is_dir()
    }

    /// Reads `HKCU\Environment\HERMES_HOME` on Windows.
    fn read_windows_registry_home(&self) -> Option<String> {
        None
    }
}

/// Production [`HermesHomeEnv`] backed by the process environment and (on
/// Windows, when not test-denied) `reg.exe query`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OsHermesHomeEnv;

impl HermesHomeEnv for OsHermesHomeEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn home_dir(&self) -> Option<String> {
        if crate::real_web_view_denied() {
            return None;
        }
        #[cfg(windows)]
        {
            if let Ok(profile) = std::env::var("USERPROFILE")
                && !profile.is_empty()
            {
                return Some(profile);
            }
            dirs::home_dir().and_then(|p| p.into_os_string().into_string().ok())
        }
        #[cfg(not(windows))]
        {
            std::env::var("HOME")
                .ok()
                .filter(|v| !v.is_empty())
                .or_else(|| dirs::home_dir().and_then(|p| p.into_os_string().into_string().ok()))
        }
    }

    fn read_windows_registry_home(&self) -> Option<String> {
        if crate::real_web_view_denied() {
            return None;
        }
        read_windows_user_env_var("HERMES_HOME")
    }
}

/// Parses the value of `name` from `reg.exe query HKCU\Environment /v <name>` output.
pub fn parse_reg_query_value(stdout: &str, name: &str) -> Option<String> {
    if stdout.is_empty() || name.is_empty() {
        return None;
    }
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        let Some(first_ws) = line.find(char::is_whitespace) else {
            continue;
        };
        let key = &line[..first_ws];
        if !key.eq_ignore_ascii_case(name) {
            continue;
        }
        let after_key = line[first_ws..].trim_start();
        let Some(type_ws) = after_key.find(char::is_whitespace) else {
            continue;
        };
        let reg_type = &after_key[..type_ws];
        if !REG_VALUE_TYPES.contains(&reg_type) {
            continue;
        }
        let value = after_key[type_ws..].trim_start();
        return Some(value.to_owned());
    }
    None
}

/// Expands `%VAR%` references using `lookup`; unknown references stay verbatim.
pub fn expand_windows_env_refs(value: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    if !value.contains('%') {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            if end == 0 {
                out.push_str("%%");
            } else {
                let var_name = &after[..end];
                if let Some(val) = lookup(var_name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var_name);
                    out.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn read_windows_user_env_var(name: &str) -> Option<String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let reg_exe = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(|root| PathBuf::from(root).join("System32").join("reg.exe"))
        .filter(|p| p.is_absolute() && p.is_file())
        .unwrap_or_else(|| PathBuf::from("reg.exe"));

    let mut child = Command::new(reg_exe)
        .args(["query", r"HKCU\Environment", "/v", name])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let stdout_pipe = child.stdout.take()?;
    let reader = std::thread::Builder::new()
        .name("wings-reg-query".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.take(64 * 1024).read_to_end(&mut buf);
            buf
        })
        .ok()?;

    let deadline = Instant::now() + REG_QUERY_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = reader.join();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    if !status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&bytes);
    let raw = parse_reg_query_value(&stdout, name)?;
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let expanded = expand_windows_env_refs(&raw, |key| {
        vars.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
    });
    let trimmed = expanded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(not(windows))]
fn read_windows_user_env_var(_name: &str) -> Option<String> {
    None
}

fn collapse_segments<'a>(iter: impl Iterator<Item = &'a str>, abs: bool) -> Vec<&'a str> {
    let mut parts: Vec<&'a str> = Vec::new();
    for seg in iter {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if parts.last().is_some_and(|&last| last != "..") {
                parts.pop();
            } else if !abs {
                parts.push("..");
            }
        } else {
            parts.push(seg);
        }
    }
    parts
}

fn posix_normalize(raw: &str) -> String {
    let abs = raw.starts_with('/');
    let parts = collapse_segments(raw.split('/'), abs);
    if abs {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

fn split_win32_prefix(raw: &str) -> (String, &str, bool) {
    let bytes = raw.as_bytes();
    if raw.starts_with(r"\\?\UNC\") && raw.len() > 8 {
        let rest = &raw[8..];
        let mut it = rest.splitn(3, ['\\', '/']);
        if let (Some(srv), Some(share)) = (it.next(), it.next())
            && !srv.is_empty()
            && !share.is_empty()
        {
            return (
                format!(r"\\?\UNC\{srv}\{share}\"),
                it.next().unwrap_or(""),
                true,
            );
        }
    }
    if raw.starts_with(r"\\?\")
        && bytes.get(4).is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(5) == Some(&b':')
    {
        let drive = (bytes[4] as char).to_ascii_uppercase();
        let after = raw[6..].trim_start_matches(['\\', '/']);
        return (format!(r"\\?\{drive}:\"), after, true);
    }
    if bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/') {
        let rest = &raw[2..];
        let mut it = rest.splitn(3, ['\\', '/']);
        if let (Some(srv), Some(share)) = (it.next(), it.next())
            && !srv.is_empty()
            && !share.is_empty()
        {
            return (format!(r"\\{srv}\{share}\"), it.next().unwrap_or(""), true);
        }
        return (r"\".to_owned(), rest.trim_start_matches(['\\', '/']), true);
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let abs = bytes.get(2).is_some_and(|b| matches!(b, b'\\' | b'/'));
        let prefix = if abs {
            format!("{drive}:\\")
        } else {
            format!("{drive}:")
        };
        let rest = if abs {
            raw[3..].trim_start_matches(['\\', '/'])
        } else {
            &raw[2..]
        };
        return (prefix, rest, abs);
    }
    if bytes.first().is_some_and(|b| matches!(b, b'\\' | b'/')) {
        return (
            r"\".to_owned(),
            raw[1..].trim_start_matches(['\\', '/']),
            true,
        );
    }
    (String::new(), raw, false)
}

fn win32_normalize(raw: &str) -> String {
    let (prefix, rest, abs) = split_win32_prefix(raw);
    let parts = collapse_segments(rest.split(['\\', '/']), abs);
    if parts.is_empty() {
        if !prefix.is_empty() {
            prefix
        } else {
            ".".to_owned()
        }
    } else {
        format!("{prefix}{}", parts.join("\\"))
    }
}

fn normalize_path(raw: &str, platform: PlatformKind) -> String {
    if platform.is_windows() {
        win32_normalize(raw)
    } else {
        posix_normalize(raw)
    }
}

fn join_platform(base: &str, child: &str, platform: PlatformKind) -> String {
    let sep = if platform.is_windows() { '\\' } else { '/' };
    let trimmed = base.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return normalize_path(&format!("{sep}{child}"), platform);
    }
    normalize_path(&format!("{trimmed}{sep}{child}"), platform)
}

fn dirname_platform(normalized: &str, platform: PlatformKind) -> String {
    if platform.is_windows() {
        let (prefix, rest, _) = split_win32_prefix(normalized);
        let trimmed = rest.trim_end_matches('\\');
        match trimmed.rfind('\\') {
            Some(idx) => format!("{prefix}{}", &trimmed[..idx]),
            None if !prefix.is_empty() => prefix,
            None => ".".to_owned(),
        }
    } else {
        let trimmed = normalized.trim_end_matches('/');
        if trimmed.is_empty() {
            return "/".to_owned();
        }
        match trimmed.rfind('/') {
            Some(0) => "/".to_owned(),
            Some(idx) => trimmed[..idx].to_owned(),
            None => ".".to_owned(),
        }
    }
}

fn basename_platform(normalized: &str, platform: PlatformKind) -> &str {
    if platform.is_windows() {
        let (_, rest, _) = split_win32_prefix(normalized);
        let trimmed = rest.trim_end_matches('\\');
        trimmed.rsplit('\\').next().unwrap_or("")
    } else {
        let trimmed = normalized.trim_end_matches('/');
        trimmed.rsplit('/').next().unwrap_or("")
    }
}

fn is_absolute_platform(raw: &str, platform: PlatformKind) -> bool {
    if platform.is_windows() {
        let (_, _, abs) = split_win32_prefix(raw);
        abs
    } else {
        raw.starts_with('/')
    }
}

/// Normalizes a `HERMES_HOME` candidate and strips a trailing `profiles/<name>`
/// segment so desktop plugins always resolve at the shared root home.
pub fn normalize_hermes_home_root(hermes_home: &str, platform: PlatformKind) -> String {
    if hermes_home.is_empty() {
        return String::new();
    }
    let resolved = if is_absolute_platform(hermes_home, platform) {
        normalize_path(hermes_home, platform)
    } else if platform == PlatformKind::current()
        && let Ok(cwd) = std::env::current_dir()
        && let Some(cwd_str) = cwd.to_str()
    {
        join_platform(cwd_str, hermes_home, platform)
    } else {
        normalize_path(hermes_home, platform)
    };
    let parent = dirname_platform(&resolved, platform);
    if basename_platform(&parent, platform).eq_ignore_ascii_case(PROFILES_DIR) {
        dirname_platform(&parent, platform)
    } else {
        resolved
    }
}

/// Computes the platform default Hermes home directory before legacy fallback.
pub fn platform_default_hermes_home(
    home: &str,
    local_app_data: Option<&str>,
    suffix: Option<&str>,
    platform: PlatformKind,
) -> String {
    let suffix = suffix.unwrap_or("");
    let base = if platform.is_windows() {
        let root = local_app_data
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| join_platform(home, r"AppData\Local", platform));
        join_platform(&root, DEFAULT_HERMES_DIR_WIN, platform)
    } else {
        join_platform(home, DEFAULT_HERMES_DIR_POSIX, platform)
    };
    format!("{base}{suffix}")
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty() && !s.contains('\0'))
}

/// Resolves the app-level desktop `HERMES_HOME` using an injected environment.
pub fn resolve_desktop_hermes_home_with(
    env: &dyn HermesHomeEnv,
    platform: PlatformKind,
) -> Option<String> {
    let hermes_env = env.var("HERMES_HOME");
    if let Some(ref val) = hermes_env
        && !val.is_empty()
    {
        if val.contains('\0') {
            return None;
        }
        return Some(normalize_hermes_home_root(val, platform));
    }
    if let Some(user_data) = clean_opt(env.var("HERMES_DESKTOP_USER_DATA_DIR")) {
        let resolved = normalize_path(&user_data, platform);
        return Some(join_platform(&resolved, USER_DATA_SUBDIR, platform));
    }
    if platform.is_windows()
        && hermes_env.is_none()
        && let Some(reg_home) = clean_opt(env.read_windows_registry_home())
    {
        return Some(normalize_hermes_home_root(&reg_home, platform));
    }
    let home = clean_opt(env.home_dir())?;
    let local_app_data = env.var("LOCALAPPDATA").filter(|s| !s.contains('\0'));
    let suffix = env.var("HERMES_DATA_DIR_SUFFIX");
    if suffix.as_ref().is_some_and(|s| s.contains('\0')) {
        return None;
    }
    let suffix = suffix.filter(|s| !s.is_empty());
    let default_home = platform_default_hermes_home(
        &home,
        local_app_data.as_deref(),
        suffix.as_deref(),
        platform,
    );
    if platform.is_windows() && suffix.is_none() {
        let legacy = join_platform(&home, DEFAULT_HERMES_DIR_POSIX, platform);
        if !env.directory_exists(&default_home) && env.directory_exists(&legacy) {
            return Some(legacy);
        }
    }
    Some(default_home)
}

/// Resolves the app-level `desktop-plugins` directory using an injected environment.
pub fn desktop_plugins_root_with(
    env: &dyn HermesHomeEnv,
    platform: PlatformKind,
) -> Option<String> {
    resolve_desktop_hermes_home_with(env, platform)
        .map(|home| join_platform(&home, DESKTOP_PLUGINS_DIR, platform))
}

/// Resolves the current process's app-level desktop `HERMES_HOME`.
///
/// Returns `None` while [`crate::real_web_view_denied`] is active so tests
/// never inspect the operator's live home directory.
pub fn resolve_desktop_hermes_home() -> Option<PathBuf> {
    if crate::real_web_view_denied() {
        return None;
    }
    resolve_desktop_hermes_home_with(&OsHermesHomeEnv, PlatformKind::current()).map(PathBuf::from)
}

/// Returns `<hermes_home>/desktop-plugins` for `hermes_home`.
pub fn desktop_plugins_root_for(hermes_home: &Path) -> PathBuf {
    hermes_home.join(DESKTOP_PLUGINS_DIR)
}

/// Resolves the current process's app-level `desktop-plugins` root directory.
pub fn desktop_plugins_root() -> Option<PathBuf> {
    resolve_desktop_hermes_home().map(|home| desktop_plugins_root_for(&home))
}

/// Returns all local Hermes home roots that must remain protected from generic
/// host open/reveal operations (resolved home, platform default, and legacy
/// `~/.hermes`), deduplicated.
pub fn all_protected_hermes_homes() -> Vec<PathBuf> {
    if crate::real_web_view_denied() {
        return Vec::new();
    }
    all_protected_hermes_homes_with(&OsHermesHomeEnv, PlatformKind::current())
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

/// Pure counterpart to [`all_protected_hermes_homes`] using an injected env.
pub fn all_protected_hermes_homes_with(
    env: &dyn HermesHomeEnv,
    platform: PlatformKind,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !out.iter().any(|existing| existing == &candidate) {
            out.push(candidate);
        }
    };
    if let Some(resolved) = resolve_desktop_hermes_home_with(env, platform) {
        push_unique(resolved);
    }
    if let Some(home) = clean_opt(env.home_dir()) {
        let lad = env.var("LOCALAPPDATA").filter(|s| !s.contains('\0'));
        let suffix = env
            .var("HERMES_DATA_DIR_SUFFIX")
            .filter(|s| !s.is_empty() && !s.contains('\0'));
        push_unique(platform_default_hermes_home(
            &home,
            lad.as_deref(),
            suffix.as_deref(),
            platform,
        ));
        push_unique(join_platform(&home, DEFAULT_HERMES_DIR_POSIX, platform));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    struct MockEnv {
        vars: HashMap<String, String>,
        home: Option<String>,
        dirs: HashSet<String>,
        reg_home: Option<String>,
        reg_reads: std::cell::Cell<usize>,
    }

    impl MockEnv {
        fn new(home: &str) -> Self {
            Self {
                vars: HashMap::new(),
                home: Some(home.to_owned()),
                dirs: HashSet::new(),
                reg_home: None,
                reg_reads: std::cell::Cell::new(0),
            }
        }
        fn set(mut self, k: &str, v: &str) -> Self {
            self.vars.insert(k.to_owned(), v.to_owned());
            self
        }
        fn with_dir(mut self, p: &str) -> Self {
            self.dirs.insert(p.to_owned());
            self
        }
        fn with_reg(mut self, v: &str) -> Self {
            self.reg_home = Some(v.to_owned());
            self
        }
    }

    impl HermesHomeEnv for MockEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.vars.get(name).cloned()
        }
        fn home_dir(&self) -> Option<String> {
            self.home.clone()
        }
        fn directory_exists(&self, path: &str) -> bool {
            self.dirs.contains(path)
        }
        fn read_windows_registry_home(&self) -> Option<String> {
            self.reg_reads.set(self.reg_reads.get() + 1);
            self.reg_home.clone()
        }
    }

    #[test]
    fn resolves_macos_and_linux_defaults_and_suffix() {
        let dot = DEFAULT_HERMES_DIR_POSIX;
        for plat in [PlatformKind::MacOs, PlatformKind::Linux] {
            let env = MockEnv::new("/srv/u");
            assert_eq!(
                resolve_desktop_hermes_home_with(&env, plat).as_deref(),
                Some(format!("/srv/u/{dot}").as_str())
            );
            assert_eq!(
                desktop_plugins_root_with(&env, plat).as_deref(),
                Some(format!("/srv/u/{dot}/desktop-plugins").as_str())
            );
            assert_eq!(env.reg_reads.get(), 0);

            let suffixed = MockEnv::new("/srv/u").set("HERMES_DATA_DIR_SUFFIX", "-dev");
            assert_eq!(
                resolve_desktop_hermes_home_with(&suffixed, plat).as_deref(),
                Some(format!("/srv/u/{dot}-dev").as_str())
            );
        }
    }

    #[test]
    fn normalizes_profiles_home_root_and_precedence() {
        let (mac, lin, win) = (
            PlatformKind::MacOs,
            PlatformKind::Linux,
            PlatformKind::Windows,
        );
        let rp = format!("/srv/u/{DEFAULT_HERMES_DIR_POSIX}");
        let n = normalize_hermes_home_root;
        let r = resolve_desktop_hermes_home_with;
        assert_eq!(n(&format!("{rp}/profiles/atlas"), mac), rp);
        assert_eq!(n(&format!("{rp}/Profiles/atlas/"), lin), rp);
        assert_eq!(n(&format!("{rp}/profiles"), mac), format!("{rp}/profiles"));
        assert_eq!(n(r"D:\Hermes\profiles\work\", win), r"D:\Hermes");
        assert_eq!(n("d:/Hermes/PROFILES/work", win), r"D:\Hermes");
        assert_eq!(n(r"\\?\D:\Hermes\profiles\work", win), r"\\?\D:\Hermes");
        assert_eq!(n(r"\\srv\share\profiles\dev", win), r"\\srv\share\");
        assert_eq!(
            n(r"\\srv\share\hermes\profiles\dev", win),
            r"\\srv\share\hermes"
        );
        let env = MockEnv::new("/srv/u")
            .set("HERMES_HOME", &format!("{rp}/profiles/work"))
            .set("HERMES_DESKTOP_USER_DATA_DIR", "/tmp/ud");
        assert_eq!(r(&env, mac).as_deref(), Some(rp.as_str()));
        let ud = MockEnv::new("/srv/u")
            .set("HERMES_DESKTOP_USER_DATA_DIR", "/tmp/ud/")
            .with_reg(r"E:\RegHome");
        assert_eq!(r(&ud, mac).as_deref(), Some("/tmp/ud/hermes-home"));
        assert_eq!(r(&ud, win).as_deref(), Some(r"\tmp\ud\hermes-home"));
        assert_eq!(ud.reg_reads.get(), 0);
    }

    #[test]
    fn resolves_windows_registry_opt_out_and_legacy_fallback() {
        let (win, home) = (PlatformKind::Windows, r"D:\Profiles\u");
        let legacy = format!(r"{home}\{DEFAULT_HERMES_DIR_POSIX}");
        let def = format!(r"{home}\AppData\Local\hermes");
        let r = |e: &MockEnv| resolve_desktop_hermes_home_with(e, win);
        let reg = MockEnv::new(home).with_reg(r"E:\Data\profiles\agent");
        assert_eq!(r(&reg).as_deref(), Some(r"E:\Data"));
        assert_eq!(reg.reg_reads.get(), 1);
        let opt = MockEnv::new(home)
            .set("HERMES_HOME", "")
            .set("LOCALAPPDATA", r"C:\Local")
            .with_reg(r"E:\Data");
        assert_eq!(r(&opt).as_deref(), Some(r"C:\Local\hermes"));
        assert_eq!(opt.reg_reads.get(), 0);
        assert_eq!(
            r(&MockEnv::new(home).with_dir(&legacy)).as_deref(),
            Some(legacy.as_str())
        );
        assert_eq!(
            r(&MockEnv::new(home).with_dir(&legacy).with_dir(&def)).as_deref(),
            Some(def.as_str())
        );
        let suf = MockEnv::new(home)
            .set("HERMES_DATA_DIR_SUFFIX", "-e2e")
            .with_dir(&legacy);
        assert_eq!(r(&suf).as_deref(), Some(format!("{def}-e2e").as_str()));
    }

    #[test]
    fn parses_reg_query_and_expands_env_refs() {
        let out = "\r\nHKEY_CURRENT_USER\\Environment\r\n    HERMES_HOME    REG_SZ    F:\\My Hermes\\data\r\n\r\n";
        assert_eq!(
            parse_reg_query_value(out, "HERMES_HOME").as_deref(),
            Some(r"F:\My Hermes\data")
        );
        assert_eq!(
            parse_reg_query_value(out, "hermes_home").as_deref(),
            Some(r"F:\My Hermes\data")
        );
        assert_eq!(parse_reg_query_value(out, "OTHER"), None);

        let exp = expand_windows_env_refs(r"%USERPROFILE%\Hermes\%UNKNOWN%", |k| {
            k.eq_ignore_ascii_case("userprofile")
                .then(|| r"D:\Profiles\u".to_owned())
        });
        assert_eq!(exp, r"D:\Profiles\u\Hermes\%UNKNOWN%");
    }

    #[test]
    fn respects_test_guard_and_lists_protected_homes() {
        assert_eq!(resolve_desktop_hermes_home(), None);
        assert_eq!(desktop_plugins_root(), None);
        assert!(all_protected_hermes_homes().is_empty());

        let dot = DEFAULT_HERMES_DIR_POSIX;
        let env = MockEnv::new(r"D:\Profiles\u").set("HERMES_HOME", r"E:\Custom");
        let homes = all_protected_hermes_homes_with(&env, PlatformKind::Windows);
        assert_eq!(
            homes,
            vec![
                r"E:\Custom".to_owned(),
                r"D:\Profiles\u\AppData\Local\hermes".to_owned(),
                format!(r"D:\Profiles\u\{dot}"),
            ]
        );
    }
}
