use super::*;
use crate::connect_card::{persist_connection_to, sync_connection_store};
use crate::first_run::startup::{StartupConfig, resolve_startup_config};
use crate::globals::{register_globals, webview_count};
use crate::runtime::{Inbox, RuntimeHandle};
use crate::upstream::connection_store::{ConnectionStore, SavedConnection};
use crate::{RuntimeOptions, WingsWorkspace, install_test_guards};
use gpui::{Keystroke, Modifiers};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::unbounded_channel;
use wings_platform::hermes_home::HermesHomeEnv;
use wings_platform::services;
use wings_protocol::api::{Command, Connection};
use wings_protocol::credentials::{CredentialStore, RecordingKeychain};
use wings_protocol::local_gateway::{
    EnsureOutcome, LocalGatewayEndpoint, clear_local_gateway, register_local_gateway,
    registered_local_gateway,
};
use wings_protocol::remote_probe::{AuthProvider, DetectedAuth, ProbeResult, TestResult};

type WireRx = tokio::sync::mpsc::UnboundedReceiver<Command>;

fn fresh_dir(tag: &str) -> PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!("wings-fr-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

/// The registered local gateway belongs to the whole process, and every connection may clear it:
/// a test that uses it runs alone until its thread ends.
fn hold_local_gateway() {
    static ONE: Mutex<()> = Mutex::new(());
    thread_local! {
        static HELD: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
    }
    HELD.with_borrow_mut(|held| {
        held.get_or_insert_with(|| ONE.lock().unwrap_or_else(|e| e.into_inner()));
    });
    clear_local_gateway();
}

fn setup_ws(
    opts: RuntimeOptions,
    cx: &mut gpui::TestAppContext,
) -> (gpui::WindowHandle<WingsWorkspace>, WireRx) {
    install_test_guards();
    hold_local_gateway();
    let ((wtx, wrx), (_etx, erx)) = (unbounded_channel(), mpsc::channel());
    let ((dtx, _drx), (_detx, derx)) = (unbounded_channel(), mpsc::channel());
    let (_, _, broker) = services::Signal::default().wrap((dtx, derx), || {});
    let (inbox, ready) = Inbox::from_channel(erx);
    let rt = RuntimeHandle::from_parts(wtx, inbox, ready, broker);
    let rt_opt = (!opts.fixture_mode).then_some(rt);
    cx.update(|cx| register_globals(cx, opts.clone(), rt_opt));
    let w = cx.add_window(|w, cx| WingsWorkspace::new_for_options(opts, w, cx));
    (w, wrx)
}

fn drain_connects(rx: &mut WireRx) -> Vec<Connection> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Connect(c) = cmd {
            out.push(c);
        }
    }
    out
}

fn read_ws<R>(
    w: gpui::WindowHandle<WingsWorkspace>,
    cx: &mut gpui::TestAppContext,
    f: impl FnOnce(&WingsWorkspace, &gpui::App) -> R,
) -> R {
    cx.update(|cx| f(w.read(cx).unwrap(), cx))
}

fn wait_until(
    w: gpui::WindowHandle<WingsWorkspace>,
    cx: &mut gpui::TestAppContext,
    mut pred: impl FnMut(&WingsWorkspace, &gpui::App) -> bool,
) {
    for _ in 0..64 {
        cx.run_until_parked();
        if read_ws(w, cx, |ws, cx| pred(ws, cx)) {
            return;
        }
    }
    panic!("timed out waiting for async first-run update");
}

struct FakeEnv {
    home: Option<String>,
    vars: HashMap<String, String>,
}

impl HermesHomeEnv for FakeEnv {
    fn var(&self, key: &str) -> Option<String> {
        self.vars.get(key).cloned()
    }
    fn home_dir(&self) -> Option<String> {
        self.home.clone()
    }
}

type ReplyFn = Box<dyn Fn(&ProcessSpec) -> Result<ProcessOutput, String> + Send>;

struct RecordingRunner {
    specs: Mutex<Vec<ProcessSpec>>,
    reply: Mutex<ReplyFn>,
    killed: Arc<AtomicBool>,
    started: Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
    gate: Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
}

impl RecordingRunner {
    fn fixed(
        reply: impl Fn(&ProcessSpec) -> Result<ProcessOutput, String> + Send + 'static,
    ) -> Self {
        Self {
            specs: Mutex::new(Vec::new()),
            reply: Mutex::new(Box::new(reply)),
            killed: Arc::new(AtomicBool::new(false)),
            started: None,
            gate: None,
        }
    }
}

struct FlagKiller(
    Arc<AtomicBool>,
    Option<Arc<(Mutex<bool>, std::sync::Condvar)>>,
);
impl ChildKiller for FlagKiller {
    fn kill(&self) {
        self.0.store(true, Ordering::SeqCst);
        if let Some(g) = &self.1 {
            let (m, cv) = &**g;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
    }
}

impl LocalProcessRunner for RecordingRunner {
    fn spawn(&self, spec: &ProcessSpec) -> Result<(Arc<dyn ChildKiller>, ChildWaiter), String> {
        self.specs.lock().unwrap().push(spec.clone());
        let res = (self.reply.lock().unwrap())(spec);
        let killed = Arc::clone(&self.killed);
        let started = self.started.clone();
        let gate = self.gate.clone();
        let killer: Arc<dyn ChildKiller> = Arc::new(FlagKiller(killed, gate.clone()));
        let waiter: ChildWaiter = Box::new(move || {
            if let Some(s) = started {
                let (m, cv) = &*s;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            if let Some(g) = gate {
                let (m, cv) = &*g;
                let mut done = m.lock().unwrap();
                while !*done {
                    done = cv.wait(done).unwrap();
                }
            }
            res
        });
        Ok((killer, waiter))
    }
}

struct FakeBackend {
    detect: Mutex<Result<(LocalInstallState, Option<String>), String>>,
    detect_calls: AtomicUsize,
    ensure: Mutex<Result<EnsureOutcome, String>>,
    ensure_calls: AtomicUsize,
    probe: Mutex<ProbeResult>,
    probe_calls: AtomicUsize,
    sign_in: Mutex<Result<Connection, String>>,
    sign_in_calls: AtomicUsize,
    test: Mutex<Result<TestResult, String>>,
    test_calls: AtomicUsize,
    /// What each check was given: address, browser sign-in, secret.
    tested: Mutex<Vec<(String, bool, String)>>,
    ssh: Mutex<Result<(), String>>,
    ssh_calls: AtomicUsize,
    opened_docs: Mutex<Vec<String>>,
}

impl Default for FakeBackend {
    fn default() -> Self {
        Self {
            detect: Mutex::new(Ok((
                LocalInstallState::None {
                    active_root: "/srv/hermes/hermes-agent".into(),
                },
                Some("/srv/hermes".into()),
            ))),
            detect_calls: AtomicUsize::new(0),
            ensure: Mutex::new(Ok(sample_outcome())),
            ensure_calls: AtomicUsize::new(0),
            probe: Mutex::new(ProbeResult {
                base_url: "https://gateway.example.test".into(),
                reachable: true,
                auth_mode: DetectedAuth::Token,
                ..ProbeResult::default()
            }),
            probe_calls: AtomicUsize::new(0),
            sign_in: Mutex::new(Err(strings::SETTINGS_GATEWAY_SIGN_IN_FAILED.into())),
            sign_in_calls: AtomicUsize::new(0),
            test: Mutex::new(Ok(passed())),
            test_calls: AtomicUsize::new(0),
            tested: Mutex::default(),
            ssh: Mutex::new(Ok(())),
            ssh_calls: AtomicUsize::new(0),
            opened_docs: Mutex::new(Vec::new()),
        }
    }
}

impl FirstRunBackend for FakeBackend {
    fn detect_local(&self) -> Result<(LocalInstallState, Option<String>), String> {
        self.detect_calls.fetch_add(1, Ordering::SeqCst);
        self.detect.lock().unwrap().clone()
    }
    fn ensure_local(
        &self,
        _manager: &Arc<LocalBackendManager>,
        _candidate: &LocalBackendCandidate,
        _hermes_home: Option<&str>,
    ) -> Result<EnsureOutcome, String> {
        self.ensure_calls.fetch_add(1, Ordering::SeqCst);
        self.ensure.lock().unwrap().clone()
    }
    fn probe_remote(&self, _url: &str) -> ProbeResult {
        self.probe_calls.fetch_add(1, Ordering::SeqCst);
        self.probe.lock().unwrap().clone()
    }
    fn sign_in(&self, _attempt: &Attempt) -> Result<Connection, String> {
        self.sign_in_calls.fetch_add(1, Ordering::SeqCst);
        self.sign_in.lock().unwrap().clone()
    }
    fn test_remote(&self, url: &str, oauth: bool, token: &str) -> Result<TestResult, String> {
        self.test_calls.fetch_add(1, Ordering::SeqCst);
        let given = (url.to_owned(), oauth, token.to_owned());
        self.tested.lock().unwrap().push(given);
        self.test.lock().unwrap().clone()
    }
    fn test_ssh(&self, _url: &str) -> Result<(), String> {
        self.ssh_calls.fetch_add(1, Ordering::SeqCst);
        self.ssh.lock().unwrap().clone()
    }
    fn open_docs(&self, url: &str) -> Result<(), String> {
        self.opened_docs.lock().unwrap().push(url.to_owned());
        Ok(())
    }
}

fn passed() -> TestResult {
    TestResult {
        base_url: "https://gateway.example.test".into(),
        version: Some("1.4.0".into()),
    }
}

fn sample_outcome() -> EnsureOutcome {
    EnsureOutcome {
        endpoint: LocalGatewayEndpoint {
            profile_id: "/srv/hermes".into(),
            instance_id: "inst-1".into(),
            authority_epoch: 1,
            runtime_protocol: 1,
            api_origin: "http://127.0.0.1:9444".into(),
            supervisor: "none".into(),
            capabilities: vec!["session-authority-v1".into()],
            control_home: None,
            expected_uid: Some(1000),
        },
        draining_restart_wait: false,
    }
}

fn installed_state() -> LocalInstallState {
    LocalInstallState::Installed {
        active_root: "/srv/hermes/hermes-agent".into(),
        backend: LocalBackendCandidate::Command {
            command: "/srv/hermes/bin/hermes".into(),
            root: None,
        },
    }
}

fn key_event(key: &str) -> gpui::KeyDownEvent {
    gpui::KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::none(),
            key: key.to_owned(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    }
}

#[gpui::test]
fn first_launch_opens_chooser_with_zero_dials_and_zero_webviews(cx: &mut gpui::TestAppContext) {
    let (w, mut rx) = setup_ws(RuntimeOptions::default(), cx);
    cx.run_until_parked();
    let (open, screen, wv) = read_ws(w, cx, |ws, cx| {
        (
            ws.first_run.is_open(),
            ws.first_run.screen(),
            webview_count(cx),
        )
    });
    assert!(open);
    assert_eq!(screen, FirstRunScreen::Choice);
    assert_eq!(wv, 0);
    assert!(drain_connects(&mut rx).is_empty());
}

#[gpui::test]
fn explicit_gateway_and_fixture_mode_bypass_chooser(cx: &mut gpui::TestAppContext) {
    let gw_opts = RuntimeOptions {
        gateway_url: Some("https://gateway.example.test".into()),
        ..Default::default()
    };
    let (w, mut rx) = setup_ws(gw_opts, cx);
    cx.run_until_parked();
    assert!(!read_ws(w, cx, |ws, _| ws.first_run.is_open()));
    assert_eq!(drain_connects(&mut rx).len(), 1);

    let fx_opts = RuntimeOptions {
        fixture_mode: true,
        ..Default::default()
    };
    let (w2, mut rx2) = setup_ws(fx_opts, cx);
    cx.run_until_parked();
    assert!(!read_ws(w2, cx, |ws, _| ws.first_run.is_open()));
    assert!(drain_connects(&mut rx2).is_empty());

    let st_opts = RuntimeOptions {
        state_preset: Some("01-empty".into()),
        ..Default::default()
    };
    let (w3, mut rx3) = setup_ws(st_opts, cx);
    cx.run_until_parked();
    assert!(!read_ws(w3, cx, |ws, _| ws.first_run.is_open()));
    assert!(drain_connects(&mut rx3).is_empty());
}

#[test]
fn resolve_startup_config_bypasses_for_saved_unreadable_secret_and_local() {
    install_test_guards();
    let dir = fresh_dir("startup");
    let kc = Arc::new(RecordingKeychain::default());
    let paths = PersistPaths::in_dir(&dir, Some(kc.clone()));
    let mut store = CredentialStore::with_keychain(dir.clone(), kc.clone());

    assert!(matches!(
        resolve_startup_config(
            &store,
            Some(&paths.last_path),
            Some(&paths.conn_dir),
            Some(&paths.setup_mode_path),
        ),
        StartupConfig::Unconfigured
    ));

    // Local setup marker bypasses chooser.
    local::save_local_mode_to(&paths.setup_mode_path).unwrap();
    assert!(matches!(
        resolve_startup_config(
            &store,
            Some(&paths.last_path),
            Some(&paths.conn_dir),
            Some(&paths.setup_mode_path),
        ),
        StartupConfig::ConfiguredLocal
    ));
    local::clear_local_mode_at(&paths.setup_mode_path);

    // Saved connection with unreadable keychain secret (active-session.json only, fresh empty keychain).
    store
        .set_active("r1", "https://gateway.example.test", true)
        .unwrap();
    let empty_store =
        CredentialStore::with_keychain(dir.clone(), Arc::new(RecordingKeychain::default()));
    assert!(matches!(
        resolve_startup_config(
            &empty_store,
            Some(&paths.last_path),
            Some(&paths.conn_dir),
            None
        ),
        StartupConfig::ConfiguredRemote {
            meta: Some(_),
            conn: None
        }
    ));
    let _ = store.clear_active();

    // Saved primary remote in connections.json (even without secret).
    let mut cs = ConnectionStore::with_dir(dir.clone());
    let mut row = SavedConnection::default();
    (row.id, row.kind, row.label, row.url, row.is_primary) = (
        "r1".into(),
        "remote".into(),
        "Remote".into(),
        "https://gateway.example.test".into(),
        true,
    );
    let _ = cs.save_all(vec![row]);
    assert!(matches!(
        resolve_startup_config(&empty_store, None, Some(&dir), None),
        StartupConfig::ConfiguredRemote { meta: Some(_), .. }
    ));

    // Full remote persist restores readable connection.
    let conn = Connection {
        url: "https://gateway.example.test".into(),
        token: "tok-syn-1".into(),
        oauth: false,
        profile: "default".into(),
    };
    assert!(persist_connection_to(&mut store, Some(&paths.last_path), &conn).is_some());
    sync_connection_store(&mut cs, &conn);
    assert!(matches!(
        resolve_startup_config(&store, Some(&paths.last_path), Some(&dir), None),
        StartupConfig::ConfiguredRemote { conn: Some(_), .. }
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn local_installed_failure_not_installed_and_retry_flows(cx: &mut gpui::TestAppContext) {
    let dir = fresh_dir("local");
    let paths = PersistPaths::in_dir(&dir, None);
    let backend = Arc::new(FakeBackend::default());
    let (w, mut rx) = setup_ws(RuntimeOptions::default(), cx);
    cx.run_until_parked();
    let _ = w.update(cx, |ws, win, cx| {
        ws.first_run.backend = backend.clone();
        ws.first_run.persist_override = Some(paths.clone());
        ws.first_run.local_state = LocalInstallState::None {
            active_root: "/srv/hermes/hermes-agent".into(),
        };
        // Clicking local card when absent opens one-time install card without running installer.
        click_local_card(ws, win, cx);
        assert_eq!(ws.first_run.screen(), FirstRunScreen::OneTimeInstall);
        assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 0);
        copy_install_command(ws, cx);
        assert!(ws.first_run.copied_command);
        view_install_docs(ws, cx);
    });
    assert_eq!(
        backend.opened_docs.lock().unwrap().as_slice(),
        &[INSTALL_DOCS_URL]
    );
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()),
        Some(install_command_for(PlatformKind::current()).to_owned())
    );

    // Retry re-detects and returns to Choice with Installed state.
    *backend.detect.lock().unwrap() = Ok((installed_state(), Some("/srv/hermes".into())));
    let _ = w.update(cx, retry_local_detect);
    wait_until(w, cx, |ws, _| !ws.first_run.local_detecting);
    assert_eq!(
        read_ws(w, cx, |ws, _| ws.first_run.screen()),
        FirstRunScreen::Choice
    );
    assert!(read_ws(w, cx, |ws, _| ws
        .first_run
        .local_state
        .is_installed()));

    // Start failure surfaces stderr/error, does not save marker, keeps chooser open.
    *backend.ensure.lock().unwrap() = Err("Gateway inaccessible (deadline).".into());
    let _ = w.update(cx, click_local_card);
    wait_until(w, cx, |ws, _| !ws.first_run.local_starting);
    assert!(read_ws(w, cx, |ws, _| ws.first_run.is_open()));
    assert!(read_ws(w, cx, |ws, _| ws.first_run.local_error.is_some()));
    assert!(!paths.setup_mode_path.exists());
    assert!(drain_connects(&mut rx).is_empty());

    // Start success (running or newly started) saves marker, registers endpoint, closes chooser, dials.
    *backend.ensure.lock().unwrap() = Ok(sample_outcome());
    let _ = w.update(cx, click_local_card);
    wait_until(w, cx, |ws, _| !ws.first_run.local_starting);
    assert!(!read_ws(w, cx, |ws, _| ws.first_run.is_open()));
    assert!(local::load_local_mode_from(&paths.setup_mode_path));
    assert_eq!(
        registered_local_gateway().map(|e| e.api_origin),
        Some("http://127.0.0.1:9444".into())
    );
    let dials = drain_connects(&mut rx);
    assert_eq!(dials.len(), 1);
    assert_eq!(dials[0].url, "http://127.0.0.1:9444");
    clear_local_gateway();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn local_runner_guard_command_shape_and_shutdown_cleanup() {
    install_test_guards();
    hold_local_gateway();
    let cand = LocalBackendCandidate::Command {
        command: "/srv/hermes/bin/hermes".into(),
        root: None,
    };
    let spec = cand.ensure_spec(Some("/srv/hermes"));
    assert_eq!(spec.args, vec!["gateway", "ensure", "--json"]);
    assert!(
        spec.env
            .contains(&("HERMES_HOME".into(), "/srv/hermes".into()))
    );
    assert!(
        spec.env
            .contains(&("GATEWAY_ON_ALL_ADAPTERS_DOWN".into(), "stay_alive".into()))
    );
    assert!(
        spec.env_remove
            .contains(&"HERMES_DESKTOP_DEV_SERVER".into())
    );

    // Production OsProcessRunner is denied under test guards.
    assert!(OsProcessRunner.spawn(&spec).is_err());

    // Detection follows rungs with recording fake.
    let env = FakeEnv {
        home: Some("/srv/u".into()),
        vars: HashMap::from([("HERMES_HOME".into(), "/srv/h".into())]),
    };
    let files = |p: &str| {
        p == "/srv/h/hermes-agent/hermes_cli/main.py" || p == "/srv/h/hermes-agent/venv/bin/python3"
    };
    let runner = RecordingRunner::fixed(|_| {
        Ok(ProcessOutput {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    });
    let (st, home) = detect_local_backend_with(&env, PlatformKind::Linux, &runner, &files).unwrap();
    assert!(st.is_installed());
    assert_eq!(home.as_deref(), Some("/srv/h"));
    assert!(runner.specs.lock().unwrap().is_empty());

    // Shutdown kills active spawned child and clears registered endpoint.
    let started = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let mut blocking = RecordingRunner::fixed(|_| {
        Ok(ProcessOutput {
            code: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
        })
    });
    let killed = Arc::clone(&blocking.killed);
    blocking.started = Some(Arc::clone(&started));
    blocking.gate = Some(gate);
    let mgr = Arc::new(LocalBackendManager::new(Arc::new(blocking)));
    register_local_gateway(Some(sample_outcome().endpoint));
    let mgr_bg = Arc::clone(&mgr);
    let spec_bg = spec.clone();
    let t = std::thread::spawn(move || mgr_bg.run_tracked(&spec_bg));
    {
        let (m, cv) = &*started;
        let mut s = m.lock().unwrap();
        while !*s {
            s = cv.wait(s).unwrap();
        }
    }
    mgr.shutdown();
    assert!(mgr.is_shutting_down());
    assert!(killed.load(Ordering::SeqCst));
    assert!(registered_local_gateway().is_none());
    let _ = t.join();
}

#[gpui::test]
fn keyboard_tab_enter_and_escape_navigate_screens(cx: &mut gpui::TestAppContext) {
    let (w, _rx) = setup_ws(RuntimeOptions::default(), cx);
    cx.run_until_parked();
    let _ = w.update(cx, |ws, win, cx| {
        assert_eq!(ws.first_run.choice_focus_idx, 0);
        // Escape on Choice stays open.
        assert!(handle_key_down(ws, &key_event("escape"), win, cx));
        assert!(ws.first_run.is_open());
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Choice);
        // Tab moves to "Other ways"; Tab again wraps back to "Sign in with Nous Portal".
        assert!(handle_key_down(ws, &key_event("tab"), win, cx));
        assert_eq!(ws.first_run.choice_focus_idx, 1);
        assert!(handle_key_down(ws, &key_event("tab"), win, cx));
        assert_eq!(ws.first_run.choice_focus_idx, 0);
        // Enter on "Other ways" expands 2 additional stops (self-hosted = 2, run locally = 3).
        assert!(handle_key_down(ws, &key_event("tab"), win, cx));
        assert!(handle_key_down(ws, &key_event("enter"), win, cx));
        assert!(ws.first_run.other_ways);
        assert!(handle_key_down(ws, &key_event("tab"), win, cx));
        assert_eq!(ws.first_run.choice_focus_idx, 2);
        // Enter opens Remote; Escape returns to Choice.
        assert!(handle_key_down(ws, &key_event("enter"), win, cx));
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Remote);
        assert!(handle_key_down(ws, &key_event("escape"), win, cx));
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Choice);
        // Escape collapses "Other ways" and clamps focus back to the toggle.
        assert!(handle_key_down(ws, &key_event("escape"), win, cx));
        assert!(!ws.first_run.other_ways);
        assert_eq!(ws.first_run.choice_focus_idx, 1);
        // OneTimeInstall Escape still returns to Choice when entered via click_local_card.
        ws.first_run.local_state = LocalInstallState::default();
        click_local_card(ws, win, cx);
        assert_eq!(ws.first_run.screen(), FirstRunScreen::OneTimeInstall);
        assert!(handle_key_down(ws, &key_event("escape"), win, cx));
        assert_eq!(ws.first_run.screen(), FirstRunScreen::Choice);
    });
}

#[path = "first_run_connect_tests.rs"]
mod connect;
#[path = "first_run_edge_tests.rs"]
mod edge;
#[path = "first_run_light_welcome_tests.rs"]
mod light_welcome_tests;
