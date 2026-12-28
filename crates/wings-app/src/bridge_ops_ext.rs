//! Extended `window.hermesDesktop.*` bridge handlers.
//!
//! Dispatched as the final fallthrough from `bridge_ops::handle_bridge_call`
//! (and routed off-thread by `live_bridge_ext` while these method names await
//! registration in `wings-webview`'s `host_bridge::is_async_bridge_method`).
//!
//! Every filesystem operation validates paths before checking isolation guards,
//! blocks protected Hermes homes and sensitive credential files, refuses
//! traversal and symlinked parent directories, never follows symlinks when
//! writing or trashing, and sanitizes all returned error strings.

use std::collections::hash_map::RandomState;
use std::fs::{self, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use wings_platform::{app_log, hermes_home, trash};
use wings_protocol::credentials::{normalize_base_url, os_keychain_denied};
use wings_protocol::groups::attachments::{decode_attachment_base64, sniff_known_mime};
use wings_webview::guards::real_web_view_denied;
use wings_webview::policy::{FileScopeContext, sensitive_file_block_reason};

use crate::live_client::redact_display_url;
use crate::prefs::load_default_project_dir;
use crate::runtime::{gateway_bridge_mode, sanitize_error_message};
use crate::upstream::GatewayPortalUpstream;
#[cfg(not(unix))]
use crate::upstream::bridge_ops::themes::atomic_write_0600;
use crate::upstream::bridge_ops::themes::{
    self, ensure_private_dir, has_ctrl, is_invalid_file_tail, is_real_dir,
};

/// Bridge methods implemented here that perform local filesystem I/O and should
/// run off the UI thread (kept in sync with `host_bridge::is_async_bridge_method`).
pub(crate) const EXT_ASYNC_METHODS: &[&str] = &[
    "sanitizeWorkspaceCwd",
    "trashPath",
    "renamePath",
    "writeTextFile",
    "saveImageBuffer",
    "savePastedText",
    "requestMicrophoneAccess",
    "getMachineProfile",
    "resolveFavicon",
    "gatewayService.get",
    "gatewayService.set",
    "transferSource",
    "logLine",
    "reportRendererError",
];

const MAX_WRITE_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_PASTED_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_BUFFER_BYTES: usize = 2 * 1024 * 1024 + 512 * 1024;
const MAX_IMAGE_BASE64_BYTES: usize = MAX_IMAGE_BUFFER_BYTES.div_ceil(3) * 4;
const MAX_BASENAME_BYTES: usize = 255;
const MAX_STAGED_FILES: usize = 64;
const DENIED_ERR: &str = "Filesystem access is disabled while OS integration is denied.";
const INVALID_PATH_ERR: &str = "Invalid filesystem path.";
const FORBIDDEN_PATH_ERR: &str = "Access to this path is blocked.";
#[cfg(unix)]
const SYS_ROOTS: [&str; 3] = ["/proc", "/sys", "/dev"];

static STAGED_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns `true` when `method` is served by [`try_handle`].
pub(crate) fn is_ext_async_method(method: &str) -> bool {
    EXT_ASYNC_METHODS.contains(&method)
}

/// Dispatches extended `window.hermesDesktop.*` bridge methods; returns `None` otherwise.
pub(crate) fn try_handle(
    up: &GatewayPortalUpstream,
    method: &str,
    args: &[Value],
) -> Option<Value> {
    // A path there is not a path here: files on an SSH machine go through its
    // gateway, and these methods only reach this device's disk.
    let away = || {
        let conn = up.active_connection();
        conn.is_some_and(|c| wings_protocol::ssh_remote::is_ssh(&c.url))
    };
    match method {
        "sanitizeWorkspaceCwd" if away() => {
            let cwd = args.first().and_then(Value::as_str).unwrap_or("").trim();
            return Some(json!({ "cwd": cwd, "sanitized": false }));
        }
        "trashPath" | "renamePath" | "writeTextFile" if away() => {
            return Some(err_json(wings_i18n::host_bridge::SSH_FILE_IS_REMOTE));
        }
        _ => {}
    }
    let val = match method {
        "sanitizeWorkspaceCwd" => handle_sanitize_workspace_cwd(args),
        "trashPath" => handle_trash_path(args),
        "renamePath" => handle_rename_path(args),
        "writeTextFile" => handle_write_text_file(args),
        "saveImageBuffer" => handle_save_image_buffer(args),
        "savePastedText" => handle_save_pasted_text(args),
        "requestMicrophoneAccess" => handle_request_microphone_access(),
        "getMachineProfile" => wings_platform::machine_profile::read(),
        "resolveFavicon" => {
            let url = args.first().and_then(Value::as_str).unwrap_or("");
            json!({ "icon": resolve_favicon(url) })
        }
        "gatewayService.get" => gateway_service(up, None),
        "gatewayService.set" => gateway_service(up, Some(args.first() == Some(&json!(true)))),
        "transferSource" => json!({ "identity": transfer_source(up, args) }),
        "logLine" | "reportRendererError" => crate::page_log::handle(method, args),
        _ => return None,
    };
    Some(val)
}

fn resolve_favicon(url: &str) -> String {
    let fut = wings_protocol::marketplace::resolve_favicon_async(url.to_owned());
    themes::run_proto(async { Ok(fut.await) }).unwrap_or_default()
}

/// This computer's login service. A page on another computer's gateway never reaches it.
fn gateway_service(up: &GatewayPortalUpstream, set: Option<bool>) -> Value {
    let over_ssh = up.with_store(|s| s.primary().is_some_and(|c| c.kind == "ssh"));
    let url = up.http_client().map(|c| c.connection().url.clone());
    let local = url.is_some_and(|url| gateway_bridge_mode(Some(&url)) == "local");
    if over_ssh || !local {
        // The page hides the setting for a remote address; one reached over SSH looks local to it.
        return match set {
            None => json!({ "ok": true, "status": wings_platform::gateway_service::unsupported() }),
            Some(_) => err_json("This window is not connected to this computer's gateway."),
        };
    }
    match wings_platform::gateway_service::request(set) {
        Ok(status) => json!({ "ok": true, "status": status }),
        Err(e) => err_json(&e),
    }
}

/// Which gateway an agent's backup is read from: a transfer stops when it changes midway
/// (`transfer-destination.ts` `routeTransferSource`).
fn transfer_source(up: &GatewayPortalUpstream, args: &[Value]) -> String {
    let url = up.http_client().map(|c| c.connection().url.clone());
    let primary = up.with_store(crate::upstream::connection_store::ConnectionStore::primary_id);
    let profile = args.first().and_then(Value::as_str).unwrap_or("default");
    let url = normalize_base_url(&url.unwrap_or_default());
    json!([primary, redact_display_url(&url), profile]).to_string()
}

fn os_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

fn err_json(msg: &str) -> Value {
    json!({ "ok": false, "error": sanitize_error_message(msg, &[]) })
}

fn abs_env(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
}

fn env_home() -> Option<PathBuf> {
    abs_env("HOME").or_else(|| abs_env("USERPROFILE"))
}

fn blocked_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(home) = env_home() {
        push(home.join(".hermes"));
    }
    if let Some(env_h) = abs_env("HERMES_HOME") {
        push(env_h);
    }
    for home in hermes_home::all_protected_hermes_homes() {
        push(home);
    }
    #[cfg(unix)]
    for root in SYS_ROOTS {
        push(PathBuf::from(root));
    }
    out
}

fn scope_context(blocked: &[PathBuf]) -> FileScopeContext {
    let mut hermes_homes = Vec::new();
    for root in blocked {
        hermes_homes.push(root.clone());
        if let Ok(canon) = fs::canonicalize(root)
            && !hermes_homes.contains(&canon)
        {
            hermes_homes.push(canon);
        }
    }
    FileScopeContext {
        hermes_homes,
        home_dir: env_home(),
        temp_dirs: vec![std::env::temp_dir()],
        ..FileScopeContext::default()
    }
}

fn has_dot_segment(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        || path
            .as_os_str()
            .as_encoded_bytes()
            .split(|&b| b == b'/' || (cfg!(windows) && b == b'\\'))
            .any(|seg| seg == b"." || seg == b"..")
}

fn is_under_blocked(candidate: &Path, blocked: &[PathBuf]) -> bool {
    blocked.iter().any(|root| {
        let canon = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        candidate.starts_with(root) || candidate.starts_with(&canon)
    })
}

fn is_blocked_or_sensitive(path: &Path, ctx: &FileScopeContext, blocked: &[PathBuf]) -> bool {
    is_under_blocked(path, blocked)
        || sensitive_file_block_reason(&path.to_string_lossy(), ctx).is_some()
}

fn validate_abs_entry_syntax(raw: &str) -> Result<PathBuf, &'static str> {
    if raw.trim().is_empty() || has_ctrl(raw) {
        return Err(INVALID_PATH_ERR);
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || has_dot_segment(path)
        || is_invalid_file_tail(path)
        || path.file_name().is_none()
        || path.parent().is_none()
    {
        return Err(INVALID_PATH_ERR);
    }
    Ok(path.to_path_buf())
}

fn resolve_checked_entry(
    path: &Path,
    ctx: &FileScopeContext,
    blocked: &[PathBuf],
    check_target: bool,
) -> Result<(PathBuf, PathBuf), &'static str> {
    if is_blocked_or_sensitive(path, ctx, blocked) {
        return Err(FORBIDDEN_PATH_ERR);
    }
    let Some(parent) = path.parent() else {
        return Err(INVALID_PATH_ERR);
    };
    let Some(name) = path.file_name() else {
        return Err(INVALID_PATH_ERR);
    };
    if !is_real_dir(parent) {
        return Err("Parent directory does not exist.");
    }
    let canon_parent = fs::canonicalize(parent).map_err(|_| "Parent directory does not exist.")?;
    let resolved = canon_parent.join(name);
    if is_blocked_or_sensitive(&canon_parent, ctx, blocked)
        || is_blocked_or_sensitive(&resolved, ctx, blocked)
    {
        return Err(FORBIDDEN_PATH_ERR);
    }
    if check_target
        && let Ok(canon_target) = fs::canonicalize(path)
        && is_blocked_or_sensitive(&canon_target, ctx, blocked)
    {
        return Err(FORBIDDEN_PATH_ERR);
    }
    Ok((canon_parent, resolved))
}

fn handle_sanitize_workspace_cwd(args: &[Value]) -> Value {
    let raw = args.first().and_then(Value::as_str);
    if os_denied() {
        let cwd = raw.map(str::trim).unwrap_or("");
        return json!({ "cwd": cwd, "sanitized": false });
    }
    let default_dir = load_default_project_dir().map(PathBuf::from);
    sanitize_workspace_cwd_with(raw, default_dir.as_deref(), env_home().as_deref())
}

pub(crate) fn sanitize_workspace_cwd_with(
    raw: Option<&str>,
    default_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> Value {
    let fallback = || {
        default_dir
            .into_iter()
            .chain(home_dir)
            .find_map(|p| {
                let c = fs::canonicalize(p).ok()?;
                c.is_dir().then(|| c.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    };
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return json!({ "cwd": fallback(), "sanitized": false });
    }
    if has_ctrl(trimmed) {
        return json!({ "cwd": fallback(), "sanitized": true });
    }
    let candidate = Path::new(trimmed);
    if candidate.is_absolute()
        && !has_dot_segment(candidate)
        && let Ok(canon) = fs::canonicalize(candidate)
        && canon.is_dir()
    {
        return json!({ "cwd": canon.to_string_lossy(), "sanitized": false });
    }
    json!({ "cwd": fallback(), "sanitized": true })
}

fn handle_trash_path(args: &[Value]) -> Value {
    let raw = args.first().and_then(Value::as_str).unwrap_or("");
    if let Err(msg) = validate_abs_entry_syntax(raw) {
        return err_json(msg);
    }
    if os_denied() || trash::real_trash_denied() {
        return err_json(DENIED_ERR);
    }
    let blocked = blocked_roots();
    let ctx = scope_context(&blocked);
    trash_path_with(args, &ctx, &blocked, |p| {
        trash::move_to_trash(p).map_err(|e| e.to_string())
    })
}

pub(crate) fn trash_path_with(
    args: &[Value],
    ctx: &FileScopeContext,
    blocked: &[PathBuf],
    mover: impl FnOnce(&Path) -> Result<(), String>,
) -> Value {
    let raw = args.first().and_then(Value::as_str).unwrap_or("");
    let path = match validate_abs_entry_syntax(raw) {
        Ok(p) => p,
        Err(msg) => return err_json(msg),
    };
    let (_, resolved) = match resolve_checked_entry(&path, ctx, blocked, false) {
        Ok(pair) => pair,
        Err(msg) => return err_json(msg),
    };
    match fs::symlink_metadata(&resolved) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return err_json("No such file or directory.");
        }
        Err(err) => return err_json(&err.to_string()),
    }
    match mover(&resolved) {
        Ok(()) => json!({ "ok": true }),
        Err(msg) => err_json(&msg),
    }
}

fn validate_new_basename(raw: &str) -> Result<&str, &'static str> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > MAX_BASENAME_BYTES
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || has_ctrl(name)
    {
        return Err("Invalid rename target.");
    }
    Ok(name)
}

fn handle_rename_path(args: &[Value]) -> Value {
    let raw_src = args.first().and_then(Value::as_str).unwrap_or("");
    let raw_name = args.get(1).and_then(Value::as_str).unwrap_or("");
    if let Err(msg) = validate_abs_entry_syntax(raw_src) {
        return err_json(msg);
    }
    if let Err(msg) = validate_new_basename(raw_name) {
        return err_json(msg);
    }
    if os_denied() {
        return err_json(DENIED_ERR);
    }
    let blocked = blocked_roots();
    let ctx = scope_context(&blocked);
    rename_path_in_ctx(raw_src, raw_name, &ctx, &blocked)
}

pub(crate) fn rename_path_in_ctx(
    raw_src: &str,
    raw_name: &str,
    ctx: &FileScopeContext,
    blocked: &[PathBuf],
) -> Value {
    let src = match validate_abs_entry_syntax(raw_src) {
        Ok(p) => p,
        Err(msg) => return err_json(msg),
    };
    let name = match validate_new_basename(raw_name) {
        Ok(n) => n,
        Err(msg) => return err_json(msg),
    };
    let (canon_parent, resolved_src) = match resolve_checked_entry(&src, ctx, blocked, true) {
        Ok(pair) => pair,
        Err(msg) => return err_json(msg),
    };
    if let Err(err) = fs::symlink_metadata(&resolved_src) {
        let msg = if err.kind() == ErrorKind::NotFound {
            "No such file or directory.".into()
        } else {
            err.to_string()
        };
        return err_json(&msg);
    }
    let dst = canon_parent.join(name);
    if is_blocked_or_sensitive(&dst, ctx, blocked) {
        return err_json(FORBIDDEN_PATH_ERR);
    }
    if dst == resolved_src {
        return json!({ "path": dst.to_string_lossy() });
    }
    if fs::symlink_metadata(&dst).is_ok() {
        return err_json(&format!("\"{name}\" already exists."));
    }
    match fs::rename(&resolved_src, &dst) {
        Ok(()) => json!({ "path": dst.to_string_lossy() }),
        Err(err) => err_json(&err.to_string()),
    }
}

fn handle_write_text_file(args: &[Value]) -> Value {
    let raw_path = args.first().and_then(Value::as_str).unwrap_or("");
    let Some(content) = args.get(1).and_then(Value::as_str) else {
        return err_json("File content must be a string.");
    };
    if let Err(msg) = validate_abs_entry_syntax(raw_path) {
        return err_json(msg);
    }
    if content.len() > MAX_WRITE_TEXT_BYTES {
        return err_json("Content exceeds the 8 MiB size limit.");
    }
    if os_denied() {
        return err_json(DENIED_ERR);
    }
    let blocked = blocked_roots();
    let ctx = scope_context(&blocked);
    write_text_file_in_ctx(raw_path, content, &ctx, &blocked)
}

pub(crate) fn write_text_file_in_ctx(
    raw_path: &str,
    content: &str,
    ctx: &FileScopeContext,
    blocked: &[PathBuf],
) -> Value {
    if content.len() > MAX_WRITE_TEXT_BYTES {
        return err_json("Content exceeds the 8 MiB size limit.");
    }
    let path = match validate_abs_entry_syntax(raw_path) {
        Ok(p) => p,
        Err(msg) => return err_json(msg),
    };
    let (_, resolved) = match resolve_checked_entry(&path, ctx, blocked, true) {
        Ok(pair) => pair,
        Err(msg) => return err_json(msg),
    };
    let existing_meta = match fs::symlink_metadata(&resolved) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return err_json(if meta.file_type().is_dir() {
                    "Path points to a directory."
                } else {
                    "Only regular files can be written."
                });
            }
            Some(meta)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return err_json(&err.to_string()),
    };
    #[cfg(unix)]
    let write_res = atomic_write_with_mode(
        &resolved,
        content.as_bytes(),
        existing_meta
            .as_ref()
            .map_or(0o600, |meta| meta.permissions().mode() & 0o777),
    );
    #[cfg(not(unix))]
    let write_res = {
        let _ = existing_meta;
        atomic_write_0600(&resolved, content.as_bytes())
    };
    match write_res {
        Ok(()) => json!({ "path": resolved.to_string_lossy() }),
        Err(err) => err_json(&err.to_string()),
    }
}

#[cfg(unix)]
fn atomic_write_with_mode(dest: &Path, body: &[u8], mode: u32) -> io::Result<()> {
    let inv = |m| io::Error::new(ErrorKind::InvalidInput, m);
    let not_regular = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| !m.file_type().is_file());
    if !dest.is_absolute() || is_invalid_file_tail(dest) {
        return Err(inv("destination path invalid"));
    }
    if not_regular(dest) {
        return Err(inv("destination is not a regular file"));
    }
    let Some(parent) = dest.parent().filter(|p| is_real_dir(p)) else {
        return Err(inv("Parent directory does not exist."));
    };
    let pid = std::process::id();
    let mut tmp = None;
    for _ in 0..8 {
        let seq = STAGED_SEQ.fetch_add(1, Ordering::Relaxed);
        let tag = RandomState::new().hash_one((pid, seq, SystemTime::now())) as u32;
        let candidate = parent.join(format!(".wings-write-{pid}-{seq}-{tag:08x}.part"));
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(wings_webview::policy::OPEN_NOFOLLOW_NONBLOCK);
        let mut file = match opts.open(&candidate) {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        let wrote = file
            .write_all(body)
            .and_then(|()| file.sync_all())
            .and_then(|()| file.set_permissions(fs::Permissions::from_mode(mode & 0o777)));
        drop(file);
        if let Err(err) = wrote {
            let _ = fs::remove_file(&candidate);
            return Err(err);
        }
        tmp = Some(candidate);
        break;
    }
    let Some(tmp) = tmp else {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "could not allocate unique file name",
        ));
    };
    let res = if is_real_dir(parent) && !not_regular(dest) {
        fs::rename(&tmp, dest)
    } else {
        Err(inv("destination is not a regular file"))
    };
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn normalize_image_ext(raw: &str) -> Option<(&'static str, &'static str)> {
    let trimmed = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    match trimmed.as_str() {
        "png" => Some(("png", "image/png")),
        "jpg" | "jpeg" => Some(("jpg", "image/jpeg")),
        "webp" => Some(("webp", "image/webp")),
        "gif" => Some(("gif", "image/gif")),
        "bmp" => Some(("bmp", "image/bmp")),
        _ => None,
    }
}

fn handle_save_image_buffer(args: &[Value]) -> Value {
    if os_denied() {
        return err_json(DENIED_ERR);
    }
    let Some(base) = app_log::config_dir() else {
        return err_json("Application data directory is unavailable.");
    };
    if let Err(msg) = ensure_private_dir(&base) {
        return err_json(&msg);
    }
    save_image_buffer_in(&base.join("composer-images"), args)
}

pub(crate) fn save_image_buffer_in(dir: &Path, args: &[Value]) -> Value {
    let Some(raw_b64) = args.first().and_then(Value::as_str) else {
        return err_json("Image data is required.");
    };
    let Some(raw_ext) = args.get(1).and_then(Value::as_str) else {
        return err_json("Image extension is required.");
    };
    let Some((ext, expected_mime)) = normalize_image_ext(raw_ext) else {
        return err_json("Unsupported image format.");
    };
    if raw_b64.is_empty() || raw_b64.len() > MAX_IMAGE_BASE64_BYTES {
        return err_json("Image data is empty or exceeds the size limit.");
    }
    let bytes = match decode_attachment_base64(raw_b64) {
        Ok(b) if !b.is_empty() && b.len() <= MAX_IMAGE_BUFFER_BYTES => b,
        _ => return err_json("Invalid image payload."),
    };
    if sniff_known_mime(&bytes) != expected_mime {
        return err_json("Image bytes do not match the requested format.");
    }
    match write_staged_file(dir, "composer-buf_", ext, &bytes) {
        Ok(path) => Value::String(path.to_string_lossy().into_owned()),
        Err(msg) => err_json(&msg),
    }
}

/// Resolves `window.hermesDesktop.requestMicrophoneAccess()` without touching live audio in tests.
/// Matches Desktop `electron/main.ts:14465-14471`: non-macOS returns `true`; macOS delegates to
/// `getUserMedia({ audio: true })` so WebKit's pinned Portal handler triggers macOS TCC.
pub(crate) fn request_microphone_access_for(denied: bool, is_macos: bool) -> Value {
    if denied {
        Value::Bool(false)
    } else if is_macos {
        json!({ "delegateToMedia": true })
    } else {
        Value::Bool(true)
    }
}

fn handle_request_microphone_access() -> Value {
    let denied = cfg!(test) || os_denied() || wings_platform::audio_in::real_audio_in_denied();
    request_microphone_access_for(denied, cfg!(target_os = "macos"))
}

fn handle_save_pasted_text(args: &[Value]) -> Value {
    if os_denied() {
        return err_json(DENIED_ERR);
    }
    let Some(base) = app_log::config_dir() else {
        return err_json("Application data directory is unavailable.");
    };
    if let Err(msg) = ensure_private_dir(&base) {
        return err_json(&msg);
    }
    save_pasted_text_in(&base.join("composer-pastes"), args)
}

pub(crate) fn save_pasted_text_in(dir: &Path, args: &[Value]) -> Value {
    let Some(text) = args.first().and_then(Value::as_str) else {
        return err_json("Pasted text is required.");
    };
    if text.is_empty() || text.contains('\0') {
        return err_json("Pasted text is empty or contains NUL bytes.");
    }
    if text.len() > MAX_PASTED_TEXT_BYTES {
        return err_json("Pasted text exceeds the 2 MiB size limit.");
    }
    match write_staged_file(dir, "paste_", "txt", text.as_bytes()) {
        Ok(path) => Value::String(path.to_string_lossy().into_owned()),
        Err(msg) => err_json(&msg),
    }
}

fn write_staged_file(dir: &Path, prefix: &str, ext: &str, body: &[u8]) -> Result<PathBuf, String> {
    ensure_private_dir(dir)?;
    if !is_real_dir(dir) {
        return Err("Staging directory is not a regular directory.".into());
    }
    prune_oldest_staged(dir, prefix, MAX_STAGED_FILES.saturating_sub(1));
    let pid = std::process::id();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for _ in 0..8 {
        let seq = STAGED_SEQ.fetch_add(1, Ordering::Relaxed);
        let tag = RandomState::new().hash_one((pid, seq, ts)) as u32;
        let path = dir.join(format!("{prefix}{ts}_{pid}-{seq}-{tag:08x}.{ext}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600)
            .custom_flags(wings_webview::policy::OPEN_NOFOLLOW_NONBLOCK);
        let mut file = match opts.open(&path) {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        };
        let wrote: io::Result<()> = (|| {
            #[cfg(unix)]
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(body)?;
            file.sync_all()
        })();
        drop(file);
        if let Err(err) = wrote {
            let _ = fs::remove_file(&path);
            return Err(err.to_string());
        }
        return Ok(path);
    }
    Err("Could not allocate a unique staged file name.".into())
}

fn prune_oldest_staged(dir: &Path, prefix: &str, keep: usize) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut entries = Vec::new();
    for entry in read.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with(prefix) {
            continue;
        }
        let path = dir.join(&name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        entries.push((mtime, name, path));
    }
    if entries.len() <= keep {
        return;
    }
    entries.sort_by(|a, b| (a.0, a.1.as_str()).cmp(&(b.0, b.1.as_str())));
    let drop_count = entries.len() - keep;
    for (_, _, path) in entries.into_iter().take(drop_count) {
        if is_real_dir(dir) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
#[path = "bridge_ops_ext_tests.rs"]
mod tests;
