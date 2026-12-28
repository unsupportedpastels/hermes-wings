//! Auxiliary `tab_bar_hidden` preference stored beside [`super::UiPrefs`] in
//! `wings-prefs.json`, so `UiPrefs` literals stay source compatible.
use super::{SAVE_DEBOUNCE, default_path, enqueue_update, read_cached_prefs};
#[cfg(test)]
use super::{read_prefs_object, update_prefs};
use serde_json::{Map, Value};
#[cfg(test)]
use std::{io, path::Path};

/// JSON key storing whether the user hid the chat tab strip.
const TAB_BAR_HIDDEN_KEY: &str = "tab_bar_hidden";

/// Loads `tab_bar_hidden` from `path` (`false` when missing or not a boolean).
#[cfg(test)]
pub(crate) fn load_tab_bar_hidden_from(path: &Path) -> bool {
    read_prefs_object(path)
        .and_then(|obj| obj.get(TAB_BAR_HIDDEN_KEY).and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Atomically persists `tab_bar_hidden` to `path`, preserving sibling keys.
#[cfg(test)]
pub(crate) fn save_tab_bar_hidden_to(path: &Path, hidden: bool) -> io::Result<()> {
    update_prefs(path, |obj| {
        obj.insert(TAB_BAR_HIDDEN_KEY.to_owned(), Value::Bool(hidden));
    })
}

/// Loads `tab_bar_hidden` from the default prefs file (`false` under isolation).
pub(crate) fn load_tab_bar_hidden() -> bool {
    default_path().is_some_and(|p| {
        read_cached_prefs(&p)
            .and_then(|obj| obj.get(TAB_BAR_HIDDEN_KEY).and_then(Value::as_bool))
            .unwrap_or(false)
    })
}

/// Persists `tab_bar_hidden` to the default prefs file (`false` under isolation).
pub(crate) fn save_tab_bar_hidden(hidden: bool) -> bool {
    default_path().is_some_and(|p| {
        enqueue_update(&p, TAB_BAR_HIDDEN_KEY, SAVE_DEBOUNCE, move |obj| {
            obj.insert(TAB_BAR_HIDDEN_KEY.to_owned(), Value::Bool(hidden));
        })
        .is_ok()
    })
}

/// Carries a valid `tab_bar_hidden` entry across whole-file `UiPrefs` saves.
pub(super) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(hidden) = prev.get(TAB_BAR_HIDDEN_KEY).and_then(Value::as_bool) {
        obj.insert(TAB_BAR_HIDDEN_KEY.to_owned(), Value::Bool(hidden));
    }
}
