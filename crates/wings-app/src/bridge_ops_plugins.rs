//! Host-side safe filesystem IPC, watcher dispatch, and plugin WebSocket path
//! normalization for desktop plugins.
//!
//! All reads are strictly confined to `<HERMES_HOME>/desktop-plugins`:
//! - `readDir`: max depth 2; allows a symlinked top-level plugin folder.
//! - `readFileText`: allowlist `plugin.js`, `.hermes-package.json`,
//!   `.hermes-origin.json`; allows a symlinked plugin folder, refuses a
//!   symlinked entry file.
//! - `readPluginSourceTicket`: validates `<root>/<dir>/plugin.js`, refuses
//!   symlinks, enforces `<= 16 MiB`, and returns `{ ok, path, byteSize }` ready
//!   for the follow-up `P1A-WEBVIEW` single-use ticket route.

#[path = "bridge_ops_plugins_reconcile.rs"]
pub mod reconcile;
use reconcile::profile_runs_elsewhere;
#[path = "bridge_ops_plugins_ws.rs"]
mod ws;
pub use ws::plugin_ws_path;
pub(crate) use ws::*;

use super::bridge_ops_logs::open_regular_readonly;
use crate::plugin_watcher::{PluginWatcherRegistry, parse_watch_target, shared_watcher};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use wings_platform::hermes_home::{
    self, DESKTOP_PLUGINS_DIR as PLATFORM_PLUGINS_DIR, desktop_plugins_root_for,
};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

pub(crate) const DESKTOP_PLUGINS_DIR: &str = PLATFORM_PLUGINS_DIR;
/// Marker file written inside a materialized unified-package desktop half.
pub const PACKAGE_MARKER: &str = ".hermes-package.json";
/// Marker file written inside a catalog-installed standalone desktop plugin.
pub const INSTALL_ORIGIN: &str = ".hermes-origin.json";
/// Runtime entry file for every desktop plugin.
pub const PLUGIN_ENTRY_FILE: &str = "plugin.js";
/// Hard cap for `readPluginSourceTicket` / `GET /__wings_plugin_source` (16 MiB).
pub const PLUGIN_SOURCE_MAX_BYTES: u64 = 16 * 1024 * 1024;
const READ_FILE_TEXT_MAX_BYTES: u64 = 512 * 1024;
const READ_FILE_TEXT_FULL_MAX_BYTES: u64 = 2 * 1024 * 1024;
const READABLE_FILES: &[&str] = &[PLUGIN_ENTRY_FILE, PACKAGE_MARKER, INSTALL_ORIGIN];
const HIDDEN_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".cache",
    ".next",
    ".turbo",
    ".venv",
    "__pycache__",
    "build",
    "dist",
    "node_modules",
    "target",
    "venv",
];

/// Validated `plugin.js` entry ready to back a single-use loopback read ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedPluginSource {
    pub canonical_path: PathBuf,
    pub byte_size: u64,
}

fn os_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

/// Serializes mutating operations targeting the same `desktop-plugins` root.
pub(crate) fn with_root_lock<T>(root: &Path, f: impl FnOnce() -> T) -> T {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = fs::canonicalize(root).unwrap_or_else(|_| root.components().collect());
    let root_mutex = {
        let map_lock = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut map = map_lock.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
    };
    let _guard = root_mutex.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

/// Removes a file, symlink (without following it), or directory tree.
pub(crate) fn remove_entry_nofollow(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        #[cfg(windows)]
        {
            let first = if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
                fs::remove_dir(path)
            } else {
                fs::remove_file(path)
            };
            first
                .or_else(|_| fs::remove_dir(path))
                .or_else(|_| fs::remove_file(path))
                .map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        {
            fs::remove_file(path).map_err(|e| e.to_string())
        }
    } else if ft.is_dir() {
        fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}

fn is_win_reserved(seg: &str) -> bool {
    let lo = seg
        .split('.')
        .next()
        .unwrap_or(seg)
        .trim_end_matches(' ')
        .to_ascii_lowercase();
    matches!(lo.as_str(), "con" | "prn" | "aux" | "nul")
        || lo
            .strip_prefix("com")
            .or_else(|| lo.strip_prefix("lpt"))
            .is_some_and(|r| matches!(r.as_bytes(), [b'1'..=b'9']))
}

fn is_invalid_win_segment(seg: &str) -> bool {
    seg.contains(':') || seg.ends_with(['.', ' ']) || is_win_reserved(seg)
}

fn is_single_segment_for(name: &str, windows: bool) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', '\0'])
        && !name.chars().any(char::is_control)
        && !(windows && is_invalid_win_segment(name))
}

fn is_python_ws(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r'
            | '\x1c'..='\x20'
            | '\u{0085}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
    )
}

fn strip_like_python(text: &str) -> &str {
    text.trim_matches(is_python_ws)
}

fn strip_win_abs_prefix(raw: &str) -> &str {
    let rest = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\\.\"))
        .unwrap_or(raw);
    let b = rest.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\') {
        &rest[3..]
    } else {
        raw
    }
}

fn has_forbidden_segment_for(raw: &str, windows: bool) -> bool {
    if raw.contains('\0') || raw.chars().any(char::is_control) {
        return true;
    }
    let body = if windows {
        strip_win_abs_prefix(raw)
    } else {
        raw
    };
    body.split(['/', '\\']).any(|seg| {
        seg == ".."
            || seg.eq_ignore_ascii_case("..namedfork")
            || (windows && seg != "." && is_invalid_win_segment(seg))
    })
}

fn has_forbidden_segment(raw: &str) -> bool {
    has_forbidden_segment_for(raw, cfg!(windows))
}

fn relative_components_under(app_root: &Path, raw: &str) -> Result<Vec<OsString>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_forbidden_segment(trimmed) {
        return Err("EINVAL");
    }
    let candidate = Path::new(trimmed);
    if !candidate.is_absolute() {
        return Err("EINVAL");
    }
    let cand_lex: PathBuf = candidate.components().collect();
    let root_lex: PathBuf = app_root.components().collect();
    let stripped = cand_lex.strip_prefix(&root_lex).ok().or_else(|| {
        let root_canon = fs::canonicalize(app_root).ok()?;
        cand_lex.strip_prefix(&root_canon).ok()
    });
    let Some(rel) = stripped else {
        return Err("EACCES");
    };
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                if seg == ".." {
                    return Err("EACCES");
                }
                parts.push(seg.to_os_string());
            }
            _ => return Err("EACCES"),
        }
    }
    Ok(parts)
}

fn resolve_confined_dir(
    app_root: &Path,
    raw: &str,
    max_depth: usize,
) -> Result<PathBuf, &'static str> {
    let parts = relative_components_under(app_root, raw)?;
    if parts.len() > max_depth {
        return Err("EACCES");
    }
    let mut cur: PathBuf = app_root.components().collect();
    for (idx, seg) in parts.iter().enumerate() {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                "ENOENT"
            } else {
                "EACCES"
            }
        })?;
        let ft = meta.file_type();
        if idx == 0 {
            if !ft.is_dir() && !(ft.is_symlink() && fs::metadata(&cur).is_ok_and(|m| m.is_dir())) {
                return Err("ENOTDIR");
            }
        } else if !ft.is_dir() {
            return Err(if ft.is_symlink() { "EACCES" } else { "ENOTDIR" });
        }
    }
    let meta = fs::metadata(&cur).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            "ENOENT"
        } else {
            "EACCES"
        }
    })?;
    if !meta.is_dir() {
        return Err("ENOTDIR");
    }
    Ok(cur)
}

fn resolve_confined_plugin_file(
    app_root: &Path,
    raw: &str,
    allowed_names: &[&str],
) -> Result<(PathBuf, String), (&'static str, String)> {
    let trimmed = raw.trim();
    if trimmed.ends_with(['/', '\\']) || trimmed.ends_with("/.") || trimmed.ends_with("\\.") {
        return Err(("EINVAL", "Invalid plugin file path.".to_owned()));
    }
    let parts = relative_components_under(app_root, trimmed)
        .map_err(|c| (c, "Path is outside the desktop plugins root.".to_owned()))?;
    if parts.len() != 2 {
        return Err((
            "EACCES",
            "Only files directly inside a plugin folder may be read.".to_owned(),
        ));
    }
    let file_name = parts[1]
        .to_str()
        .ok_or(("EINVAL", "Invalid file name.".to_owned()))?;
    if !allowed_names.contains(&file_name) {
        return Err((
            "EACCES",
            format!("File '{file_name}' is not readable through the plugin bridge."),
        ));
    }
    let folder_lex = app_root.components().collect::<PathBuf>().join(&parts[0]);
    let folder_meta = fs::symlink_metadata(&folder_lex).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ("ENOENT", "Plugin folder not found.".to_owned())
        } else {
            ("EACCES", "Cannot inspect plugin folder.".to_owned())
        }
    })?;
    if !folder_meta.file_type().is_dir() && !folder_meta.file_type().is_symlink() {
        return Err(("ENOTDIR", "Plugin entry parent is not a folder.".to_owned()));
    }
    let folder_canon = fs::canonicalize(&folder_lex).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ("ENOENT", "Plugin folder target not found.".to_owned())
        } else {
            ("EACCES", "Cannot resolve plugin folder.".to_owned())
        }
    })?;
    if !folder_canon.is_dir() {
        return Err((
            "ENOTDIR",
            "Plugin folder target is not a directory.".to_owned(),
        ));
    }
    let file_path = folder_canon.join(file_name);
    let file_meta = fs::symlink_metadata(&file_path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ("ENOENT", "Plugin file not found.".to_owned())
        } else {
            ("EACCES", "Cannot inspect plugin file.".to_owned())
        }
    })?;
    if file_meta.file_type().is_symlink() || !file_meta.file_type().is_file() {
        return Err((
            "EACCES",
            "Plugin entry file must be a regular file, not a symbolic link.".to_owned(),
        ));
    }
    Ok((file_path, file_name.to_owned()))
}

fn read_bounded(reader: impl Read, limit: u64, hint: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let cap = usize::try_from(hint.min(limit)).unwrap_or(0).min(64 * 1024);
    let mut buf = Vec::with_capacity(cap);
    reader.take(limit + 1).read_to_end(&mut buf)?;
    let truncated = buf.len() as u64 > limit;
    if truncated {
        buf.truncate(usize::try_from(limit).unwrap_or(buf.len()));
    }
    Ok((buf, truncated))
}

fn read_file_err(code: &str, message: &str, path: &str) -> Value {
    json!({ "ok": false, "error": code, "message": message, "path": path })
}

/// Lists entries inside `raw_path` confined to `app_root` (max depth 2).
pub fn read_dir_in(app_root: &Path, raw_path: &str) -> Value {
    let dir = match resolve_confined_dir(app_root, raw_path, 2) {
        Ok(d) => d,
        Err(code) => return json!({ "entries": [], "error": code }),
    };
    let Ok(read) = fs::read_dir(&dir) else {
        return json!({ "entries": [], "error": "read-error" });
    };
    let mut rows: Vec<(bool, String, String)> = Vec::new();
    for entry in read.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if HIDDEN_DIR_NAMES.contains(&name.as_str()) {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let full = dir.join(&name);
        let is_dir =
            ft.is_dir() || (ft.is_symlink() && fs::metadata(&full).is_ok_and(|m| m.is_dir()));
        rows.push((is_dir, name, full.to_string_lossy().into_owned()));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let entries: Vec<Value> = rows
        .into_iter()
        .map(|(is_dir, name, path)| json!({ "name": name, "path": path, "isDirectory": is_dir }))
        .collect();
    json!({ "entries": entries })
}

/// Reads an allowlisted plugin text file confined to `app_root`.
pub fn read_file_text_in(app_root: &Path, raw_path: &str, full: bool) -> Value {
    let (file_path, file_name) =
        match resolve_confined_plugin_file(app_root, raw_path, READABLE_FILES) {
            Ok(pair) => pair,
            Err((code, msg)) => return read_file_err(code, &msg, raw_path),
        };
    let (file, len) = match open_regular_readonly(&file_path) {
        Ok(pair) => pair,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return read_file_err("ENOENT", "Plugin file not found.", raw_path);
        }
        Err(_) => {
            return read_file_err(
                "EACCES",
                "Plugin entry file must be a regular file, not a symbolic link.",
                raw_path,
            );
        }
    };
    let limit = if full {
        READ_FILE_TEXT_FULL_MAX_BYTES
    } else {
        READ_FILE_TEXT_MAX_BYTES
    };
    let Ok((buf, truncated)) = read_bounded(file, limit, len) else {
        return read_file_err("EIO", "Could not read plugin file.", raw_path);
    };
    let binary = buf[..buf.len().min(4096)].contains(&0);
    let decoded = String::from_utf8_lossy(&buf);
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    let is_js = file_name.ends_with(".js");
    json!({
        "binary": binary,
        "byteSize": len,
        "language": if is_js { "javascript" } else { "json" },
        "mimeType": if is_js { "text/javascript" } else { "application/json" },
        "path": file_path.to_string_lossy(),
        "text": text,
        "truncated": truncated,
    })
}

/// Validates `<app_root>/<dir>/plugin.js` (refusing symlinked entry files and
/// files larger than 16 MiB) and returns its canonical path and byte size.
pub fn validate_plugin_source_in(
    app_root: &Path,
    raw_path: &str,
) -> Result<ValidatedPluginSource, (&'static str, String)> {
    let (file_path, _) = resolve_confined_plugin_file(app_root, raw_path, &[PLUGIN_ENTRY_FILE])?;
    let (_file, byte_size) = open_regular_readonly(&file_path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ("ENOENT", "Plugin file not found.".to_owned())
        } else {
            (
                "EACCES",
                "Plugin entry file must be a regular file, not a symbolic link.".to_owned(),
            )
        }
    })?;
    if byte_size > PLUGIN_SOURCE_MAX_BYTES {
        return Err((
            "EFBIG",
            "Plugin source exceeds the 16 MiB size limit.".to_owned(),
        ));
    }
    Ok(ValidatedPluginSource {
        canonical_path: file_path,
        byte_size,
    })
}

fn remove_desktop_plugin_for(app_root: &Path, raw_name: &str, windows: bool) -> Value {
    with_root_lock(app_root, || {
        let root: PathBuf = app_root.components().collect();
        let exact_exists = is_single_segment_for(raw_name, windows)
            && fs::symlink_metadata(root.join(raw_name)).is_ok();
        let name = if exact_exists {
            raw_name
        } else {
            strip_like_python(raw_name)
        };
        if !is_single_segment_for(name, windows) {
            return json!({ "ok": false, "error": "invalid plugin folder name" });
        }
        let target = root.join(name);
        let outside = || json!({ "ok": false, "error": format!("{name} is not inside the desktop-plugins folder") });
        if target.parent() != Some(root.as_path()) {
            return outside();
        }
        let Ok(meta) = fs::symlink_metadata(&target) else {
            return json!({ "ok": false, "error": format!("{name} is not installed") });
        };
        let ft = meta.file_type();
        if !ft.is_dir() && !ft.is_symlink() {
            return json!({ "ok": false, "error": format!("{name} is not a plugin folder") });
        }
        if !ft.is_symlink()
            && !fs::canonicalize(&root)
                .ok()
                .zip(fs::canonicalize(&target).ok())
                .is_some_and(|(rc, tc)| tc.parent() == Some(rc.as_path()))
        {
            return outside();
        }
        if ft.is_dir() && fs::symlink_metadata(target.join(PACKAGE_MARKER)).is_ok() {
            return json!({
                "ok": false,
                "error": format!("{name} is the desktop half of an agent plugin — uninstall that plugin instead")
            });
        }
        match remove_entry_nofollow(&target) {
            Ok(()) => json!({ "ok": true, "path": target.to_string_lossy() }),
            Err(error) => json!({ "ok": false, "error": error }),
        }
    })
}

/// Removes a standalone plugin folder under `app_root`, refusing unified halves.
pub fn remove_desktop_plugin_in(app_root: &Path, raw_name: &str) -> Value {
    remove_desktop_plugin_for(app_root, raw_name, cfg!(windows))
}

fn ensure_desktop_plugins_root_in(
    hermes_home: &Path,
    app_root: &Path,
    is_launched: &dyn Fn(&str) -> bool,
) -> PathBuf {
    let _ = fs::create_dir_all(app_root);
    let _ = reconcile::migrate_profile_scoped_desktop_plugins(hermes_home, app_root, is_launched);
    let _ = reconcile::reconcile_unified_desktop_halves(hermes_home, app_root, is_launched);
    app_root.to_path_buf()
}

fn resolve_linked_source_watch(app_root: &Path, candidate: &Path) -> Option<PathBuf> {
    if candidate.file_name().and_then(|n| n.to_str()) != Some(PLUGIN_ENTRY_FILE) {
        return None;
    }
    let cand_lex: PathBuf = candidate.components().collect();
    let cand_canon = fs::canonicalize(candidate).ok();
    for entry in fs::read_dir(app_root).ok()?.flatten() {
        let Some(marker) = reconcile::read_marker(&entry.path()) else {
            continue;
        };
        if !marker.linked {
            continue;
        }
        let expected = Path::new(&marker.source).join(PLUGIN_ENTRY_FILE);
        let exp_lex: PathBuf = expected.components().collect();
        let matches = cand_lex == exp_lex
            || cand_canon
                .as_ref()
                .is_some_and(|c| fs::canonicalize(&expected).is_ok_and(|e| e == *c));
        if matches {
            let parent_canon = fs::canonicalize(expected.parent()?).ok()?;
            let file = parent_canon.join(PLUGIN_ENTRY_FILE);
            if open_regular_readonly(&file).is_ok() {
                return Some(file);
            }
        }
    }
    None
}

fn first_str_or_field<'a>(args: &'a [Value], keys: &[&str]) -> &'a str {
    match args.first() {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Object(obj)) => keys
            .iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_str))
            .unwrap_or(""),
        _ => "",
    }
}

/// Dispatches plugin filesystem and watcher bridge calls against an explicit
/// Hermes home, plugin root, and watcher registry.
pub fn try_handle_in(
    hermes_home: &Path,
    app_root: &Path,
    watcher: &PluginWatcherRegistry,
    is_launched: &dyn Fn(&str) -> bool,
    method: &str,
    args: &[Value],
) -> Option<Value> {
    let val = match method {
        "desktopPluginsRoot" => {
            let root = ensure_desktop_plugins_root_in(hermes_home, app_root, is_launched);
            Value::String(root.to_string_lossy().into_owned())
        }
        "readDir" => read_dir_in(app_root, first_str_or_field(args, &["path", "dir"])),
        "readFileText" => {
            let raw = first_str_or_field(args, &["path", "filePath"]);
            let full = args
                .get(1)
                .and_then(|v| v.get("full"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            read_file_text_in(app_root, raw, full)
        }
        "readPluginSourceTicket" => {
            let raw = first_str_or_field(args, &["path", "filePath"]);
            match validate_plugin_source_in(app_root, raw) {
                Ok(v) => json!({
                    "ok": true,
                    "path": v.canonical_path.to_string_lossy(),
                    "byteSize": v.byte_size,
                }),
                Err((code, msg)) => read_file_err(code, &msg, raw),
            }
        }
        "reconcileDesktopPlugins" => {
            let _ = fs::create_dir_all(app_root);
            json!(reconcile::reconcile_unified_desktop_halves(
                hermes_home,
                app_root,
                is_launched
            ))
        }
        "reconcileDesktopPluginsReport" => {
            let _ = fs::create_dir_all(app_root);
            reconcile::reconcile_desktop_halves_report(hermes_home, app_root, is_launched).to_json()
        }
        "adoptDesktopHalf" => {
            let _ = fs::create_dir_all(app_root);
            let obj = args.first().and_then(Value::as_object);
            let profile = obj
                .and_then(|o| o.get("profile"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = obj
                .and_then(|o| o.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match reconcile::adopt_desktop_half(hermes_home, app_root, profile, name, is_launched) {
                Ok(report) => report.to_json(),
                Err(error) => json!({ "ok": false, "error": error }),
            }
        }
        "removeDesktopPlugin" => {
            let name = first_str_or_field(args, &["name"]);
            remove_desktop_plugin_in(app_root, name)
        }
        "watchDirectory" => {
            let raw = first_str_or_field(args, &["dir", "path"]);
            match resolve_confined_dir(app_root, raw, 1)
                .map_err(|c| format!("Cannot watch directory ({c})."))
                .and_then(|d| watcher.watch_directory(&d))
            {
                Ok(h) => json!({ "id": h.id, "path": h.path }),
                Err(error) => json!({ "ok": false, "error": error }),
            }
        }
        "watchPreviewFile" => {
            let raw = first_str_or_field(args, &["url", "path"]);
            let parsed = match parse_watch_target(raw) {
                Ok(p) => p,
                Err(msg) => return Some(read_file_err("EINVAL", &msg, raw)),
            };
            let parsed_str = parsed.to_string_lossy().into_owned();
            let resolved = resolve_confined_plugin_file(app_root, &parsed_str, READABLE_FILES)
                .map(|(p, _)| p)
                .or_else(|err| resolve_linked_source_watch(app_root, &parsed).ok_or(err));
            match resolved {
                Ok(file) => match watcher.watch_file(&file) {
                    Ok(h) => json!({ "id": h.id, "path": h.path }),
                    Err(msg) => read_file_err("ENOENT", &msg, raw),
                },
                Err((code, msg)) => read_file_err(code, &msg, raw),
            }
        }
        "stopPreviewFileWatch" => {
            let id = first_str_or_field(args, &["id"]);
            Value::Bool(watcher.stop(id))
        }
        _ => return None,
    };
    Some(val)
}

/// Dispatches plugin filesystem and watcher bridge calls against the host home.
pub fn try_handle(method: &str, args: &[Value]) -> Option<Value> {
    let handled = matches!(
        method,
        "desktopPluginsRoot"
            | "readDir"
            | "readFileText"
            | "readPluginSourceTicket"
            | "reconcileDesktopPlugins"
            | "reconcileDesktopPluginsReport"
            | "adoptDesktopHalf"
            | "removeDesktopPlugin"
            | "watchDirectory"
            | "watchPreviewFile"
            | "stopPreviewFileWatch"
    );
    if !handled {
        return None;
    }
    if os_denied() {
        return Some(match method {
            "desktopPluginsRoot" => Value::String(String::new()),
            "readDir" => json!({ "entries": [], "error": "disabled" }),
            "reconcileDesktopPlugins" => json!([]),
            "reconcileDesktopPluginsReport" => json!({ "published": [], "refused": [] }),
            "stopPreviewFileWatch" => Value::Bool(false),
            _ => {
                json!({ "ok": false, "error": "Plugin filesystem IPC is disabled while OS integration is denied." })
            }
        });
    }
    let Some(home) = hermes_home::resolve_desktop_hermes_home() else {
        return Some(match method {
            "desktopPluginsRoot" => Value::String(String::new()),
            "readDir" => json!({ "entries": [], "error": "ENOENT" }),
            "reconcileDesktopPlugins" => json!([]),
            "reconcileDesktopPluginsReport" => json!({ "published": [], "refused": [] }),
            "stopPreviewFileWatch" => Value::Bool(false),
            _ => json!({ "ok": false, "error": "Hermes home directory is unavailable." }),
        });
    };
    let root = desktop_plugins_root_for(&home);
    let is_launched = |profile: &str| profile_runs_elsewhere(&home, profile);
    try_handle_in(&home, &root, shared_watcher(), &is_launched, method, args)
}

// ---------------------------------------------------------------------------
// Extracted default-project-dir helpers (keeps `bridge_ops.rs` <= 800 LOC)
// ---------------------------------------------------------------------------

pub(crate) fn default_project_dir_json(dir: Option<String>) -> Value {
    json!({ "defaultLabel": "", "dir": dir, "resolvedCwd": dir.as_deref().unwrap_or("") })
}

fn parse_project_dir_arg(args: &[Value]) -> Result<Option<String>, &'static str> {
    match args.first() {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) if raw.chars().any(char::is_control) => {
            Err("Default project directory contains invalid characters.")
        }
        Some(Value::String(raw)) => {
            let t = raw.trim();
            if t.is_empty() {
                Ok(None)
            } else if !Path::new(t).is_absolute() && !t.starts_with('/') {
                Err("Default project directory must be an absolute path.")
            } else {
                Ok(Some(t.to_owned()))
            }
        }
        Some(_) => Err("Default project directory must be a string or null."),
    }
}

pub(crate) fn set_default_project_dir_with(
    args: &[Value],
    load: impl FnOnce() -> Option<String>,
    save: impl FnOnce(Option<String>) -> bool,
) -> Value {
    let msg = match parse_project_dir_arg(args) {
        Ok(next) if save(next.clone()) => return json!({ "dir": next }),
        Ok(_) => "Could not save default project directory.",
        Err(msg) => msg,
    };
    json!({ "ok": false, "dir": load(), "error": msg })
}

// ---------------------------------------------------------------------------
// Plugin WebSocket path normalization & query formatting (`ctx.socket` fix)
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "bridge_ops_plugins_tests.rs"]
mod tests;
