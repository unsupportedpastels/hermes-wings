use std::any::TypeId;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gpui::{Keystroke, VisualTestContext, px};
use serde_json::Value;
use wings_shell::model::NavDestination;
use wings_ui::Theme;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig, WebViewHost};

use super::*;
use crate::RuntimeOptions;
use crate::bootstrap::{ZoomIn, ZoomOut, ZoomReset, install_app_menus, open_main_window};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::install_test_guards;
use crate::secondary::{SecondaryRouteRequest, SecondarySurfaceHost};
use crate::workspace::{ConnectionMode, WingsWorkspace};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-wz-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn host_msgs(rec: &RecordingWebView) -> Vec<Value> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    rec.calls()
        .into_iter()
        .filter_map(|c| serde_json::from_str(c.strip_prefix(PFX)?.strip_suffix(')')?).ok())
        .collect()
}

fn approx_eq(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-4
}

#[test]
fn exponential_level_clamp_step_percent_and_rem_size_math_match_desktop() {
    install_test_guards();
    assert_eq!(ZOOM_FACTOR_BASE, 1.2);
    assert_eq!(MIN_ZOOM_LEVEL, -9.0);
    assert_eq!(MAX_ZOOM_LEVEL, 9.0);
    assert_eq!(ZOOM_STEP, 0.1);

    assert_eq!(clamp_zoom_level(0.0), 0.0);
    assert_eq!(clamp_zoom_level(-0.0).to_bits(), 0.0_f32.to_bits());
    assert_eq!(clamp_zoom_level(-99.0), MIN_ZOOM_LEVEL);
    assert_eq!(clamp_zoom_level(99.0), MAX_ZOOM_LEVEL);
    assert_eq!(clamp_zoom_level(f32::NAN), DEFAULT_ZOOM_LEVEL);
    assert_eq!(clamp_zoom_level(f32::INFINITY), DEFAULT_ZOOM_LEVEL);

    assert!(approx_eq(zoom_level_to_factor(0.0), 1.0));
    assert!(approx_eq(zoom_level_to_factor(1.0), 1.2));
    assert!(approx_eq(
        zoom_level_to_factor(MIN_ZOOM_LEVEL),
        MIN_ZOOM_FACTOR
    ));
    assert!(approx_eq(
        zoom_level_to_factor(MAX_ZOOM_LEVEL),
        MAX_ZOOM_FACTOR
    ));

    // One step from 0 is level 0.1 -> 102%; bounds round to 19% / 516%.
    assert_eq!(step_zoom_level(0.0, 1), 0.1);
    assert_eq!(step_zoom_level(0.0, -1), -0.1);
    assert_eq!(level_to_percent(0.0), 100);
    assert_eq!(level_to_percent(0.1), 102);
    assert_eq!(level_to_percent(0.2), 104);
    assert_eq!(level_to_percent(-0.1), 98);
    assert_eq!(level_to_percent(1.0), 120);
    assert_eq!(level_to_percent(MIN_ZOOM_LEVEL), 19);
    assert_eq!(level_to_percent(MAX_ZOOM_LEVEL), 516);
    assert_eq!(step_zoom_level(9.0, 1), MAX_ZOOM_LEVEL);
    assert_eq!(step_zoom_level(-9.0, -1), MIN_ZOOM_LEVEL);

    // Ten steps of +0.1 land exactly on 1.0 without floating-point drift.
    let mut lvl = DEFAULT_ZOOM_LEVEL;
    for _ in 0..10 {
        lvl = step_zoom_level(lvl, 1);
    }
    assert_eq!(lvl, 1.0);
    assert_eq!(level_to_percent(lvl), 120);

    assert_eq!(level_to_percent(percent_to_level(100)), 100);
    assert_eq!(level_to_percent(percent_to_level(125)), 125);
    assert_eq!(percent_to_level(0), MIN_ZOOM_LEVEL);
    assert_eq!(percent_to_level(9999), MAX_ZOOM_LEVEL);

    assert!(approx_eq(clamp_zoom(0.01), MIN_ZOOM_FACTOR));
    assert!(approx_eq(clamp_zoom(20.0), MAX_ZOOM_FACTOR));
    assert_eq!(clamp_zoom(f32::NAN), DEFAULT_ZOOM_FACTOR);
    assert_eq!(zoom_percent(step_zoom(1.0, 1)), 102);
    assert_eq!(zoom_percent(step_zoom(1.0, -1)), 98);

    assert_eq!(rem_size_for(1.0), px(16.0));
    assert!(approx_eq(f32::from(rem_size_for(1.2)), 19.2));
}

#[test]
fn round_trip_persistence_loads_v1_compat_and_rejects_corrupt_or_unsafe_paths() {
    install_test_guards();
    assert!(is_isolated());
    assert_eq!(default_path(), None);
    assert_eq!(load_default(), None);

    let plain = RuntimeOptions::default();
    assert!(persistence_enabled_with(&plain, false));
    assert!(!persistence_enabled_with(&plain, true));
    assert!(!persistence_enabled_with(
        &RuntimeOptions {
            state_preset: Some("ready".into()),
            ..RuntimeOptions::default()
        },
        false
    ));
    assert!(!persistence_enabled_with(
        &RuntimeOptions {
            headless_smoke: true,
            ..RuntimeOptions::default()
        },
        false
    ));

    let dir = TempDir::new("rt");
    let path = dir.path().join(WINDOW_ZOOM_FILE_NAME);
    for lvl in [-9.0_f32, -1.0, -0.1, 0.0, 0.1, 1.0, 9.0] {
        let factor = zoom_level_to_factor(lvl);
        save_to(&path, factor).expect("save zoom");
        let loaded = load_from(&path).expect("load zoom");
        assert_eq!(zoom_percent(loaded), level_to_percent(lvl));
        let raw: Value =
            serde_json::from_slice(&fs::read(&path).expect("read json")).expect("valid json");
        assert_eq!(raw["version"], WINDOW_ZOOM_SCHEMA_VERSION);
        assert!((raw["zoom_level"].as_f64().unwrap() - f64::from(lvl)).abs() < 1e-5);
    }

    // Legacy version: 1 payloads load cleanly into matching exponential zoom factors.
    assert_eq!(
        zoom_percent(parse_json_bytes(br#"{"version":1,"zoom_factor":1.0}"#).unwrap()),
        100
    );
    assert_eq!(
        zoom_percent(parse_json_bytes(br#"{"version":1,"zoom_factor":1.2}"#).unwrap()),
        120
    );
    assert_eq!(
        zoom_percent(parse_json_bytes(br#"{"version":1,"zoom_factor":1.25}"#).unwrap()),
        125
    );
    assert_eq!(
        zoom_percent(parse_json_bytes(br#"{"version":1,"zoom_factor":0.75}"#).unwrap()),
        75
    );
    assert_eq!(
        zoom_percent(parse_json_bytes(br#"{"version":1,"zoom_factor":20.0}"#).unwrap()),
        516
    );
    assert_eq!(
        zoom_percent(parse_json_bytes(br#"{"version":1,"zoom_factor":0.01}"#).unwrap()),
        19
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let mode = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let link = dir.path().join("link.json");
        symlink(&path, &link).expect("symlink");
        assert_eq!(load_from(&link), None);
        assert!(save_to(&link, 1.2).is_err());
    }

    // Out-of-range v2 levels clamp; missing/wrong-version/non-positive payloads reject.
    assert_eq!(
        parse_json_level(br#"{"version":2,"zoom_level":42.0}"#),
        Some(MAX_ZOOM_LEVEL)
    );
    assert_eq!(
        parse_json_level(br#"{"version":2,"zoom_level":-42.0}"#),
        Some(MIN_ZOOM_LEVEL)
    );
    for bad in [
        &b""[..],
        b"{bad",
        b"{}",
        br#"{"version":2,"zoom_factor":1.0}"#,
        br#"{"version":3,"zoom_level":0.0}"#,
        br#"{"version":1,"zoom_level":0.1}"#,
        br#"{"version":1,"zoom_factor":0.0}"#,
        br#"{"version":1,"zoom_factor":-1.0}"#,
        br#"{"version":1,"zoom_factor":"1.0"}"#,
        br#"{"version":2,"zoom_level":"0.1"}"#,
    ] {
        assert_eq!(parse_json_bytes(bad), None);
    }
    assert!(serialize_json(f32::NAN).is_err());
    assert!(serialize_level_json(f32::INFINITY).is_err());
    assert!(save_to(Path::new("relative.json"), 1.2).is_err());
}

#[gpui::test]
fn zoom_keybindings_apply_rem_size_inherit_in_new_window_and_seed_late_webview(
    cx: &mut gpui::TestAppContext,
) {
    install_test_guards();
    let os = cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        install_app_menus(cx);
        let os = cx.platform_info().os;
        let km = cx.key_bindings();
        let km = km.borrow();
        for (spec, expected) in [
            ("secondary-=", TypeId::of::<ZoomIn>()),
            ("secondary-+", TypeId::of::<ZoomIn>()),
            ("secondary--", TypeId::of::<ZoomOut>()),
            ("secondary-0", TypeId::of::<ZoomReset>()),
        ] {
            let ks = Keystroke::parse_with_os(spec, os).expect("valid keystroke");
            let hits = km.all_bindings_for_input(&[ks]);
            assert_eq!(hits.len(), 1, "{spec} should bind once");
            assert_eq!(hits[0].action().as_any().type_id(), expected, "{spec}");
        }
        os
    });

    let win = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let send = |vcx: &mut VisualTestContext, spec: &str| {
        let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
        vcx.dispatch_keystroke(win.into(), ks);
        vcx.run_until_parked();
    };
    let rem =
        |vcx: &mut VisualTestContext| win.update(vcx, |_, w, _| w.rem_size()).expect("rem_size");

    assert_eq!(rem(&mut vcx), px(16.0));
    send(&mut vcx, "secondary-=");
    assert_eq!(vcx.update(|_, cx| current_level(cx)), 0.1);
    assert_eq!(vcx.update(|_, cx| zoom_percent(current_factor(cx))), 102);
    assert_eq!(rem(&mut vcx), rem_size_for(zoom_level_to_factor(0.1)));
    send(&mut vcx, "secondary-+");
    assert_eq!(vcx.update(|_, cx| current_level(cx)), 0.2);
    assert_eq!(vcx.update(|_, cx| zoom_percent(current_factor(cx))), 104);

    // A newly opened window inherits the session zoom level (unless state_preset is set).
    vcx.update(|_, cx| open_main_window(cx));
    vcx.run_until_parked();
    drop(vcx);
    let w2 = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<WingsWorkspace>())
            .next_back()
            .expect("second window")
    });
    assert_eq!(
        w2.update(cx, |_, w, _| w.rem_size()).unwrap(),
        rem_size_for(zoom_level_to_factor(0.2))
    );

    // Late secondary-webview mount receives the saved FontConfig { ui_scale_percent }.
    let mut unmounted = WebViewHost::new();
    cx.update(|cx| seed_webview(&mut unmounted, cx));
    assert_eq!(unmounted.pending_outbound_len(), 0);

    let webapp = TempDir::new("webapp");
    fs::write(webapp.path().join("index.html"), b"<!doctype html>").expect("index.html");
    let rec = cx.update(|cx| {
        set_zoom(1.2, cx);
        let bh = BrowserHost::recording(Default::default(), Default::default(), None);
        let rec = RecordingWebView::new(&WebViewConfig::default(), bh);
        let cl = rec.clone();
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            g.test_host_mut()
                .ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(cl), None)))
                .unwrap();
        });
        rec
    });
    w2.update(cx, |_, window, cx| {
        let mut sec = SecondarySurfaceHost::default();
        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme: Theme::dark(),
            profile: "default",
            session_id: None,
            webapp_dir: Some(webapp.path()),
            gateway_display_url: None,
        };
        assert_eq!(
            sec.open_route_with_now(req, Instant::now(), window, cx),
            Ok(true)
        );
        cx.update_global::<WebViewHostGlobal, _>(|g, _| g.test_host_mut().mark_ready());
    })
    .unwrap();
    let fonts: Vec<Value> = host_msgs(&rec)
        .into_iter()
        .filter(|m| m["type"] == "host.fontConfig")
        .collect();
    assert_eq!(fonts.len(), 1);
    assert_eq!(fonts[0]["payload"]["uiScalePercent"], 120);

    // Cold secondary mount (was_mounted == false) also seeds the saved zoom.
    cx.update(|cx| {
        cx.update_global::<WebViewHostGlobal, _>(|g, _| {
            let _ = g.test_host_mut().force_evict();
        });
    });
    w2.update(cx, |_, window, cx| {
        let mut sec = SecondarySurfaceHost::default();
        let req = SecondaryRouteRequest {
            destination: NavDestination::Settings,
            theme: Theme::dark(),
            profile: "default",
            session_id: None,
            webapp_dir: Some(webapp.path()),
            gateway_display_url: None,
        };
        assert_eq!(
            sec.open_route_with_now(req, Instant::now(), window, cx),
            Ok(true)
        );
    })
    .unwrap();
    // ThemeChanged + ScopeChanged + FontConfig are queued before guest.ready.
    let pending = cx.update(|cx| {
        cx.global::<WebViewHostGlobal>()
            .test_host()
            .map_or(0, |h| h.pending_outbound_len())
    });
    assert!(pending >= 3, "expected FontConfig queued, got {pending}");

    cx.update(|cx| cx.dispatch_action(&ZoomOut));
    cx.run_until_parked();
    assert_eq!(cx.read(current_level), 0.9);
    cx.update(|cx| cx.dispatch_action(&ZoomReset));
    cx.run_until_parked();
    assert_eq!(cx.read(current_level), DEFAULT_ZOOM_LEVEL);
    assert_eq!(cx.read(current_factor), DEFAULT_ZOOM_FACTOR);
    assert_eq!(w2.update(cx, |_, w, _| w.rem_size()).unwrap(), px(16.0));
}

#[gpui::test]
fn refresh_factor_reloads_when_zoom_file_changes_or_is_removed(cx: &mut gpui::TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "wings-zoom-refresh-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(WINDOW_ZOOM_FILE_NAME);
    let initial = cx.update(|cx| refresh_factor_from(Some(&path), true, cx));
    assert!((initial - DEFAULT_ZOOM_FACTOR).abs() < 1e-4);

    save_to(&path, 1.5).unwrap();
    let updated = cx.update(|cx| refresh_factor_from(Some(&path), true, cx));
    cx.run_until_parked();
    assert!(
        (updated - 1.5).abs() < 0.01,
        "expected ~1.5 after file write, got {updated}"
    );
    assert!((cx.read(current_factor) - updated).abs() < 1e-4);

    // Deleting the file resets back to the default zoom factor.
    std::fs::remove_file(&path).unwrap();
    let reset = cx.update(|cx| refresh_factor_from(Some(&path), true, cx));
    cx.run_until_parked();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        (reset - DEFAULT_ZOOM_FACTOR).abs() < 1e-4,
        "expected default after removal, got {reset}"
    );
}
