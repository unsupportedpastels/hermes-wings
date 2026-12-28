//! Edge cases for the first-run chooser: saved-state upgrades, late workers, and local recovery.

use super::*;
use wings_protocol::api::Event;
use wings_protocol::credentials::ACTIVE_SESSION_FILE;
use wings_protocol::local_gateway::LOCAL_TICKET_FAILED;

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

fn saved_row(id: &str, kind: &str, url: &str, primary: bool) -> SavedConnection {
    SavedConnection {
        id: id.into(),
        kind: kind.into(),
        label: id.into(),
        url: url.into(),
        is_primary: primary,
        ..SavedConnection::default()
    }
}

#[test]
fn saved_or_damaged_connection_files_never_classify_as_unconfigured() {
    install_test_guards();
    let kc = Arc::new(RecordingKeychain::default());
    let known = |c: StartupConfig| matches!(c, StartupConfig::ConfiguredRemote { .. });

    // Several saved machines, none of them primary.
    let dir = fresh_dir("noprimary");
    let mut cs = ConnectionStore::with_dir(dir.clone());
    cs.save_all(vec![
        saved_row("a", "remote", "https://a.example.test", false),
        saved_row("b", "ssh", "b.example.test", false),
    ])
    .unwrap();
    assert!(known(classify(&dir, &kc)));
    // Removing every one of them is a real first run again.
    cs.save_all(Vec::new()).unwrap();
    assert!(matches!(classify(&dir, &kc), StartupConfig::Unconfigured));
    let _ = fs::remove_dir_all(&dir);

    for name in [
        "connections.json",
        LAST_CONNECTION_FILE,
        ACTIVE_SESSION_FILE,
    ] {
        for body in ["", "{\"url\": \"https://a.exam"] {
            let dir = fresh_dir("damaged");
            let file = dir.join(name);
            fs::write(&file, body).unwrap();
            assert!(known(classify(&dir, &kc)), "{name} with {body:?}");
            assert_eq!(fs::read_to_string(&file).unwrap(), body);
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn startup_opens_the_machine_the_user_chose() {
    install_test_guards();
    let kc = Arc::new(RecordingKeychain::default());
    let dir = fresh_dir("chosen");
    let paths = PersistPaths::in_dir(&dir, None);
    let mut cs = ConnectionStore::with_dir(paths.conn_dir.clone());
    cs.save_all(vec![
        saved_row("home", "remote", "https://home.example.test", true),
        saved_row("box", "ssh", "box.example.test", false),
    ])
    .unwrap();
    let mut creds = CredentialStore::with_keychain(dir.clone(), kc.clone());
    let last = "https://last.example.test";
    creds.save_session_token(last, "t").unwrap();
    creds.set_active("last", last, false).unwrap();
    let opens = || match classify(&dir, &kc) {
        StartupConfig::ConfiguredRemote { conn, .. } => conn.map(|c| c.url).unwrap_or_default(),
        StartupConfig::ConfiguredLocal => "local".to_owned(),
        StartupConfig::Unconfigured => "chooser".to_owned(),
    };
    assert_eq!(opens(), last);
    cs.set_launch_primary(true).unwrap();
    assert_eq!(opens(), "https://home.example.test");
    // Back to the last machine, which now is an SSH one.
    cs.set_launch_primary(false).unwrap();
    cs.set_last_used("box", 1).unwrap();
    assert!(wings_protocol::ssh_remote::is_ssh(&opens()));
    // "This computer" as the primary machine starts the local gateway.
    local::save_local_mode_to(&paths.setup_mode_path).unwrap();
    cs.save_all(vec![saved_row("box", "ssh", "box.example.test", false)])
        .unwrap();
    cs.set_launch_primary(true).unwrap();
    assert_eq!(opens(), "local");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn upgrade_restores_the_same_gateway_earlier_builds_dialed() {
    install_test_guards();
    let dir = fresh_dir("upgrade");
    let kc = Arc::new(RecordingKeychain::default());
    let mut store = CredentialStore::with_keychain(dir.clone(), kc.clone());
    let paths = PersistPaths::in_dir(&dir, None);
    // A tokenless loopback gateway (an SSH tunnel) used to reconnect by itself.
    let tunnel = Connection {
        url: "http://127.0.0.1:9119".into(),
        ..Connection::default()
    };
    persist_connection_to(&mut store, Some(&paths.last_path), &tunnel).unwrap();
    let StartupConfig::ConfiguredRemote { conn, .. } = classify(&dir, &kc) else {
        panic!("expected a saved connection");
    };
    assert_eq!(conn.unwrap().url, "http://127.0.0.1:9119");

    // The connection used last wins over another saved primary, as before.
    let mut cs = ConnectionStore::with_dir(dir.clone());
    cs.save_all(vec![saved_row(
        "a",
        "remote",
        "https://a.example.test",
        true,
    )])
    .unwrap();
    let StartupConfig::ConfiguredRemote { conn, .. } = classify(&dir, &kc) else {
        panic!("expected a saved connection");
    };
    assert_eq!(conn.unwrap().url, "http://127.0.0.1:9119");
    let _ = fs::remove_dir_all(&dir);
}

fn local_backend() -> Arc<FakeBackend> {
    let backend = Arc::new(FakeBackend::default());
    *backend.detect.lock().unwrap() = Ok((installed_state(), Some("/srv/hermes".into())));
    backend
}

#[gpui::test]
fn late_local_start_never_replaces_a_newer_connection(cx: &mut gpui::TestAppContext) {
    let (w, mut rx) = setup_ws(RuntimeOptions::default(), cx);
    let backend = local_backend();
    let _ = w.update(cx, |ws, win, cx| {
        ws.first_run.backend = backend.clone();
        start_saved_local_startup(ws, win, cx);
        let remote = Connection {
            url: "https://gateway.example.test".into(),
            token: "tok-syn".into(),
            ..Connection::default()
        };
        ws.connect_connection(remote, win, cx);
    });
    cx.run_until_parked();
    let dials = drain_connects(&mut rx);
    assert_eq!(dials.len(), 1);
    assert_eq!(dials[0].url, "https://gateway.example.test");
    assert!(registered_local_gateway().is_none());
}

#[gpui::test]
fn restarted_local_gateway_is_found_again_on_its_new_port(cx: &mut gpui::TestAppContext) {
    let (w, mut rx) = setup_ws(RuntimeOptions::default(), cx);
    let backend = local_backend();
    let _ = w.update(cx, |ws, win, cx| {
        ws.first_run.backend = backend.clone();
        start_saved_local_startup(ws, win, cx);
    });
    cx.run_until_parked();
    assert_eq!(drain_connects(&mut rx)[0].url, "http://127.0.0.1:9444");

    let mut moved = sample_outcome();
    moved.endpoint.api_origin = "http://127.0.0.1:9555".into();
    *backend.ensure.lock().unwrap() = Ok(moved);
    let lose = |ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>| {
        // Other tests share the registration and clear it whenever they connect.
        if registered_local_gateway().is_none() {
            register_local_gateway(Some(sample_outcome().endpoint));
        }
        let client = &mut cx.global_mut::<ProtocolClientGlobal>().0;
        client.event(Event::Connecting(String::new()));
        client.event(Event::Disconnected(LOCAL_TICKET_FAILED.into()));
        for _ in 0..3 {
            ws.sync_from_client(win, cx);
        }
    };
    let _ = w.update(cx, lose);
    cx.run_until_parked();
    assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 2);
    let dials = drain_connects(&mut rx);
    assert_eq!(dials.last().unwrap().url, "http://127.0.0.1:9555");

    // Still gone right after: no `gateway ensure` storm.
    let _ = w.update(cx, lose);
    cx.run_until_parked();
    assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 2);
    clear_local_gateway();
}

#[test]
fn a_launcher_names_the_python_that_mints_tickets() {
    install_test_guards();
    let here = std::env::temp_dir();
    let python = here.join("python-9.9").to_string_lossy().into_owned();
    let root = here.join("hermes-agent");
    let (py, dir) = (python.clone(), root.clone());
    let answer = move |spec: &ProcessSpec| {
        let stdout = match spec.args[0].as_str() {
            "--version" => format!("Hermes 1.0\nInstall directory: {}\n", dir.display()),
            "--print-runtime-command" => serde_json::json!([py, "-I", "-c", "x"]).to_string(),
            other => panic!("unexpected {other}"),
        };
        Ok(ProcessOutput {
            code: 0,
            stdout,
            stderr: String::new(),
            timed_out: false,
        })
    };
    let runner = Arc::new(RecordingRunner::fixed(answer));
    let manager = LocalBackendManager::new(runner.clone());
    let launcher = |root| LocalBackendCandidate::Command {
        command: "hermes".into(),
        root,
    };
    // A launcher found on its own says where it belongs; one found in its folder is not asked.
    for (known, asked) in [(None, 2), (Some(root.clone()), 1)] {
        runner.specs.lock().unwrap().clear();
        let runtime = local::tickets::ticket_runtime(&manager, &launcher(known)).unwrap();
        assert_eq!(runtime.python, PathBuf::from(&python));
        assert_eq!(runtime.root, root);
        assert_eq!(runner.specs.lock().unwrap().len(), asked);
    }
    *runner.reply.lock().unwrap() = Box::new(|_| Err("no".into()));
    assert!(local::tickets::ticket_runtime(&manager, &launcher(Some(root))).is_err());
}

#[test]
fn local_hermes_never_inherits_python_paths() {
    install_test_guards();
    let cleared = |spec: &ProcessSpec| {
        ["PYTHONPATH", "PYTHONHOME"]
            .iter()
            .all(|k| spec.env_remove.iter().any(|r| r == k))
    };
    let ok = |_: &ProcessSpec| {
        Ok(ProcessOutput {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    };
    let runner = RecordingRunner::fixed(ok);
    let env = FakeEnv {
        home: Some("/srv/u".into()),
        vars: HashMap::new(),
    };
    let files = |p: &str| p == "/srv/u/.local/bin/hermes";
    let (state, home) =
        detect_local_backend_with(&env, PlatformKind::Linux, &runner, &files).unwrap();
    assert!(cleared(&runner.specs.lock().unwrap()[0]));
    let LocalInstallState::Installed { backend, .. } = state else {
        panic!("expected an installed launcher");
    };
    assert!(cleared(&backend.ensure_spec(home.as_deref())));
}

#[test]
fn remote_form_debug_output_hides_the_token() {
    let key = RemotePayloadKey {
        url: "https://gateway.example.test".into(),
        auth_mode: RemoteAuthMode::Token,
        token: "tok-syn-debug".into(),
        oauth_connected: false,
    };
    let out = format!("{key:?}");
    assert!(!out.contains("tok-syn-debug"), "{out}");
    assert!(out.contains("has_token: true"), "{out}");
}

#[gpui::test]
fn early_local_click_waits_for_detection(cx: &mut gpui::TestAppContext) {
    let (w, mut rx) = setup_ws(RuntimeOptions::default(), cx);
    let backend = local_backend();
    let _ = w.update(cx, |ws, win, cx| {
        ws.first_run.backend = backend.clone();
        start_local_detect(ws, false, win, cx);
        click_local_card(ws, win, cx);
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Choice);
        assert!(ws.first_run.local_waiting);
    });
    cx.run_until_parked();
    assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 1);
    assert_eq!(drain_connects(&mut rx)[0].url, "http://127.0.0.1:9444");
    clear_local_gateway();
}

fn press(vcx: &mut gpui::VisualTestContext, key: &str) {
    vcx.simulate_event(key_event(key));
    vcx.simulate_event(gpui::KeyUpEvent {
        keystroke: key_event(key).keystroke,
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn remote_form_buttons_work_from_the_keyboard(cx: &mut gpui::TestAppContext) {
    let (w, mut rx) = setup_ws(RuntimeOptions::default(), cx);
    let backend = Arc::new(FakeBackend::default());
    let mut vcx = gpui::VisualTestContext::from_window(w.into(), cx);
    vcx.run_until_parked();
    let show = |vcx: &mut gpui::VisualTestContext, mode: RemoteAuthMode| {
        let _ = w.update(vcx, |ws, win, cx| {
            win.activate_window();
            ws.first_run.backend = backend.clone();
            open_remote(ws, win, cx);
            let url = "https://gateway.example.test";
            ws.first_run
                .url_input
                .update(cx, |i, cx| i.set_text(url, cx));
            ws.first_run
                .token_input
                .update(cx, |i, cx| i.set_text("tok-syn", cx));
            ws.first_run.auth_mode = mode;
            ws.first_run.auth_resolved = true;
            cx.notify();
        });
        vcx.run_until_parked();
    };
    let read = |vcx: &mut gpui::VisualTestContext, f: fn(&WingsWorkspace) -> bool| {
        w.read_with(vcx, |ws, _| f(ws)).unwrap()
    };

    // Address, Back, then the one button, which starts the sign-in here.
    show(&mut vcx, RemoteAuthMode::OAuth);
    for _ in 0..2 {
        press(&mut vcx, "tab");
    }
    press(&mut vcx, "enter");
    assert!(read(&mut vcx, |ws| ws.first_run.error.as_deref()
        == Some(strings::SETTINGS_GATEWAY_SIGN_IN_FAILED)));
    vcx.simulate_keystrokes("shift-tab");
    press(&mut vcx, "enter");
    assert!(read(&mut vcx, |ws| ws.first_run.screen == FirstRunScreen::Choice));

    // Address, token, Back, then the one button: one press opens the machine.
    show(&mut vcx, RemoteAuthMode::Token);
    for _ in 0..3 {
        press(&mut vcx, "tab");
    }
    press(&mut vcx, "enter");
    assert_eq!(backend.test_calls.load(Ordering::SeqCst), 1);
    assert_eq!(drain_connects(&mut rx).len(), 1);
}

#[gpui::test]
fn menu_shortcuts_do_nothing_behind_the_chooser(cx: &mut gpui::TestAppContext) {
    use crate::bootstrap::{OpenSettings, ToggleCommandPalette, install_app_menus};
    let (w, _rx) = setup_ws(RuntimeOptions::default(), cx);
    cx.update(install_app_menus);
    let mut vcx = gpui::VisualTestContext::from_window(w.into(), cx);
    let _ = w.update(&mut vcx, |ws, win, cx| {
        win.activate_window();
        open_remote(ws, win, cx);
        cx.write_to_clipboard(ClipboardItem::new_string("https://pasted.example".into()));
    });
    vcx.run_until_parked();
    let nav = w.read_with(&vcx, |ws, _| ws.shell.active_nav).unwrap();
    vcx.dispatch_action(OpenSettings);
    vcx.dispatch_action(ToggleCommandPalette);
    vcx.simulate_keystrokes("secondary-v");
    vcx.run_until_parked();
    let _ = w.read_with(&vcx, |ws, cx| {
        assert_eq!(ws.shell.active_nav, nav);
        assert!(!ws.shell.command_palette_open);
        assert_eq!(ws.first_run.current_url(cx), "https://pasted.example");
    });
}
