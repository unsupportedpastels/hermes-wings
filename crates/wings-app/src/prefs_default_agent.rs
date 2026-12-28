//! The saved default agent: `profile.getDefault` and `profile.setDefault`.
//!
//! Validates like `requireDesktopProfileRoute` in Desktop's `electron/desktop-profile.ts`.
use super::{
    default_path, enqueue_default_key, read_cached_prefs, read_prefs_object, update_prefs,
};
use serde_json::{Map, Value, json};
use std::path::Path;

const DEFAULT_AGENT_KEY: &str = "default_agent";
const MAX_PROFILE_BYTES: usize = 64;
const MAX_CONNECTION_BYTES: usize = 256;

/// An agent on a machine. `None` is the machine Wings runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentRoute {
    pub(crate) connection_id: Option<String>,
    pub(crate) profile: String,
}

impl AgentRoute {
    pub(crate) fn parse(value: &Value) -> Result<Self, &'static str> {
        let profile = value.get("profile").and_then(Value::as_str);
        let profile = profile
            .filter(|name| is_profile_name(name))
            .ok_or("Invalid profile name.")?;
        let connection_id = match value.get("connectionId") {
            Some(Value::Null) => None,
            Some(Value::String(id)) if is_connection_id(id) => Some(id.clone()),
            _ => return Err("Invalid connection id."),
        };
        Ok(Self {
            connection_id,
            profile: profile.to_owned(),
        })
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({ "connectionId": self.connection_id, "profile": self.profile })
    }
}

fn is_profile_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.len() <= MAX_PROFILE_BYTES
        && name.bytes().next().is_some_and(plain)
        && name.bytes().all(|b| plain(b) || matches!(b, b'_' | b'-'))
}

fn is_connection_id(id: &str) -> bool {
    !id.is_empty()
        && id.trim() == id
        && id.len() <= MAX_CONNECTION_BYTES
        && !id.chars().any(char::is_control)
}

/// Reads the saved default agent from `path`; an invalid one reads as none.
pub(crate) fn load_from(path: &Path) -> Option<AgentRoute> {
    let obj = read_prefs_object(path)?;
    AgentRoute::parse(obj.get(DEFAULT_AGENT_KEY)?).ok()
}

pub(crate) fn load() -> Option<AgentRoute> {
    default_path()
        .and_then(|path| AgentRoute::parse(read_cached_prefs(&path)?.get(DEFAULT_AGENT_KEY)?).ok())
}

/// Saves `route` to `path`, or to the default file; `false` when nothing was written.
pub(crate) fn save(path: Option<&Path>, route: &AgentRoute) -> bool {
    let val = route.to_json();
    match path {
        Some(path) => update_prefs(path, |obj| {
            _ = obj.insert(DEFAULT_AGENT_KEY.to_owned(), val.clone())
        })
        .is_ok(),
        None => enqueue_default_key(DEFAULT_AGENT_KEY, Some(val)),
    }
}

/// Carries a valid default agent across whole-file saves.
pub(super) fn preserve(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(value) = prev.get(DEFAULT_AGENT_KEY)
        && let Ok(route) = AgentRoute::parse(value)
    {
        obj.insert(DEFAULT_AGENT_KEY.to_owned(), route.to_json());
    }
}
