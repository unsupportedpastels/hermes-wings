//! Durable host-side storage for `hermes.desktop.pluginDecisions.v2`.
//!
//! Stored in `plugin-decisions.json` under [`wings_platform::app_log::config_dir`]
//! (atomic temp+rename, `0o600` on Unix) so ephemeral loopback port fallback
//! cannot drop explicit plugin enable/disable choices, and outside the 16 KiB
//! `wings-prefs.json` cap.

use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use wings_platform::app_log;
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

/// File name under `wings_platform::app_log::config_dir()`.
pub const DECISIONS_FILE_NAME: &str = "plugin-decisions.json";
/// Bundled Bot Mode plugin identifier (`plugins/hermes-bots/plugin.tsx`).
pub const BOT_MODE_PLUGIN_ID: &str = "hermes-bots";
/// Matching `localStorage` key used by Hermes Desktop's `plugins-store.ts`.
pub const DECISIONS_STORAGE_KEY: &str = "hermes.desktop.pluginDecisions.v2";
/// Maximum serialized byte size of `plugin-decisions.json` (128 KiB).
pub const MAX_DECISIONS_BYTES: u64 = 128 * 1024;
/// Maximum number of plugin decision entries stored.
pub const MAX_DECISION_ENTRIES: usize = 2048;
/// Maximum byte length of a single plugin identifier key.
pub const MAX_PLUGIN_ID_BYTES: usize = 128;

/// Explicit user enable/disable choices (`pluginId -> enabled`).
pub type PluginDecisions = BTreeMap<String, bool>;

/// Cached enablement of `hermes-bots` (`0` = unset, `1` = disabled, `2` = enabled).
static BOT_MODE_CACHE: AtomicU8 = AtomicU8::new(0);

/// Returns whether Bot Mode is active for `decisions` (`contrib/plugins-store.ts:77`:
/// bundled `hermes-bots` ships enabled by default unless explicitly set to `false`).
pub fn is_bot_mode_enabled_in(decisions: &PluginDecisions) -> bool {
    decisions.get(BOT_MODE_PLUGIN_ID).copied().unwrap_or(true)
}

fn store_bot_mode_cache(enabled: bool) {
    BOT_MODE_CACHE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
}

/// Returns whether Bot Mode is enabled, caching the on-disk decision so render stays I/O-free.
pub(crate) fn bot_mode_enabled() -> bool {
    match BOT_MODE_CACHE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ if os_denied() => true,
        _ => {
            let enabled = app_log::config_dir().is_none_or(|dir| {
                let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
                is_bot_mode_enabled_in(&load_with_exists_in(&dir).1)
            });
            store_bot_mode_cache(enabled);
            enabled
        }
    }
}

#[cfg(test)]
pub(crate) fn set_bot_mode_override_for_test(enabled: Option<bool>) {
    BOT_MODE_CACHE.store(
        match enabled {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        },
        Ordering::Relaxed,
    );
}

fn io_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn os_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

fn is_valid_plugin_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_PLUGIN_ID_BYTES
        && !key.contains(['/', '\\', '\0'])
        && !key.chars().any(char::is_control)
}

fn parse_decisions_map(obj: &Map<String, Value>) -> PluginDecisions {
    let mut out = PluginDecisions::new();
    for (key, val) in obj {
        if out.len() >= MAX_DECISION_ENTRIES {
            break;
        }
        if is_valid_plugin_key(key)
            && let Some(enabled) = val.as_bool()
        {
            out.insert(key.clone(), enabled);
        }
    }
    out
}

fn parse_decisions_value(value: &Value) -> Option<PluginDecisions> {
    match value {
        Value::Object(obj) => {
            if let Some(inner) = obj.get("values").and_then(Value::as_object) {
                Some(parse_decisions_map(inner))
            } else if obj.values().all(Value::is_boolean) {
                Some(parse_decisions_map(obj))
            } else {
                None
            }
        }
        Value::String(raw) => {
            if raw.len() as u64 > MAX_DECISIONS_BYTES {
                return None;
            }
            let parsed: Value = serde_json::from_str(raw).ok()?;
            parse_decisions_value(&parsed)
        }
        _ => None,
    }
}

fn load_with_exists_in(dir: &Path) -> (bool, PluginDecisions) {
    if !is_real_dir(dir) {
        return (false, PluginDecisions::new());
    }
    let path = dir.join(DECISIONS_FILE_NAME);
    let (file, len) = match open_regular_readonly(&path) {
        Ok(pair) => pair,
        Err(err) if err.kind() == ErrorKind::NotFound => return (false, PluginDecisions::new()),
        Err(_) => return (false, PluginDecisions::new()),
    };
    if len > MAX_DECISIONS_BYTES {
        return (false, PluginDecisions::new());
    }
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0).min(16 * 1024));
    if file
        .take(MAX_DECISIONS_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_DECISIONS_BYTES
    {
        return (false, PluginDecisions::new());
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&buf) else {
        return (false, PluginDecisions::new());
    };
    let Some(obj) = parsed.as_object() else {
        return (false, PluginDecisions::new());
    };
    let source = obj
        .get("values")
        .or_else(|| obj.get("decisions"))
        .and_then(Value::as_object)
        .unwrap_or(obj);
    (true, parse_decisions_map(source))
}

/// Loads persisted plugin decisions from `dir`, returning empty on missing or corrupt data.
pub fn load_decisions_in(dir: &Path) -> PluginDecisions {
    let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
    load_with_exists_in(dir).1
}

/// Atomically writes `decisions` to `dir/plugin-decisions.json` with mode `0o600` on Unix.
pub fn save_decisions_in(dir: &Path, decisions: &PluginDecisions) -> Result<(), String> {
    if decisions.len() > MAX_DECISION_ENTRIES {
        return Err("Too many plugin decision entries.".to_owned());
    }
    let mut map = Map::with_capacity(decisions.len());
    for (key, &enabled) in decisions {
        if !is_valid_plugin_key(key) {
            return Err("Plugin decision contains an invalid plugin id.".to_owned());
        }
        map.insert(key.clone(), Value::Bool(enabled));
    }
    let mut bytes = serde_json::to_vec_pretty(&Value::Object(map))
        .map_err(|_| "Could not serialize plugin decisions.".to_owned())?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_DECISIONS_BYTES {
        return Err("Plugin decisions exceed the 128 KiB size limit.".to_owned());
    }
    let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
    ensure_private_dir(dir)?;
    let path = dir.join(DECISIONS_FILE_NAME);
    atomic_write_0600(&path, &bytes).map_err(|e| format!("Could not save plugin decisions: {e}"))
}

fn decisions_to_value(decisions: &PluginDecisions) -> Value {
    let mut map = Map::with_capacity(decisions.len());
    for (k, &v) in decisions {
        map.insert(k.clone(), Value::Bool(v));
    }
    Value::Object(map)
}

/// Dispatches `pluginDecisions.read` and `pluginDecisions.write` against `dir`.
pub fn try_handle_in(dir: &Path, method: &str, args: &[Value]) -> Option<Value> {
    match method {
        "pluginDecisions.read" => {
            let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
            let (exists, decisions) = load_with_exists_in(dir);
            Some(json!({ "exists": exists, "values": decisions_to_value(&decisions) }))
        }
        "pluginDecisions.write" => {
            let Some(arg) = args.first() else {
                return Some(
                    json!({ "ok": false, "error": "Plugin decisions payload is required." }),
                );
            };
            let Some(decisions) = parse_decisions_value(arg) else {
                return Some(json!({ "ok": false, "error": "Invalid plugin decisions payload." }));
            };
            match save_decisions_in(dir, &decisions) {
                Ok(()) => Some(json!({ "ok": true })),
                Err(error) => Some(json!({ "ok": false, "error": error })),
            }
        }
        _ => None,
    }
}

/// Dispatches `pluginDecisions.read` and `pluginDecisions.write` against the
/// host config directory (staying inert while OS integration is denied).
pub fn handle_bridge(method: &str, args: &[Value]) -> Option<Value> {
    if !matches!(method, "pluginDecisions.read" | "pluginDecisions.write") {
        return None;
    }
    if os_denied() {
        return Some(if method == "pluginDecisions.read" {
            json!({ "exists": false, "values": {} })
        } else {
            json!({ "ok": false, "error": "Plugin decision persistence is disabled while OS integration is denied." })
        });
    }
    let Some(dir) = app_log::config_dir() else {
        return Some(if method == "pluginDecisions.read" {
            json!({ "exists": false, "values": {} })
        } else {
            json!({ "ok": false, "error": "Config directory is unavailable." })
        });
    };
    let reply = try_handle_in(&dir, method, args);
    if method == "pluginDecisions.write"
        && reply
            .as_ref()
            .and_then(|v| v.get("ok"))
            .and_then(Value::as_bool)
            == Some(true)
        && let Some(decisions) = args.first().and_then(parse_decisions_value)
    {
        store_bot_mode_cache(is_bot_mode_enabled_in(&decisions));
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install_test_guards;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    fn fresh_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wings-pdec-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plugin_decisions_round_trip_and_bridge_shapes() {
        install_test_guards();
        let dir = fresh_dir("rt");

        assert_eq!(
            try_handle_in(&dir, "pluginDecisions.read", &[]),
            Some(json!({ "exists": false, "values": {} }))
        );
        assert_eq!(
            try_handle_in(
                &dir,
                "pluginDecisions.write",
                &[json!({ "kanban": true, "radio": false })],
            ),
            Some(json!({ "ok": true }))
        );
        assert_eq!(
            try_handle_in(&dir, "pluginDecisions.read", &[]),
            Some(json!({ "exists": true, "values": { "kanban": true, "radio": false } }))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::symlink_metadata(dir.join(DECISIONS_FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Accepts `{ values }` wrapper and JSON string form.
        assert_eq!(
            try_handle_in(
                &dir,
                "pluginDecisions.write",
                &[json!({ "values": { "alpha": false } })],
            ),
            Some(json!({ "ok": true }))
        );
        assert_eq!(
            try_handle_in(&dir, "pluginDecisions.write", &[json!("{\"beta\":true}")],),
            Some(json!({ "ok": true }))
        );
        let loaded = load_decisions_in(&dir);
        assert_eq!(loaded.get("beta"), Some(&true));
        assert!(!loaded.contains_key("alpha"));

        // Rejects invalid payloads and oversized files cleanly.
        assert_eq!(
            try_handle_in(&dir, "pluginDecisions.write", &[json!([1, 2])]).unwrap()["ok"],
            json!(false)
        );
        let mut huge = PluginDecisions::new();
        for i in 0..=MAX_DECISION_ENTRIES {
            huge.insert(format!("plugin-{i}"), true);
        }
        assert!(save_decisions_in(&dir, &huge).is_err());

        // Ignores corrupt JSON on read without panicking.
        std::fs::write(dir.join(DECISIONS_FILE_NAME), b"{not-json").unwrap();
        assert!(load_decisions_in(&dir).is_empty());

        // Refuses symlink destination.
        #[cfg(unix)]
        {
            let victim = dir.join("victim.json");
            std::fs::write(&victim, b"keep").unwrap();
            let link_dir = fresh_dir("link");
            std::os::unix::fs::symlink(&victim, link_dir.join(DECISIONS_FILE_NAME)).unwrap();
            assert!(save_decisions_in(&link_dir, &PluginDecisions::new()).is_err());
            assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
            let _ = std::fs::remove_dir_all(link_dir);
        }

        // Top-level bridge handler stays inert when OS integration is denied.
        assert_eq!(
            handle_bridge("pluginDecisions.read", &[]),
            Some(json!({ "exists": false, "values": {} }))
        );
        assert_eq!(
            handle_bridge("pluginDecisions.write", &[json!({})]).unwrap()["ok"],
            json!(false)
        );
        assert_eq!(handle_bridge("unrelated", &[]), None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn new_group_chat_follows_bot_mode_decision_offline_and_online(cx: &mut gpui::TestAppContext) {
        use crate::fixture_loader::LoadedWorkspace;
        use crate::workspace_mutations::group_chat_glue::sync_for_render;
        use crate::{ConnectionMode, RuntimeOptions, WingsWorkspace, register_globals};
        use gpui::VisualTestContext;
        use wings_sidebar::model::SidebarAction;

        struct ResetOverride;
        impl Drop for ResetOverride {
            fn drop(&mut self) {
                set_bot_mode_override_for_test(None);
            }
        }
        install_test_guards();
        let _guard = ResetOverride;

        // Default is enabled unless explicitly disabled.
        let mut decisions = PluginDecisions::new();
        assert!(is_bot_mode_enabled_in(&decisions));
        decisions.insert(BOT_MODE_PLUGIN_ID.into(), false);
        assert!(!is_bot_mode_enabled_in(&decisions));
        decisions.insert(BOT_MODE_PLUGIN_ID.into(), true);
        assert!(is_bot_mode_enabled_in(&decisions));

        let opts = RuntimeOptions {
            fixture_mode: true,
            ..RuntimeOptions::default()
        };
        cx.update(|app| register_globals(app, opts.clone(), None));
        let base = LoadedWorkspace::empty(Some("local".into()));
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Fixture, opts, cx)
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);

        // Enabled in fixture/offline mode with no rooms and no search -> shown.
        win.update(&mut vcx, |ws, w, cx| {
            sync_for_render(ws, cx);
            assert!(ws.group_chats.sidebar.bot_mode_loaded);
            assert!(ws.workspace.sidebar.show_new_group_chat);
            ws.handle_sidebar_or_hover(SidebarAction::NewGroupChat, w, cx);
            assert!(ws.group_chats.create.is_some());
        })
        .unwrap();

        // Explicitly disabled -> hidden.
        set_bot_mode_override_for_test(Some(false));
        win.update(&mut vcx, |ws, _, cx| {
            ws.connection_mode = ConnectionMode::Disconnected;
            sync_for_render(ws, cx);
            assert!(!ws.group_chats.sidebar.bot_mode_loaded);
            assert!(!ws.workspace.sidebar.show_new_group_chat);
        })
        .unwrap();

        // Re-enabled while searching -> hidden until search clears.
        set_bot_mode_override_for_test(Some(true));
        win.update(&mut vcx, |ws, _, cx| {
            ws.workspace.sidebar.search_open = true;
            ws.workspace.sidebar.search_query = "ops".into();
            sync_for_render(ws, cx);
            assert!(!ws.workspace.sidebar.show_new_group_chat);
            ws.workspace.sidebar.search_query.clear();
            sync_for_render(ws, cx);
            assert!(ws.workspace.sidebar.show_new_group_chat);
        })
        .unwrap();
    }
}
