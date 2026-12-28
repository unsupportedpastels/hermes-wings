//! No system-wide shortcuts on this platform.

use super::Shortcut;

pub struct Hotkey(());

impl Hotkey {
    pub fn new(_: &Shortcut, _: impl Fn() + 'static) -> Option<Self> {
        None
    }
}
