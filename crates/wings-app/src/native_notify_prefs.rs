//! Device-local persistence for `hermes:native-notifications`.
//!
//! Stored beside `wings-prefs.json` under `wings_platform::app_log::config_dir()`
//! as `wings-native-notifications.json` using atomic `0600` writes and
//! symlink-safe, size-bounded reads so notification preferences remain local to
//! this device rather than entering machine-shared `prefs_shared.rs`.
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value, json};
use wings_platform::app_log;

use super::{KIND_KEYS, NATIVE_NOTIFY_PREF_KEY, NativeNotifyPrefs};
use crate::prefs::{self, SHARED_UI_PREFS_KEY};
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::window_bounds::{is_isolated, split_bounds_path};

/// Device-local file name persisted inside `wings_platform::app_log::config_dir()`.
pub(crate) const NATIVE_NOTIFY_PREFS_FILE_NAME: &str = "wings-native-notifications.json";
const MAX_PREF_JSON_BYTES: usize = 16_384;

fn io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Parses a `hermes:native-notifications` JSON value (object, encoded JSON string, or `null`).
pub(crate) fn parse_prefs_value(val: &Value) -> Option<NativeNotifyPrefs> {
    let owned;
    let obj = match val {
        Value::Null => return Some(NativeNotifyPrefs::default()),
        Value::Object(o) => o,
        Value::String(s) if s.len() <= MAX_PREF_JSON_BYTES => {
            owned = serde_json::from_str::<Value>(s).ok()?;
            owned.as_object()?
        }
        _ => return None,
    };
    let mut p = NativeNotifyPrefs::default();
    if let Some(e) = obj.get("enabled").and_then(Value::as_bool) {
        p.enabled = e;
    }
    if let Some(ks) = obj.get("kinds").and_then(Value::as_object) {
        for (k, key, _) in KIND_KEYS {
            if let Some(v) = ks.get(key).and_then(Value::as_bool) {
                p.kinds[k as usize] = v;
            }
        }
    }
    Some(p)
}

/// Serializes [`NativeNotifyPrefs`] into the canonical JSON object shape.
pub(crate) fn prefs_to_value(prefs: &NativeNotifyPrefs) -> Value {
    let mut kinds = Map::with_capacity(KIND_KEYS.len());
    for (k, key, _) in KIND_KEYS {
        kinds.insert(key.to_owned(), Value::Bool(prefs.kinds[k as usize]));
    }
    json!({
        "enabled": prefs.enabled,
        "kinds": kinds,
    })
}

/// Loads `hermes:native-notifications` from `StartupPrefsBundle::raw` (top-level or `shared_ui_prefs`).
pub(crate) fn load_prefs_from_raw(raw: &Map<String, Value>) -> NativeNotifyPrefs {
    let sub = raw
        .get(SHARED_UI_PREFS_KEY)
        .and_then(|v| v.get(NATIVE_NOTIFY_PREF_KEY));
    raw.get(NATIVE_NOTIFY_PREF_KEY)
        .or(sub)
        .and_then(parse_prefs_value)
        .unwrap_or_default()
}

/// Default `wings-native-notifications.json` path, or `None` in tests or under isolation guards.
pub(crate) fn default_path() -> Option<PathBuf> {
    (!cfg!(test) && !is_isolated())
        .then(app_log::config_dir)
        .flatten()
        .map(|dir| dir.join(NATIVE_NOTIFY_PREFS_FILE_NAME))
}

/// Resolves the sibling device-local file next to an explicit `wings-prefs.json` override path.
pub(crate) fn device_local_path_for(prefs_path: &Path) -> Option<PathBuf> {
    split_bounds_path(prefs_path)
        .ok()
        .map(|(parent, _)| parent.join(NATIVE_NOTIFY_PREFS_FILE_NAME))
}

/// Resolves the persistence target unless suppressed by a state preset, smoke mode, or isolation.
pub(crate) fn resolve_persist_path(
    has_preset: bool,
    headless_smoke: bool,
    prefs_path: Option<&Path>,
) -> Option<PathBuf> {
    if has_preset || headless_smoke {
        return None;
    }
    match prefs_path {
        Some(path) => device_local_path_for(path),
        None => default_path(),
    }
}

/// Reads and validates persisted preferences from `path` (symlink-safe and size-bounded).
pub(crate) fn load_from(path: &Path) -> Option<NativeNotifyPrefs> {
    let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
    let (parent, dest) = split_bounds_path(path).ok()?;
    let (file, len) = is_real_dir(parent).then(|| open_regular_readonly(&dest).ok())??;
    let cap = MAX_PREF_JSON_BYTES as u64;
    let mut buf = Vec::new();
    let ok =
        len <= cap && file.take(cap + 1).read_to_end(&mut buf).is_ok() && buf.len() as u64 <= cap;
    let val: Value = ok.then(|| serde_json::from_slice(&buf).ok())??;
    parse_prefs_value(&val)
}

/// Loads persisted preferences from [`default_path`], returning `None` when absent or isolated.
pub(crate) fn load_default() -> Option<NativeNotifyPrefs> {
    default_path().and_then(|path| load_from(&path))
}

/// Atomically writes `prefs` to `path` via a sibling temp file (`0600` on Unix).
pub(crate) fn save_to(path: &Path, prefs: &NativeNotifyPrefs) -> io::Result<()> {
    let body = serde_json::to_vec_pretty(&prefs_to_value(prefs))
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
    if body.len() > MAX_PREF_JSON_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "too large"));
    }
    let (parent, dest) = split_bounds_path(path)?;
    let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
    ensure_private_dir(parent).map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;
    atomic_write_0600(&dest, &body)
}

/// Loads startup preferences, preferring the device-local file over any legacy bundle entry.
pub(crate) fn load_startup_prefs() -> NativeNotifyPrefs {
    load_default().unwrap_or_else(|| load_prefs_from_raw(&prefs::load_startup_bundle().raw))
}

/// Returns the active device-local `hermes:native-notifications` JSON string when hydrated or saved.
pub(crate) fn active_prefs_json(cx: &gpui::App) -> Option<String> {
    let prefs = if let Some(st) = cx.try_global::<super::NativeNotifyState>()
        && st.is_prefs_hydrated()
    {
        st.prefs.clone()
    } else {
        load_default()?
    };
    serde_json::to_string(&prefs_to_value(&prefs)).ok()
}

/// Seeds `snapshot.values["hermes:native-notifications"]` with the device-local JSON string.
pub(crate) fn seed_host_snapshot(snapshot: &mut Value, cx: &gpui::App) {
    let Some(values) = snapshot.get_mut("values").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(serialized) = active_prefs_json(cx) {
        values.insert(NATIVE_NOTIFY_PREF_KEY.to_owned(), Value::String(serialized));
    }
}

/// Pushes `snapshot` after reloading an already-mounted webview so `localStorage` stays synced.
pub(crate) fn seed_webview_on_reload(
    host: &mut wings_webview::WebViewHost,
    was_mounted: bool,
    snapshot: &Value,
) {
    if was_mounted
        && host.is_mounted()
        && snapshot
            .get("values")
            .and_then(|v| v.get(NATIVE_NOTIFY_PREF_KEY))
            .is_some()
    {
        host.post_bridge_message(wings_webview::PortalBridgeToWeb::UiPreferencesChanged {
            snapshot: snapshot.clone(),
        });
    }
}
