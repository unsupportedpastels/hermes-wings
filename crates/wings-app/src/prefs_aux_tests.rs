use super::*;
use crate::install_test_guards;
use crate::prefs::{
    PREFS_FILE_NAME, TMP_SEQ, UiPrefs, is_persisted_shell_action,
    load_dismissed_notifications_from, load_from, load_hidden_status_items_from,
    save_dismissed_notifications_to, save_hidden_status_items_to, save_to,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use wings_shell::model::{ShellAction, ShellState};
fn temp_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("wings-prefs-aux-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}
#[test]
fn portal_accent_round_trips_all_eight_rejects_invalid_and_preserves_siblings() {
    install_test_guards();
    assert_eq!(load_portal_accent(), None);
    assert!(!save_portal_accent(Some(PortalAccent::Violet)));
    assert!(!save_portal_accent(None));
    let dir = temp_dir("accent");
    let path = dir.join(PREFS_FILE_NAME);
    assert_eq!(load_portal_accent_from(&path), None);
    let prefs = UiPrefs {
        skin: "noir".into(),
        theme_dark: Some(false),
        rail_collapsed: Some(true),
        sidebar_open: Some(true),
        status_bar_open: None,
        sidebar_width: Some(300.0),
        overview_width: Some(380.0),
        ..Default::default()
    };
    save_to(&path, &prefs).unwrap();
    save_hidden_status_items_to(&path, &["context-usage".into()]).unwrap();
    save_dismissed_notifications_to(&path, &["routine-result".into()]).unwrap();
    save_composer_autopredict_to(&path, false).unwrap();
    for accent in PortalAccent::ALL {
        save_portal_accent_to(&path, Some(accent)).unwrap();
        assert_eq!(load_portal_accent_from(&path), Some(accent));
        let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw.get(PORTAL_ACCENT_KEY), Some(&json!(accent.name())));

        // Saving UiPrefs preserves portal_accent and every sibling key.
        save_to(&path, &prefs).unwrap();
        assert_eq!(load_portal_accent_from(&path), Some(accent));
        assert_eq!(load_from(&path), prefs);
        assert_eq!(
            load_hidden_status_items_from(&path).as_deref(),
            Some(["context-usage".into()].as_slice())
        );
        assert_eq!(load_dismissed_notifications_from(&path), ["routine-result"]);
        assert!(!load_composer_autopredict_from(&path));
    }

    // Trimming and ASCII case normalization on load and save_to; strict `#rrggbb` round-trips.
    fs::write(&path, br#"{"skin":"mono","portal_accent":"  VIOLET  "}"#).unwrap();
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Violet));
    save_to(&path, &prefs).unwrap();
    let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw.get(PORTAL_ACCENT_KEY), Some(&json!("violet")));
    let h = PortalAccent::Custom([0xae, 0x77, 0xff]);
    fs::write(&path, br##"{"portal_accent":"#Ae77fF"}"##).unwrap();
    assert_eq!(load_portal_accent_from(&path), Some(h));
    save_to(&path, &prefs).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    save_portal_accent_to(&path, Some(h)).unwrap();
    assert!(saved.contains("\"#ae77ff\"") && load_portal_accent_from(&path) == Some(h));
    assert!(parse_portal_accent_value(&json!("#AE77FF")) == Some((h, Some(h))));

    // Clearing via None removes only portal_accent.
    save_portal_accent_to(&path, None).unwrap();
    assert_eq!(load_portal_accent_from(&path), None);
    assert_eq!(load_from(&path), prefs);
    let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(raw.get(PORTAL_ACCENT_KEY).is_none());
    // Invalid/unknown values are rejected without breaking UiPrefs and dropped by save_to.
    let bad_hex = "custom|#fff|#ffffffff|ae77ff| #ae77ff|#ae77ff ";
    assert!(bad_hex.split('|').all(|s| parse_portal_accent(s).is_none()));
    for bad in [
        json!("chartreuse"),
        json!("default"),
        json!(""),
        json!("   "),
        json!("blue\0"),
        json!(123),
        json!(true),
        json!(null),
    ] {
        let body = json!({ "skin": "mono", "portal_accent": bad });
        fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(load_portal_accent_from(&path), None, "bad={bad}");
        assert_eq!(load_from(&path).skin, "mono");
        save_to(&path, &prefs).unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(after.get(PORTAL_ACCENT_KEY).is_none(), "bad={bad}");
    }

    // Inbound bridge payload decoding (null resets to default Blue and removes key).
    for (raw, want) in [
        (
            json!("cyan"),
            Some((PortalAccent::Cyan, Some(PortalAccent::Cyan))),
        ),
        (
            json!(" BLUE "),
            Some((PortalAccent::Blue, Some(PortalAccent::Blue))),
        ),
        (json!(null), Some((PortalAccent::Blue, None))),
        (json!(""), None),
        (json!("chartreuse"), None),
        (json!("default"), None),
        (json!(42), None),
    ] {
        assert_eq!(parse_portal_accent_value(&raw), want, "raw={raw}");
    }

    #[cfg(unix)]
    {
        let target = dir.join("target.json");
        let link = dir.join("link.json");
        fs::write(&target, br#"{"portal_accent":"green"}"#).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(load_portal_accent_from(&target), Some(PortalAccent::Green));
        assert_eq!(load_portal_accent_from(&link), None);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn composer_autopredict_round_trips_defaults_true_and_preserves_siblings() {
    install_test_guards();
    assert!(load_composer_autopredict());
    assert!(!save_composer_autopredict(false));

    let dir = temp_dir("autopredict");
    let path = dir.join(PREFS_FILE_NAME);
    assert!(load_composer_autopredict_from(&path));

    let prefs = UiPrefs {
        skin: "portal".into(),
        theme_dark: Some(true),
        ..Default::default()
    };
    save_to(&path, &prefs).unwrap();
    assert!(load_composer_autopredict_from(&path));
    save_portal_accent_to(&path, Some(PortalAccent::Cyan)).unwrap();

    save_composer_autopredict_to(&path, false).unwrap();
    assert!(!load_composer_autopredict_from(&path));
    let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw.get(COMPOSER_AUTOPREDICT_KEY), Some(&Value::Bool(false)));
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Cyan));

    // save_to preserves both false and true as well as sibling portal_accent.
    save_to(&path, &prefs).unwrap();
    assert!(!load_composer_autopredict_from(&path));
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Cyan));
    assert_eq!(load_from(&path), prefs);

    save_composer_autopredict_to(&path, true).unwrap();
    assert!(load_composer_autopredict_from(&path));
    save_to(&path, &prefs).unwrap();
    assert!(load_composer_autopredict_from(&path));

    // Accepts boolean and string encodings; null/invalid default to true.
    for (raw_val, want) in [
        (json!(false), false),
        (json!("false"), false),
        (json!(" FALSE "), false),
        (json!(true), true),
        (json!("true"), true),
        (json!(" TRUE "), true),
        (json!(null), true),
        (json!("maybe"), true),
        (json!(0), true),
    ] {
        let body = json!({ "composer_autopredict": raw_val });
        fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(load_composer_autopredict_from(&path), want, "raw={raw_val}");
    }

    // save_to normalizes stored string "false" to JSON bool false and drops invalid values.
    fs::write(&path, br#"{"composer_autopredict":"false"}"#).unwrap();
    save_to(&path, &prefs).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        after.get(COMPOSER_AUTOPREDICT_KEY),
        Some(&Value::Bool(false))
    );
    fs::write(&path, br#"{"composer_autopredict":"maybe"}"#).unwrap();
    save_to(&path, &prefs).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(after.get(COMPOSER_AUTOPREDICT_KEY).is_none());

    // Inbound write parser: null resets to true, invalid returns None (no clobber).
    for (raw_val, want) in [
        (json!(false), Some(false)),
        (json!("false"), Some(false)),
        (json!(" FALSE "), Some(false)),
        (json!(true), Some(true)),
        (json!("true"), Some(true)),
        (json!(null), Some(true)),
        (json!("maybe"), None),
        (json!(1), None),
    ] {
        assert_eq!(parse_composer_autopredict_write(&raw_val), want);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prefs_io_rejects_relative_trailing_slash_symlinks_and_fifo() {
    install_test_guards();
    let prefs = UiPrefs {
        skin: "noir".into(),
        theme_dark: Some(false),
        ..Default::default()
    };
    let reject = |p: &Path| {
        let err = save_to(p, &prefs).unwrap_err().kind();
        assert_eq!(load_from(p), UiPrefs::default(), "p={}", p.display());
        assert_eq!(err, io::ErrorKind::InvalidInput, "p={}", p.display());
    };
    for rel in ["", PREFS_FILE_NAME, "sub/wings-prefs.json"] {
        reject(Path::new(rel));
    }

    let dir = temp_dir("harden");
    let real = dir.join("real");
    let file = real.join(PREFS_FILE_NAME);
    save_to(&file, &prefs).unwrap();
    assert_eq!(load_from(&file).skin, "noir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&real), mode(&file)), (0o700, 0o600));
    }

    for suffix in ["/", "/."] {
        reject(Path::new(&format!("{}{suffix}", file.display())));
    }
    assert_eq!(
        save_to(&real, &prefs).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );

    #[cfg(unix)]
    {
        let target = dir.join("outside.json");
        fs::write(&target, br#"{"skin":"mono"}"#).unwrap();
        let file_link = real.join("link.json");
        std::os::unix::fs::symlink(&target, &file_link).unwrap();
        reject(&file_link);
        assert_eq!(fs::read(&target).unwrap(), br#"{"skin":"mono"}"#);
        assert!(
            fs::symlink_metadata(&file_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let dangling = real.join("dangling.json");
        std::os::unix::fs::symlink(dir.join("missing.json"), &dangling).unwrap();
        assert_eq!(
            save_to(&dangling, &prefs).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(!dir.join("missing.json").exists());

        let dir_link = dir.join("sym-dir");
        std::os::unix::fs::symlink(&real, &dir_link).unwrap();
        for p in [
            dir_link.join(PREFS_FILE_NAME),
            PathBuf::from(format!("{}/./{PREFS_FILE_NAME}", dir_link.display())),
            PathBuf::from(format!("{}//{PREFS_FILE_NAME}", dir_link.display())),
            dir_link.join("new.json"),
        ] {
            reject(&p);
        }
        assert!(!real.join("new.json").exists());

        let fifo = real.join("pipe.json");
        let st = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(st.success());
        reject(&fifo);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn status_bar_open_round_trips_preserves_none_and_rejects_invalid() {
    install_test_guards();
    let dir = temp_dir("status-bar-rt");
    let path = dir.join(PREFS_FILE_NAME);

    // Missing file and default UiPrefs leave status_bar_open unset (omitted on disk).
    assert_eq!(load_from(&path).status_bar_open, None);
    save_to(&path, &UiPrefs::default()).unwrap();
    let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(raw.get("status_bar_open").is_none());
    assert_eq!(load_from(&path).status_bar_open, None);

    // Some(false) and Some(true) write JSON bools, survive None saves, and overwrite each other.
    let read_sb = |p: &Path| {
        serde_json::from_slice::<Value>(&fs::read(p).unwrap())
            .unwrap()
            .get("status_bar_open")
            .cloned()
    };
    for (open, next) in [(false, true), (true, false)] {
        let first = UiPrefs {
            skin: "noir".into(),
            status_bar_open: Some(open),
            ..Default::default()
        };
        save_to(&path, &first).unwrap();
        assert_eq!(
            (read_sb(&path), load_from(&path)),
            (Some(Value::Bool(open)), first)
        );

        let keep = UiPrefs {
            skin: "mono".into(),
            status_bar_open: None,
            ..Default::default()
        };
        save_to(&path, &keep).unwrap();
        let loaded = load_from(&path);
        assert_eq!(read_sb(&path), Some(Value::Bool(open)));
        assert_eq!(
            (loaded.skin.as_str(), loaded.status_bar_open),
            ("mono", Some(open))
        );

        let updated = UiPrefs {
            status_bar_open: Some(next),
            ..Default::default()
        };
        save_to(&path, &updated).unwrap();
        assert_eq!(read_sb(&path), Some(Value::Bool(next)));
        assert_eq!(load_from(&path).status_bar_open, Some(next));
    }

    // Non-boolean values load as None and are not preserved when saving None.
    for bad in serde_json::json!(["false", "true", 0, 1, null, []])
        .as_array()
        .unwrap()
    {
        let body = json!({ "skin": "portal", "status_bar_open": bad });
        fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(load_from(&path).status_bar_open, None, "bad={bad}");
        save_to(&path, &UiPrefs::default()).unwrap();
        assert!(read_sb(&path).is_none(), "bad={bad}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn status_bar_open_from_shell_apply_and_toggle_action_persist() {
    install_test_guards();
    assert!(is_persisted_shell_action(&ShellAction::ToggleStatusBar));
    assert!(!is_persisted_shell_action(&ShellAction::ToggleOverview));

    let dir = temp_dir("status-bar-shell");
    let path = dir.join(PREFS_FILE_NAME);

    // None in apply_to_shell leaves shell.status_bar_open untouched (default and toggled).
    let mut shell = ShellState::default();
    let default_open = shell.status_bar_open;
    assert!(default_open);
    UiPrefs::default().apply_to_shell(&mut shell);
    assert_eq!(shell.status_bar_open, default_open);
    shell.status_bar_open = false;
    UiPrefs::default().apply_to_shell(&mut shell);
    assert!(!shell.status_bar_open);

    // from_shell captures all persisted fields and round-trips through apply_to_shell.
    let mut src = ShellState {
        rail_collapsed: true,
        sidebar_open: false,
        ..Default::default()
    };
    src.set_sidebar_width(340.0);
    src.set_overview_width(410.0);
    src.apply_action(&ShellAction::ToggleStatusBar);
    assert!(!src.status_bar_open);

    let snap = UiPrefs::from_shell("noir", false, &src);
    assert_eq!(
        snap,
        UiPrefs {
            skin: "noir".into(),
            theme_dark: Some(false),
            rail_collapsed: Some(true),
            rail_width: Some(200.0),
            sidebar_open: Some(false),
            status_bar_open: Some(false),
            sidebar_width: Some(340.0),
            overview_width: Some(410.0),
            ..Default::default()
        }
    );
    save_to(&path, &snap).unwrap();
    let mut restored = ShellState::default();
    load_from(&path).apply_to_shell(&mut restored);
    assert!(!restored.status_bar_open && !restored.sidebar_open);
    assert_eq!(
        (restored.sidebar_width, restored.overview_width),
        (340.0, 410.0)
    );

    // Toggling back open persists Some(true) and restores over a closed shell.
    src.apply_action(&ShellAction::ToggleStatusBar);
    assert!(src.status_bar_open);
    save_to(&path, &UiPrefs::from_shell("portal", true, &src)).unwrap();
    let mut closed = ShellState {
        status_bar_open: false,
        ..Default::default()
    };
    load_from(&path).apply_to_shell(&mut closed);
    assert!(closed.status_bar_open);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn shared_prefs_typed_readers_decode_clamps_and_defaults() {
    use wings_sidebar::filter::SidebarOrdering;

    let empty = SharedUiPrefs::new();
    assert_eq!(portal_density(&empty), PortalDensity::Comfortable);
    assert_eq!(
        portal_reading_width(&empty),
        PortalReadingWidth::Comfortable
    );
    assert!(reasoning_collapsed_by_default(&empty));
    assert!(!tool_hide_code_diffs(&empty) && !tool_technical(&empty));
    assert!(!sidebar_hide_messaging(&empty) && !sidebar_show_archived(&empty));
    assert_eq!(sidebar_sort_key(&empty), SidebarOrdering::Updated);

    let m = SharedUiPrefs::from([
        ("hermes.desktop.portalDensity.v1".into(), "compact".into()),
        ("hermes.desktop.portalReadingWidth.v1".into(), "wide".into()),
        (
            "hermes.desktop.reasoning.collapsedByDefault".into(),
            "false".into(),
        ),
        (
            "hermes.desktop.toolView.hideCodeDiffs".into(),
            "true".into(),
        ),
        ("hermes.desktop.toolView.technical".into(), "true".into()),
        ("hermes.desktop.sidebarHideMessaging".into(), "true".into()),
        ("hermes.desktop.sidebarShowArchived".into(), "true".into()),
        ("hermes.desktop.sidebarSortKey".into(), "tokens".into()),
    ]);
    assert_eq!(portal_density(&m), PortalDensity::Compact);
    assert_eq!(portal_reading_width(&m), PortalReadingWidth::Wide);
    assert!(!reasoning_collapsed_by_default(&m) && tool_hide_code_diffs(&m) && tool_technical(&m));
    assert!(sidebar_hide_messaging(&m) && sidebar_show_archived(&m));
    assert_eq!(sidebar_sort_key(&m), SidebarOrdering::Tokens);
    assert_eq!(
        portal_reading_width(&SharedUiPrefs::from([(
            "hermes.desktop.portalReadingWidth.v1".into(),
            "full".into()
        )])),
        PortalReadingWidth::Full
    );
    for (raw, want) in [
        ("created", SidebarOrdering::Created),
        ("status", SidebarOrdering::Status),
        ("cost", SidebarOrdering::Cost),
        ("unknown", SidebarOrdering::Updated),
    ] {
        let s = SharedUiPrefs::from([("hermes.desktop.sidebarSortKey".into(), raw.into())]);
        assert_eq!(sidebar_sort_key(&s), want);
    }
}

#[gpui::test]
fn shared_prefs_bridge_status_bar_sync_seed_and_state_preset(cx: &mut gpui::TestAppContext) {
    use crate::RuntimeOptions;
    use crate::globals::register_globals;
    use crate::secondary::{EmbedScope, SecondaryRouteRequest};
    use crate::secondary_fallback::build_embed_config_at;
    use crate::workspace::WingsWorkspace;
    use wings_shell::model::NavDestination;
    use wings_shell::status_bar::default_hidden_status_items;
    use wings_ui::Theme;

    install_test_guards();
    let dir = temp_dir("shared-bridge");
    let path = dir.join(PREFS_FILE_NAME);
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    win.update(cx, |ws, w, cx| {
        let too_many = serde_json::to_string(
            &(0..=MAX_HIDDEN_STATUS_ITEMS)
                .map(|i| format!("i{i}"))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let ok32 = serde_json::to_string(
            &(0..MAX_HIDDEN_STATUS_ITEMS)
                .map(|i| format!("i{i}"))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(
            prefs_shared::parse_statusbar_hidden_write(&json!(ok32))
                .unwrap()
                .unwrap()
                .len(),
            MAX_HIDDEN_STATUS_ITEMS
        );
        for bad in ["not-json", "{}", "[1]", &too_many, "[\"bad id\"]"] {
            assert!(
                prefs_shared::parse_statusbar_hidden_write(&json!(bad)).is_none(),
                "bad={bad}"
            );
        }
        assert!(prefs_shared::parse_statusbar_hidden_write(&json!(42)).is_none());

        let density_key = "hermes.desktop.portalDensity.v1";
        let payload = json!({
            "values": {
                STATUSBAR_VISIBLE_PREF_KEY: "false",
                STATUSBAR_HIDDEN_PREF_KEY: "[\"context-usage\",\"cache-hit-rate\",\"context-usage\"]",
                density_key: "compact",
                "hermes.desktop.secretToken": "nope",
                "hermes.desktop.keybinds": "x".repeat(MAX_SHARED_UI_PREF_VALUE_BYTES + 1),
                "hermes-desktop-mode-v1": "dark",
            }
        });
        ws.apply_guest_ui_preferences_at(&[payload], w, cx, Some(&path));
        assert!(!ws.shell.status_bar_open && load_from(&path).status_bar_open == Some(false));
        assert_eq!(
            load_hidden_status_items_from(&path).as_deref(),
            Some(["context-usage".into(), "cache-hit-rate".into()].as_slice())
        );
        assert_eq!(
            load_shared_ui_prefs_from(&path),
            SharedUiPrefs::from([(density_key.into(), "compact".into())])
        );

        let scope = EmbedScope::new("default", "local", None);
        let snap = || {
            build_embed_config_at(Path::new(""), Theme::dark(), "", scope, "", "/", Some(&path))
                .ui_preferences_snapshot
        };
        let v = &snap()["values"];
        assert_eq!(v[density_key], "compact");
        assert_eq!(v[STATUSBAR_VISIBLE_PREF_KEY], "false");
        assert_eq!(
            v[STATUSBAR_HIDDEN_PREF_KEY],
            "[\"context-usage\",\"cache-hit-rate\"]"
        );

        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme: Theme::dark(),
            profile: "default",
            session_id: None,
            webapp_dir: None,
            gateway_display_url: None,
        };
        assert_eq!(ws.secondary.open_route(req, w, cx), Ok(true));
        let script = &ws.secondary.last_init_options().unwrap().user_scripts[0];
        assert!(script.contains("compact") && script.contains("statusbarVisible.v2"));
        ws.shell.status_bar_open = true;
        ws.shell.hidden_items.clear();
        ws.sync_secondary_context();
        let req2 = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme: Theme::dark(),
            profile: "default",
            session_id: None,
            webapp_dir: None,
            gateway_display_url: None,
        };
        assert_eq!(ws.secondary.open_route(req2, w, cx), Ok(true));
        let script2 = &ws.secondary.last_init_options().unwrap().user_scripts[0];
        assert!(script2.contains(r#"\"statusbarVisible.v2\":\"true\""#) || script2.contains(r#""hermes.desktop.statusbarVisible.v2":"true""#));

        ws.apply_guest_ui_preferences_at(
            &[json!({ "values": { STATUSBAR_HIDDEN_PREF_KEY: "[]" } })],
            w,
            cx,
            Some(&path),
        );
        assert!(ws.shell.hidden_items.is_empty());
        assert_eq!(load_hidden_status_items_from(&path), Some(Vec::new()));
        assert_eq!(snap()["values"][STATUSBAR_HIDDEN_PREF_KEY], "[]");

        let reset = json!({
            "values": {
                STATUSBAR_VISIBLE_PREF_KEY: null,
                STATUSBAR_HIDDEN_PREF_KEY: null,
                density_key: null,
            }
        });
        ws.apply_guest_ui_preferences_at(&[reset], w, cx, Some(&path));
        assert!(ws.shell.status_bar_open && ws.shell.hidden_items == default_hidden_status_items());
        assert_eq!(load_from(&path).status_bar_open, Some(true));
        assert_eq!(load_hidden_status_items_from(&path), None);
        assert!(load_shared_ui_prefs_from(&path).is_empty());
        assert_eq!(snap()["values"][STATUSBAR_VISIBLE_PREF_KEY], "true");
        assert!(snap()["values"].get(STATUSBAR_HIDDEN_PREF_KEY).is_none());

        let seed_msg = json!({
            "seed": true,
            "values": { density_key: "compact", STATUSBAR_VISIBLE_PREF_KEY: "false" }
        });
        ws.apply_guest_ui_preferences_at(&[seed_msg], w, cx, Some(&path));
        assert!(ws.shell.status_bar_open && load_shared_ui_prefs_from(&path).is_empty());

        ws.options.state_preset = Some("01-empty".into());
        let preset_msg = json!({
            "values": {
                density_key: "compact",
                STATUSBAR_VISIBLE_PREF_KEY: "false",
                STATUSBAR_HIDDEN_PREF_KEY: "[\"context-usage\"]",
            }
        });
        ws.apply_guest_ui_preferences_at(&[preset_msg], w, cx, Some(&path));
        assert!(!ws.shell.status_bar_open);
        assert_eq!(load_from(&path).status_bar_open, Some(true));
        assert_eq!(load_hidden_status_items_from(&path), None);
        assert!(load_shared_ui_prefs_from(&path).is_empty());

        save_hidden_status_items_to(&path, &["tokens-per-second".into()]).unwrap();
        assert_eq!(
            snap()["values"][STATUSBAR_HIDDEN_PREF_KEY],
            "[\"tokens-per-second\"]"
        );
    })
    .unwrap();
    let _ = fs::remove_dir_all(&dir);
}
