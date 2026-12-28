//! No tray on this platform.

use super::TrayChoice;

pub struct Tray(());

impl Tray {
    pub fn new(_: impl Fn(TrayChoice) + 'static) -> Option<Self> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeWindow(());

impl NativeWindow {
    pub fn of(_: &gpui::Window) -> Option<Self> {
        None
    }
    pub fn is_minimized(self) -> bool {
        false
    }
    pub fn hide(self) {}
    pub fn show(self) {}
    pub fn hide_app_icon(_: bool) {}
}
