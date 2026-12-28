use wings_protocol::core::mail::PendingSkinChange;
use wings_ui::ThemeMode;
use wings_ui::custom_skin::CustomSkinPalette;

use super::{WingsWorkspace, bump_connection_generation};
use crate::{RuntimeOptions, globals::register_globals, install_test_guards};

#[gpui::test]
fn bump_generation_clears_inflight_fetches_and_profiles(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let o = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, o.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(o, w, cx));
    assert!(
        win.update(cx, |ws, _, _| {
            let g0 = ws.live.connection_generation;
            let l = &mut ws.live;
            (l.appearances_in_flight, l.server_version_in_flight) = (true, true);
            l.fetched_profiles.insert("default".into());
            let (before, g1) = (ws.live.need_appearances(), bump_connection_generation(ws));
            let l = &mut ws.live;
            assert!(!before && g1 == g0.wrapping_add(1) && l.fetched_profiles.is_empty());
            assert!(
                !l.appearances_in_flight && !l.server_version_in_flight && l.need_appearances()
            );
            for (g, set, a, n) in [
                (g0, false, false, true),
                (g0, true, true, false),
                (g1, false, false, true),
            ] {
                l.appearances_in_flight |= set;
                l.finish_appearances(g, true);
                assert_eq!((l.appearances_in_flight, l.need_appearances()), (a, n));
            }
        })
        .is_ok()
    );
}

#[gpui::test]
fn apply_custom_skin_sets_rendered_mode_and_clears_on_builtin(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let o = RuntimeOptions {
        fixture_mode: true,
        theme_mode: ThemeMode::Light,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, o.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(o, w, cx));
    win.update(cx, |ws, _, cx| {
        let mid = CustomSkinPalette::from_lookup(|k| (k == "background").then_some("#707070"));
        assert!(!mid.is_dark && mid.rendered_is_dark());
        ws.apply_custom_skin("  SynthWave  ", mid, cx);
        assert_eq!(ws.skin, "SynthWave");
        assert_eq!(ws.secondary.skin, "SynthWave");
        assert_eq!(ws.theme.mode, ThemeMode::Dark);
        assert!(ws.theme.has_custom_skin());
        assert_eq!(wings_ui::Theme::current(cx), ws.theme);

        // Invalid custom skin name is ignored.
        ws.apply_custom_skin("bad\0name", mid, cx);
        assert_eq!(ws.skin, "SynthWave");

        // Switching back to a built-in skin clears custom state.
        let PendingSkinChange::Builtin(slug) = PendingSkinChange::Builtin("noir") else {
            unreachable!();
        };
        ws.apply_skin(slug, cx);
        assert_eq!(ws.skin, "noir");
        assert!(!ws.theme.has_custom_skin());
    })
    .expect("apply_custom_skin test");
}
