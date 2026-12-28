//! Small yes/no choices this computer keeps for itself, one file each beside `keep-awake.json`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const MAX_BYTES: u64 = 4 * 1024;

/// "Disable F12 DevTools".
pub const DISABLE_F12: &str = "disable-f12";
/// "Minimize to tray".
pub const MINIMIZE_TO_TRAY: &str = "minimize-to-tray";

/// Where `name` is kept, or `None` under test isolation.
pub fn path(name: &str) -> Option<PathBuf> {
    #[cfg(not(test))]
    if crate::real_web_view_denied() {
        return None;
    }
    crate::app_log::config_dir().map(|dir| dir.join(format!("{name}.json")))
}

/// The small JSON file at `path`, or `null` when nothing usable is there.
pub fn read_json(path: &Path) -> Value {
    crate::app_log::read_regular_limited(path, MAX_BYTES)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    crate::app_log::atomic_write_0600(path, value.to_string().as_bytes())
}

fn load_from(path: &Path) -> bool {
    read_json(path)["on"] == true
}

fn save_to(path: &Path, on: bool) -> std::io::Result<()> {
    write_json(path, &json!({ "on": on }))
}

/// Off when nothing usable is saved, and always off under test isolation.
pub fn load(name: &str) -> bool {
    path(name).is_some_and(|p| load_from(&p))
}

/// Does nothing under test isolation.
pub fn save(name: &str, on: bool) -> std::io::Result<()> {
    path(name).map_or(Ok(()), |p| save_to(&p, on))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_survives_a_restart_and_garbage_reads_as_off() {
        let dir = std::env::temp_dir().join(format!("wings-flag-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.json");
        assert!(!load_from(&file));
        save_to(&file, true).unwrap();
        assert!(load_from(&file));
        std::fs::write(&file, "{").unwrap();
        assert!(!load_from(&file));
        let _ = std::fs::remove_dir_all(dir);
    }
}
