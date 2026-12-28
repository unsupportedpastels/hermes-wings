use std::collections::BTreeMap;

use gpui::Keystroke;

use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

fn bound_to(spec: &str, cx: &App) -> Vec<&'static str> {
    let ks = Keystroke::parse_with_os(spec, cx.platform_info().os).expect("keystroke");
    let map = cx.key_bindings();
    let hits = map.borrow().all_bindings_for_input(&[ks]);
    hits.iter()
        .filter(|b| b.predicate().is_none())
        .map(|b| b.action().name())
        .collect()
}

#[gpui::test]
fn saved_shortcuts_survive_a_restart(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let name = format!("wings-keymap-restart-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("ui_prefs.json");
    let raw = r#"{"nav.settings":["mod+shift+e"],"session.new":[]}"#.to_owned();
    let updates = BTreeMap::from([(KEYBINDS_PREF.to_owned(), Some(raw))]);
    prefs_shared::update_shared_ui_prefs_to(&path, &updates).expect("saved");
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_with(&prefs_shared::load_shared_ui_prefs_from(&path), cx);
        assert_eq!(
            bound_to("secondary-shift-e", cx),
            ["wings_app::OpenSettings"]
        );
        assert!(bound_to("secondary-,", cx).is_empty());
        assert!(bound_to("secondary-n", cx).is_empty());
        assert_eq!(bound_to("secondary-t", cx), ["wings_app::NewTab"]);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn control_h_hides_the_app_only_on_macos(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install(cx);
        let hits = bound_to("secondary-h", cx);
        assert_eq!(hits.contains(&"wings_app::Hide"), cfg!(target_os = "macos"));
    });
}

#[gpui::test]
fn a_user_shortcut_replaces_a_fixed_one_but_never_text_undo(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install(cx);
        assert_eq!(bound_to("secondary-m", cx), ["wings_app::Minimize"]);
        set_stored(
            Some(r#"{"nav.cron":["mod+m"],"nav.artifacts":["mod+z"]}"#),
            cx,
        );
        assert!(bound_to("secondary-m", cx).is_empty());
        assert_eq!(bound_to("secondary-z", cx), ["wings_app::Undo"]);
        set_stored(None, cx);
        assert_eq!(bound_to("secondary-m", cx), ["wings_app::Minimize"]);
    });
}

#[gpui::test]
fn pages_hand_over_only_shortcuts_that_work_there(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install(cx);
        let has = |combo: &str, cx: &App| forwarded_combos(cx).iter().any(|c| c == combo);
        for combo in ["mod+k", "mod+n", "mod+shift+n", "mod+b", "mod+,", "mod+1"] {
            assert!(has(combo, cx), "{combo}");
        }
        for combo in ["mod+f", "mod+z", "mod+c", "mod+.", "mod+g"] {
            assert!(!has(combo, cx), "{combo}");
        }
        set_stored(Some(r#"{"view.toggleSidebar":["mod+y"]}"#), cx);
        assert!(has("mod+y", cx) && !has("mod+b", cx));
    });
}
