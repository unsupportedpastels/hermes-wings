//! What Stop does while the connection is down. Hermes Desktop keeps the click too
//! (`api/pending-stops.ts`), but does not say so.

/// Native waiting-row copy. An empty name means the loader has not identified a handler yet.
pub fn waiting_for_plugin(name: &str) -> String {
    if name.is_empty() {
        "Waiting for plugins".to_owned()
    } else {
        format!("Waiting for plugin: {name}")
    }
}

pub const SEND_WITHOUT_PLUGINS: &str = "Send without plugins";

pub const WAITS: &str = "Stop is sent when the connection is back, if this answer is still running";
