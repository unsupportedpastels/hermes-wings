//! Extracted pure host-bridge helpers and path-open validation for `live_bridge`.

use crate::bridge_ops_plugin_files::{self as plugin_files, PluginFileGrantsStore};
use crate::globals::{WebViewHostGlobal, deep_link::ConfirmedDeepLinks};
use crate::plugin_watcher::{WatchChangeEvent, shared_watcher};
use crate::secondary::SecondarySurfaceHost;
use crate::upstream::bridge_ops;
use crate::workspace::WingsWorkspace;
use gpui::{
    App, BorrowAppContext, ClipboardItem, Context, Global, PathPromptOptions, SharedString, Window,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use wings_webview::bridge::{PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb};
use wings_webview::{
    DeferredBridgeOp, PortalBridgeToWeb, SecondarySurface, bridge_ok_response,
    embed::script::PORTAL_EMBED_BRIDGE_HANDLER,
};

pub(crate) const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_WATCH_EVENTS: usize = 128;
pub(crate) type HostOpReplyTarget = (SecondarySurface, Option<u64>);
pub(crate) type PathRes = Result<PathBuf, &'static str>;

pub(crate) fn first_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| Some(v.get(*k)?.as_str()?.trim()).filter(|s| !s.is_empty()))
}

pub(crate) fn try_parse_host_op(handler: &str, payload: &str) -> Option<PortalBridgeFromWeb> {
    let trusted = handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER;
    let is_op = |s: &str| {
        s.contains("guest.clipboard") || s.contains("guest.dialog") || s.contains("guest.notify")
    };
    if !trusted || payload.len() > MAX_BRIDGE_PAYLOAD_BYTES || !is_op(payload) {
        return None;
    }
    let m: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
    use PortalBridgeFromWeb as M;
    matches!(m, M::Clipboard { .. } | M::Dialog { .. } | M::Notify { .. }).then_some(m)
}

/// Parses UI-thread-owned `guest.bridge` calls (`pluginFiles.request`,
/// `signalDeepLinkReady`) before `WebViewHost` can emit a premature fallback reply.
pub(crate) fn try_parse_ui_bridge_call(
    handler: &str,
    payload: &str,
) -> Option<PortalBridgeFromWeb> {
    let trusted = handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER;
    let is_ui = |s: &str| {
        s.contains("guest.bridge")
            && (s.contains("pluginFiles.request") || s.contains("signalDeepLinkReady"))
    };
    if !trusted || payload.len() > MAX_BRIDGE_PAYLOAD_BYTES || !is_ui(payload) {
        return None;
    }
    let msg: PortalBridgeFromWeb = serde_json::from_str(payload).ok()?;
    match &msg {
        PortalBridgeFromWeb::BridgeCall { method, .. }
            if matches!(
                method.as_str(),
                "pluginFiles.request" | "signalDeepLinkReady"
            ) =>
        {
            Some(msg)
        }
        _ => None,
    }
}

/// Broadcasts an app-wide `msg` to every mounted secondary `WebViewHost`.
pub(crate) fn post_bridge_if_mounted(cx: &mut App, msg: PortalBridgeToWeb) -> bool {
    cx.has_global::<WebViewHostGlobal>()
        && cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            let mut sent = false;
            g.for_each_mounted(|host| {
                host.post_bridge_message(msg.clone());
                sent = true;
            });
            sent
        })
}

static ACTIVE_WATCH_PUMP: Mutex<u64> = Mutex::new(0);

struct WatchPumpGlobal {
    id: u64,
    task: Option<gpui::Task<()>>,
}

impl Global for WatchPumpGlobal {}

impl Drop for WatchPumpGlobal {
    fn drop(&mut self) {
        drop(self.task.take());
        let active = ACTIVE_WATCH_PUMP.lock().unwrap_or_else(|e| e.into_inner());
        if *active == self.id {
            shared_watcher().set_callback(Arc::new(|_| {}));
        }
    }
}

/// Attaches one bounded non-blocking watcher pump per GPUI `App` and clears
/// the shared callback on drop so a subsequent `App` never wakes a dead thread.
pub(crate) fn ensure_watch_event_pump(cx: &mut Context<WingsWorkspace>) {
    if cx.has_global::<WatchPumpGlobal>() {
        return;
    }
    let (tx, rx) = async_channel::bounded(MAX_WATCH_EVENTS);
    let id = {
        let mut active = ACTIVE_WATCH_PUMP.lock().unwrap_or_else(|e| e.into_inner());
        *active += 1;
        shared_watcher().set_callback(Arc::new(move |ev| {
            let _ = tx.try_send(ev);
        }));
        *active
    };
    let task = Some(spawn_watch_event_pump(rx, cx));
    cx.set_global(WatchPumpGlobal { id, task });
}

pub(crate) fn is_plugin_job_op(op: &DeferredBridgeOp) -> bool {
    matches!(
        op,
        DeferredBridgeOp::BridgeCall { method, .. }
            if matches!(method.as_str(), "probePluginRepo" | "installDesktopPlugin")
    )
}

pub(crate) fn plugin_files_revoke_target(op: &DeferredBridgeOp) -> Option<String> {
    match op {
        DeferredBridgeOp::BridgeCall { method, args, .. } if method == "pluginFiles.revoke" => args
            .first()
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

pub(crate) fn bridge_resp_removed_count(resp: &PortalBridgeToWeb) -> u64 {
    match resp {
        PortalBridgeToWeb::BridgeResponse {
            ok: true,
            payload: Some(p),
            ..
        } => p.get("removed").and_then(Value::as_u64).unwrap_or(0),
        _ => 0,
    }
}

/// Delivers a `pluginFiles.request` reply and notifies mounted guests when a
/// non-null folder grant was added.
pub(crate) fn deliver_plugin_files_reply(
    host: &SecondarySurfaceHost,
    target: Option<HostOpReplyTarget>,
    id: &str,
    plugin_id: String,
    reply: Value,
    cx: &mut App,
) -> bool {
    let changed = reply.get("folder").is_some_and(|v| !v.is_null());
    let ok = deliver_host_op_reply(host, target, id, reply, cx);
    if ok && changed {
        post_bridge_if_mounted(cx, PortalBridgeToWeb::PluginFilesChanged { plugin_id });
    }
    ok
}

/// Replies `{ ok: true }` for `signalDeepLinkReady` and drains queued confirmed
/// deep links when the calling workspace owns the mounted webview slot.
pub(crate) fn handle_signal_deep_link_ready(
    host: &SecondarySurfaceHost,
    id: &str,
    target: Option<HostOpReplyTarget>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !deliver_host_op_reply(host, target, id, json!({ "ok": true }), cx) {
        return;
    }
    host.link_subscription
        .set(target.and_then(|(_, generation)| generation));
    deliver_confirmed_links(host, cx);
}

pub(crate) fn deliver_confirmed_links(host: &SecondarySurfaceHost, cx: &mut App) {
    let Some((_, Some(generation))) = owned_host_op_target(host, cx) else {
        return;
    };
    if host.link_subscription.get() != Some(generation) || !cx.has_global::<ConfirmedDeepLinks>() {
        return;
    }
    let drained = cx.update_global::<ConfirmedDeepLinks, _>(|g, _| g.drain_for(host.window_id));
    for payload in drained {
        host.post_if_mounted(cx, || PortalBridgeToWeb::DeepLink { payload });
    }
}

/// Drains watcher change events on the UI thread, coalescing bursts by watch id.
pub(crate) fn spawn_watch_event_pump(
    watch_rx: async_channel::Receiver<WatchChangeEvent>,
    cx: &App,
) -> gpui::Task<()> {
    cx.spawn(async move |cx| {
        while let Ok(first) = watch_rx.recv().await {
            let mut batch = HashMap::from([(first.id.clone(), first)]);
            while let Ok(ev) = watch_rx.try_recv() {
                batch.insert(ev.id.clone(), ev);
            }
            cx.update(|cx| {
                for ev in batch.into_values() {
                    crate::plugin_host::file_changed(&ev, cx);
                    let msg = PortalBridgeToWeb::PreviewFileChanged {
                        id: ev.id,
                        path: ev.path,
                        url: ev.url,
                    };
                    post_bridge_if_mounted(cx, msg);
                }
            });
        }
    })
}

/// Validates and runs a `pluginFiles.request` directory picker on the UI thread,
/// persisting any granted folder off-thread and emitting `PluginFilesChanged`.
pub(crate) fn spawn_plugin_files_request(
    ws: &WingsWorkspace,
    id: &str,
    args: &[Value],
    t: Option<HostOpReplyTarget>,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(t) = t.filter(|&t| slot_target_is_live(&ws.secondary, t, cx)) else {
        return;
    };
    let fail = |v: Value, cx: &mut Context<WingsWorkspace>| {
        let _ = deliver_host_op_reply(&ws.secondary, Some(t), id, v, cx);
    };
    let p = match plugin_files::prepare_plugin_files_request(args) {
        Ok(p) => p,
        Err(e) => return fail(e.to_json(), cx),
    };
    let dir = bridge_ops::store_dir(ws.secondary.upstream());
    let Some(st) = (!crate::live_bridge::os_denied())
        .then(|| PluginFileGrantsStore::open_or_default(dir))
        .flatten()
    else {
        return fail(json!({ "ok": false, "error": "unavailable" }), cx);
    };
    let opts = PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(p.title.into()),
    };
    let (req_id, pid, rx) = (id.to_owned(), p.plugin_id, cx.prompt_for_paths(opts));
    let picked = async move {
        rx.await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .and_then(|v| v.into_iter().next())
    };
    spawn_plugin_files_finish(req_id, pid, t, st, picked, w, cx);
}

fn spawn_plugin_files_finish(
    req_id: String,
    pid: String,
    t: HostOpReplyTarget,
    st: PluginFileGrantsStore,
    picked_fut: impl Future<Output = Option<PathBuf>> + 'static,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    cx.spawn_in(w, async move |weak, cx| {
        let picked = picked_fut.await;
        let live = weak
            .update(cx, |s, cx| slot_target_is_live(&s.secondary, t, cx))
            .unwrap_or(false);
        if !live {
            return;
        }
        let p2 = pid.clone();
        let reply = crate::live_bridge::run_off_thread("wings-plugin-files", move || {
            plugin_files::finish_plugin_files_request(&st, &p2, picked.as_deref())
        })
        .await
        .unwrap_or_else(|| json!({ "ok": false, "error": "unavailable" }));
        let _ = weak.update(cx, |s, cx| {
            if slot_target_is_live(&s.secondary, t, cx) {
                deliver_plugin_files_reply(&s.secondary, Some(t), &req_id, pid, reply, cx);
            }
        });
    })
    .detach();
}

/// Returns `(surface, Some(generation))` only when `host` owns its window's slot
/// and its `slot_handle` matches `current_handle()`.
pub(crate) fn owned_host_op_target(
    host: &SecondarySurfaceHost,
    cx: &App,
) -> Option<HostOpReplyTarget> {
    if !host.owns_slot(cx) {
        return None;
    }
    let cur = host.with_host(cx, |h| h.current_handle()).flatten()?;
    (host.slot_handle == Some(cur)).then_some((cur.surface(), Some(cur.generation())))
}

fn slot_target_is_live(host: &SecondarySurfaceHost, target: HostOpReplyTarget, cx: &App) -> bool {
    target.1.is_some() && owned_host_op_target(host, cx) == Some(target)
}

#[cfg(test)]
pub(crate) fn current_host_op_target(
    host: &SecondarySurfaceHost,
    cx: &App,
) -> Option<HostOpReplyTarget> {
    host.with_host(cx, |h| {
        let surface = h.current_surface()?;
        let gen_id = host
            .slot_handle
            .filter(|sh| sh.surface() == surface)
            .or_else(|| h.current_handle().filter(|sh| sh.surface() == surface))
            .map(|sh| sh.generation());
        Some((surface, gen_id))
    })
    .flatten()
}

pub(crate) fn deliver_host_op_reply(
    host: &SecondarySurfaceHost,
    target: Option<HostOpReplyTarget>,
    id: &str,
    payload: Value,
    cx: &mut App,
) -> bool {
    let Some((surface, Some(gen_id))) = target else {
        return false;
    };
    host.deliver_bridge_response(surface, gen_id, bridge_ok_response(id, payload), cx)
}

pub(crate) fn handle_clipboard_op(op: &str, text: Option<&str>, cx: &mut App) -> Value {
    match op {
        "readText" => {
            let text = cx
                .read_from_clipboard()
                .and_then(|i| i.text())
                .unwrap_or_default();
            json!({ "ok": true, "text": text })
        }
        "writeText" => {
            cx.write_to_clipboard(ClipboardItem::new_string(text.unwrap_or_default().into()));
            json!({ "ok": true })
        }
        _ => json!({ "ok": false, "unsupported": true }),
    }
}

fn abs_os(v: Option<std::ffi::OsString>) -> Option<PathBuf> {
    v.map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
}

fn env_home() -> Option<PathBuf> {
    abs_os(std::env::var_os("HOME")).or_else(|| abs_os(std::env::var_os("USERPROFILE")))
}

pub(crate) fn parse_path_prompt_options(opts: &Value) -> PathPromptOptions {
    let props = opts.get("properties").and_then(Value::as_array);
    let has = |n: &str| props.is_some_and(|a| a.iter().any(|v| v.as_str() == Some(n)));
    let flag = |ks: &[&str]| ks.iter().find_map(|k| opts.get(*k)?.as_bool());
    let directories = flag(&["directories", "directory"]).unwrap_or_else(|| has("openDirectory"));
    let files = flag(&["files"]).unwrap_or_else(|| has("openFile") || !directories);
    let multiple = flag(&["multiple"]).unwrap_or_else(|| has("multiSelections"));
    let p = first_str(opts, &["prompt", "buttonLabel", "title"]);
    PathPromptOptions {
        files,
        directories,
        multiple,
        prompt: p.map(|s| SharedString::from(s.to_owned())),
    }
}

pub(crate) fn parse_save_prompt_target(opts: &Value) -> (PathBuf, Option<String>) {
    let fb = || {
        env_home()
            .filter(|p| p.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    };
    let (dir, fallback_name) = match first_str(opts, &["defaultPath", "directory"]).map(Path::new) {
        Some(p) if p.is_dir() => (p.to_path_buf(), None),
        Some(p) => (
            p.parent()
                .filter(|d| d.is_dir())
                .map_or_else(fb, Path::to_path_buf),
            p.file_name().map(|n| n.to_string_lossy().into_owned()),
        ),
        None => (fb(), None),
    };
    let ks = &["suggestedName", "defaultName", "filename", "fileName"];
    let name = first_str(opts, ks).map(str::to_owned).or(fallback_name);
    (dir, name)
}

fn has_parent_dir(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
    }) || (cfg!(windows)
        && path
            .as_os_str()
            .as_encoded_bytes()
            .split(|&b| matches!(b, b'/' | b'\\'))
            .any(|seg| seg == b".."))
}

fn normalized_lexical(path: &Path) -> PathBuf {
    path.components().collect()
}

fn canonical_with_tail(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            let mut out = canon;
            for part in missing.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cur.file_name() else {
            return normalized_lexical(path);
        };
        missing.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return normalized_lexical(path);
        };
        cur = parent;
    }
}

fn matches_allowed_root(candidate: &Path, allowed_root: &Path) -> bool {
    let cand_lex = normalized_lexical(candidate);
    let allow_lex = normalized_lexical(allowed_root);
    cand_lex == allow_lex || canonical_with_tail(candidate) == canonical_with_tail(allowed_root)
}

fn no_symlink_between_parent_and_root(allowed_root: &Path) -> bool {
    let Some(parent) = allowed_root.parent() else {
        return false;
    };
    if let Ok(meta) = std::fs::symlink_metadata(allowed_root) {
        return meta.file_type().is_dir();
    }
    if let Ok(meta) = std::fs::symlink_metadata(parent) {
        return meta.file_type().is_dir();
    }
    true
}

/// File extensions the OS runs, installs, mounts, or hands to an interpreter
/// when opened (matches `apps/desktop/electron/local-filesystem-path.ts`).
pub(crate) const LAUNCHABLE_EXTENSIONS: &[&str] = &[
    // Windows executables, installers, scripts and shell shortcuts.
    ".exe",
    ".com",
    ".scr",
    ".pif",
    ".cpl",
    ".msc",
    ".msi",
    ".msp",
    ".mst",
    ".msix",
    ".msixbundle",
    ".appx",
    ".appxbundle",
    ".appinstaller",
    ".application",
    ".appref-ms",
    ".gadget",
    ".bat",
    ".cmd",
    ".ps1",
    ".psm1",
    ".psd1",
    ".ps1xml",
    ".psc1",
    ".vb",
    ".vbs",
    ".vbe",
    ".js",
    ".jse",
    ".ws",
    ".wsf",
    ".wsh",
    ".wsc",
    ".hta",
    ".chm",
    ".lnk",
    ".url",
    ".scf",
    ".inf",
    ".reg",
    ".settingcontent-ms",
    ".shs",
    ".shb",
    ".msu",
    ".website",
    ".library-ms",
    ".search-ms",
    ".searchconnector-ms",
    ".diagcab",
    // macOS bundles, installers, disk images and launchers.
    ".app",
    ".pkg",
    ".mpkg",
    ".dmg",
    ".command",
    ".tool",
    ".terminal",
    ".workflow",
    ".action",
    ".scpt",
    ".scptd",
    ".applescript",
    ".prefpane",
    ".kext",
    ".saver",
    ".screensaver",
    ".webloc",
    ".term",
    // Location files open the URL, file or share they name; profiles start an install.
    ".inetloc",
    ".fileloc",
    ".afploc",
    ".ftploc",
    ".vncloc",
    ".mailloc",
    ".mobileconfig",
    ".provisionprofile",
    ".mobileprovision",
    // Linux launchers and packages.
    ".desktop",
    ".appimage",
    ".run",
    ".bin",
    ".deb",
    ".rpm",
    ".snap",
    ".flatpak",
    ".flatpakref",
    // Scripts any OS can associate with an interpreter.
    ".sh",
    ".bash",
    ".zsh",
    ".fish",
    ".csh",
    ".ksh",
    ".py",
    ".pyw",
    ".pyz",
    ".pl",
    ".rb",
    ".php",
    ".jar",
    ".jnlp",
];

/// Returns `true` when `path`'s basename carries an ASCII case-insensitive
/// extension in [`LAUNCHABLE_EXTENSIONS`], ignoring trailing slashes, dots,
/// spaces, and (on Windows) alternate data stream suffixes.
pub(crate) fn is_launchable_extension(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    let base = if cfg!(windows) {
        base.split(':').next().unwrap_or(base)
    } else {
        base
    };
    let name = base.trim_end_matches(['.', ' ']);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || ext.is_empty() {
        return false;
    }
    LAUNCHABLE_EXTENSIONS
        .iter()
        .any(|candidate| candidate[1..].eq_ignore_ascii_case(ext))
}

/// Returns `true` when a validated host path should be revealed in the OS file
/// manager rather than passed to `open_with_system` (fails closed to reveal).
pub(crate) fn should_reveal_host_path(op: &str, raw: &Path, canonical: &Path) -> bool {
    !matches!(op, "openDir" | "openPath")
        || is_launchable_extension(raw)
        || is_launchable_extension(canonical)
}

/// Validates a host path for `revealPath` or `openDir`.
///
/// Blocks the local Hermes homes (`.env`, `config.yaml`, `sessions/`, keys)
/// while carving out only the resolved app-level `desktop-plugins` root (and
/// its real descendants). When `require_dir` is `true` (`openDir`), creates the
/// `desktop-plugins` root if it does not yet exist.
pub(crate) fn validate_host_open_path(raw: &str, require_dir: bool) -> PathRes {
    let mut blocked: Vec<PathBuf> = env_home().map(|h| h.join(".hermes")).into_iter().collect();
    if let Some(env_h) = abs_os(std::env::var_os("HERMES_HOME"))
        && !blocked.contains(&env_h)
    {
        blocked.push(env_h);
    }
    for home in wings_platform::hermes_home::all_protected_hermes_homes() {
        if !blocked.contains(&home) {
            blocked.push(home);
        }
    }
    let allowed: Vec<PathBuf> = wings_platform::hermes_home::desktop_plugins_root()
        .into_iter()
        .collect();
    validate_host_open_path_with_allow(raw, require_dir, &blocked, &allowed, require_dir)
}

/// Validates `raw` against `blocked` directories with no carve-out roots.
#[cfg(test)]
pub(crate) fn validate_host_open_path_against(r: &str, d: bool, blk: &[PathBuf]) -> PathRes {
    validate_host_open_path_with_allow(r, d, blk, &[], false)
}

/// Validates `raw` against `blocked` directories while permitting `allowed_roots`
/// (and their canonical descendants). When `create_allowed_dir` and `require_dir`
/// are both `true`, creates an exact matching `allowed_roots` directory on demand.
pub(crate) fn validate_host_open_path_with_allow(
    raw: &str,
    require_dir: bool,
    blocked: &[PathBuf],
    allowed_roots: &[PathBuf],
    create_allowed_dir: bool,
) -> PathRes {
    let trimmed = raw.trim();
    let candidate = Path::new(trimmed);
    if trimmed.is_empty() || trimmed.contains('\0') || !candidate.is_absolute() {
        return Err("invalid_path");
    }
    if create_allowed_dir
        && require_dir
        && !has_parent_dir(candidate)
        && std::fs::symlink_metadata(candidate).is_err()
        && let Some(root) = allowed_roots
            .iter()
            .find(|a| matches_allowed_root(candidate, a) && no_symlink_between_parent_and_root(a))
    {
        std::fs::create_dir_all(root).map_err(|_| "not_found")?;
    }
    let canon = std::fs::canonicalize(candidate).map_err(|_| "not_found")?;
    let canonical = |p: &PathBuf| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
    let allowed = allowed_roots.iter().any(|root| {
        std::fs::canonicalize(root).is_ok_and(|canon_root| canon.starts_with(canon_root))
    });
    if !allowed && blocked.iter().any(|p| canon.starts_with(canonical(p))) {
        return Err("forbidden");
    }
    if require_dir && !canon.is_dir() {
        return Err("not_a_directory");
    }
    Ok(canon)
}

#[cfg(test)]
#[path = "live_bridge_helpers_tests.rs"]
mod tests;
