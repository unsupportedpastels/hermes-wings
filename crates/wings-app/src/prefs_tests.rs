use super::*;
use crate::install_test_guards;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use wings_shell::model::{
    MAX_OVERVIEW_WIDTH as MAX_O, MAX_SIDEBAR_WIDTH as MAX_S, MIN_OVERVIEW_WIDTH as MIN_O,
    MIN_SIDEBAR_WIDTH as MIN_S,
};
use wings_ui::PortalAccent;

fn temp_dir(tag: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("wings-prefs-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    d
}
fn mk(tag: &str) -> (PathBuf, PathBuf) {
    let d = temp_dir(tag);
    fs::create_dir_all(&d).unwrap();
    let p = d.join(PREFS_FILE_NAME);
    (d, p)
}
fn wr(p: &Path, b: &[u8]) {
    fs::write(p, b).unwrap();
}
fn rj(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}
fn sv(s: &str) -> Vec<String> {
    s.split('|').map(str::to_owned).collect()
}
fn sample_prefs(status_bar_open: Option<bool>, sw: f32, ow: f32) -> UiPrefs {
    UiPrefs {
        skin: "noir".into(),
        theme_dark: Some(false),
        theme_system: Some(false),
        theme_palette: None,
        rail_collapsed: Some(true),
        sidebar_open: Some(true),
        status_bar_open,
        rail_width: Some(216.0),
        sidebar_width: Some(sw),
        overview_width: Some(ow),
    }
}
#[test]
fn round_trip_atomic_mode_and_guard() {
    install_test_guards();
    assert!(default_path().is_none() && save_default(&UiPrefs::default()).is_ok());
    let dir = temp_dir("rt");
    let p = dir.join("nested").join(PREFS_FILE_NAME);
    let mut prefs = sample_prefs(Some(false), 312.3, 420.5);
    prefs.sidebar_open = Some(false);
    save_to(&p, &prefs).unwrap();
    assert_eq!(load_from(&p), prefs);
    assert_eq!(fs::read_dir(p.parent().unwrap()).unwrap().count(), 1);
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn rejects_missing_corrupt_invalid_skin_and_oversized() {
    install_test_guards();
    let (dir, p) = mk("err");
    assert_eq!(load_from(&p), UiPrefs::default());
    wr(&p, b"{corrupt");
    assert_eq!(load_from(&p), UiPrefs::default());
    wr(&p, br#"{"skin":"sepia","theme_dark":false}"#);
    let b = load_from(&p);
    assert!(b.skin.is_empty() && b.theme_dark == Some(false) && b.rail_collapsed.is_none());
    let pad = "x".repeat(MAX_PREFS_BYTES as usize);
    wr(&p, format!(r#"{{"skin":"mono","pad":"{pad}"}}"#).as_bytes());
    assert_eq!(load_from(&p), UiPrefs::default());
    let _ = fs::remove_dir_all(&dir);
}
#[cfg(unix)]
#[test]
fn rejects_symlink() {
    install_test_guards();
    let (dir, link) = mk("sym");
    let target = dir.join("target.json");
    wr(&target, br#"{"skin":"noir","theme_dark":false}"#);
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(load_from(&target).skin == "noir" && load_from(&link) == UiPrefs::default());
    assert_eq!(load_from(&dir), UiPrefs::default());
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn save_to_does_not_unlink_existing_tmp_on_open_collision() {
    install_test_guards();
    let (dir, p) = mk("tmp-collide");
    let (base, pid) = (TMP_SEQ.load(Ordering::Relaxed), std::process::id());
    let planted: Vec<_> = (base..base + 32)
        .map(|seq| dir.join(format!(".{PREFS_FILE_NAME}.{pid}.{seq}.tmp")))
        .inspect(|q| wr(q, b"keep"))
        .collect();
    save_to(&p, &UiPrefs::default()).unwrap();
    assert!(
        planted
            .iter()
            .all(|q| fs::read(q).ok().as_deref() == Some(b"keep"))
    );
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn pane_prefs_default_when_missing_and_clamp_valid_widths() {
    install_test_guards();
    let (dir, p) = mk("pane-clamp");
    wr(
        &p,
        br#"{"skin":"mono","theme_dark":true,"rail_collapsed":false}"#,
    );
    let mut exp = UiPrefs::default();
    (exp.skin, exp.theme_dark, exp.rail_collapsed) = ("mono".into(), Some(true), Some(false));
    assert_eq!(load_from(&p), exp);
    wr(
        &p,
        br#"{"sidebar_open":true,"sidebar_width":360,"overview_width":440}"#,
    );
    let m = load_from(&p);
    assert!(m.sidebar_open == Some(true) && m.sidebar_width == Some(360.0));
    assert_eq!(m.overview_width, Some(440.0));
    for (raw, sw, ow) in [
        (
            br#"{"sidebar_width":-50,"overview_width":100}"#.as_slice(),
            MIN_S,
            MIN_O,
        ),
        (
            br#"{"sidebar_width":900,"overview_width":1200.5}"#,
            MAX_S,
            MAX_O,
        ),
    ] {
        wr(&p, raw);
        let g = load_from(&p);
        assert!(g.sidebar_width == Some(sw) && g.overview_width == Some(ow));
    }
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn pane_widths_drop_non_finite_and_invalid_values() {
    install_test_guards();
    let (dir, p) = mk("pane-nan");
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut prefs = sample_prefs(None, bad, bad);
        (prefs.theme_dark, prefs.rail_collapsed, prefs.sidebar_open) = (None, None, Some(false));
        save_to(&p, &prefs).unwrap();
        let l = load_from(&p);
        assert!(l.skin == "noir" && l.sidebar_open == Some(false));
        assert!(l.sidebar_width.is_none() && l.overview_width.is_none());
    }
    for raw in [
        r#"{"skin":"portal","sidebar_width":1e40,"overview_width":-1e40}"#,
        r#"{"skin":"portal","sidebar_width":"NaN","overview_width":"Infinity"}"#,
        r#"{"skin":"portal","sidebar_width":null,"overview_width":true}"#,
        r#"{"skin":"portal","sidebar_width":[300],"overview_width":{}}"#,
    ] {
        wr(&p, raw.as_bytes());
        let l = load_from(&p);
        assert!(l.skin == "portal" && l.sidebar_width.is_none() && l.overview_width.is_none());
    }
    for raw in [r#"{"sidebar_width":NaN}"#, r#"{"overview_width":Infinity}"#] {
        wr(&p, raw.as_bytes());
        assert_eq!(load_from(&p), UiPrefs::default());
    }
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn apply_to_shell_updates_present_fields_and_preserves_defaults() {
    install_test_guards();
    let mut s = ShellState::default();
    let (open, ow) = (s.sidebar_open, s.overview_width);
    let (mut u, mut v) = (UiPrefs::default(), UiPrefs::default());
    u.sidebar_width = Some(360.0);
    u.apply_to_shell(&mut s);
    assert!(s.sidebar_open == open && s.sidebar_width == 360.0 && s.overview_width == ow);
    (v.sidebar_open, v.sidebar_width, v.overview_width) =
        (Some(false), Some(f32::NAN), Some(420.0));
    v.apply_to_shell(&mut s);
    assert!(!s.sidebar_open && s.sidebar_width == 360.0 && s.overview_width == 420.0);
    let p = is_persisted_shell_action;
    assert!(p(&ShellAction::ResizeSidebar(300.0)) && p(&ShellAction::ResizeOverview(380.0)));
    assert!(p(&ShellAction::ResetPaneWidths) && p(&ShellAction::ToggleStatusBar));
}
#[test]
fn default_project_dir_round_trips_preserves_siblings_and_guards() {
    install_test_guards();
    assert!(load_default_project_dir().is_none());
    assert!(!save_default_project_dir(Some("/srv/work/demo".into())));
    let (dir, mut prefs) = (temp_dir("proj-dir"), sample_prefs(None, 300.0, 380.0));
    let (p, proj, sp) = (
        dir.join(PREFS_FILE_NAME),
        load_default_project_dir_from,
        save_default_project_dir_to,
    );
    save_to(&p, &prefs).unwrap();
    sp(&p, Some("  /srv/work/demo  ")).unwrap();
    assert!(proj(&p).as_deref() == Some("/srv/work/demo") && load_from(&p) == prefs);
    let mut raw = rj(&p);
    raw["status_bar_open"] = Value::Bool(false);
    wr(&p, &serde_json::to_vec(&raw).unwrap());
    save_to(&p, &prefs).unwrap();
    assert!(proj(&p).as_deref() == Some("/srv/work/demo"));
    assert_eq!(rj(&p).get("status_bar_open"), Some(&Value::Bool(false)));
    prefs.status_bar_open = Some(false);
    for clear in [None, Some("   "), Some("bad\0path")] {
        sp(&p, Some("/srv/work/keep")).unwrap();
        sp(&p, clear).unwrap();
        assert!(proj(&p).is_none() && load_from(&p) == prefs);
    }
    assert!(sp(&p, Some(&"a".repeat(MAX_PREFS_BYTES as usize + 16))).is_err());
    for (raw, want) in [
        (r#"{"mode":"light"}"#, Some(false)),
        (r#"{"mode":"DARK"}"#, Some(true)),
        (r#"{"theme_dark":false,"mode":"dark"}"#, Some(false)),
    ] {
        wr(&p, raw.as_bytes());
        assert_eq!(load_from(&p).theme_dark, want);
    }
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn hidden_status_items_round_trips_preserves_empty_and_siblings() {
    install_test_guards();
    assert!(load_hidden_status_items().is_none() && !save_hidden_status_items(&sv("a")));
    let (dir, prefs) = (temp_dir("status-items"), sample_prefs(None, 300.0, 380.0));
    let (p, lh, sh) = (
        dir.join(PREFS_FILE_NAME),
        load_hidden_status_items_from,
        save_hidden_status_items_to,
    );
    save_to(&p, &prefs).unwrap();
    assert_eq!(lh(&p), None);
    let raw = sv(" context-usage ||bad id|bad\0id|context-usage|workspace-cwd");
    sh(&p, &raw).unwrap();
    let want = Some(sv("context-usage|workspace-cwd"));
    assert!(lh(&p) == want && load_from(&p) == prefs);
    save_to(&p, &prefs).unwrap();
    assert_eq!(lh(&p), want);
    sh(&p, &[]).unwrap();
    save_to(&p, &prefs).unwrap();
    assert_eq!(lh(&p), Some(Vec::new()));
    let mut s = ShellState::default();
    let def = s.hidden_items.clone();
    apply_hidden_status_items(None, &mut s);
    assert_eq!(s.hidden_items, def);
    apply_hidden_status_items(Some(sv("workspace-cwd")), &mut s);
    assert_eq!(
        s.hidden_items.iter().cloned().collect::<Vec<_>>(),
        sv("workspace-cwd")
    );
    apply_hidden_status_items(Some(Vec::new()), &mut s);
    assert!(s.hidden_items.is_empty());
    wr(&p, br#"{"skin":"mono","hidden_status_items":"bad"}"#);
    assert!(load_from(&p).skin == "mono" && lh(&p).is_none());
    let huge = vec!["x".repeat(MAX_PREFS_BYTES as usize + 16)];
    assert!(sh(&p, &huge).is_err() && load_from(&p).skin == "mono");
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn dismissed_notifications_round_trips_caps_dedups_and_preserves_siblings() {
    install_test_guards();
    let (ld, sd) = (
        load_dismissed_notifications_from,
        save_dismissed_notifications_to,
    );
    assert!(load_dismissed_notifications().is_empty() && !save_dismissed_notifications(&sv("r")));
    assert!(!clear_dismissed_notifications());
    let dir = temp_dir("dismissed-notifs");
    let (p, mut prefs) = (dir.join(PREFS_FILE_NAME), UiPrefs::default());
    (prefs.skin, prefs.theme_dark) = ("noir".into(), Some(false));
    assert!(ld(&p).is_empty());
    save_to(&p, &prefs).unwrap();
    save_hidden_status_items_to(&p, &sv("context-usage")).unwrap();
    let raw = sv(" routine-result ||   |bad id|bad\0id|routine-result|app-update");
    sd(&p, &raw).unwrap();
    assert!(ld(&p) == ["routine-result", "app-update"] && load_from(&p) == prefs);
    assert_eq!(
        load_hidden_status_items_from(&p).as_deref(),
        Some(sv("context-usage").as_slice())
    );
    save_to(&p, &prefs).unwrap();
    assert_eq!(ld(&p), ["routine-result", "app-update"]);
    let cap = MAX_DISMISSED_NOTIFICATIONS;
    let mut dup: Vec<String> = (0..cap).map(|i| format!("d-{i}")).collect();
    dup.extend(sv("d-0|d-1"));
    sd(&p, &dup).unwrap();
    assert_eq!(ld(&p).len(), cap);
    let many: Vec<String> = (0..cap + 6).map(|i| format!("n-{i}")).collect();
    sd(&p, &many).unwrap();
    let g = ld(&p);
    assert!((g.len(), g[0].as_str(), g[cap - 1].as_str()) == (cap, "n-6", "n-69"));
    sd(&p, &[]).unwrap();
    assert!(ld(&p).is_empty() && load_from(&p) == prefs);
    wr(&p, br#"{"skin":"mono","dismissed_notifications":123}"#);
    assert!(load_from(&p).skin == "mono" && ld(&p).is_empty());
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn coalesced_saver_batches_burst_off_thread_and_skips_unchanged() {
    let (dir, caller) = (temp_dir("coalesce"), std::thread::current().id());
    let path = dir.join(PREFS_FILE_NAME);
    let writes = Arc::new(AtomicUsize::new(0));
    let who = Arc::new(Mutex::new(None));
    let (wc, wh) = (Arc::clone(&writes), Arc::clone(&who));
    let saver = CoalescedSaver::spawn(Duration::from_millis(80), move |p, u| {
        wc.fetch_add(1, Ordering::AcqRel);
        let t = std::thread::current();
        *wh.lock().unwrap() = Some((t.id(), t.name().map(str::to_owned)));
        save_to(p, u)
    })
    .unwrap();
    for i in 0..100 {
        saver.enqueue(
            path.clone(),
            sample_prefs(Some(true), 200.0 + i as f32, 380.0),
        );
    }
    assert!(saver.wait_idle(Duration::from_secs(3)));
    assert_eq!(writes.load(Ordering::Acquire), 1);
    assert_eq!(load_from(&path).sidebar_width, Some(299.0));
    let (tid, name) = who.lock().unwrap().clone().unwrap();
    assert!(tid != caller && name.as_deref() == Some("wings-prefs-save"));
    let same = sample_prefs(Some(true), 299.0, 380.0);
    for _ in 0..10 {
        saver.enqueue(path.clone(), same.clone());
    }
    assert!(saver.wait_idle(Duration::from_secs(1)));
    assert_eq!(writes.load(Ordering::Acquire), 1);
    drop(saver);
    let _ = fs::remove_dir_all(&dir);
}
static TEST_SAVER_LOCK: Mutex<()> = Mutex::new(());
fn lock_test_saver() -> MutexGuard<'static, ()> {
    TEST_SAVER_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
#[test]
fn save_default_and_aux_writers_serialize_flush_and_invalidate_last() {
    install_test_guards();
    let _saver_lock = lock_test_saver();
    let (dir, path) = mk("aux-race");
    let p1 = sample_prefs(Some(true), 310.0, 390.0);
    let mut p2 = sample_prefs(Some(false), 340.0, 410.0);
    (p2.skin, p2.theme_dark) = ("mono".into(), Some(true));

    // Pending debounced save flushes before aux write so neither update is lost.
    enqueue_default(path.clone(), &p1).unwrap();
    save_portal_accent_to(&path, Some(PortalAccent::Violet)).unwrap();
    assert_eq!(load_from(&path), p1);
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Violet));

    // Remaining aux writers serialize with a pending debounced save and preserve siblings.
    enqueue_default(path.clone(), &p2).unwrap();
    save_composer_autopredict_to(&path, false).unwrap();
    save_hidden_status_items_to(&path, &sv("context-usage")).unwrap();
    save_dismissed_notifications_to(&path, &sv("n-1")).unwrap();
    save_default_project_dir_to(&path, Some("/srv/demo")).unwrap();
    assert_eq!(load_from(&path), p2);
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Violet));
    assert!(!load_composer_autopredict_from(&path));
    assert_eq!(
        load_hidden_status_items_from(&path).as_deref(),
        Some(sv("context-usage").as_slice())
    );
    assert_eq!(load_dismissed_notifications_from(&path), sv("n-1"));
    assert_eq!(
        load_default_project_dir_from(&path).as_deref(),
        Some("/srv/demo")
    );

    // Explicit quit flush drains immediately, and an intervening write invalidates `last`.
    enqueue_default(path.clone(), &p2).unwrap();
    flush_pending_saves();
    save_to(&path, &p1).unwrap();
    assert_eq!(load_from(&path), p1);
    enqueue_default(path.clone(), &p2).unwrap();
    flush_pending_saves();
    assert_eq!(load_from(&path), p2);

    // Concurrent background saver writes and aux writes do not drop either side.
    let saver = CoalescedSaver::spawn(Duration::ZERO, save_to_locked).unwrap();
    let aux_path = path.clone();
    let aux = std::thread::spawn(move || {
        for i in 0..12 {
            let accent = PortalAccent::ALL[i % PortalAccent::ALL.len()];
            save_portal_accent_to(&aux_path, Some(accent)).unwrap();
            save_composer_autopredict_to(&aux_path, i % 2 == 0).unwrap();
        }
    });
    for i in 0..12 {
        saver.enqueue(
            path.clone(),
            sample_prefs(Some(true), 260.0 + i as f32, 380.0),
        );
    }
    aux.join().unwrap();
    assert!(saver.wait(Duration::from_secs(2), true));
    assert_eq!(load_from(&path).sidebar_width, Some(271.0));
    assert_eq!(
        load_portal_accent_from(&path),
        Some(PortalAccent::ALL[11 % PortalAccent::ALL.len()])
    );
    assert!(!load_composer_autopredict_from(&path));
    drop(saver);
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn coalesced_saver_skips_caching_stale_last_after_mid_write_invalidation() {
    install_test_guards();
    let (dir, path) = mk("epoch");
    let p1 = sample_prefs(Some(true), 300.0, 380.0);
    let p2 = sample_prefs(Some(false), 350.0, 420.0);
    let writes = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let resume_rx = Mutex::new(resume_rx);
    let wc = Arc::clone(&writes);
    let saver = CoalescedSaver::spawn(Duration::ZERO, move |p, u| {
        let res = save_to_locked(p, u);
        if wc.fetch_add(1, Ordering::AcqRel) == 0 {
            entered_tx.send(()).unwrap();
            resume_rx.lock().unwrap().recv().unwrap();
        }
        res
    })
    .unwrap();

    saver.enqueue(path.clone(), p1.clone());
    entered_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    // Simulate another writer overwriting disk before saver_loop re-acquires state.
    save_to_locked(&path, &p2).unwrap();
    saver.invalidate_last();
    resume_tx.send(()).unwrap();
    assert!(saver.wait_idle(Duration::from_secs(2)));
    assert_eq!(load_from(&path), p2);

    // Re-enqueuing p1 must still write back because epoch advanced during the first write.
    saver.enqueue(path.clone(), p1.clone());
    assert!(saver.wait(Duration::from_secs(2), true));
    assert_eq!(writes.load(Ordering::Acquire), 2);
    assert_eq!(load_from(&path), p1);
    drop(saver);
    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn idle_flush_skips_wakeup_and_io_lock_panic_invalidates_last() {
    install_test_guards();
    let _saver_lock = lock_test_saver();
    let (dir, path) = mk("panic-idle");
    let p1 = sample_prefs(Some(true), 300.0, 380.0);
    let p2 = sample_prefs(Some(false), 360.0, 420.0);

    // Flushing an already-idle saver must not wake `wings-prefs-save` or leak `flush`.
    let saver = CoalescedSaver::spawn(Duration::from_millis(50), |_, _| Ok(())).unwrap();
    saver.enqueue(path.clone(), p1.clone());
    assert!(saver.wait(Duration::from_secs(2), true));
    let before_notifies = lock_saver(&saver.shared.0).wait_notifies;
    for _ in 0..8 {
        assert!(saver.wait(Duration::from_secs(1), true));
    }
    {
        let st = lock_saver(&saver.shared.0);
        assert_eq!(st.wait_notifies, before_notifies);
        assert_eq!(st.flush, 0);
    }
    drop(saver);

    // A panic inside `with_prefs_io_lock` must still invalidate `SAVER`'s `last` cache.
    enqueue_default(path.clone(), &p1).unwrap();
    flush_pending_saves();
    let global = SAVER.get().and_then(Option::as_ref).unwrap();
    let epoch_before = lock_saver(&global.shared.0).epoch;
    let pan = std::panic::catch_unwind(|| {
        with_prefs_io_lock(|| {
            save_to_unlocked(&path, &p2).unwrap();
            panic!("boom");
        });
    });
    assert!(pan.is_err());
    assert_eq!(load_from(&path), p2);
    {
        let st = lock_saver(&global.shared.0);
        assert!(st.epoch > epoch_before);
        assert!(st.last.as_ref().is_none_or(|(p, _)| p != &path));
    }
    enqueue_default(path.clone(), &p1).unwrap();
    flush_pending_saves();
    assert_eq!(load_from(&path), p1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_rail_width_is_kept_while_the_rail_is_folded() {
    let (dir, path) = mk("rail");
    let mut shell = ShellState::default();
    (shell.rail_collapsed, shell.rail.width) = (true, 226.0);
    save_to(&path, &UiPrefs::from_shell("portal", true, &shell)).unwrap();
    let saved = load_from(&path);
    let mut next = ShellState::default();
    saved.apply_to_shell(&mut next);
    assert_eq!((saved.rail_collapsed, next.rail.width), (Some(true), 226.0));
    // A width from an odd file is brought into range.
    fs::write(&path, r#"{"rail_width": 900}"#).unwrap();
    assert_eq!(load_from(&path).rail_width, Some(240.0));
    let _ = fs::remove_dir_all(&dir);

    use wings_shell::model::RailAction as R;
    let kept = |a| super::is_persisted_shell_action(&ShellAction::Rail(a));
    assert!(kept(R::Release) && kept(R::Wider) && kept(R::Narrower));
    assert!(!kept(R::Drag { x: 1.0, y: 1.0 }) && !kept(R::Leave));
}

#[test]
fn enqueued_patches_coalesce_skip_unchanged_preserve_external_keys_and_never_block() {
    install_test_guards();
    let _saver_lock = lock_test_saver();
    let (dir, path) = mk("patch-writer");
    save_to(&path, &sample_prefs(Some(true), 280.0, 360.0)).unwrap();

    // Hold IO_LOCK to prove enqueue_update and overlay reads never wait on disk or IO_LOCK.
    let before = writer::test_write_count();
    {
        let _held = IO_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Simulate an external process writing a sibling key before the queued patch flushes.
        let mut ext = read_prefs_object_disk(&path).unwrap();
        ext.insert("external_app_key".to_owned(), json!("keep-me"));
        fs::write(&path, serde_json::to_vec_pretty(&ext).unwrap()).unwrap();
        for i in 0..200 {
            enqueue_update(&path, "k-a", Duration::from_secs(60), move |obj| {
                obj.insert("k_a".to_owned(), json!(i));
            })
            .unwrap();
        }
        enqueue_key(&path, "k_b", Some(json!("ok"))).unwrap();
        let seen = read_prefs_object(&path).unwrap();
        assert_eq!(seen.get("k_a"), Some(&json!(199)));
        assert_eq!(seen.get("k_b"), Some(&json!("ok")));
        assert_eq!(seen.get("external_app_key"), Some(&json!("keep-me")));
    }
    flush_pending_saves();
    let writes = writer::test_write_count() - before;
    assert_eq!(
        writes, 1,
        "200 updates + sibling key must merge into 1 write"
    );
    let on_disk = read_prefs_object_disk(&path).unwrap();
    assert_eq!(on_disk.get("k_a"), Some(&json!(199)));
    assert_eq!(on_disk.get("k_b"), Some(&json!("ok")));
    assert_eq!(on_disk.get("external_app_key"), Some(&json!("keep-me")));

    // Re-enqueuing the same value must not touch disk.
    let before_same = writer::test_write_count();
    enqueue_key(&path, "k_b", Some(json!("ok"))).unwrap();
    flush_pending_saves();
    assert_eq!(writer::test_write_count() - before_same, 0);

    // Rate guard trips once at write 31 in a 60 s window and resets after 60 s.
    reset_rate_guard();
    let t0 = std::time::Instant::now();
    for i in 1..=60 {
        let tripped = record_write_at(&path, t0);
        assert_eq!(tripped, i == 31, "unexpected trip at write {i}");
    }
    let t1 = t0 + Duration::from_secs(60);
    for i in 1..=31 {
        assert_eq!(record_write_at(&path, t1), i == 31);
    }
    let _ = fs::remove_dir_all(&dir);
}
