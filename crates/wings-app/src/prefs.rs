//! Persistent UI preferences stored in `wings-prefs.json` under the
//! `wings_platform` config directory (guarded against test/headless disk I/O).
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::MutexGuard;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use wings_protocol::credentials::os_keychain_denied;
use wings_shell::model::{
    ShellAction, ShellState, clamp_overview_width, clamp_rail_width, clamp_sidebar_width,
};
use wings_webview::guards::real_web_view_denied;
#[path = "prefs_aux.rs"]
pub(crate) mod prefs_aux;
pub use prefs_aux::*;
#[path = "prefs_notif.rs"]
mod prefs_notif;
pub use prefs_notif::*;
#[path = "prefs_agent_sections.rs"]
pub(crate) mod agent_sections;
#[path = "prefs_default_agent.rs"]
pub(crate) mod default_agent;
#[path = "prefs_last_chat.rs"]
pub(crate) mod last_chat;
#[path = "prefs_tab_bar.rs"]
pub(crate) mod tab_bar;
#[path = "prefs_theme.rs"]
pub(crate) mod theme;
#[path = "prefs_writer.rs"]
pub(crate) mod writer;
pub(crate) use writer::SAVE_DEBOUNCE;
pub(crate) use writer::record_write as record_atomic_write;
pub(crate) use writer::schedule_shared_ui_prefs_update;
pub const PREFS_FILE_NAME: &str = "wings-prefs.json";
pub const HIDDEN_STATUS_ITEMS_KEY: &str = "hidden_status_items";
/// Auxiliary JSON key storing sidebar agent keys hidden from the `Agents` section.
pub const HIDDEN_SIDEBAR_AGENTS_KEY: &str = "hidden_sidebar_agents";
pub const DISMISSED_NOTIFICATIONS_KEY: &str = "dismissed_notifications";
pub const MAX_DISMISSED_NOTIFICATIONS: usize = 64;
pub const MAX_PREFS_BYTES: u64 = 2 * 1024 * 1024 + 128 * 1024;
#[cfg(test)]
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
/// Lightweight persisted UI preferences for `hermes-wings`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiPrefs {
    pub skin: String,
    pub theme_dark: Option<bool>,
    pub theme_system: Option<bool>,
    pub theme_palette: Option<wings_ui::CustomSkin>,
    pub rail_collapsed: Option<bool>,
    pub rail_width: Option<f32>,
    pub sidebar_open: Option<bool>,
    pub status_bar_open: Option<bool>,
    pub sidebar_width: Option<f32>,
    pub overview_width: Option<f32>,
}
impl UiPrefs {
    /// Captures persistable UI preferences from `skin`, `theme_dark`, and `shell`.
    pub fn from_shell(skin: &str, theme_dark: bool, shell: &ShellState) -> Self {
        Self {
            skin: skin.to_owned(),
            theme_dark: Some(theme_dark),
            rail_collapsed: Some(shell.rail_collapsed),
            rail_width: Some(shell.rail.width),
            sidebar_open: Some(shell.sidebar_open),
            status_bar_open: Some(shell.status_bar_open),
            sidebar_width: Some(shell.sidebar_width),
            overview_width: Some(shell.overview_width),
            ..Self::default()
        }
    }
    /// Applies saved pane visibility and widths onto `shell` when present.
    pub fn apply_to_shell(&self, shell: &mut ShellState) {
        if let Some(open) = self.sidebar_open {
            shell.sidebar_open = open;
        }
        if let Some(open) = self.status_bar_open {
            shell.status_bar_open = open;
        }
        if let Some(width) = self.rail_width {
            shell.rail.width = width;
        }
        if let Some(width) = self.sidebar_width {
            shell.set_sidebar_width(width);
        }
        if let Some(width) = self.overview_width {
            shell.set_overview_width(width);
        }
    }
}
pub(crate) const fn is_persisted_shell_action(action: &ShellAction) -> bool {
    matches!(action, ShellAction::Rail(a) if a.settles())
        || matches!(
            action,
            ShellAction::ToggleRail
                | ShellAction::ToggleSidebar
                | ShellAction::ToggleStatusBar
                | ShellAction::ResizeSidebar(_)
                | ShellAction::ResizeOverview(_)
                | ShellAction::ResetPaneWidths
        )
}
/// Default `wings-prefs.json` path, or `None` when isolation guards are active.
pub fn default_path() -> Option<PathBuf> {
    if real_web_view_denied() || os_keychain_denied() {
        return None;
    }
    wings_platform::app_log::config_dir().map(|dir| dir.join(PREFS_FILE_NAME))
}
fn parse_width(obj: &Map<String, Value>, key: &str, clamp: fn(f32) -> f32) -> Option<f32> {
    let width = obj.get(key).and_then(Value::as_f64)? as f32;
    width.is_finite().then(|| clamp(width))
}
fn sanitize_project_dir(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.contains('\0')).then(|| trimmed.to_owned())
}
fn sanitize_status_item_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.contains('\0') && !trimmed.chars().any(char::is_whitespace))
        .then(|| trimmed.to_owned())
}
fn sanitize_id_list<'a>(
    items: impl IntoIterator<Item = &'a str>,
    max_tail: Option<usize>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in items {
        if let Some(clean) = sanitize_status_item_id(raw)
            && seen.insert(clean.clone())
        {
            out.push(clean);
        }
    }
    if let Some(cap) = max_tail
        && out.len() > cap
    {
        out.drain(..out.len() - cap);
    }
    out
}
fn parse_id_list(value: &Value, max_tail: Option<usize>) -> Option<Vec<String>> {
    Some(sanitize_id_list(
        value.as_array()?.iter().filter_map(Value::as_str),
        max_tail,
    ))
}
fn parse_theme_dark(obj: &Map<String, Value>) -> Option<bool> {
    if let Some(dark) = obj.get("theme_dark").and_then(Value::as_bool) {
        return Some(dark);
    }
    match obj
        .get("mode")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("dark") => Some(true),
        Some("light") => Some(false),
        _ => None,
    }
}
fn invalid_input(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}
fn split_prefs_path(path: &Path) -> io::Result<(&Path, PathBuf)> {
    let raw = path.to_string_lossy();
    let (Some(name), Some(raw_parent)) = (path.file_name(), path.parent()) else {
        return Err(invalid_input("invalid prefs path"));
    };
    let parent = raw_parent.components().as_path();
    let bad_tail = raw.ends_with(['/', '\\']) || raw.ends_with("/.") || raw.ends_with("\\.");
    if raw.is_empty() || raw.contains('\0') || bad_tail || !parent.is_absolute() {
        return Err(invalid_input("invalid prefs path"));
    }
    Ok((parent, parent.join(name)))
}
#[cfg(test)]
thread_local! {
    static READ_PREFS_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
pub(crate) fn read_prefs_object_disk(path: &Path) -> Option<Map<String, Value>> {
    #[cfg(test)]
    READ_PREFS_COUNT.with(|c| c.set(c.get() + 1));
    let (parent, dest) = split_prefs_path(path).ok()?;
    let (file, len) = is_real_dir(parent).then(|| open_regular_readonly(&dest).ok())??;
    let mut buf = Vec::new();
    let ok = len <= MAX_PREFS_BYTES
        && file.take(MAX_PREFS_BYTES + 1).read_to_end(&mut buf).is_ok()
        && buf.len() as u64 <= MAX_PREFS_BYTES;
    ok.then(|| serde_json::from_slice(&buf).ok())??
}
pub(crate) fn read_prefs_object(path: &Path) -> Option<Map<String, Value>> {
    let disk = read_prefs_object_disk(path);
    if let Some(Some(saver)) = SAVER.get() {
        return saver.overlay_disk(path, disk);
    }
    disk
}
pub(crate) fn read_cached_prefs(path: &Path) -> Option<Map<String, Value>> {
    if let Some(saver) = global_saver() {
        if let Some(hit) = saver.read_cached(path) {
            return hit;
        }
        let disk = read_prefs_object_disk(path);
        if let Some(ref obj) = disk {
            saver.seed_cache(path, obj);
        }
        return saver.overlay_disk(path, disk);
    }
    read_prefs_object_disk(path)
}
pub(crate) fn write_prefs_if_changed(
    path: &Path,
    prev: Option<&Map<String, Value>>,
    obj: &Map<String, Value>,
) -> io::Result<()> {
    if prev == Some(obj) {
        return Ok(());
    }
    write_prefs_object(path, obj)
}
pub(crate) fn write_prefs_object(path: &Path, obj: &Map<String, Value>) -> io::Result<()> {
    let body = serde_json::to_vec_pretty(obj)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if body.len() as u64 > MAX_PREFS_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "too large"));
    }
    let (parent, dest) = split_prefs_path(path)?;
    ensure_private_dir(parent).map_err(invalid_input)?;
    crate::damaged_files::keep_aside(&dest, MAX_PREFS_BYTES);
    atomic_write_0600(&dest, &body)
}
/// Snapshot of `prefs.rs`-owned keys parsed from a single read of
/// `wings-prefs.json`, paired with the raw JSON map so sibling modules can
/// parse auxiliary keys without reading disk a second time.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StartupPrefsBundle {
    pub(crate) ui: UiPrefs,
    pub(crate) default_project_dir: Option<String>,
    pub(crate) hidden_status_items: Option<Vec<String>>,
    pub(crate) hidden_sidebar_agents: Option<Vec<String>>,
    pub(crate) dismissed_notifications: Vec<String>,
    pub(crate) raw: Map<String, Value>,
}
impl StartupPrefsBundle {
    fn from_map(raw: Map<String, Value>) -> Self {
        Self {
            ui: parse_ui_prefs(&raw),
            default_project_dir: parse_default_project_dir(&raw),
            hidden_status_items: parse_hidden_status_items(&raw),
            hidden_sidebar_agents: parse_hidden_agents(&raw),
            dismissed_notifications: parse_dismissed_notifications(&raw),
            raw,
        }
    }
}
fn parse_ui_prefs(obj: &Map<String, Value>) -> UiPrefs {
    let b = |k| obj.get(k).and_then(Value::as_bool);
    let mut ui = UiPrefs {
        theme_dark: parse_theme_dark(obj),
        rail_collapsed: b("rail_collapsed"),
        rail_width: parse_width(obj, "rail_width", clamp_rail_width),
        sidebar_open: b("sidebar_open"),
        status_bar_open: b("status_bar_open"),
        sidebar_width: parse_width(obj, "sidebar_width", clamp_sidebar_width),
        overview_width: parse_width(obj, "overview_width", clamp_overview_width),
        ..UiPrefs::default()
    };
    theme::parse(obj, &mut ui);
    ui
}
fn parse_default_project_dir(obj: &Map<String, Value>) -> Option<String> {
    obj.get("default_project_dir")
        .and_then(Value::as_str)
        .and_then(sanitize_project_dir)
}
fn parse_hidden_status_items(obj: &Map<String, Value>) -> Option<Vec<String>> {
    obj.get(HIDDEN_STATUS_ITEMS_KEY)
        .and_then(|v| parse_id_list(v, None))
}
fn parse_hidden_agents(obj: &Map<String, Value>) -> Option<Vec<String>> {
    obj.get(HIDDEN_SIDEBAR_AGENTS_KEY)
        .and_then(|v| parse_id_list(v, None))
}
fn parse_dismissed_notifications(obj: &Map<String, Value>) -> Vec<String> {
    obj.get(DISMISSED_NOTIFICATIONS_KEY)
        .and_then(|v| parse_id_list(v, Some(MAX_DISMISSED_NOTIFICATIONS)))
        .unwrap_or_default()
}
/// Reads `path` once using the symlink-safe, size-bounded prefs reader and
/// parses all `prefs.rs`-owned keys into a [`StartupPrefsBundle`] (defaults on
/// missing, corrupt, symlinked, relative, non-object, or `> MAX_PREFS_BYTES` input).
pub(crate) fn load_startup_bundle_from(path: &Path) -> StartupPrefsBundle {
    read_prefs_object(path).map_or_else(StartupPrefsBundle::default, StartupPrefsBundle::from_map)
}
/// Reads [`default_path`] once into a [`StartupPrefsBundle`], returning
/// defaults under isolation guards or when missing/invalid.
pub(crate) fn load_startup_bundle() -> StartupPrefsBundle {
    default_path().map_or_else(StartupPrefsBundle::default, |p| {
        crate::damaged_files::keep_aside(&p, MAX_PREFS_BYTES);
        let bundle = load_startup_bundle_from(&p);
        if let Some(saver) = global_saver() {
            saver.seed_cache(&p, &bundle.raw);
        }
        bundle
    })
}
/// Loads [`UiPrefs`] from `path` (default on missing, corrupt, or `> MAX_PREFS_BYTES`),
/// validating `skin`, dropping non-finite widths, and clamping valid widths.
pub fn load_from(path: &Path) -> UiPrefs {
    read_prefs_object(path).map_or_else(UiPrefs::default, |obj| parse_ui_prefs(&obj))
}
fn build_ui_prefs_object(
    prev_raw: Option<&Map<String, Value>>,
    prefs: &UiPrefs,
) -> Map<String, Value> {
    let prev = prev_raw
        .cloned()
        .map_or_else(StartupPrefsBundle::default, StartupPrefsBundle::from_map);
    let mut obj = Map::new();
    let sw = prefs.sidebar_width.filter(|w| w.is_finite());
    let ow = prefs.overview_width.filter(|w| w.is_finite());
    for (k, v) in [
        ("skin", json!(prefs.skin)),
        ("theme_dark", json!(prefs.theme_dark)),
        ("rail_collapsed", json!(prefs.rail_collapsed)),
        ("rail_width", json!(prefs.rail_width)),
        ("sidebar_open", json!(prefs.sidebar_open)),
        ("sidebar_width", json!(sw)),
        ("overview_width", json!(ow)),
    ] {
        obj.insert(k.to_owned(), v);
    }
    if let Some(open) = prefs.status_bar_open.or(prev.ui.status_bar_open) {
        obj.insert("status_bar_open".to_owned(), Value::Bool(open));
    }
    if let Some(dir) = prev.default_project_dir {
        obj.insert("default_project_dir".to_owned(), Value::String(dir));
    }
    if let Some(items) = prev.hidden_status_items {
        obj.insert(HIDDEN_STATUS_ITEMS_KEY.to_owned(), json!(items));
    }
    if let Some(items) = prev.hidden_sidebar_agents {
        obj.insert(HIDDEN_SIDEBAR_AGENTS_KEY.to_owned(), json!(items));
    }
    if !prev.dismissed_notifications.is_empty() {
        obj.insert(
            DISMISSED_NOTIFICATIONS_KEY.to_owned(),
            json!(prev.dismissed_notifications),
        );
    }
    prefs_notif::preserve(&prev.raw, &mut obj);
    prefs_aux::preserve_aux_keys(&prev.raw, &mut obj);
    crate::interface_mode::dock_order::preserve(&prev.raw, &mut obj);
    tab_bar::preserve(&prev.raw, &mut obj);
    default_agent::preserve(&prev.raw, &mut obj);
    last_chat::preserve(&prev.raw, &mut obj);
    theme::write(&prev.raw, prefs, &mut obj);
    agent_sections::preserve(&prev.raw, &mut obj);
    obj
}
fn save_to_unlocked(path: &Path, prefs: &UiPrefs) -> io::Result<()> {
    let prev = read_prefs_object_disk(path);
    let obj = build_ui_prefs_object(prev.as_ref(), prefs);
    write_prefs_if_changed(path, prev.as_ref(), &obj)
}
fn apply_ui_and_patches_locked(
    path: &Path,
    ui: Option<&UiPrefs>,
    patches: &[writer::Patch],
) -> io::Result<Map<String, Value>> {
    let _guard = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = read_prefs_object_disk(path);
    let mut obj = match ui {
        Some(prefs) => build_ui_prefs_object(prev.as_ref(), prefs),
        None => prev.clone().unwrap_or_default(),
    };
    for patch in patches {
        (patch.apply)(&mut obj);
    }
    write_prefs_if_changed(path, prev.as_ref(), &obj)?;
    Ok(obj)
}
fn save_to_locked(path: &Path, prefs: &UiPrefs) -> io::Result<()> {
    let _guard = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    save_to_unlocked(path, prefs)
}
/// Runs `f` while holding the shared prefs-file I/O lock and invalidates the
/// background saver's last-written snapshot so subsequent saves are not skipped.
/// Callers must invoke [`flush_pending_saves`] before entering (never inside).
pub(crate) fn with_prefs_io_lock<R>(f: impl FnOnce() -> R) -> R {
    struct InvalidateOnDrop;
    impl Drop for InvalidateOnDrop {
        fn drop(&mut self) {
            if let Some(Some(saver)) = SAVER.get() {
                saver.invalidate_last();
            }
        }
    }
    let _guard = IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _invalidate = InvalidateOnDrop;
    f()
}
pub(crate) fn update_prefs(path: &Path, f: impl FnOnce(&mut Map<String, Value>)) -> io::Result<()> {
    flush_pending_saves();
    with_prefs_io_lock(|| {
        let prev = read_prefs_object_disk(path);
        let mut obj = prev.clone().unwrap_or_default();
        f(&mut obj);
        write_prefs_if_changed(path, prev.as_ref(), &obj)
    })
}
/// Enqueues a debounced, key-coalesced prefs mutation on the single background writer.
/// Never blocks on disk or `IO_LOCK`; the writer re-reads disk before applying so sibling
/// processes keep their own keys, and skips writing when the JSON object is unchanged.
pub(crate) fn enqueue_update<F>(
    path: &Path,
    key: impl Into<String>,
    delay: Duration,
    f: F,
) -> io::Result<()>
where
    F: Fn(&mut Map<String, Value>) + Send + Sync + 'static,
{
    let _ = split_prefs_path(path)?;
    match global_saver() {
        Some(saver) => {
            saver.enqueue_patch(path.to_path_buf(), key.into(), delay, Arc::new(f));
            Ok(())
        }
        None => update_prefs(path, f),
    }
}
/// Enqueues setting (`Some`) or removing (`None`) a single top-level key on `path`.
pub(crate) fn enqueue_key(path: &Path, key: &str, val: Option<Value>) -> io::Result<()> {
    let k = key.to_owned();
    enqueue_update(path, key, SAVE_DEBOUNCE, move |obj| match &val {
        Some(v) => {
            obj.insert(k.clone(), v.clone());
        }
        None => {
            obj.remove(&k);
        }
    })
}
/// Enqueues setting or removing a top-level key on [`default_path`].
pub(crate) fn enqueue_default_key(key: &str, val: Option<Value>) -> bool {
    default_path().is_some_and(|p| enqueue_key(&p, key, val.clone()).is_ok())
}
/// Atomically writes `prefs` to `path` via a sibling temp file (`0o600` on Unix),
/// preserving `status_bar_open` (when `None`) and auxiliary keys.
pub fn save_to(path: &Path, prefs: &UiPrefs) -> io::Result<()> {
    flush_pending_saves();
    with_prefs_io_lock(|| save_to_unlocked(path, prefs))
}
#[cfg(test)]
fn load_default_project_dir_from(path: &Path) -> Option<String> {
    read_prefs_object(path).and_then(|o| parse_default_project_dir(&o))
}
#[cfg(test)]
fn save_default_project_dir_to(path: &Path, dir: Option<&str>) -> io::Result<()> {
    update_prefs(path, |obj| match dir.and_then(sanitize_project_dir) {
        Some(clean) => {
            obj.insert("default_project_dir".to_owned(), Value::String(clean));
        }
        None => {
            obj.remove("default_project_dir");
        }
    })
}
/// Loads the persisted `default_project_dir` from [`default_path`], returning
/// `None` under isolation guards or when missing/invalid.
pub fn load_default_project_dir() -> Option<String> {
    default_path().and_then(|p| read_cached_prefs(&p).and_then(|o| parse_default_project_dir(&o)))
}
/// Atomically persists or clears `default_project_dir` in [`default_path`]
/// while preserving sibling [`UiPrefs`] keys. Returns `false` under isolation
/// guards (`real_web_view_denied()` / `os_keychain_denied()`) or on write error.
pub fn save_default_project_dir(dir: Option<String>) -> bool {
    let clean = dir.as_deref().and_then(sanitize_project_dir);
    default_path().is_some_and(|p| {
        enqueue_update(
            &p,
            "default_project_dir",
            SAVE_DEBOUNCE,
            move |obj| match &clean {
                Some(v) => {
                    obj.insert("default_project_dir".to_owned(), Value::String(v.clone()));
                }
                None => {
                    obj.remove("default_project_dir");
                }
            },
        )
        .is_ok()
    })
}
/// Loads persisted `hidden_status_items` from `path`, returning `None` when
/// missing, invalid, or non-array (callers should keep default hidden items).
/// An explicit `Some(vec![])` represents the user choosing "Show all".
pub fn load_hidden_status_items_from(path: &Path) -> Option<Vec<String>> {
    read_prefs_object(path).and_then(|o| parse_hidden_status_items(&o))
}
/// Atomically persists `hidden_status_items` to `path` while preserving sibling
/// [`UiPrefs`] and auxiliary keys. Stored as an auxiliary key (matching
/// `default_project_dir` and `status_bar_open`) so `UiPrefs` stays compatible
/// with callers constructing it without serde or `..Default::default()`.
pub fn save_hidden_status_items_to(path: &Path, items: &[String]) -> io::Result<()> {
    let clean = sanitize_id_list(items.iter().map(String::as_str), None);
    update_prefs(path, |obj| {
        obj.insert(HIDDEN_STATUS_ITEMS_KEY.to_owned(), json!(clean));
    })
}
/// Loads persisted `hidden_status_items` from [`default_path`], returning
/// `None` under isolation guards or when missing/invalid.
pub fn load_hidden_status_items() -> Option<Vec<String>> {
    default_path().and_then(|p| read_cached_prefs(&p).and_then(|o| parse_hidden_status_items(&o)))
}
/// Atomically persists `hidden_status_items` in [`default_path`] while
/// preserving sibling [`UiPrefs`] keys. Returns `false` under isolation guards
/// or on write error.
pub fn save_hidden_status_items(items: &[String]) -> bool {
    let clean = sanitize_id_list(items.iter().map(String::as_str), None);
    default_path().is_some_and(|p| {
        enqueue_update(&p, HIDDEN_STATUS_ITEMS_KEY, SAVE_DEBOUNCE, move |obj| {
            obj.insert(HIDDEN_STATUS_ITEMS_KEY.to_owned(), json!(clean));
        })
        .is_ok()
    })
}
/// Applies loaded `hidden_status_items` onto `shell` when present, leaving
/// `shell.hidden_items` at its default when `None`.
pub fn apply_hidden_status_items(items: Option<Vec<String>>, shell: &mut ShellState) {
    if let Some(list) = items {
        shell.hidden_items = list.into_iter().collect();
    }
}
/// Loads persisted `hidden_sidebar_agents` from `path`, returning `None` when
/// missing, invalid, or non-array. An explicit `Some(vec![])` clears all hidden agents.
pub fn load_hidden_agents_from(path: &Path) -> Option<Vec<String>> {
    read_prefs_object(path).and_then(|o| parse_hidden_agents(&o))
}
/// Atomically persists `hidden_sidebar_agents` to `path` while preserving sibling
/// [`UiPrefs`] and auxiliary keys.
pub fn save_hidden_agents_to(path: &Path, items: &[String]) -> io::Result<()> {
    let clean = sanitize_id_list(items.iter().map(String::as_str), None);
    update_prefs(path, |obj| {
        obj.insert(HIDDEN_SIDEBAR_AGENTS_KEY.to_owned(), json!(clean));
    })
}
/// Loads persisted `hidden_sidebar_agents` from [`default_path`], returning
/// `None` under isolation guards or when missing/invalid.
pub fn load_hidden_agents() -> Option<Vec<String>> {
    default_path().and_then(|p| read_cached_prefs(&p).and_then(|o| parse_hidden_agents(&o)))
}
/// Atomically persists `hidden_sidebar_agents` in [`default_path`] while
/// preserving sibling [`UiPrefs`] keys. Returns `false` under isolation guards
/// or on write error.
pub fn save_hidden_agents(items: &[String]) -> bool {
    let clean = sanitize_id_list(items.iter().map(String::as_str), None);
    default_path().is_some_and(|p| {
        enqueue_update(&p, HIDDEN_SIDEBAR_AGENTS_KEY, SAVE_DEBOUNCE, move |obj| {
            obj.insert(HIDDEN_SIDEBAR_AGENTS_KEY.to_owned(), json!(clean));
        })
        .is_ok()
    })
}
/// Loads from [`default_path`], returning defaults under isolation.
pub fn load_default() -> UiPrefs {
    default_path().map_or_else(UiPrefs::default, |p| {
        read_cached_prefs(&p).map_or_else(UiPrefs::default, |obj| parse_ui_prefs(&obj))
    })
}
use writer::{CoalescedSaver, SAVE_FLUSH_TIMEOUT};
#[cfg(test)]
use writer::{lock_saver, record_write_at, reset_rate_guard};
static IO_LOCK: Mutex<()> = Mutex::new(());
static SAVER: OnceLock<Option<CoalescedSaver>> = OnceLock::new();
fn global_saver() -> Option<&'static CoalescedSaver> {
    SAVER
        .get_or_init(|| {
            CoalescedSaver::spawn_combined(SAVE_DEBOUNCE, |path, ui, patches| {
                apply_ui_and_patches_locked(path, ui, patches).map(Some)
            })
            .ok()
        })
        .as_ref()
}
/// Flushes any pending debounced [`save_default`] or enqueued prefs write, bounded by
/// `SAVE_FLUSH_TIMEOUT`. No-op when the saver is uninitialized or idle.
pub fn flush_pending_saves() {
    if let Some(Some(saver)) = SAVER.get() {
        let _ = saver.wait(SAVE_FLUSH_TIMEOUT, true);
    }
}
fn enqueue_default(path: PathBuf, prefs: &UiPrefs) -> io::Result<()> {
    match global_saver() {
        Some(saver) => {
            saver.enqueue(path, prefs.clone());
            Ok(())
        }
        None => save_to_locked(&path, prefs),
    }
}
/// Enqueues a debounced, coalesced save to [`default_path`] on one persistent
/// writer thread, returning `Ok(())` under isolation.
pub fn save_default(prefs: &UiPrefs) -> io::Result<()> {
    let Some(path) = default_path() else {
        return Ok(());
    };
    enqueue_default(path, prefs)
}
#[cfg(test)]
#[path = "prefs_tests.rs"]
mod tests;
#[cfg(test)]
mod hidden_agents_tests {
    use super::*;
    use crate::install_test_guards;
    use std::fs;
    use std::sync::atomic::Ordering;

    #[test]
    fn hidden_agents_round_trips_preserves_fleet_keys_empty_and_siblings() {
        install_test_guards();
        assert!(load_hidden_agents().is_none() && !save_hidden_agents(&["scout".into()]));
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wings-prefs-hidden-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(PREFS_FILE_NAME);
        let prefs = UiPrefs {
            skin: "noir".into(),
            theme_dark: Some(false),
            ..UiPrefs::default()
        };
        save_to(&path, &prefs).unwrap();
        assert_eq!(load_hidden_agents_from(&path), None);
        let fleet = "fleet\x1fnode-east\x1falpha".to_owned();
        let raw = vec![
            " scout ".into(),
            String::new(),
            "bad id".into(),
            "bad\0id".into(),
            "scout".into(),
            fleet.clone(),
        ];
        save_hidden_agents_to(&path, &raw).unwrap();
        let want = Some(vec!["scout".into(), fleet]);
        assert_eq!(load_hidden_agents_from(&path), want);
        assert_eq!(load_from(&path), prefs);
        save_to(&path, &prefs).unwrap();
        assert_eq!(load_hidden_agents_from(&path), want);
        save_hidden_agents_to(&path, &[]).unwrap();
        save_to(&path, &prefs).unwrap();
        assert_eq!(load_hidden_agents_from(&path), Some(Vec::new()));
        fs::write(&path, br#"{"skin":"mono","hidden_sidebar_agents":"bad"}"#).unwrap();
        assert_eq!(load_from(&path).skin, "mono");
        assert_eq!(load_hidden_agents_from(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_bundle_reads_once_matches_getters_and_rejects_invalid_inputs() {
        install_test_guards();
        let take_reads = || READ_PREFS_COUNT.with(|c| c.replace(0));
        let _ = take_reads();
        assert_eq!(load_startup_bundle(), StartupPrefsBundle::default());
        assert_eq!(take_reads(), 0);

        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wings-prefs-bundle-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(PREFS_FILE_NAME);

        // Missing file -> default in a single attempt.
        let _ = take_reads();
        assert_eq!(
            load_startup_bundle_from(&path),
            StartupPrefsBundle::default()
        );
        assert_eq!(take_reads(), 1);

        // Valid file -> single read matches every individual getter + preserves raw aux keys.
        let payload = json!({
            "skin": "Noir",
            "mode": "light",
            "rail_collapsed": true,
            "sidebar_open": false,
            "status_bar_open": true,
            "sidebar_width": 9999.0,
            "overview_width": 20.0,
            "default_project_dir": "  /tmp/example-proj  ",
            HIDDEN_STATUS_ITEMS_KEY: ["a", " a ", "bad id", "b"],
            HIDDEN_SIDEBAR_AGENTS_KEY: ["scout"],
            DISMISSED_NOTIFICATIONS_KEY: ["n1", "n2", "n1"],
            "portal_accent": "emerald",
            "composer_autopredict": false
        });
        fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
        let _ = take_reads();
        let bundle = load_startup_bundle_from(&path);
        assert_eq!(take_reads(), 1);
        assert_eq!(bundle.ui, load_from(&path));
        assert_eq!(
            bundle.default_project_dir,
            load_default_project_dir_from(&path)
        );
        assert_eq!(
            bundle.hidden_status_items,
            load_hidden_status_items_from(&path)
        );
        assert_eq!(bundle.hidden_sidebar_agents, load_hidden_agents_from(&path));
        assert_eq!(
            bundle.dismissed_notifications,
            load_dismissed_notifications_from(&path)
        );
        assert_eq!(bundle.raw.get("portal_accent"), Some(&json!("emerald")));
        assert_eq!(bundle.raw.get("composer_autopredict"), Some(&json!(false)));
        assert_eq!(load_default(), UiPrefs::default());

        // Corrupt JSON and non-object JSON -> default.
        for bad in [b"{not-json".as_slice(), b"[1,2,3]".as_slice()] {
            fs::write(&path, bad).unwrap();
            assert_eq!(
                load_startup_bundle_from(&path),
                StartupPrefsBundle::default()
            );
        }

        // Oversized (> MAX_PREFS_BYTES) -> default.
        let mut big = String::from(r#"{"skin":"noir","pad":""#);
        big.extend(std::iter::repeat_n(
            'x',
            usize::try_from(MAX_PREFS_BYTES).unwrap(),
        ));
        big.push_str("\"}");
        fs::write(&path, big.as_bytes()).unwrap();
        assert_eq!(
            load_startup_bundle_from(&path),
            StartupPrefsBundle::default()
        );

        // Relative path -> default.
        assert_eq!(
            load_startup_bundle_from(Path::new("relative/wings-prefs.json")),
            StartupPrefsBundle::default()
        );

        // Symlinked file and symlinked parent dir -> default.
        #[cfg(unix)]
        {
            let target = dir.join("real.json");
            let link = dir.join("link.json");
            let ldir = dir.join("ldir");
            fs::write(&target, br#"{"skin":"noir"}"#).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            std::os::unix::fs::symlink(&dir, &ldir).unwrap();
            assert_eq!(
                load_startup_bundle_from(&link),
                StartupPrefsBundle::default()
            );
            assert_eq!(
                load_startup_bundle_from(&ldir.join("real.json")),
                StartupPrefsBundle::default()
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
