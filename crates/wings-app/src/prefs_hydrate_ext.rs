//! Startup hydration and live updates for the shared tool-row display preferences
//! (`hermes.desktop.toolView.hideCodeDiffs` and `hermes.desktop.toolView.technical`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Map, Value};
use wings_protocol::credentials::os_keychain_denied;
use wings_transcript::cards::{set_tool_drawer_prefs, tool_drawer_prefs};
use wings_transcript::markdown::{
    TABLE_WIDTHS_STORAGE_KEY, load_table_widths_json, set_table_widths_saver,
};

use crate::prefs::{self, SharedUiPrefs};
use crate::workspace::prefs_hydrate::{parse_bool_str, parse_bool_value};

const TOOL_HIDE_CODE_DIFFS_KEY: &str = "hermes.desktop.toolView.hideCodeDiffs";
const TOOL_TECHNICAL_KEY: &str = "hermes.desktop.toolView.technical";

/// Applies persisted tool-row preferences, leaving missing or invalid entries untouched.
/// Returns `true` when a preference changed.
pub(crate) fn hydrate_tool_prefs(shared: &SharedUiPrefs) -> bool {
    let valid = |key: &str| shared.get(key).and_then(|s| parse_bool_str(s)).is_some();
    let mut next = tool_drawer_prefs();
    if valid(TOOL_HIDE_CODE_DIFFS_KEY) {
        next.hide_code_diffs = prefs::tool_hide_code_diffs(shared);
    }
    if valid(TOOL_TECHNICAL_KEY) {
        next.technical = prefs::tool_technical(shared);
    }
    set_tool_drawer_prefs(next)
}

/// Applies an inbound `uiPreferences.write` payload, where `null` restores the default.
/// Returns `true` when a preference changed.
pub(crate) fn apply_live_tool_prefs(values: &Map<String, Value>) -> bool {
    let read = |key: &str| values.get(key).and_then(|v| parse_bool_value(v, false));
    let mut next = tool_drawer_prefs();
    if let Some(hidden) = read(TOOL_HIDE_CODE_DIFFS_KEY) {
        next.hide_code_diffs = hidden;
    }
    if let Some(technical) = read(TOOL_TECHNICAL_KEY) {
        next.technical = technical;
    }
    set_tool_drawer_prefs(next)
}

/// Hydrates persisted markdown table column widths, returning `true` when loaded.
pub(crate) fn hydrate_table_widths(shared: &SharedUiPrefs) -> bool {
    shared
        .get(TABLE_WIDTHS_STORAGE_KEY)
        .is_some_and(|raw| load_table_widths_json(raw))
}

/// Applies a live `uiPreferences.write` update for markdown table column widths.
pub(crate) fn apply_live_table_widths(values: &Map<String, Value>) -> bool {
    values
        .get(TABLE_WIDTHS_STORAGE_KEY)
        .and_then(Value::as_str)
        .is_some_and(load_table_widths_json)
}

fn save_table_widths_at(path: &Path, payload: Option<String>) {
    let updates = BTreeMap::from([(TABLE_WIDTHS_STORAGE_KEY.to_owned(), payload)]);
    let _ = prefs::schedule_shared_ui_prefs_update(path, &updates);
}

fn install_table_widths_saver_at(path: Option<PathBuf>) {
    let saver = path.map(|path| -> wings_transcript::markdown::TableWidthsSaver {
        Rc::new(move |payload| save_table_widths_at(&path, payload))
    });
    set_table_widths_saver(saver);
}

/// Installs the debounced persistence callback for resized markdown tables on the default prefs file.
pub(crate) fn install_table_widths_saver() {
    if cfg!(test) || os_keychain_denied() {
        return;
    }
    install_table_widths_saver_at(prefs::default_path());
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use wings_transcript::cards::ToolDrawerPrefs;

    use super::*;
    use crate::globals::register_globals;
    use crate::prefs::{ALLOWED_SHARED_UI_PREF_KEYS, load_shared_ui_prefs_from};
    use crate::workspace::WingsWorkspace;
    use crate::{RuntimeOptions, install_test_guards};

    fn active() -> (bool, bool) {
        let ToolDrawerPrefs {
            hide_code_diffs,
            technical,
        } = tool_drawer_prefs();
        (hide_code_diffs, technical)
    }

    #[test]
    fn prefs_hydrate_ext_applies_valid_entries_and_ignores_the_rest() {
        set_tool_drawer_prefs(ToolDrawerPrefs::default());
        for key in [TOOL_HIDE_CODE_DIFFS_KEY, TOOL_TECHNICAL_KEY] {
            assert!(ALLOWED_SHARED_UI_PREF_KEYS.contains(&key), "missing {key}");
        }
        let map = |hide: &str, technical: &str| {
            SharedUiPrefs::from([
                (TOOL_HIDE_CODE_DIFFS_KEY.to_owned(), hide.to_owned()),
                (TOOL_TECHNICAL_KEY.to_owned(), technical.to_owned()),
            ])
        };
        assert!(!hydrate_tool_prefs(&SharedUiPrefs::new()));
        assert!(hydrate_tool_prefs(&map("true", "maybe")));
        assert_eq!(active(), (true, false));
        assert!(hydrate_tool_prefs(&map("maybe", "TRUE")));
        assert_eq!(active(), (true, true));
        assert!(!hydrate_tool_prefs(&SharedUiPrefs::new()));
        assert_eq!(active(), (true, true));
        assert!(hydrate_tool_prefs(&map("false", "false")));
        assert_eq!(active(), (false, false));
    }

    #[gpui::test]
    fn prefs_hydrate_ext_guest_write_persists_applies_and_resets(cx: &mut gpui::TestAppContext) {
        install_test_guards();
        set_tool_drawer_prefs(ToolDrawerPrefs::default());
        let dir = std::env::temp_dir().join(format!("wings-tool-prefs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(prefs::PREFS_FILE_NAME);
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let mut send = |hide: Value, technical: Value| {
            let payload = json!({"values": {
                TOOL_HIDE_CODE_DIFFS_KEY: hide,
                TOOL_TECHNICAL_KEY: technical,
            }});
            win.update(cx, |ws, w, cx| {
                let _ = ws.apply_guest_ui_preferences_at(&[payload], w, cx, Some(&path));
            })
            .unwrap();
        };
        send(json!("true"), json!("true"));
        assert_eq!(active(), (true, true));

        // A restart reads the same values back from disk.
        set_tool_drawer_prefs(ToolDrawerPrefs::default());
        assert!(hydrate_tool_prefs(&load_shared_ui_prefs_from(&path)));
        assert_eq!(active(), (true, true));

        send(json!(7), json!("nope"));
        assert_eq!(active(), (true, true));
        send(Value::Null, Value::Null);
        assert_eq!(active(), (false, false));
        let _ = fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn prefs_hydrate_ext_table_widths_persist_and_hydrate(cx: &mut gpui::TestAppContext) {
        use std::time::{SystemTime, UNIX_EPOCH};
        use wings_transcript::markdown::{markdown_table_key, serialize_table_widths};

        struct ClearSaver;
        impl Drop for ClearSaver {
            fn drop(&mut self) {
                set_table_widths_saver(None);
                let _ = load_table_widths_json(r#"{"e":{},"v":1}"#);
            }
        }

        install_test_guards();
        let _guard = ClearSaver;
        assert!(ALLOWED_SHARED_UI_PREF_KEYS.contains(&TABLE_WIDTHS_STORAGE_KEY));
        let dir = std::env::temp_dir().join(format!("wings-table-widths-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(prefs::PREFS_FILE_NAME);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let key = markdown_table_key(&["Metric", "Value"]);
        let raw = format!(r#"{{"e":{{"{key}":{{"w":[35,65],"t":{now_ms}}}}},"v":1}}"#);

        save_table_widths_at(&path, Some(raw.clone()));
        prefs::flush_pending_saves();
        let loaded = load_shared_ui_prefs_from(&path);
        assert_eq!(loaded.get(TABLE_WIDTHS_STORAGE_KEY), Some(&raw));
        assert!(hydrate_table_widths(&loaded));
        assert!(
            serialize_table_widths().is_some_and(|s| s.contains(&key)),
            "hydrated table widths must be present in the active store"
        );

        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), None));
        let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
        let key2 = markdown_table_key(&["Col1", "Col2"]);
        let raw2 = format!(r#"{{"e":{{"{key2}":{{"w":[60,40],"t":{now_ms}}}}},"v":1}}"#);
        let payload = json!({"values": { TABLE_WIDTHS_STORAGE_KEY: raw2 }});
        win.update(cx, |ws, w, cx| {
            let _ = ws.apply_guest_ui_preferences_at(&[payload], w, cx, Some(&path));
        })
        .unwrap();
        assert!(serialize_table_widths().is_some_and(|s| s.contains(&key2)));
        let _ = fs::remove_dir_all(&dir);
    }
}
