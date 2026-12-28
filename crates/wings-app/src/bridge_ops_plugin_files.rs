//! Scoped host-file access for desktop plugins (`ctx.files` / `pluginFiles.*`).
//!
//! Mirrors `6ecdb1f5:apps/desktop/electron/plugin-files{,-ops,-guards,-ipc}.ts` and
//! `apps/desktop/src/global.d.ts`. Grants persist atomically (`0o600` on Unix) in
//! `plugin-grants.json` inside the caller-supplied config directory (default:
//! [`wings_platform::app_log::config_dir`]). [`handle_plugin_files_op`] exposes the
//! seven upstream IPC operations (`list`, `stat`, `readText`, `readDataUrl`,
//! `writeText`, `rename`, `trash`); [`PluginFileOp`] also exposes `Mkdir` and
//! `Delete` for explicit host callers. `Read` grants refuse all mutating ops.
#[path = "bridge_ops_plugin_files_guards.rs"]
mod guards;
#[path = "bridge_ops_plugin_files_ops.rs"]
mod ops;

use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use guards::{
    check_grantable_root, dedup_paths, is_win_reserved, split_rel_or_abs, verify_grant_root,
    walk_confined,
};
use ops::{op_list, op_mkdir, op_read, op_remove, op_rename, op_stat, op_write, open_folder};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use wings_platform::app_log;
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;
use wings_webview::policy::{FileScopeContext, mint_capability_token};

/// Durable grants record file stored inside the config directory.
pub const GRANTS_FILE_NAME: &str = "plugin-grants.json";
/// Reserved folder handle mapping to a plugin's private data directory.
pub const PLUGIN_DATA_FOLDER: &str = "data";
/// Maximum UTF-8 text size for `readText` and `writeText` (4 MiB).
pub const TEXT_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Maximum file size for `readDataUrl` (16 MiB).
pub const DATA_URL_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Maximum entries returned by a single `list` call before setting `truncated`.
pub const LIST_MAX_ENTRIES: usize = 10_000;
/// Maximum persisted `plugin-grants.json` size accepted on load (1 MiB).
pub const MAX_GRANTS_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum Unicode scalar count preserved for picker title and button labels.
pub const PICKER_LABEL_MAX: usize = 200;

const GRANT_ID_LEN: usize = 16;
static IO_LOCK: Mutex<()> = Mutex::new(());

type Res<T> = Result<T, PluginFilesError>;
type GrantMap = BTreeMap<String, Vec<PluginFileGrant>>;
/// Callback invoked by `trash` to move a verified entry to the OS trash.
pub type TrashHandler = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// Access level recorded on a [`PluginFileGrant`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PluginFileAccess {
    /// Allows `list`, `stat`, `readText`, and `readDataUrl` only.
    Read,
    /// Allows reading and mutating operations inside the granted folder.
    #[default]
    ReadWrite,
}
impl PluginFileAccess {
    /// Stable wire/storage string (`"read"` or `"readwrite"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "readwrite",
        }
    }
    /// Parses a stored access string (`"read"` or `"readwrite"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read" => Some(Self::Read),
            "readwrite" | "read-write" | "read_write" => Some(Self::ReadWrite),
            _ => None,
        }
    }
}

/// Durable folder grant linking one plugin to one canonical directory root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginFileGrant {
    pub id: String,
    pub plugin_id: String,
    pub root: PathBuf,
    pub access: PluginFileAccess,
    pub granted_at_ms: u64,
}
impl PluginFileGrant {
    /// Basename shown in folder-access lists (falls back to full path).
    pub fn display_name(&self) -> String {
        let fb = || self.root.to_string_lossy().into_owned();
        let ok = |n: &std::ffi::OsStr| (!n.is_empty()).then(|| n.to_string_lossy().into_owned());
        self.root.file_name().and_then(ok).unwrap_or_else(fb)
    }
    /// Serializes to the `HermesPluginFolderGrant` IPC object shape.
    pub fn to_ipc_json(&self) -> Value {
        let (n, p, a) = (
            self.display_name(),
            self.root.to_string_lossy(),
            iso8601_utc(self.granted_at_ms),
        );
        json!({ "id": self.id, "name": n, "path": p, "grantedAt": a })
    }
    fn to_row(&self) -> Value {
        let (r, a) = (self.root.to_string_lossy(), self.access.as_str());
        json!({
            "id": self.id,
            "plugin_id": self.plugin_id,
            "root": r,
            "access": a,
            "granted_at_ms": self.granted_at_ms,
        })
    }
    fn from_row(pid: &str, v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let id = o.get("id")?.as_str()?.trim();
        let sp = o.get("plugin_id").and_then(Value::as_str).unwrap_or(pid);
        let rs = o.get("root").or_else(|| o.get("path"))?.as_str()?.trim();
        let ok = valid_gid(id)
            && sp == pid
            && validate_plugin_id(pid).is_ok()
            && !rs.is_empty()
            && !rs.contains('\0');
        let acc = match o.get("access") {
            None => PluginFileAccess::ReadWrite,
            Some(v) => v
                .as_str()
                .and_then(PluginFileAccess::parse)
                .unwrap_or(PluginFileAccess::Read),
        };
        let ms = o.get("granted_at_ms").and_then(Value::as_u64).unwrap_or(0);
        ok.then(|| Self {
            id: id.into(),
            plugin_id: pid.into(),
            root: rs.into(),
            access: acc,
            granted_at_ms: ms,
        })
    }
}

/// Structured refusal returned by `pluginFiles.*` operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginFilesError {
    pub code: &'static str,
    pub message: String,
}
impl PluginFilesError {
    /// Creates a refusal matching `{ ok: false, error, message }`.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    /// Serializes to the upstream `PluginFilesFailure` JSON shape.
    pub fn to_json(&self) -> Value {
        json!({ "ok": false, "error": self.code, "message": self.message })
    }
}
impl fmt::Display for PluginFilesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for PluginFilesError {}

/// Validated picker parameters extracted from a `pluginFiles.request` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginFileRequestPrompt {
    pub plugin_id: String,
    pub title: String,
    pub button_label: String,
}

/// File operation dispatched against a granted folder or [`PLUGIN_DATA_FOLDER`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginFileOp {
    List {
        path: String,
    },
    Stat {
        path: String,
    },
    ReadText {
        path: String,
    },
    ReadDataUrl {
        path: String,
    },
    WriteText {
        path: String,
        text: String,
        exclusive: bool,
    },
    Rename {
        path: String,
        name: String,
    },
    Trash {
        path: String,
    },
    Mkdir {
        path: String,
        recursive: bool,
    },
    Delete {
        path: String,
        recursive: bool,
    },
}
impl PluginFileOp {
    const fn is_mutating(&self) -> bool {
        use PluginFileOp as O;
        matches!(
            self,
            O::WriteText { .. }
                | O::Rename { .. }
                | O::Trash { .. }
                | O::Mkdir { .. }
                | O::Delete { .. }
        )
    }
}

/// Synchronized, durable backing store for `plugin-grants.json`.
pub struct PluginFileGrantsStore {
    config_dir: PathBuf,
    protected_roots: Vec<PathBuf>,
    trash_handler: Option<TrashHandler>,
}
impl fmt::Debug for PluginFileGrantsStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginFileGrantsStore")
            .field("config_dir", &self.config_dir)
            .field("protected_roots", &self.protected_roots)
            .field("has_trash_handler", &self.trash_handler.is_some())
            .finish()
    }
}
impl PluginFileGrantsStore {
    /// Opens a store under `config_dir` using [`default_protected_roots`].
    pub fn new(config_dir: PathBuf) -> Self {
        Self::with_protected_roots(config_dir, default_protected_roots())
    }
    /// Opens a store under `config_dir` with explicit protected roots.
    pub fn with_protected_roots(config_dir: PathBuf, protected_roots: Vec<PathBuf>) -> Self {
        Self {
            config_dir,
            protected_roots,
            trash_handler: None,
        }
    }
    /// Installs an OS trash handler invoked by [`PluginFileOp::Trash`].
    pub fn with_trash_handler(mut self, handler: TrashHandler) -> Self {
        self.trash_handler = Some(handler);
        self
    }
    /// Installs the default platform OS trash handler unless running under
    /// `cfg(test)` or an active OS isolation guard.
    pub fn with_os_trash_handler(self) -> Self {
        #[cfg(test)]
        {
            self
        }
        #[cfg(not(test))]
        {
            if os_denied() || wings_platform::real_trash_denied() {
                self
            } else {
                self.with_trash_handler(os_trash_handler())
            }
        }
    }
    /// Opens the default store in [`app_log::config_dir`] with the OS trash handler
    /// attached outside tests/isolation guards, or `None` under isolation guards.
    pub fn open_default() -> Option<Self> {
        (!os_denied())
            .then(app_log::config_dir)
            .flatten()
            .map(|dir| Self::new(dir).with_os_trash_handler())
    }
    /// Returns the store in `dir` when supplied (with the OS trash handler attached
    /// outside tests/isolation guards), otherwise falls back to [`Self::open_default`].
    pub fn open_or_default(dir: Option<PathBuf>) -> Option<Self> {
        dir.map(|d| Self::new(d).with_os_trash_handler())
            .or_else(Self::open_default)
    }
    /// Base configuration directory holding `plugin-grants.json`.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }
    /// Full path to `plugin-grants.json`.
    pub fn grants_path(&self) -> PathBuf {
        self.config_dir.join(GRANTS_FILE_NAME)
    }
}

fn os_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}
fn err(c: &'static str, m: impl Into<String>) -> PluginFilesError {
    PluginFilesError::new(c, m)
}
fn io_err(e: impl fmt::Display) -> PluginFilesError {
    err("io-error", e.to_string())
}
fn ensure(ok: bool, c: &'static str, m: &'static str) -> Res<()> {
    ok.then_some(()).ok_or_else(|| err(c, m))
}
fn map_io(e: io::Error) -> PluginFilesError {
    match e.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => {
            err("not-found", "No such file or folder.")
        }
        ErrorKind::AlreadyExists => err("exists", "A file with that name already exists."),
        _ => io_err(e),
    }
}
fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}
fn mtime_ms(m: &Metadata) -> u64 {
    m.modified().map_or(0, epoch_ms)
}

/// Returns Hermes home directories protected from being granted to plugins.
pub fn default_protected_roots() -> Vec<PathBuf> {
    let mut roots = FileScopeContext::from_env().hermes_homes;
    if !os_denied() {
        let abs = |k| {
            std::env::var_os(k)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        if let Some(h) = abs("HOME").or_else(|| abs("USERPROFILE")) {
            roots.push(h.join(".hermes"));
            #[cfg(windows)]
            if let Some(l) = abs("LOCALAPPDATA") {
                roots.push(l.join("hermes"));
            }
        }
    }
    dedup_paths(roots)
}
/// Validates a plugin identifier as a plain slug (`1..=128` chars, no reserved Windows names).
pub fn validate_plugin_id(id: &str) -> Res<&str> {
    let b = id.as_bytes();
    let end = |c: &u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
    let ok = !b.is_empty()
        && b.len() <= 128
        && b.first().is_some_and(u8::is_ascii_alphanumeric)
        && b.last().is_some_and(end)
        && b.iter().all(|c| end(c) || *c == b'.')
        && !is_win_reserved(id);
    ensure(ok, "invalid-plugin", "Plugin id is not a plain slug.")?;
    Ok(id)
}
/// Lists all durable grants recorded for `plugin_id`.
pub fn list_grants(store: &PluginFileGrantsStore, plugin_id: &str) -> Res<Vec<PluginFileGrant>> {
    if plugin_id.is_empty() {
        return Ok(Vec::new());
    }
    let _g = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(load_map(store)?.remove(plugin_id).unwrap_or_default())
}
/// Canonicalizes `root`, checks denylist/sensitivity rules, and persists a grant.
pub fn add_grant(
    store: &PluginFileGrantsStore,
    pid: &str,
    root: &Path,
    access: PluginFileAccess,
) -> Res<PluginFileGrant> {
    validate_plugin_id(pid)?;
    let raw = root.as_os_str().as_encoded_bytes();
    ensure(
        !raw.is_empty() && !raw.contains(&b'\0'),
        "not-a-directory",
        "Pick a folder.",
    )?;
    let real = fs::canonicalize(root)
        .ok()
        .filter(|p| p.is_dir())
        .ok_or_else(|| err("not-a-directory", "Pick a folder."))?;
    check_grantable_root(store, &real)?;
    let _g = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_map(store)?;
    let rows = map.entry(pid.to_owned()).or_default();
    if let Some(ex) = rows.iter_mut().find(|r| r.root == real) {
        let changed = ex.access != access;
        ex.access = access;
        let out = ex.clone();
        if changed {
            save_map(store, &map)?;
        }
        return Ok(out);
    }
    let grant = PluginFileGrant {
        id: mint_capability_token()[..GRANT_ID_LEN].to_owned(),
        plugin_id: pid.to_owned(),
        root: real,
        access,
        granted_at_ms: epoch_ms(SystemTime::now()),
    };
    rows.push(grant.clone());
    save_map(store, &map)?;
    Ok(grant)
}
/// Revokes one grant (`Some(id)`) or every grant (`None`) held by `pid`.
pub fn revoke_grant(store: &PluginFileGrantsStore, pid: &str, gid: Option<&str>) -> Res<usize> {
    if pid.is_empty() {
        return Ok(0);
    }
    let _g = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_map(store)?;
    let Some(rows) = map.get_mut(pid) else {
        return Ok(0);
    };
    let before = rows.len();
    match gid {
        Some(id) => rows.retain(|r| r.id != id),
        None => rows.clear(),
    }
    let removed = before - rows.len();
    if rows.is_empty() {
        map.remove(pid);
    }
    if removed > 0 {
        save_map(store, &map)?;
    }
    Ok(removed)
}
/// Validates that `rel_or_abs_path` resolves strictly inside `grant.root`.
pub fn validate_grant_path(grant: &PluginFileGrant, rel_or_abs_path: &str) -> Res<PathBuf> {
    ensure(
        !rel_or_abs_path.contains('\0'),
        "invalid-path",
        "Path must not contain NUL bytes.",
    )?;
    let real_root = verify_grant_root(&grant.root)?;
    walk_confined(&real_root, &split_rel_or_abs(&real_root, rel_or_abs_path)?)
}
/// Executes one [`PluginFileOp`] against `gid` (or [`PLUGIN_DATA_FOLDER`]).
pub fn execute_plugin_file_op(
    store: &PluginFileGrantsStore,
    pid: &str,
    gid: &str,
    op: &PluginFileOp,
) -> Res<Value> {
    validate_plugin_id(pid)?;
    let f = open_folder(store, pid, gid)?;
    let can = !op.is_mutating() || f.access == PluginFileAccess::ReadWrite;
    ensure(can, "read-only", "This folder grant is read-only.")?;
    let ctx = FileScopeContext {
        hermes_homes: f.avoid.clone(),
        ..Default::default()
    };
    use PluginFileOp as O;
    match op {
        O::List { path } => op_list(&f, path),
        O::Stat { path } => op_stat(&f, path),
        O::ReadText { path } => op_read(&f, &ctx, path, false),
        O::ReadDataUrl { path } => op_read(&f, &ctx, path, true),
        O::WriteText {
            path,
            text,
            exclusive,
        } => op_write(&f, &ctx, path, text, *exclusive),
        O::Rename { path, name } => op_rename(&f, &ctx, path, name),
        O::Trash { path } => op_remove(&f, &ctx, path, store.trash_handler.as_ref(), None),
        O::Mkdir { path, recursive } => op_mkdir(&f, &ctx, path, *recursive),
        O::Delete { path, recursive } => op_remove(&f, &ctx, path, None, Some(*recursive)),
    }
}
/// Validates and extracts picker prompt fields for `pluginFiles.request`.
pub fn prepare_plugin_files_request(args: &[Value]) -> Res<PluginFileRequestPrompt> {
    let pid = validate_plugin_id(arg_str(args, 0))?;
    let lbl = args.get(1).and_then(Value::as_object);
    let pick = |k, fb: &str| {
        lbl.and_then(|o| o.get(k)?.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| fb.to_owned(), |t| trunc_chars(t, PICKER_LABEL_MAX))
    };
    Ok(PluginFileRequestPrompt {
        plugin_id: pid.to_owned(),
        title: pick("title", "Choose a folder"),
        button_label: pick("buttonLabel", "Allow access"),
    })
}
/// Finalizes a `pluginFiles.request` call after the native folder picker completes.
pub fn finish_plugin_files_request(
    store: &PluginFileGrantsStore,
    pid: &str,
    picked: Option<&Path>,
) -> Value {
    let Some(p) = picked else {
        return json!({ "ok": true, "folder": Value::Null });
    };
    match add_grant(store, pid, p, PluginFileAccess::ReadWrite) {
        Ok(g) => json!({ "ok": true, "folder": g.to_ipc_json() }),
        Err(e) => e.to_json(),
    }
}
/// JSON entrypoint for `pluginFiles.grants(pluginId)`.
pub fn handle_plugin_files_grants(store: &PluginFileGrantsStore, args: &[Value]) -> Value {
    match list_grants(store, arg_str(args, 0)) {
        Ok(rows) => Value::Array(rows.iter().map(PluginFileGrant::to_ipc_json).collect()),
        Err(e) => e.to_json(),
    }
}
/// JSON entrypoint for `pluginFiles.revoke(pluginId, folderId?)`.
pub fn handle_plugin_files_revoke(store: &PluginFileGrantsStore, args: &[Value]) -> Value {
    let gid = match args.get(1) {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.as_str()),
        Some(_) => return json!({ "ok": true, "removed": 0 }),
    };
    match revoke_grant(store, arg_str(args, 0), gid) {
        Ok(removed) => json!({ "ok": true, "removed": removed }),
        Err(e) => e.to_json(),
    }
}
/// JSON entrypoint for `pluginFiles.op(pluginId, request)` (7 upstream `ctx.files` ops).
pub fn handle_plugin_files_op(store: &PluginFileGrantsStore, args: &[Value]) -> Value {
    parse_ipc_op(args)
        .and_then(|(p, f, o)| execute_plugin_file_op(store, p, f, &o))
        .unwrap_or_else(|e| e.to_json())
}
/// Dispatches synchronous `pluginFiles.{grants,revoke,op}` bridge calls.
pub fn try_handle(store: &PluginFileGrantsStore, method: &str, args: &[Value]) -> Option<Value> {
    Some(match method {
        "pluginFiles.grants" => handle_plugin_files_grants(store, args),
        "pluginFiles.revoke" => handle_plugin_files_revoke(store, args),
        "pluginFiles.op" => handle_plugin_files_op(store, args),
        _ => return None,
    })
}

fn arg_str(args: &[Value], i: usize) -> &str {
    args.get(i).and_then(Value::as_str).unwrap_or("")
}
fn parse_ipc_op(args: &[Value]) -> Res<(&str, &str, PluginFileOp)> {
    let pid = validate_plugin_id(arg_str(args, 0))?;
    let req = args
        .get(1)
        .and_then(Value::as_object)
        .ok_or_else(|| err("invalid-op", "Unknown file operation."))?;
    let folder = req.get("folder").and_then(Value::as_str).unwrap_or("");
    let path = || {
        req.get("path")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| err("invalid-path", "Path must be a string."))
    };
    let s = |k| req.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let ex = req
        .get("exclusive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    use PluginFileOp as O;
    let op = match req.get("op").and_then(Value::as_str).unwrap_or("") {
        "list" => O::List { path: path()? },
        "stat" => O::Stat { path: path()? },
        "readText" => O::ReadText { path: path()? },
        "readDataUrl" => O::ReadDataUrl { path: path()? },
        "writeText" => O::WriteText {
            path: path()?,
            text: s("text"),
            exclusive: ex,
        },
        "rename" => O::Rename {
            path: path()?,
            name: s("name"),
        },
        "trash" => O::Trash { path: path()? },
        _ => return Err(err("invalid-op", "Unknown file operation.")),
    };
    Ok((pid, folder, op))
}
fn iso8601_utc(ms: u64) -> String {
    let (secs, rem) = ((ms / 1000) as i64, ms % 1000);
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (z, h, m, s) = (days + 719_468, sod / 3600, (sod % 3600) / 60, sod % 60);
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, mo) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe as i64 + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.{rem:03}Z")
}
fn trunc_chars(raw: &str, max: usize) -> String {
    raw.char_indices()
        .nth(max)
        .map_or_else(|| raw.to_owned(), |(i, _)| raw[..i].to_owned())
}
fn valid_gid(id: &str) -> bool {
    id.len() == GRANT_ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
/// Deterministic folder name under `<config_dir>/plugin-files/data/`; mixed-case
/// slugs append an 8-hex suffix so case-insensitive filesystems stay isolated.
fn data_dir_name(id: &str) -> String {
    let lo = id.to_ascii_lowercase();
    if lo == id {
        return lo;
    }
    let h = id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |a, b| {
        (a ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{lo}~{:08x}", h as u32)
}
fn load_map(store: &PluginFileGrantsStore) -> Res<GrantMap> {
    match fs::symlink_metadata(&store.config_dir) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => return Err(err("io-error", "Config directory is not a real directory.")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(GrantMap::new()),
        Err(e) => return Err(io_err(e)),
    }
    ensure(
        is_real_dir(&store.config_dir),
        "io-error",
        "Config directory must be absolute.",
    )?;
    let (file, len) = match open_regular_readonly(&store.grants_path()) {
        Ok(p) => p,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(GrantMap::new()),
        Err(e) => return Err(io_err(e)),
    };
    ensure(
        len <= MAX_GRANTS_FILE_BYTES,
        "io-error",
        "Grants store exceeds size limit.",
    )?;
    let mut buf = Vec::with_capacity((len as usize).min(64 * 1024));
    file.take(MAX_GRANTS_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(io_err)?;
    ensure(
        buf.len() as u64 <= MAX_GRANTS_FILE_BYTES,
        "io-error",
        "Grants store exceeds size limit.",
    )?;
    let mut out = GrantMap::new();
    if let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&buf)
        && let Some(Value::Object(g)) = root.get("grants")
    {
        for (pid, arr) in g {
            if let Some(items) = arr.as_array() {
                let rows: Vec<_> = items
                    .iter()
                    .filter_map(|v| PluginFileGrant::from_row(pid, v))
                    .collect();
                if !rows.is_empty() {
                    out.insert(pid.clone(), rows);
                }
            }
        }
    }
    Ok(out)
}
fn save_map(store: &PluginFileGrantsStore, map: &GrantMap) -> Res<()> {
    let mut obj = Map::new();
    for (pid, rows) in map.iter().filter(|(_, r)| !r.is_empty()) {
        obj.insert(
            pid.clone(),
            Value::Array(rows.iter().map(PluginFileGrant::to_row).collect()),
        );
    }
    let body =
        serde_json::to_vec_pretty(&json!({ "version": 1, "grants": obj })).map_err(io_err)?;
    ensure(
        body.len() as u64 <= MAX_GRANTS_FILE_BYTES,
        "io-error",
        "Grants store exceeds size limit.",
    )?;
    ensure_private_dir(&store.config_dir).map_err(io_err)?;
    atomic_write_0600(&store.grants_path(), &body).map_err(io_err)
}

fn os_trash_handler() -> TrashHandler {
    Arc::new(|path| wings_platform::move_to_trash(path).map_err(io::Error::from))
}

#[cfg(test)]
#[path = "bridge_ops_plugin_files_tests.rs"]
mod tests;

#[cfg(test)]
mod trash_wiring_tests {
    use super::*;
    use crate::install_test_guards;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn plugin_files_os_trash_wiring_guards_tests_and_delegates() {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        install_test_guards();
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!("wings-pf-trash-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&raw);
        fs::create_dir_all(raw.join("vault")).unwrap();
        let root = fs::canonicalize(&raw).unwrap();
        let (cfg, vault, tr) = (root.join("cfg"), root.join("vault"), root.join("Trash"));
        let file = vault.join("note.txt");
        fs::write(&file, "hello").unwrap();

        let plain = PluginFileGrantsStore::with_protected_roots(cfg.clone(), Vec::new());
        assert!(plain.trash_handler.is_none());
        assert!(plain.with_os_trash_handler().trash_handler.is_none());
        let opened = PluginFileGrantsStore::open_or_default(Some(cfg)).unwrap();
        assert!(opened.trash_handler.is_none());

        let grant = add_grant(&opened, "demo", &vault, PluginFileAccess::ReadWrite).unwrap();
        let op = PluginFileOp::Trash {
            path: "note.txt".into(),
        };
        assert_eq!(
            execute_plugin_file_op(&opened, "demo", &grant.id, &op)
                .unwrap_err()
                .code,
            "io-error"
        );
        // Even with the OS adapter installed explicitly, test guards fail closed.
        let forced = opened.with_trash_handler(os_trash_handler());
        assert_eq!(
            execute_plugin_file_op(&forced, "demo", &grant.id, &op)
                .unwrap_err()
                .code,
            "io-error"
        );
        assert!(file.is_file());

        let tr_ref = tr.clone();
        let wired = forced.with_trash_handler(Arc::new(move |p| {
            #[cfg(target_os = "linux")]
            {
                wings_platform::trash::move_to_trash_in_root(p, &tr_ref)
                    .map(|_| ())
                    .map_err(io::Error::from)
            }
            #[cfg(target_os = "macos")]
            {
                wings_platform::trash::move_to_trash_in_dir(p, &tr_ref)
                    .map(|_| ())
                    .map_err(io::Error::from)
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                fs::create_dir_all(&tr_ref)?;
                fs::rename(p, tr_ref.join(p.file_name().unwrap()))
            }
        }));
        let req = json!({ "op": "trash", "folder": grant.id, "path": "note.txt" });
        assert_eq!(
            handle_plugin_files_op(&wired, &[json!("demo"), req]),
            json!({ "ok": true })
        );
        assert!(!file.exists());
        #[cfg(target_os = "linux")]
        assert!(
            tr.join("files/note.txt").is_file() && tr.join("info/note.txt.trashinfo").is_file()
        );
        let _ = fs::remove_dir_all(root);
    }
}
