//! The system tray icon behind "Minimize to tray", and hiding a window behind it
//! (`electron/minimize-to-tray.ts`).
//!
//! Windows and macOS only. A Linux desktop offers one over D-Bus, and only when a tray host runs;
//! this build has no D-Bus client, so there the setting is not shown.

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod imp;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[path = "none.rs"]
mod imp;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod imp;

pub use imp::{NativeWindow, Tray};

/// Whether this platform can show a tray icon at all.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// What the person chose on the tray icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayChoice {
    Show,
    Quit,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const TOOLTIP: &str = "Hermes";
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const SHOW_LABEL: &str = "Show Hermes";
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const QUIT_LABEL: &str = "Quit Hermes";
