use std::path::PathBuf;

use gpui::{TestAppContext, WindowAppearance, WindowHandle};
use serde_json::json;
use wings_tokens::themes::{generated::THEMES, seed};
use wings_webview::bridge::ThemeMode as PageMode;

use super::*;
use crate::globals::register_globals;
use crate::install_test_guards;
use crate::prefs::{PREFS_FILE_NAME, load_from, save_to};
use crate::secondary_fallback::bridge_theme;

struct Rig {
    dir: PathBuf,
    path: PathBuf,
}

impl Rig {
    fn new(tag: &str, cx: &mut TestAppContext) -> Self {
        install_test_guards();
        cx.update(|cx| register_globals(cx, live(), None));
        let dir = std::env::temp_dir().join(format!("wings-theme-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(PREFS_FILE_NAME);
        Self { dir, path }
    }

    fn write(&self, win: WindowHandle<Ws>, cx: &mut TestAppContext, values: Value) {
        win.update(cx, |ws, w, cx| {
            ws.apply_guest_ui_preferences_at(
                &[json!({ "values": values })],
                w,
                cx,
                Some(&self.path),
            );
        })
        .expect("write");
        cx.run_until_parked();
    }

    /// Saves what the window would save, then starts again from the file.
    fn restart(&self, win: WindowHandle<Ws>, cx: &mut TestAppContext) -> (Theme, String) {
        let prefs = win
            .read_with(cx, |ws, _| ws.ui_prefs_snapshot())
            .expect("snapshot");
        save_to(&self.path, &prefs).expect("save");
        cx.update(|cx| startup(&load_from(&self.path), &live(), Some(&self.path), cx))
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn live() -> RuntimeOptions {
    RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    }
}

fn startup(
    prefs: &UiPrefs,
    options: &RuntimeOptions,
    path: Option<&Path>,
    cx: &mut App,
) -> (Theme, String) {
    let running = cx
        .has_global::<Looks>()
        .then(|| cx.remove_global::<Looks>());
    let (skin, mode, _) = crate::workspace::resolve_startup_prefs(options, prefs);
    let pick = (skin.as_str(), mode);
    let out = startup_theme_at(options, prefs, pick, PortalAccent::Blue, path, cx);
    if let Some(running) = running {
        cx.set_global(running);
    }
    out
}

fn open(cx: &mut TestAppContext) -> WindowHandle<Ws> {
    cx.add_window(|window, cx| {
        let mut ws = Ws::new_for_options(live(), window, cx);
        attach(&mut ws, window, cx);
        ws
    })
}

fn state(win: WindowHandle<Ws>, cx: &TestAppContext) -> (Theme, String) {
    win.read_with(cx, |ws, _| {
        assert_eq!(ws.skin, ws.secondary.skin);
        (ws.theme, ws.skin.clone())
    })
    .expect("window")
}

fn colors(background: &str) -> Value {
    json!({"background": background, "foreground": "#e0e8f0", "primary": "#40a0ff"})
}

fn record(name: &str, theme: Value) -> String {
    let mut theme = theme;
    theme["name"] = json!(name);
    theme["label"] = json!("Label");
    json!({ name: theme }).to_string()
}

#[gpui::test]
fn every_builtin_theme_applies_everywhere_and_survives_a_restart(cx: &mut TestAppContext) {
    let rig = Rig::new("builtin", cx);
    let (one, two) = (open(cx), open(cx));
    for theme in THEMES {
        for mode in ["light", "dark"] {
            rig.write(
                one,
                cx,
                json!({THEME_PREF_KEY: theme.name, MODE_PREF_KEY: mode}),
            );
            let got = state(one, cx);
            assert_eq!(got.1, theme.name);
            let want = Theme::new(ThemeMode::Dark, PortalAccent::Blue)
                .with_mode(got.0.chosen_mode())
                .with_builtin(theme.name);
            assert_eq!(Some(got.0), want);
            assert_eq!(got.0.is_dark(), mode == "dark", "{}", theme.name);
            assert_eq!(state(two, cx), got, "second window");
            assert_eq!(rig.restart(one, cx), got, "restart");
        }
    }
}

#[gpui::test]
fn installed_theme_is_learned_picked_updated_removed_and_restored(cx: &mut TestAppContext) {
    let rig = Rig::new("installed", cx);
    let (one, two) = (open(cx), open(cx));
    let rec = |bg| {
        record(
            "my-theme",
            json!({"colors": colors(bg), "darkColors": colors(bg)}),
        )
    };
    // Installing alone changes nothing; picking it later finds the stored colors.
    rig.write(one, cx, json!({USER_THEMES_PREF_KEY: rec("#101820")}));
    assert_eq!(state(one, cx).1, "portal");
    rig.write(one, cx, json!({THEME_PREF_KEY: "my-theme"}));
    let picked = state(one, cx);
    let bg = |theme: &Theme| theme.custom_skin().expect("custom").color(seed::BACKGROUND);
    assert_eq!(
        (picked.1.as_str(), bg(&picked.0)),
        ("my-theme", 0x1018_20ff)
    );
    assert_eq!(state(two, cx), picked);
    assert_eq!(rig.restart(one, cx), picked);
    assert_eq!(
        saved::load_user_themes(Some(&rig.path)),
        Some(rec("#101820"))
    );

    // Editing the theme in use repaints it, and removing it falls back to the default.
    rig.write(one, cx, json!({USER_THEMES_PREF_KEY: rec("#203040")}));
    assert_eq!(bg(&state(two, cx).0), 0x2030_40ff);
    rig.write(one, cx, json!({USER_THEMES_PREF_KEY: "{}"}));
    assert_eq!(state(one, cx).1, "portal");
    assert_eq!(state(two, cx).1, "portal");
}

#[gpui::test]
fn broken_and_unknown_themes_paint_the_default(cx: &mut TestAppContext) {
    let rig = Rig::new("broken", cx);
    let win = open(cx);
    let no_label = json!({"x": {"name": "x", "colors": colors("#101820")}}).to_string();
    let bad = [
        json!(null),
        json!("not json"),
        json!("[]"),
        json!(record("x", json!({"colors": {"background": "#fff"}}))),
        json!(record("x", json!({"colors": colors("javascript:1")}))),
        json!(no_label),
    ];
    for themes in bad {
        rig.write(win, cx, json!({THEME_PREF_KEY: "ember"}));
        rig.write(
            win,
            cx,
            json!({THEME_PREF_KEY: "x", USER_THEMES_PREF_KEY: themes}),
        );
        assert_eq!(state(win, cx).1, "portal", "{themes}");
    }
    for name in ["", "default", "gold", "no-such-theme"] {
        rig.write(win, cx, json!({THEME_PREF_KEY: "ember"}));
        rig.write(win, cx, json!({ THEME_PREF_KEY: name }));
        assert_eq!(state(win, cx).1, "portal", "{name}");
    }
    // An installed theme cannot take a built-in name.
    let shadow = record("ember", json!({"colors": colors("#ffffff")}));
    rig.write(
        win,
        cx,
        json!({THEME_PREF_KEY: "ember", USER_THEMES_PREF_KEY: shadow}),
    );
    let ember = state(win, cx).0;
    assert_eq!(
        ember.custom_palettes().copied(),
        CustomSkin::builtin("ember")
    );
    // An oversized record is not stored, and the theme picked with it still paints.
    let huge = "x".repeat(saved::MAX_USER_THEMES_BYTES);
    let big = record(
        "big",
        json!({"colors": colors("#101820"), "description": huge}),
    );
    rig.write(
        win,
        cx,
        json!({THEME_PREF_KEY: "big", USER_THEMES_PREF_KEY: big}),
    );
    assert_eq!(state(win, cx).1, "big");
    assert_eq!(saved::load_user_themes(Some(&rig.path)), None);
    assert_eq!(rig.restart(win, cx), state(win, cx));
}

#[gpui::test]
fn invalid_saved_themes_start_with_the_default(cx: &mut TestAppContext) {
    let rig = Rig::new("saved", cx);
    let seeds = |n: usize| vec![255u32; n];
    for palette in [
        json!(null),
        json!({"light": seeds(25)}),
        json!({"light": seeds(24), "dark": seeds(25)}),
        json!({"light": seeds(25), "dark": vec!["red"; 25]}),
        json!({"light": seeds(25), "dark": vec![u64::MAX; 25]}),
    ] {
        let file = json!({"skin": "x", "theme_dark": false, "theme_palette": palette});
        std::fs::write(&rig.path, file.to_string()).expect("write");
        let (theme, skin) = cx.update(|cx| startup(&load_from(&rig.path), &live(), None, cx));
        assert_eq!(skin, "portal", "{palette}");
        assert_eq!(theme, Theme::light());
    }
}

/// A theme pushed by an agent comes back after a restart and reaches the other window.
#[gpui::test]
fn pushed_theme_survives_a_restart(cx: &mut TestAppContext) {
    let rig = Rig::new("pushed", cx);
    let (one, two) = (open(cx), open(cx));
    let palette = wings_ui::custom_skin::CustomSkinPalette::from_lookup(|key| {
        (key == "background").then_some("#203040")
    });
    one.update(cx, |ws, _, cx| {
        ws.apply_custom_skin("SynthWave", palette, cx);
        commit(ws, cx);
    })
    .expect("push");
    cx.run_until_parked();
    let pushed = state(one, cx);
    assert_eq!(pushed.1, "SynthWave");
    assert_eq!(state(two, cx), pushed);
    assert_eq!(rig.restart(one, cx), pushed);
    // The page repeats the name without knowing the colors.
    rig.write(one, cx, json!({THEME_PREF_KEY: "SynthWave"}));
    rig.write(one, cx, json!({USER_THEMES_PREF_KEY: "{}"}));
    assert_eq!(state(one, cx), pushed);
}

#[gpui::test]
fn system_mode_follows_the_os_in_every_window(cx: &mut TestAppContext) {
    let rig = Rig::new("system", cx);
    let (one, two) = (open(cx), open(cx));
    // GPUI keeps its fake appearance change private, so this calls what the observer calls.
    let os = |cx: &mut TestAppContext, appearance| {
        for win in [one, two] {
            win.update(cx, |ws, _, cx| {
                os_changed(ws, ThemeMode::from_window_appearance(appearance), cx);
            })
            .expect("window");
        }
        cx.run_until_parked();
    };
    // A fixed mode ignores the system.
    rig.write(one, cx, json!({MODE_PREF_KEY: "dark"}));
    os(cx, WindowAppearance::Light);
    assert!(state(one, cx).0.is_dark());

    rig.write(
        one,
        cx,
        json!({MODE_PREF_KEY: "system", THEME_PREF_KEY: "github"}),
    );
    for (appearance, dark) in [
        (WindowAppearance::Dark, true),
        (WindowAppearance::Light, false),
        (WindowAppearance::VibrantDark, true),
    ] {
        os(cx, appearance);
        for win in [one, two] {
            let (theme, skin) = state(win, cx);
            assert_eq!((theme.is_dark(), theme.follows_system()), (dark, true));
            let page = bridge_theme(theme, &skin);
            assert_eq!(page.mode, PageMode::System);
        }
    }
    // The restart asks the system again (the test platform is light).
    let (theme, _) = rig.restart(one, cx);
    assert!(theme.follows_system() && !theme.is_dark());

    // Picking a side stops following.
    rig.write(two, cx, json!({MODE_PREF_KEY: "light"}));
    os(cx, WindowAppearance::Dark);
    assert!(!state(one, cx).0.is_dark() && !state(two, cx).0.follows_system());
    assert!(!rig.restart(one, cx).0.follows_system());

    // The page clears the key to go back to the default, which is the system.
    rig.write(one, cx, json!({MODE_PREF_KEY: null}));
    assert!(state(two, cx).0.follows_system());
    rig.write(one, cx, json!({MODE_PREF_KEY: "sepia"}));
    assert!(state(two, cx).0.follows_system());
}

/// Command-line choices win over saved ones, and presets ignore saved ones.
#[gpui::test]
fn explicit_options_win_over_the_saved_theme(cx: &mut TestAppContext) {
    install_test_guards();
    let prefs = UiPrefs {
        skin: "ember".into(),
        theme_system: Some(true),
        ..Default::default()
    };
    let mut options = live();
    (options.theme_explicit, options.theme_mode) = (true, ThemeMode::Dark);
    cx.update(|cx| {
        let (theme, skin) = startup(&prefs, &options, None, cx);
        assert_eq!((skin.as_str(), theme.follows_system()), ("ember", false));
        assert!(theme.is_dark());
        options.state_preset = Some("shell-idle-dark-1440".into());
        let (theme, skin) = startup(&prefs, &options, None, cx);
        assert_eq!((skin.as_str(), theme), ("portal", Theme::dark()));
    });
}

#[gpui::test]
fn page_snapshot_carries_installed_themes_and_system_mode(cx: &mut TestAppContext) {
    let rig = Rig::new("snapshot", cx);
    let win = open(cx);
    let rec = record("mine", json!({"colors": colors("#101820")}));
    // A page that already had themes sends them once, without changing the theme in use.
    win.update(cx, |ws, w, cx| {
        let seeded = json!({"seed": true, "values": {
            USER_THEMES_PREF_KEY: rec, THEME_PREF_KEY: "mine",
        }});
        ws.apply_guest_ui_preferences_at(&[seeded], w, cx, Some(&rig.path));
        assert_eq!(ws.skin, "portal");
        let mut snap = json!({"values": {}});
        crate::prefs::prefs_aux::prefs_shared::seed_snapshot_shared_and_status(
            &mut snap,
            Some(&rig.path),
        );
        assert_eq!(snap["values"][USER_THEMES_PREF_KEY], json!(rec));
        assert_eq!(
            mode_pref(&ws.theme.with_system_mode(ThemeMode::Dark)),
            "system"
        );
        assert_eq!(mode_pref(&ws.theme.with_mode(ThemeMode::Dark)), "dark");
    })
    .expect("window");
}

#[gpui::test]
fn spacing_and_bubble_transparency_reach_every_window(cx: &mut TestAppContext) {
    let rig = Rig::new("display", cx);
    let (one, two) = (open(cx), open(cx));
    for (key, raw, want) in [
        (DENSITY_PREF_KEY, json!("compact"), (true, 0)),
        (BUBBLE_PREF_KEY, json!("40"), (true, 40)),
        (BUBBLE_PREF_KEY, json!("60.5"), (true, 61)),
        (BUBBLE_PREF_KEY, json!("900"), (true, 100)),
        (BUBBLE_PREF_KEY, json!("-5"), (true, 0)),
        (BUBBLE_PREF_KEY, json!("25"), (true, 25)),
        (DENSITY_PREF_KEY, json!("roomy"), (false, 25)),
        (BUBBLE_PREF_KEY, json!("inf"), (false, 0)),
        (DENSITY_PREF_KEY, json!("compact"), (true, 0)),
        (DENSITY_PREF_KEY, json!(null), (false, 0)),
    ] {
        rig.write(one, cx, json!({ key: raw }));
        for win in [one, two] {
            let (theme, _) = state(win, cx);
            let got = (theme.is_compact(), theme.bubble_transparency());
            assert_eq!(got, want, "{key} {raw}");
        }
        // A restart reads the same values back from the file.
        let shared = crate::prefs::load_shared_ui_prefs_from(&rig.path);
        let again = with_display_prefs(Theme::dark(), &shared, |raw| Some(raw));
        assert_eq!((again.is_compact(), again.bubble_transparency()), want);
    }
    // Picking a theme keeps both.
    rig.write(
        one,
        cx,
        json!({DENSITY_PREF_KEY: "compact", BUBBLE_PREF_KEY: "30"}),
    );
    rig.write(
        one,
        cx,
        json!({THEME_PREF_KEY: "ember", MODE_PREF_KEY: "light"}),
    );
    let (theme, _) = state(two, cx);
    assert_eq!(
        (theme.is_compact(), theme.bubble_transparency()),
        (true, 30)
    );
}

#[path = "theme_agents_tests.rs"]
mod agents_tests;
