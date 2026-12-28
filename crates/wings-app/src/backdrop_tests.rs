use super::*;
use crate::prefs::prefs_aux::update_shared_ui_prefs_to;

const MAC: Host = Host {
    support: WindowSupport {
        glass: true,
        fade: true,
    },
    windows: false,
    solid: false,
};
const WINDOWS_10: Host = Host {
    support: WindowSupport {
        glass: false,
        fade: true,
    },
    windows: true,
    solid: false,
};

fn read(shared: &BTreeMap<String, String>, host: Host) -> Backdrop {
    let get = |key: &str| shared.get(key).map(String::as_str);
    resolve(get, host, || Artwork::Sword)
}

fn saved(key: &str, value: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(key.to_owned(), value.to_owned())])
}

fn dark(book: &str, host: Host) -> WindowLook {
    read(&saved(TRANSLUCENCY_PREF_KEY, book), host).dark
}

#[test]
fn artwork_setting_picks_the_plate_and_unknown_values_pick_none() {
    let art = |raw| read(&saved(ARTWORK_PREF_KEY, raw), Host::default()).artwork;
    assert_eq!(read(&BTreeMap::new(), Host::default()), Backdrop::NONE);
    assert_eq!(art("none"), None);
    assert_eq!(art("throne"), Some(Artwork::Throne));
    assert_eq!(art("rotate"), Some(Artwork::Sword));
    assert_eq!(art("aurora"), None);
}

#[test]
fn a_fresh_mac_gets_desktops_sidebar_glass() {
    let fresh = read(&BTreeMap::new(), MAC);
    let glass = |frost| {
        Some(Glass {
            tint: 29,
            scope: GlassScope::Sidebar,
            frost,
        })
    };
    assert_eq!(fresh.dark.glass, glass(Frost::Titlebar));
    assert_eq!(fresh.light.glass, glass(Frost::Header));
    assert_eq!((fresh.dark.fade, fresh.light.fade), (0, 0));
    // An unreadable book is the same as none.
    assert_eq!(dark("{oops", MAC), fresh.dark);
}

#[test]
fn each_mode_overrides_the_shared_values() {
    let raw = r#"{"mode":"glass","base":{"intensity":40,"scope":"window"},
        "light":{"intensity":10,"material":"popover"},"dark":{"fade":50}}"#;
    let both = read(&saved(TRANSLUCENCY_PREF_KEY, raw), MAC);
    let (night, day) = (both.dark.glass.unwrap(), both.light.glass.unwrap());
    assert_eq!((night.tint, day.tint), (40, 10));
    assert_eq!(
        (night.scope, day.scope),
        (GlassScope::Window, GlassScope::Window)
    );
    assert_eq!((night.frost, day.frost), (Frost::Titlebar, Frost::Popover));
    assert_eq!((both.dark.fade, both.light.fade), (50, 0));
}

#[test]
fn odd_values_fall_back_like_desktop() {
    let odd = r#"{"mode":"glass","dark":{"intensity":"250","scope":"moon","material":7}}"#;
    let glass = dark(odd, MAC).glass.unwrap();
    assert_eq!(glass.tint, 100);
    assert_eq!(
        (glass.scope, glass.frost),
        (GlassScope::Sidebar, Frost::UnderWindow)
    );
    // Tint zero turns everything off, fade included.
    let off = r#"{"mode":"glass","dark":{"intensity":0,"fade":80}}"#;
    assert_eq!(dark(off, MAC), WindowLook::SOLID);
    // A tuned record from before the modes existed was a fading window and stays one.
    let old = dark(r#"{"intensity":60}"#, MAC);
    assert_eq!((old.glass, old.fade), (None, 60));
}

#[test]
fn windows_stay_solid_where_the_system_cannot_or_should_not_show_through() {
    let book = r#"{"mode":"glass","base":{"intensity":70,"fade":30}}"#;
    assert_eq!(dark(book, Host::default()), WindowLook::SOLID);
    let reduced = Host { solid: true, ..MAC };
    assert_eq!(dark(book, reduced), WindowLook::SOLID);
    let ten = dark(book, WINDOWS_10);
    assert_eq!((ten.glass, ten.fade), (None, 70));
}

#[test]
fn frost_maps_to_the_backings_gpui_has() {
    use WindowBackgroundAppearance as Look;
    let at = |frost, windows| {
        let glass = Glass {
            tint: 29,
            frost,
            ..Glass::default()
        };
        background_for(Some(glass), windows, Look::Opaque)
    };
    assert_eq!(background_for(None, true, Look::Opaque), Look::Opaque);
    assert_eq!(at(Frost::UnderWindow, true), Look::MicaBackdrop);
    assert_eq!(at(Frost::Popover, true), Look::MicaAltBackdrop);
    assert_eq!(at(Frost::Header, true), Look::MicaBackdrop);
    assert_eq!(at(Frost::Header, false), Look::Blurred);
}

#[test]
fn windows_draws_the_materials_hermes_desktop_names() {
    let at = |frost| {
        let glass = Glass {
            frost,
            ..Glass::default()
        };
        material_for(Some(glass))
    };
    assert_eq!(material_for(None), Material::None);
    assert_eq!(at(Frost::UnderWindow), Material::Acrylic);
    assert_eq!(at(Frost::Popover), Material::Tabbed);
    assert_eq!(at(Frost::Titlebar), Material::Mica);
    assert_eq!(at(Frost::Header), Material::Mica);
}

#[test]
fn rotation_survives_a_restart_and_other_saves() {
    crate::install_test_guards();
    let dir = std::env::temp_dir().join(format!("wings-artwork-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("wings-prefs.json");
    let launch = || next_for_launch(Some(&path), ThemeMode::Dark);
    assert_eq!(launch(), Artwork::Ascend);
    prefs::save_to(&path, &prefs::UiPrefs::default()).unwrap();
    assert_eq!(launch(), Artwork::Cathedral);
    // The setting itself is read back too.
    let updates = [(ARTWORK_PREF_KEY.to_owned(), Some("wing".to_owned()))];
    update_shared_ui_prefs_to(&path, &updates.into()).unwrap();
    let shared = prefs::prefs_aux::load_shared_ui_prefs_from(&path);
    assert_eq!(read(&shared, MAC).artwork, Some(Artwork::Wing));
    std::fs::remove_dir_all(&dir).unwrap();
}

mod live {
    use super::*;
    use crate::{ConnectionMode, LoadedWorkspace, RuntimeOptions};
    use gpui::TestAppContext;

    type Handle = gpui::WindowHandle<WingsWorkspace>;

    fn open(cx: &mut TestAppContext) -> Handle {
        crate::install_test_guards();
        cx.add_window(|_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(
                empty,
                ConnectionMode::Fixture,
                RuntimeOptions::default(),
                cx,
            )
        })
    }

    fn write(win: Handle, value: Value, cx: &mut TestAppContext) {
        win.update(cx, |ws, window, cx| {
            let write = [serde_json::json!({ "values": { ARTWORK_PREF_KEY: value } })];
            ws.apply_guest_ui_preferences_at(&write, window, cx, None);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn art(win: Handle, cx: &mut TestAppContext) -> Option<Artwork> {
        win.read_with(cx, |ws, _| ws.theme.backdrop().artwork)
            .unwrap()
    }

    #[gpui::test]
    fn a_change_reaches_every_window_and_new_ones(cx: &mut TestAppContext) {
        let (first, second) = (open(cx), open(cx));
        assert_eq!(art(first, cx), None);
        write(first, "forest".into(), cx);
        assert_eq!(art(first, cx), Some(Artwork::Forest));
        assert_eq!(art(second, cx), Some(Artwork::Forest));
        assert_eq!(
            cx.update(|cx| Theme::current(cx).backdrop().artwork),
            Some(Artwork::Forest)
        );
        write(second, Value::Null, cx);
        assert_eq!((art(first, cx), art(second, cx)), (None, None));
    }

    #[gpui::test]
    fn switching_mode_keeps_the_pick_and_repaints_what_the_mode_draws(cx: &mut TestAppContext) {
        let win = open(cx);
        write(win, "forest".into(), cx);
        let painted = |mode, cx: &mut TestAppContext| {
            win.read_with(cx, |ws, _| ws.theme.with_mode(mode).painted_artwork())
                .unwrap()
        };
        assert_eq!(painted(ThemeMode::Dark, cx), Some(Artwork::Forest));
        assert_eq!(painted(ThemeMode::Light, cx), Some(Artwork::Vanilla));
    }

    #[gpui::test]
    fn only_the_painted_plate_stays_in_memory(cx: &mut TestAppContext) {
        use wings_ui::backdrop::loaded_plates;
        let win = open(cx);
        let count = |cx: &mut TestAppContext| cx.update(|cx| loaded_plates(cx).len());
        assert_eq!(count(cx), 0);
        write(win, "forest".into(), cx);
        assert_eq!(count(cx), 1);
        let first = cx.update(|cx| loaded_plates(cx).remove(0));
        write(win, "lattice".into(), cx);
        assert_eq!(count(cx), 1);
        assert_eq!(
            std::sync::Arc::strong_count(&first),
            1,
            "the old plate is let go"
        );
        write(win, "none".into(), cx);
        assert_eq!(count(cx), 0);
        write(win, "forest".into(), cx);
        win.update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(count(cx), 0);
    }
}

#[test]
fn the_log_line_names_the_reason_for_solid_windows() {
    let solid = Host { solid: true, ..MAC };
    let says = |raw, host| super::describe(raw, host);
    assert_eq!(says(None, MAC), "dark mode glass 29%, light mode glass 29%");
    assert_eq!(says(None, solid), "off: the system asks for solid windows");
    assert_eq!(says(None, Host::default()), "not available on this system");
    let off = r#"{"mode":"glass","base":{"intensity":0}}"#;
    let want = "dark mode off in Settings, light mode off in Settings";
    assert_eq!(says(Some(off), MAC), want);
}
