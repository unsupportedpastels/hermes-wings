//! Which key presses a focused webview hands to the native window.
//!
//! On Windows the webview offers reserved keys to the host before the page sees them.
//! The app publishes the shortcuts that must work over a page, and turns the hand-over
//! off while the page is recording a new shortcut.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// `(virtual key, shift)`; `Ctrl` is implied.
type Chord = (u32, bool);

struct State {
    /// `None` until the app publishes its shortcuts.
    forwarded: Option<HashSet<Chord>>,
    recording: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    forwarded: None,
    recording: false,
});

const VK_Q: u32 = 0x51;

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn virtual_key(base: &str) -> Option<u32> {
    let mut chars = base.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_ascii_alphanumeric()
    {
        return Some(u32::from(c.to_ascii_uppercase()));
    }
    if let Some(n) = base.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x6F + n);
    }
    Some(match base {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" => 0x0D,
        "escape" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "delete" => 0x2E,
        ";" => 0xBA,
        "=" => 0xBB,
        "," => 0xBC,
        "-" => 0xBD,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        "[" => 0xDB,
        "\\" => 0xDC,
        "]" => 0xDD,
        "'" => 0xDE,
        _ => return None,
    })
}

/// Parses `mod+key` and `mod+shift+key`. `Ctrl+Alt` types characters on many layouts
/// (AltGr), so those chords always stay with the page.
fn parse(combo: &str) -> Option<Chord> {
    let mut parts: Vec<&str> = combo.split('+').collect();
    let vk = virtual_key(parts.pop()?)?;
    match parts.as_slice() {
        ["mod"] => Some((vk, false)),
        ["mod", "shift"] => Some((vk, true)),
        _ => None,
    }
}

/// Publishes the shortcuts that must work while a page has focus.
pub fn set_forwarded(combos: &[String]) {
    let mut chords: HashSet<Chord> = combos.iter().filter_map(|c| parse(c)).collect();
    chords.insert((VK_Q, false));
    state().forwarded = Some(chords);
}

/// Turns the hand-over off while a page records a new shortcut.
pub fn set_recording(recording: bool) {
    state().recording = recording;
}

/// Returns `None` when nothing was published and the built-in list applies.
#[cfg(any(test, target_os = "windows"))]
pub(crate) fn forwards(vk: u32, ctrl: bool, alt: bool, shift: bool) -> Option<bool> {
    let state = state();
    if state.recording {
        return Some(false);
    }
    let chords = state.forwarded.as_ref()?;
    Some(ctrl && !alt && chords.contains(&(vk, shift)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_chords_forward_and_recording_hands_every_key_to_the_page() {
        let combos = ["mod+k", "mod+shift+n", "mod+,", "mod+alt+t", "pageup"];
        set_forwarded(&combos.map(str::to_owned));
        let ctrl = |vk, shift| forwards(vk, true, false, shift);
        assert_eq!(ctrl(0x4B, false), Some(true));
        assert_eq!(ctrl(0x4B, true), Some(false));
        assert_eq!(ctrl(0x4E, true), Some(true));
        assert_eq!(ctrl(0x4E, false), Some(false));
        assert_eq!(ctrl(0xBC, false), Some(true));
        assert_eq!(ctrl(VK_Q, false), Some(true));
        assert_eq!(
            ctrl(0x42, false),
            Some(false),
            "a removed default stays with the page"
        );
        assert_eq!(forwards(0x54, true, true, false), Some(false));
        assert_eq!(forwards(0x4B, false, false, false), Some(false));

        set_recording(true);
        for vk in [0x4B, 0x4E, VK_Q, 0xBC, 0x31] {
            assert_eq!(ctrl(vk, false), Some(false), "vk {vk:#x}");
        }
        set_recording(false);
        assert_eq!(ctrl(0x4B, false), Some(true));
        state().forwarded = None;
        assert_eq!(ctrl(0x4B, false), None);
    }
}
