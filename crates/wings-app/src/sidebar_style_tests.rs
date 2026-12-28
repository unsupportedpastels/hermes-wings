use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use wings_sidebar::SidebarStyle;
use wings_ui::PortalAccent;

use super::{hydrate_at, seed_host_snapshot, seed_snapshot};
use crate::globals::register_globals;
use crate::prefs::prefs_aux::{
    PORTAL_SIDEBAR_STYLE_PREF_KEY, SIDEBAR_STYLE_KEY, load_sidebar_style, load_sidebar_style_from,
    parse_sidebar_style_write, save_sidebar_style, save_sidebar_style_to,
};
use crate::prefs::{
    PREFS_FILE_NAME, UiPrefs, load_portal_accent_from, save_portal_accent_to, save_to,
};
use crate::secondary::SecondarySurfaceHost;
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_prefs_path(tag: &str) -> (PathBuf, PathBuf) {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-sb-style-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    (dir.clone(), dir.join(PREFS_FILE_NAME))
}

#[test]
fn sidebar_style_pref_round_trip_and_parser() {
    install_test_guards();
    assert_eq!(
        PORTAL_SIDEBAR_STYLE_PREF_KEY,
        "hermes.desktop.portalSidebarStyle.v1"
    );
    assert_eq!(SIDEBAR_STYLE_KEY, "sidebar_style");
    assert_eq!(load_sidebar_style(), SidebarStyle::Cards);
    assert!(!save_sidebar_style(SidebarStyle::Slim));
    assert!(!save_sidebar_style(SidebarStyle::Cards));

    let (dir, path) = temp_prefs_path("rt");
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Cards);

    save_portal_accent_to(&path, Some(PortalAccent::Violet)).unwrap();
    save_sidebar_style_to(&path, SidebarStyle::Slim).unwrap();
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Slim);
    let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw.get(SIDEBAR_STYLE_KEY), Some(&json!("slim")));

    // Sibling save_to preserves sidebar_style and portal_accent.
    let prefs = UiPrefs {
        skin: "noir".into(),
        ..Default::default()
    };
    save_to(&path, &prefs).unwrap();
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Slim);
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Violet));
    fs::write(&path, br#"{"sidebar_style":"  SLIM  "}"#).unwrap();
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Slim);

    // Switch to rows, then reset to cards (key removed).
    save_sidebar_style_to(&path, SidebarStyle::Rows).unwrap();
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Rows);
    save_sidebar_style_to(&path, SidebarStyle::Cards).unwrap();
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Cards);
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(after.get(SIDEBAR_STYLE_KEY).is_none());

    // Parser handles canonical slugs, case/whitespace, null, empty, and rejects bogus values.
    for (val, want) in [
        (json!("slim"), Some(SidebarStyle::Slim)),
        (json!(" SLIM "), Some(SidebarStyle::Slim)),
        (json!("rows"), Some(SidebarStyle::Rows)),
        (json!("ROWS"), Some(SidebarStyle::Rows)),
        (json!("cards"), Some(SidebarStyle::Cards)),
        (json!(""), Some(SidebarStyle::Cards)),
        (json!("   "), Some(SidebarStyle::Cards)),
        (json!(null), Some(SidebarStyle::Cards)),
        (json!("bogus"), None),
        (json!(42), None),
        (json!(true), None),
    ] {
        assert_eq!(parse_sidebar_style_write(&val), want, "val={val}");
    }

    // save_to strips invalid sidebar_style values.
    fs::write(&path, br#"{"sidebar_style":"bogus"}"#).unwrap();
    save_to(&path, &prefs).unwrap();
    let cleaned: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(cleaned.get(SIDEBAR_STYLE_KEY).is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn seed_snapshot_omits_cards_and_emits_slim_and_rows() {
    let mut snap = json!({ "exists": true, "revision": 1, "values": { "a": "1" } });
    seed_snapshot(&mut snap, SidebarStyle::Cards);
    assert!(snap["values"].get(PORTAL_SIDEBAR_STYLE_PREF_KEY).is_none());

    seed_snapshot(&mut snap, SidebarStyle::Slim);
    assert_eq!(snap["values"][PORTAL_SIDEBAR_STYLE_PREF_KEY], "slim");

    seed_snapshot(&mut snap, SidebarStyle::Rows);
    assert_eq!(snap["values"][PORTAL_SIDEBAR_STYLE_PREF_KEY], "rows");

    seed_snapshot(&mut snap, SidebarStyle::Cards);
    assert!(snap["values"].get(PORTAL_SIDEBAR_STYLE_PREF_KEY).is_none());

    let mut host = SecondarySurfaceHost::default();
    seed_host_snapshot(&mut snap, &host);
    assert!(snap["values"].get(PORTAL_SIDEBAR_STYLE_PREF_KEY).is_none());
    host.sidebar_style = SidebarStyle::Rows;
    host.sidebar_style_hydrated = true;
    seed_host_snapshot(&mut snap, &host);
    assert_eq!(snap["values"][PORTAL_SIDEBAR_STYLE_PREF_KEY], "rows");
}

#[gpui::test]
fn live_bridge_updates_persists_and_hydrates_sidebar_style(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let (dir, path) = temp_prefs_path("bridge");
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    let notifies = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let n_cb = std::rc::Rc::clone(&notifies);
    let _sub = win
        .update(cx, |ws, _, cx| {
            assert_eq!(ws.workspace.sidebar.sidebar_style, SidebarStyle::Cards);
            let entity = cx.entity();
            cx.observe(&entity, move |_, _, _| n_cb.set(n_cb.get() + 1))
        })
        .unwrap();
    let send = |cx: &mut gpui::TestAppContext, v: Value| {
        win.update(cx, |ws, w, cx| {
            assert!(!ws.apply_guest_ui_preferences_at(&[v], w, cx, Some(&path)));
            (
                ws.workspace.sidebar.sidebar_style,
                ws.secondary.sidebar_style,
            )
        })
        .unwrap()
    };

    assert_eq!(
        send(
            cx,
            json!({"values": {PORTAL_SIDEBAR_STYLE_PREF_KEY: "slim"}})
        ),
        (SidebarStyle::Slim, SidebarStyle::Slim)
    );
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Slim);
    let n1 = notifies.get();
    assert!(n1 >= 1);

    // Duplicate write, absent key, and seed write do not re-notify or change state.
    assert_eq!(
        send(
            cx,
            json!({"values": {PORTAL_SIDEBAR_STYLE_PREF_KEY: "slim"}})
        ),
        (SidebarStyle::Slim, SidebarStyle::Slim)
    );
    assert_eq!(notifies.get(), n1);
    assert_eq!(
        send(
            cx,
            json!({"values": {"hermes.desktop.hideThreadTimeline": true}})
        ),
        (SidebarStyle::Slim, SidebarStyle::Slim)
    );
    assert_eq!(
        send(
            cx,
            json!({"seed": true, "values": {PORTAL_SIDEBAR_STYLE_PREF_KEY: "rows"}})
        ),
        (SidebarStyle::Slim, SidebarStyle::Slim)
    );

    assert_eq!(
        send(
            cx,
            json!({"values": {PORTAL_SIDEBAR_STYLE_PREF_KEY: "rows"}})
        ),
        (SidebarStyle::Rows, SidebarStyle::Rows)
    );
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Rows);

    // Null resets to cards and clears disk key.
    assert_eq!(
        send(cx, json!({"values": {PORTAL_SIDEBAR_STYLE_PREF_KEY: null}})),
        (SidebarStyle::Cards, SidebarStyle::Cards)
    );
    assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Cards);

    // State preset skips disk writes; startup hydration loads persisted style outside presets.
    win.update(cx, |ws, w, cx| {
        ws.options.state_preset = Some("01-empty".into());
        assert!(!ws.apply_guest_ui_preferences_at(
            &[json!({"values": {PORTAL_SIDEBAR_STYLE_PREF_KEY: "slim"}})],
            w,
            cx,
            Some(&path),
        ));
        assert_eq!(ws.workspace.sidebar.sidebar_style, SidebarStyle::Slim);
        assert_eq!(load_sidebar_style_from(&path), SidebarStyle::Cards);
        ws.options.state_preset = None;

        save_sidebar_style_to(&path, SidebarStyle::Rows).unwrap();
        ws.workspace.sidebar.sidebar_style = SidebarStyle::Cards;
        ws.secondary.sidebar_style = SidebarStyle::Cards;
        ws.secondary.sidebar_style_hydrated = false;
        hydrate_at(ws, Some(&path));
        assert_eq!(ws.workspace.sidebar.sidebar_style, SidebarStyle::Rows);
        assert_eq!(ws.secondary.sidebar_style, SidebarStyle::Rows);
    })
    .unwrap();
    let _ = fs::remove_dir_all(&dir);
}
