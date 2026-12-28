use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Bounds, WindowBounds, point, px, size};

use super::*;
use crate::RuntimeOptions;
use crate::bootstrap::window_options_for_size;
use crate::globals::register_globals;
use crate::install_test_guards;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-wb-{label}-{}-{n}", std::process::id()));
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

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn display(x: f32, y: f32, w: f32, h: f32, primary: bool) -> DisplayRect {
    let r = rect(x, y, w, h);
    DisplayRect {
        full: r,
        visible: r,
        is_primary: primary,
    }
}

fn saved(mode: WindowMode, x: f32, y: f32, width: f32, height: f32) -> SavedWindowBounds {
    SavedWindowBounds {
        mode,
        x,
        y,
        width,
        height,
    }
}

#[test]
fn round_trip_modes_atomic_write_and_permissions() {
    install_test_guards();
    let dir = TempDir::new("rt");
    let path = dir.path().join(WINDOW_BOUNDS_FILE_NAME);

    for sample in [
        saved(WindowMode::Windowed, 120.5, 84.25, 1280.0, 820.0),
        saved(WindowMode::Maximized, 0.0, 25.0, 1440.0, 875.0),
        saved(WindowMode::Fullscreen, -1600.0, 40.0, 1200.0, 900.0),
    ] {
        save_to(&path, sample).expect("save bounds");
        let loaded = load_from(&path).expect("load bounds");
        assert_eq!(loaded, sample);

        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read json")).expect("valid json");
        assert_eq!(raw["version"], WINDOW_BOUNDS_SCHEMA_VERSION);
        assert_eq!(raw["mode"], sample.mode.as_str());
    }

    // `-0.0` normalizes to `0.0` on save/parse.
    save_to(&path, saved(WindowMode::Windowed, -0.0, -0.0, 800.0, 600.0)).expect("save neg zero");
    let loaded = load_from(&path).expect("load neg zero");
    assert_eq!(loaded.x.to_bits(), 0.0_f32.to_bits());
    assert_eq!(loaded.y.to_bits(), 0.0_f32.to_bits());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn rejects_corrupt_invalid_oversized_and_unsafe_paths() {
    install_test_guards();
    let bad_payloads: &[&[u8]] = &[
        b"",
        b"{not-json",
        b"[1,2,3]",
        b"{}",
        br#"{"version":2,"mode":"windowed","x":0,"y":0,"width":800,"height":600}"#,
        br#"{"mode":"windowed","x":0,"y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":"minimized","x":0,"y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":1,"x":0,"y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":"0","y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":800}"#,
        br#"{"version":1,"mode":"windowed","x":1e309,"y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":1e40,"y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":0,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":800,"height":0}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":-100,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":800,"height":-1}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":16385,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":0,"width":800,"height":99999}"#,
        br#"{"version":1,"mode":"windowed","x":70000,"y":0,"width":800,"height":600}"#,
        br#"{"version":1,"mode":"windowed","x":0,"y":-70000,"width":800,"height":600}"#,
    ];
    for raw in bad_payloads {
        assert_eq!(
            parse_json_bytes(raw),
            None,
            "expected rejection for {:?}",
            String::from_utf8_lossy(raw)
        );
    }

    // Oversized file (> MAX_WINDOW_BOUNDS_BYTES) is rejected.
    let dir = TempDir::new("bad");
    let path = dir.path().join(WINDOW_BOUNDS_FILE_NAME);
    let mut big = String::from(
        r#"{"version":1,"mode":"windowed","x":0,"y":0,"width":800,"height":600,"pad":""#,
    );
    big.extend(std::iter::repeat_n('x', MAX_WINDOW_BOUNDS_BYTES as usize));
    big.push_str("\"}");
    fs::write(&path, big.as_bytes()).expect("write oversized");
    assert_eq!(load_from(&path), None);

    // Non-finite and negative/absurd structs cannot be serialized or saved.
    for invalid in [
        saved(WindowMode::Windowed, f32::NAN, 0.0, 800.0, 600.0),
        saved(WindowMode::Windowed, f32::INFINITY, 0.0, 800.0, 600.0),
        saved(WindowMode::Windowed, 0.0, 0.0, -800.0, 600.0),
        saved(WindowMode::Windowed, 0.0, 0.0, 0.0, 600.0),
        saved(WindowMode::Windowed, 0.0, 0.0, 20_000.0, 600.0),
    ] {
        assert!(serialize_json(invalid).is_err());
        assert!(save_to(&path, invalid).is_err());
    }

    // Tiny positive size parses and clamps up to MIN_WINDOW_WIDTH x MIN_WINDOW_HEIGHT.
    fs::write(
        &path,
        br#"{"version":1,"mode":"windowed","x":10,"y":20,"width":200,"height":100}"#,
    )
    .expect("write tiny");
    assert_eq!(
        load_from(&path),
        Some(saved(
            WindowMode::Windowed,
            10.0,
            20.0,
            MIN_WINDOW_WIDTH,
            MIN_WINDOW_HEIGHT
        ))
    );

    // Relative path is rejected for both load and save.
    let rel = Path::new("relative/wings-window-bounds.json");
    assert_eq!(load_from(rel), None);
    assert!(save_to(rel, saved(WindowMode::Windowed, 0.0, 0.0, 800.0, 600.0)).is_err());

    // Symlinked file and symlinked parent directory are rejected.
    #[cfg(unix)]
    {
        let real = dir.path().join("real.json");
        save_to(&real, saved(WindowMode::Windowed, 10.0, 20.0, 900.0, 700.0)).expect("save real");
        let link = dir.path().join("link.json");
        let ldir = dir.path().join("ldir");
        std::os::unix::fs::symlink(&real, &link).expect("symlink file");
        std::os::unix::fs::symlink(dir.path(), &ldir).expect("symlink dir");
        assert_eq!(load_from(&link), None);
        assert_eq!(load_from(&ldir.join("real.json")), None);
        assert!(save_to(&link, saved(WindowMode::Windowed, 1.0, 2.0, 900.0, 700.0)).is_err());
    }
}

#[test]
fn resolve_clamps_across_displays_and_handles_disconnected_monitors() {
    install_test_guards();
    let primary = DisplayRect {
        full: rect(0.0, 0.0, 1440.0, 900.0),
        visible: rect(0.0, 25.0, 1440.0, 835.0),
        is_primary: true,
    };
    let right = display(1440.0, 0.0, 2560.0, 1440.0, false);
    let left = display(-1920.0, 0.0, 1920.0, 1080.0, false);
    let all = [left, primary, right];

    // Primary preserved verbatim when completely inside visible_bounds.
    let on_primary = saved(WindowMode::Windowed, 100.0, 50.0, 1100.0, 750.0);
    let res = resolve_saved_bounds(on_primary, &all, 0);
    assert_eq!(res.display_index, Some(1));
    assert_eq!(res.restored, on_primary);

    // Titlebar hidden under top menu bar gets pulled into visible_bounds.
    let under_bar = saved(WindowMode::Windowed, 100.0, 0.0, 1100.0, 750.0);
    let res = resolve_saved_bounds(under_bar, &all, 0);
    assert_eq!(res.display_index, Some(1));
    assert_eq!(res.restored.y, 25.0);

    // Secondary (right) preserved verbatim.
    let on_right = saved(WindowMode::Windowed, 1600.0, 120.0, 1280.0, 820.0);
    let res = resolve_saved_bounds(on_right, &all, 0);
    assert_eq!(res.display_index, Some(2));
    assert_eq!(res.restored, on_right);

    // Secondary (left, negative origin) preserved verbatim.
    let on_left = saved(WindowMode::Windowed, -1700.0, 100.0, 1280.0, 820.0);
    let res = resolve_saved_bounds(on_left, &all, 0);
    assert_eq!(res.display_index, Some(0));
    assert_eq!(res.restored, on_left);

    // Spanning two monitors picks the display with larger intersection area.
    let mostly_right = saved(WindowMode::Windowed, 1240.0, 100.0, 1000.0, 700.0);
    let res = resolve_saved_bounds(mostly_right, &all, 0);
    assert_eq!(res.display_index, Some(2));
    assert_eq!(res.restored.x, 1440.0);

    // Disconnected external monitor -> centered on primary display's visible_bounds.
    let only_primary = [primary];
    let res = resolve_saved_bounds(on_right, &only_primary, 0);
    assert_eq!(res.display_index, Some(0));
    assert_eq!(res.restored.width, 1280.0);
    assert_eq!(res.restored.height, 820.0);
    assert_eq!(res.restored.x, 80.0);
    assert_eq!(res.restored.y, 25.0 + (835.0 - 820.0) * 0.5);

    // When no display is flagged primary, disconnected monitor falls back to index 0.
    let res = resolve_saved_bounds(on_right, &[left], 0);
    assert_eq!(res.display_index, Some(0));
    assert_eq!(res.restored.x, -1920.0 + (1920.0 - 1280.0) * 0.5);

    // Oversized saved rect is clamped to visible_bounds.
    let huge = saved(WindowMode::Windowed, 200.0, 200.0, 3000.0, 2000.0);
    let res = resolve_saved_bounds(huge, &only_primary, 0);
    assert_eq!(
        res.restored,
        saved(WindowMode::Windowed, 0.0, 25.0, 1440.0, 835.0)
    );

    // Tiny saved rect is clamped up to MIN_WINDOW_WIDTH x MIN_WINDOW_HEIGHT.
    let tiny = saved(WindowMode::Windowed, 100.0, 100.0, 150.0, 90.0);
    let res = resolve_saved_bounds(tiny, &only_primary, 0);
    assert_eq!(
        res.restored,
        saved(
            WindowMode::Windowed,
            100.0,
            100.0,
            MIN_WINDOW_WIDTH,
            MIN_WINDOW_HEIGHT
        )
    );

    // Display smaller than minimum window size caps cleanly to display size.
    let small_disp = [display(0.0, 0.0, 380.0, 480.0, true)];
    let res = resolve_saved_bounds(tiny, &small_disp, 0);
    assert_eq!(
        res.restored,
        saved(WindowMode::Windowed, 0.0, 0.0, 380.0, 480.0)
    );

    // Degenerate visible_bounds falls back to full display bounds; empty uses fallback.
    let degen = [DisplayRect {
        full: rect(0.0, 0.0, 1200.0, 800.0),
        visible: rect(0.0, 0.0, 0.0, 0.0),
        is_primary: true,
    }];
    let res = resolve_saved_bounds(on_primary, &degen, 0);
    assert_eq!(res.restored.width, 1100.0);
    assert_eq!(res.restored.height, 750.0);
    let res_empty = resolve_saved_bounds(on_primary, &[], 0);
    assert_eq!(res_empty.display_index, None);
    assert_eq!(res_empty.restored, on_primary);

    // Fullscreen mode maps directly when allowed, or downgrades to Maximized otherwise.
    let fs_saved = saved(WindowMode::Fullscreen, 100.0, 50.0, 1100.0, 750.0);
    assert_eq!(
        resolve_saved_bounds_with(fs_saved, &only_primary, 0, true).window_bounds,
        WindowBounds::Fullscreen(rect(100.0, 50.0, 1100.0, 750.0))
    );
    assert_eq!(
        resolve_saved_bounds_with(fs_saved, &only_primary, 0, false).window_bounds,
        WindowBounds::Maximized(rect(100.0, 50.0, 1100.0, 750.0))
    );
}

#[test]
fn cascade_offsets_second_window_and_clamps_to_display() {
    install_test_guards();
    let displays = [display(0.0, 0.0, 1920.0, 1080.0, true)];
    let base = saved(WindowMode::Windowed, 100.0, 120.0, 1000.0, 700.0);
    let second = resolve_saved_bounds(base, &displays, 1);
    assert_eq!(second.restored.x, 124.0);
    assert_eq!(second.restored.y, 144.0);

    let near_edge = saved(WindowMode::Windowed, 910.0, 370.0, 1000.0, 700.0);
    let clamped = resolve_saved_bounds(near_edge, &displays, 1);
    assert_eq!(clamped.restored.x, 920.0);
    assert_eq!(clamped.restored.y, 380.0);

    // A cascaded second window opens windowed instead of maximized/fullscreen on top.
    for mode in [WindowMode::Maximized, WindowMode::Fullscreen] {
        let extra = resolve_saved_bounds(saved(mode, 100.0, 120.0, 1000.0, 700.0), &displays, 1);
        assert_eq!(extra.restored.mode, WindowMode::Windowed);
        assert_eq!(extra.restored.x, 124.0);
        assert_eq!(extra.restored.y, 144.0);
    }
}

#[test]
fn coalesced_saver_debounces_dedups_and_flushes_immediately() {
    install_test_guards();
    let dir = TempDir::new("saver");
    let path = dir.path().join(WINDOW_BOUNDS_FILE_NAME);
    let writes = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(Vec::<SavedWindowBounds>::new()));
    let w_cnt = Arc::clone(&writes);
    let rec = Arc::clone(&recorded);

    let a = saved(WindowMode::Windowed, 100.0, 100.0, 1000.0, 700.0);
    let b = saved(WindowMode::Windowed, 200.0, 150.0, 1100.0, 750.0);
    let c = saved(WindowMode::Maximized, 200.0, 150.0, 1100.0, 750.0);

    let saver = CoalescedBoundsSaver::spawn(
        Duration::from_secs(10),
        Some((path.clone(), a)),
        move |p, bounds| {
            w_cnt.fetch_add(1, Ordering::SeqCst);
            rec.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(bounds);
            save_to_locked(p, bounds)
        },
    )
    .expect("spawn saver");

    // Seeded value and A -> B -> A revert before flush produce zero writes.
    saver.enqueue(path.clone(), a);
    assert!(saver.wait(Duration::from_secs(2), true));
    assert_eq!(writes.load(Ordering::SeqCst), 0);

    saver.enqueue(path.clone(), b);
    saver.enqueue(path.clone(), a);
    assert!(saver.wait(Duration::from_secs(2), true));
    assert_eq!(writes.load(Ordering::SeqCst), 0);

    // Rapid updates coalesce under the 10s debounce until flushed immediately.
    saver.enqueue(path.clone(), b);
    saver.enqueue(path.clone(), c);
    saver.enqueue(path.clone(), c);
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert!(saver.wait(Duration::from_secs(2), true));
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert_eq!(
        *recorded.lock().unwrap_or_else(PoisonError::into_inner),
        vec![c]
    );
    assert_eq!(load_from(&path), Some(c));

    // Re-enqueuing the last persisted value is a no-op.
    saver.enqueue(path.clone(), c);
    assert!(saver.wait(Duration::from_secs(2), true));
    assert_eq!(writes.load(Ordering::SeqCst), 1);

    // Live-save filter rejects sub-minimum and non-finite frames.
    assert_eq!(
        SavedWindowBounds::from_valid_window_bounds(WindowBounds::Windowed(rect(
            0.0, 0.0, 200.0, 200.0
        ))),
        None
    );
    assert_eq!(
        SavedWindowBounds::from_valid_window_bounds(WindowBounds::Windowed(rect(
            f32::NAN,
            0.0,
            900.0,
            700.0
        ))),
        None
    );
    assert_eq!(
        SavedWindowBounds::from_valid_window_bounds(WindowBounds::Windowed(rect(
            10.0, 20.0, 900.0, 700.0
        ))),
        Some(saved(WindowMode::Windowed, 10.0, 20.0, 900.0, 700.0))
    );
}

#[test]
fn isolation_and_override_guards_block_persistence() {
    install_test_guards();
    assert!(is_isolated());
    assert_eq!(default_path(), None);
    assert_eq!(load_default(), None);

    let plain = RuntimeOptions::default();
    assert!(!persistence_enabled_for(&plain));
    assert!(persistence_enabled_with(&plain, false, false));
    assert!(!persistence_enabled_with(&plain, true, false));
    assert!(!persistence_enabled_with(&plain, false, true));

    let with_preset = RuntimeOptions {
        state_preset: Some("ready".into()),
        ..RuntimeOptions::default()
    };
    let with_fixture = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    let with_fixture_path = RuntimeOptions {
        fixture_path: Some(PathBuf::from("golden.json")),
        ..RuntimeOptions::default()
    };
    let with_size = RuntimeOptions {
        window_size: Some((1440, 900)),
        ..RuntimeOptions::default()
    };
    for opts in [with_preset, with_fixture, with_fixture_path, with_size] {
        assert!(!persistence_enabled_with(&opts, false, false));
    }
}

#[gpui::test]
fn isolated_options_for_main_matches_exact_centered_default(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        let base = window_options_for_size(cx, None);
        let (resolved, saved) = options_for_main(cx, &RuntimeOptions::default(), None);
        assert_eq!(saved, None);
        assert_eq!(resolved.window_bounds, base.window_bounds);
        assert_eq!(resolved.display_id, base.display_id);

        let sized_base = window_options_for_size(cx, Some((1440, 900)));
        let (sized, saved_sized) = options_for_main(
            cx,
            &RuntimeOptions {
                window_size: Some((1440, 900)),
                ..RuntimeOptions::default()
            },
            Some((1440, 900)),
        );
        assert_eq!(saved_sized, None);
        assert_eq!(sized.window_bounds, sized_base.window_bounds);
        assert_eq!(sized.display_id, sized_base.display_id);
        capture_and_flush_all(cx);
    });

    // When a workspace window is already open, even isolated/fixture opens cascade by +24,+24.
    let _existing = cx.add_window(|_, cx| {
        WingsWorkspace::from_loaded(
            crate::fixture_loader::LoadedWorkspace::empty(None),
            crate::ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    cx.update(|cx| {
        let base = window_options_for_size(cx, None);
        let (cascaded, saved) = options_for_main(cx, &RuntimeOptions::default(), None);
        assert_eq!(saved, None);
        let (Some(WindowBounds::Windowed(b)), Some(WindowBounds::Windowed(c))) =
            (base.window_bounds, cascaded.window_bounds)
        else {
            panic!("expected windowed bounds");
        };
        assert_eq!(c.origin.x, b.origin.x + px(CASCADE_OFFSET));
        assert_eq!(c.origin.y, b.origin.y + px(CASCADE_OFFSET));
    });
}
