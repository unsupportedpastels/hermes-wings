//! The chat each agent had open last, for "Resume last session".
#[cfg(test)]
use super::update_prefs;
use super::{default_path, enqueue_update, read_cached_prefs, read_prefs_object};
use serde_json::{Map, Value};
use std::path::Path;
use std::time::Duration;

const LAST_CHATS_KEY: &str = "last_chats";
const RESUME_KEY: &str = "resume_last_session";
const MAX_LAST_CHATS: usize = 64;
const MAX_TEXT_BYTES: usize = 2048;
const LAST_CHAT_DEBOUNCE: Duration = Duration::from_secs(1);

fn usable(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_TEXT_BYTES && !text.chars().any(char::is_control)
}

fn apply_entry(obj: &mut Map<String, Value>, key: &str, agent: &str, value: Value) {
    let mut all = match obj.remove(key) {
        Some(Value::Object(all)) => all,
        _ => Map::new(),
    };
    if !all.contains_key(agent) && all.len() >= MAX_LAST_CHATS {
        all.clear();
    }
    all.insert(agent.to_owned(), value);
    obj.insert(key.to_owned(), Value::Object(all));
}

fn read(path: Option<&Path>) -> Option<Map<String, Value>> {
    match path {
        Some(path) => read_prefs_object(path),
        None => read_cached_prefs(&default_path()?),
    }
}

/// Reads the last chat of `agent` from `path`, or from the cached default file.
pub(crate) fn load(path: Option<&Path>, agent: &str) -> Option<String> {
    let obj = read(path)?;
    let id = obj.get(LAST_CHATS_KEY)?.get(agent)?.as_str()?;
    usable(id).then(|| id.to_owned())
}

/// Whether the gateway of `agent` last said that its last chat is to be opened at the start.
pub(crate) fn load_wanted(path: Option<&Path>, agent: &str) -> Option<bool> {
    read(path)?.get(RESUME_KEY)?.get(agent)?.as_bool()
}

/// Saves the last chat of `agent` to `path`, or to the default file.
#[cfg(test)]
pub(crate) fn save(path: Option<&Path>, agent: &str, id: &str) -> bool {
    let default = default_path();
    let Some(path) = path.or(default.as_deref()) else {
        return false;
    };
    let id_value = Value::String(id.to_owned());
    usable(agent)
        && usable(id)
        && update_prefs(path, |obj| {
            apply_entry(obj, LAST_CHATS_KEY, agent, id_value)
        })
        .is_ok()
}

/// Schedules a debounced, coalesced save of `agent`'s last chat without blocking on disk.
pub(crate) fn schedule(path: Option<&Path>, agent: &str, id: &str) -> bool {
    usable(id) && put(path, LAST_CHATS_KEY, agent, Value::String(id.to_owned()))
}

/// The same for whether that chat is to be opened at the start.
pub(crate) fn schedule_wanted(path: Option<&Path>, agent: &str, wanted: bool) -> bool {
    put(path, RESUME_KEY, agent, Value::Bool(wanted))
}

fn put(path: Option<&Path>, key: &'static str, agent: &str, value: Value) -> bool {
    let default = default_path();
    let Some(path) = path.or(default.as_deref()).filter(|_| usable(agent)) else {
        return false;
    };
    let (job, agent) = (format!("{key}\0{agent}"), agent.to_owned());
    enqueue_update(path, job, LAST_CHAT_DEBOUNCE, move |obj| {
        apply_entry(obj, key, &agent, value.clone());
    })
    .is_ok()
}

/// Carries the remembered chats across whole-file saves.
pub(super) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    for key in [LAST_CHATS_KEY, RESUME_KEY] {
        if let Some(all) = prev.get(key).filter(|value| value.is_object()) {
            obj.insert(key.to_owned(), all.clone());
        }
    }
}
