//! Mounted GPUI and startup-gate tests for parity13b finding 20 (`LightWelcome`).

use super::*;
use gpui::{Modifiers, MouseButton, VisualTestContext, px, size};
use wings_protocol::credentials::ACTIVE_SESSION_FILE;

fn classify(dir: &Path, kc: &Arc<RecordingKeychain>) -> StartupConfig {
    let paths = PersistPaths::in_dir(dir, None);
    let store = CredentialStore::with_keychain(dir.to_path_buf(), kc.clone());
    resolve_startup_config(
        &store,
        Some(&paths.last_path),
        Some(&paths.conn_dir),
        Some(&paths.setup_mode_path),
    )
}

#[gpui::test]
fn point3_light_welcome_renders_instead_of_two_cards_and_toggles_other_ways(
    cx: &mut gpui::TestAppContext,
) {
    let dir = fresh_dir("lw-render");
    let backend = Arc::new(FakeBackend::default());
    let (w, _rx) = setup_ws(RuntimeOptions::default(), cx);
    let mut vcx = VisualTestContext::from_window(w.into(), cx);
    vcx.simulate_window_resize(w.into(), size(px(1200.0), px(800.0)));
    w.update(&mut vcx, |ws, win, cx| {
        ws.first_run.backend = backend.clone();
        ws.first_run.persist_override = Some(PersistPaths::in_dir(&dir, None));
        open_chooser(ws, win, cx);
    })
    .unwrap();
    vcx.run_until_parked();

    // Real first start renders LightWelcome, not the legacy 2-card chooser.
    assert!(
        vcx.debug_bounds("first-run-light-card").is_some(),
        "expected LightWelcome card on fresh first start"
    );
    assert!(vcx.debug_bounds("first-run-cloud-signin").is_some());
    assert!(vcx.debug_bounds("first-run-other-ways").is_some());
    assert!(vcx.debug_bounds("first-run-footer").is_some());
    assert!(
        vcx.debug_bounds("first-run-choice-card").is_none(),
        "legacy 2-card chooser must not render"
    );
    assert!(vcx.debug_bounds("first-run-other-ways-panel").is_none());

    // Opening LightWelcome must not write any files into the config dir.
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        0,
        "opening LightWelcome must not touch disk"
    );

    // Click "Other ways to use Hermes" -> reveals self-hosted and run-locally actions.
    let toggle = vcx.debug_bounds("first-run-other-ways").unwrap().center();
    vcx.simulate_click(toggle, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("first-run-other-ways-panel").is_some());
    let local_pt = vcx.debug_bounds("first-run-run-locally").unwrap().center();
    vcx.simulate_click(local_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        backend.opened_docs.lock().unwrap().as_slice(),
        &["https://hermesagent.com/desktop"],
        "absent local Hermes opens Desktop download URL"
    );

    // Click "Connect to a self-hosted agent" -> opens Remote form; Escape returns to LightWelcome.
    let self_pt = vcx.debug_bounds("first-run-self-hosted").unwrap().center();
    vcx.simulate_click(self_pt, Modifiers::none());
    vcx.run_until_parked();
    w.update(&mut vcx, |ws, win, cx| {
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Remote);
        assert!(handle_key_down(ws, &key_event("escape"), win, cx));
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Choice);
        // Escape collapses "Other ways" without dismissing the overlay.
        assert!(handle_key_down(ws, &key_event("escape"), win, cx));
        assert!(ws.first_run.is_open());
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("first-run-other-ways-panel").is_none());

    // When a local Hermes installation IS present, Run locally triggers local startup instead of docs.
    backend.opened_docs.lock().unwrap().clear();
    let cand = LocalBackendCandidate::Command {
        command: "/usr/local/bin/hermes".into(),
        root: Some(PathBuf::from("/srv/hermes/hermes-agent")),
    };
    w.update(&mut vcx, |ws, win, cx| {
        ws.first_run.local_state = LocalInstallState::Installed {
            backend: cand,
            active_root: "/srv/hermes/hermes-agent".into(),
        };
        ws.first_run.choice_focus_idx = 1;
        assert!(handle_key_down(ws, &key_event("enter"), win, cx));
        ws.first_run.choice_focus_idx = 3;
        assert!(handle_key_down(ws, &key_event("enter"), win, cx));
    })
    .unwrap();
    for _ in 0..64 {
        vcx.run_until_parked();
        if backend.ensure_calls.load(Ordering::SeqCst) == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 1);
    assert!(backend.opened_docs.lock().unwrap().is_empty());

    // Avoid unused import warning in case of platform differences.
    let _ = MouseButton::Left;
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn point3_existing_install_traces_never_classify_as_unconfigured_or_mutate_files() {
    install_test_guards();
    let kc = Arc::new(RecordingKeychain::default());

    // 1. Fresh empty dir -> Unconfigured, no files created beyond store initialization.
    let empty = fresh_dir("lw-empty");
    let paths = PersistPaths::in_dir(&empty, None);
    let store = CredentialStore::with_keychain(empty.clone(), kc.clone());
    let before = fs::read_dir(&empty).unwrap().count();
    assert!(matches!(
        resolve_startup_config(
            &store,
            Some(&paths.last_path),
            Some(&paths.conn_dir),
            Some(&paths.setup_mode_path),
        ),
        StartupConfig::Unconfigured
    ));
    assert_eq!(fs::read_dir(&empty).unwrap().count(), before);
    let _ = fs::remove_dir_all(&empty);

    // 2. Saved connections.json (remote) -> ConfiguredRemote, bytes untouched.
    let remote = fresh_dir("lw-remote");
    let mut cs = ConnectionStore::with_dir(remote.clone());
    cs.save_all(vec![SavedConnection {
        id: "c1".into(),
        kind: "remote".into(),
        label: "Prod".into(),
        url: "https://gw.example.test".into(),
        is_primary: true,
        ..SavedConnection::default()
    }])
    .unwrap();
    let conn_file = remote.join(connection_store::CONNECTIONS_FILE_NAME);
    let payload = fs::read(&conn_file).unwrap();
    assert!(matches!(
        classify(&remote, &kc),
        StartupConfig::ConfiguredRemote { .. }
    ));
    assert_eq!(fs::read(&conn_file).unwrap(), payload);
    let _ = fs::remove_dir_all(&remote);

    // 3. Existing cloud-bindings file (hermes-cloud-agents.json) -> ConfiguredRemote, untouched.
    let cloud = fresh_dir("lw-cloud");
    let cloud_file = cloud.join("hermes-cloud-agents.json");
    fs::write(&cloud_file, b"{}").unwrap();
    assert!(matches!(
        classify(&cloud, &kc),
        StartupConfig::ConfiguredRemote { .. }
    ));
    assert_eq!(fs::read(&cloud_file).unwrap(), b"{}");
    let _ = fs::remove_dir_all(&cloud);

    // 4. Local setup-mode marker -> ConfiguredLocal, untouched.
    let local_d = fresh_dir("lw-local");
    let mode_file = local_d.join(local::SETUP_MODE_FILE);
    local::save_local_mode_to(&mode_file).unwrap();
    let mode_bytes = fs::read(&mode_file).unwrap();
    assert!(matches!(
        classify(&local_d, &kc),
        StartupConfig::ConfiguredLocal
    ));
    assert_eq!(fs::read(&mode_file).unwrap(), mode_bytes);
    let _ = fs::remove_dir_all(&local_d);

    // 5. Corrupt connections.json & active_session file -> ConfiguredRemote, untouched.
    let corrupt = fresh_dir("lw-corrupt");
    let cf = corrupt.join(connection_store::CONNECTIONS_FILE_NAME);
    fs::write(&cf, b"{broken").unwrap();
    assert!(matches!(
        classify(&corrupt, &kc),
        StartupConfig::ConfiguredRemote { .. }
    ));
    assert_eq!(fs::read(&cf).unwrap(), b"{broken");
    let _ = fs::remove_dir_all(&corrupt);

    let active = fresh_dir("lw-active");
    fs::write(active.join(ACTIVE_SESSION_FILE), b"{}").unwrap();
    assert!(matches!(
        classify(&active, &kc),
        StartupConfig::ConfiguredRemote { .. }
    ));
    let _ = fs::remove_dir_all(&active);
}

#[test]
fn first_run_cloud_cancel_tracks_discover_fallback_without_cancelling_peer() {
    use super::cloud::{CloudPhase, FirstRunCloud, begin_login_attempt, should_cancel_session};

    // During plain discover() (Loading, login_started=false), do not cancel a peer window's login,
    // and prevent a subsequent fallback login on this attempt from launching.
    let mut loading = FirstRunCloud {
        phase: CloudPhase::Loading,
        ..Default::default()
    };
    let (started, cancelled) = (loading.login_started.clone(), loading.cancelled.clone());
    assert!(!should_cancel_session(&loading));
    assert!(!begin_login_attempt(&started, &cancelled));
    loading.reset();
    assert!(begin_login_attempt(
        &loading.login_started,
        &loading.cancelled
    ));

    // Once discover() falls back into login() while phase is still Loading, cancel_pending_only
    // reports that the shared session login must be cancelled.
    let fallback = FirstRunCloud {
        phase: CloudPhase::Loading,
        ..Default::default()
    };
    assert!(begin_login_attempt(
        &fallback.login_started,
        &fallback.cancelled
    ));
    assert!(should_cancel_session(&fallback));
}
