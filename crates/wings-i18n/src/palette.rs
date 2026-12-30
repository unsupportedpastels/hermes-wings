//! Command names that Hermes Desktop writes in code (`app/contrib/controller.tsx`) instead of its
//! language files.

pub const RELOAD_PLUGINS: &str = "Reload desktop plugins";
pub const KEYBOARD_SHORTCUTS: &str = "Keyboard shortcuts";
pub const TOGGLE_YOLO: &str = "Toggle yolo";
/// The redesign's name of the page Desktop's classic look calls Capabilities.
pub const HERMES_MARKET: &str = "Hermes Market";
pub const NEW_AGENT: &str = "New bot…";
pub const TOGGLE_TERMINAL: &str = "Toggle terminal";
/// `zones.toggleStripTab` for the chat list.
pub const TOGGLE_CHATS: &str = "Toggle Chats tab";
pub const TOGGLE_LAYOUT_EDITOR: &str = "Toggle layout edit mode";
pub const RESET_LAYOUT: &str = "Reset layout";
/// The note after a command that turns something on or off.
pub const ON: &str = "on";
pub const OFF: &str = "off";

/// The Hermes a machine runs, as the status bar names it.
#[must_use]
pub fn backend(version: &str) -> String {
    let version = version.trim();
    let mark = if version.starts_with('v') { "" } else { "v" };
    format!("backend {mark}{version}")
}

/// `commandCenter.startInBranch`.
#[must_use]
pub fn in_branch(branch: &str) -> String {
    format!("New conversation in {branch}")
}

/// `openFolderAt`.
#[must_use]
pub fn open_folder_at(path: &str) -> String {
    format!("Open folder as project — {path}")
}

/// `formerlyLine`: under the new name of a place Desktop's classic look called `classic`.
#[must_use]
pub fn formerly(classic: &str) -> String {
    format!("Formerly {classic}")
}
