//! Mute, completion sound and volume: read at startup and followed live.
//!
//! Mirrors `apps/desktop/src/store/completion-sound.ts` and `haptics.ts`. The player is one per
//! app, so a change reaches every window at once.

use gpui::{App, BorrowAppContext};
use serde_json::{Map, Value};
use wings_platform::completion_sound::{
    DEFAULT_VARIANT, DEFAULT_VOLUME, SoundPrefs, resolve_variant, resolve_volume,
};

use crate::globals::SoundsGlobal;
use crate::prefs::SharedUiPrefs;

const MUTED_KEY: &str = "hermes.desktop.hapticsMuted";
const VARIANT_KEY: &str = "hermes.desktop.completionSoundVariantId";
const VOLUME_KEY: &str = "hermes.desktop.completionSoundVolume";

/// JavaScript's `parseInt(raw, 10)`: the whole number a text starts with.
fn parse_int(raw: &str) -> Option<i64> {
    let raw = raw.trim_start();
    let digits = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let len = digits.bytes().take_while(u8::is_ascii_digit).count();
    let end = raw.len() - digits.len() + len;
    if len == 0 {
        return None;
    }
    // More digits than fit are out of range either way.
    let limit = if raw.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    };
    Some(raw[..end].parse().unwrap_or(limit))
}

/// Applies one stored value; `None` is a cleared key, which means the default.
fn set(prefs: &mut SoundPrefs, key: &str, raw: Option<&str>) {
    let number = raw.and_then(parse_int);
    match key {
        MUTED_KEY => prefs.mute_sounds = raw == Some("true"),
        VARIANT_KEY => prefs.sound_variant = number.map_or(DEFAULT_VARIANT, resolve_variant),
        VOLUME_KEY => prefs.sound_volume = number.map_or(DEFAULT_VOLUME, resolve_volume),
        _ => {}
    }
}

/// The sound settings saved in `shared`.
pub(crate) fn from_shared(shared: &SharedUiPrefs) -> SoundPrefs {
    let mut prefs = SoundPrefs::default();
    for key in [MUTED_KEY, VARIANT_KEY, VOLUME_KEY] {
        set(&mut prefs, key, shared.get(key).map(String::as_str));
    }
    prefs
}

/// Applies the sound settings of a preference write from the page.
pub(crate) fn apply_live(values: &Map<String, Value>, cx: &mut App) {
    if !cx.has_global::<SoundsGlobal>() {
        return;
    }
    let mut prefs = cx.global::<SoundsGlobal>().0.prefs();
    let before = prefs;
    for (key, value) in values {
        if value.is_null() || value.is_string() {
            set(&mut prefs, key, value.as_str());
        }
    }
    if prefs != before {
        cx.update_global::<SoundsGlobal, _>(|sounds, _| sounds.0.apply(&prefs));
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use serde_json::json;

    use super::*;
    use crate::globals::register_globals;
    use crate::prefs::{PREFS_FILE_NAME, load_shared_ui_prefs_from};
    use crate::workspace::WingsWorkspace;
    use crate::{RuntimeOptions, install_test_guards};

    fn sound(mute_sounds: bool, sound_variant: u8, sound_volume: u8) -> SoundPrefs {
        SoundPrefs {
            mute_sounds,
            sound_variant,
            sound_volume,
        }
    }

    #[test]
    fn stored_values_follow_the_desktop_rules() {
        for (raw, variant, volume) in [
            (None, 1, 50),
            (Some(""), 1, 50),
            (Some("loud"), 1, 50),
            (Some("0"), 0, 0),
            (Some(" 7.9"), 7, 7),
            (Some("14px"), 14, 14),
            (Some("15"), 1, 15),
            (Some("-3"), 1, 0),
            (Some("99999999999999999999"), 1, 100),
        ] {
            let mut prefs = SoundPrefs::default();
            set(&mut prefs, VARIANT_KEY, raw);
            set(&mut prefs, VOLUME_KEY, raw);
            assert_eq!(prefs, sound(false, variant, volume), "{raw:?}");
        }
    }

    #[gpui::test]
    fn sounds_follow_writes_from_any_window_and_a_restart(cx: &mut TestAppContext) {
        install_test_guards();
        let options = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, options.clone(), None));
        let dir = std::env::temp_dir().join(format!("wings-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        let windows = [(); 2].map(|()| {
            let options = options.clone();
            cx.add_window(|w, cx| WingsWorkspace::new_for_options(options, w, cx))
        });
        for (window, values, want) in [
            (0, json!({MUTED_KEY: "true"}), sound(true, 1, 50)),
            (1, json!({VARIANT_KEY: "9"}), sound(true, 9, 50)),
            (0, json!({VOLUME_KEY: "0"}), sound(true, 9, 0)),
            (1, json!({VOLUME_KEY: 80}), sound(true, 9, 0)),
            (0, json!({MUTED_KEY: null}), sound(false, 9, 0)),
        ] {
            windows[window]
                .update(cx, |ws, w, cx| {
                    let write = [json!({ "values": values })];
                    ws.apply_guest_ui_preferences_at(&write, w, cx, Some(&path));
                    assert_eq!(cx.global::<SoundsGlobal>().0.prefs(), want);
                })
                .expect("window");
            assert_eq!(from_shared(&load_shared_ui_prefs_from(&path)), want);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
