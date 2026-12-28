//! Connecting from the first-run form: one press checks, saves and opens, and an answer never
//! counts for a form it was not asked for.

use super::*;
use crate::live_client::refetch_tests::harness::MockGateway;
use gpui::{EntityInputHandler, TestAppContext};
use wings_protocol::remote_probe::probe_remote_auth;

const URL: &str = "https://gateway.example.test";
const TOKEN: &str = "tok-syn-9";
const EXPIRED: &str = "Your sign-in expired or was declined. Sign in again.";
type Win = gpui::WindowHandle<WingsWorkspace>;

struct Form {
    w: Win,
    rx: WireRx,
    dir: PathBuf,
    kc: Arc<RecordingKeychain>,
}

impl Drop for Form {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Form {
    fn open(backend: Arc<dyn FirstRunBackend>, tag: &str, cx: &mut TestAppContext) -> Self {
        let dir = fresh_dir(tag);
        let kc = Arc::new(RecordingKeychain::default());
        let paths = PersistPaths::in_dir(&dir, Some(kc.clone()));
        let (w, rx) = setup_ws(RuntimeOptions::default(), cx);
        cx.run_until_parked();
        w.update(cx, |ws, win, cx| {
            win.activate_window();
            ws.first_run.backend = backend;
            ws.first_run.persist_override = Some(paths);
            open_remote(ws, win, cx);
        })
        .unwrap();
        Self { w, rx, dir, kc }
    }

    /// Types over what is there, the way the keyboard does.
    fn enter(&self, url: &str, token: &str, cx: &mut TestAppContext) {
        self.w
            .update(cx, |ws, win, cx| {
                let st = &ws.first_run;
                for (field, text) in [(&st.url_input, url), (&st.token_input, token)] {
                    field.update(cx, |i, cx| {
                        if i.text() != text {
                            i.select_all();
                            i.replace_text_in_range(None, text, win, cx);
                        }
                    });
                }
            })
            .unwrap();
    }

    /// The pause after typing, which finds out how to sign in.
    fn pause(cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(Duration::from_millis(550));
        cx.run_until_parked();
    }

    /// One press, without waiting for what it starts.
    fn press(&self, cx: &mut TestAppContext) {
        self.w.update(cx, submit).unwrap();
    }

    fn state<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&FirstRunState) -> R) -> R {
        read_ws(self.w, cx, |ws, _| f(&ws.first_run))
    }

    fn error(&self, cx: &mut TestAppContext) -> String {
        self.state(cx, |st| st.error.clone().unwrap_or_default())
    }

    fn texts(&self, cx: &mut TestAppContext) -> (String, String) {
        read_ws(self.w, cx, |ws, cx| {
            let st = &ws.first_run;
            (st.current_url(cx), st.current_token(cx))
        })
    }

    /// What the next launch would open.
    fn saved(&self) -> Option<Connection> {
        let paths = PersistPaths::in_dir(&self.dir, None);
        let store = CredentialStore::with_keychain(self.dir.clone(), self.kc.clone());
        match resolve_startup_config(
            &store,
            Some(&paths.last_path),
            Some(&paths.conn_dir),
            Some(&paths.setup_mode_path),
        ) {
            StartupConfig::ConfiguredRemote { conn, .. } => conn,
            _ => None,
        }
    }

    fn assert_opened(&mut self, cx: &mut TestAppContext) -> Connection {
        cx.run_until_parked();
        assert_eq!(self.error(cx), "");
        assert!(!self.state(cx, |st| st.is_open()));
        let mut dials = drain_connects(&mut self.rx);
        assert_eq!(dials.len(), 1);
        dials.remove(0)
    }

    fn assert_untouched(&mut self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        assert!(self.state(cx, |st| st.is_open() && !st.busy()));
        assert!(drain_connects(&mut self.rx).is_empty());
        assert!(self.saved().is_none());
    }
}

fn calls(count: &AtomicUsize) -> usize {
    count.load(Ordering::SeqCst)
}

fn browser_backend() -> Arc<FakeBackend> {
    let backend = FakeBackend::default();
    *backend.probe.lock().unwrap() = ProbeResult {
        base_url: URL.into(),
        reachable: true,
        auth_mode: DetectedAuth::OAuth,
        providers: vec![AuthProvider {
            name: "nous".into(),
            display_name: "Nous".into(),
            supports_password: false,
        }],
        ..ProbeResult::default()
    };
    *backend.sign_in.lock().unwrap() = Ok(Connection {
        url: URL.into(),
        token: "oauth-syn-1".into(),
        oauth: true,
        profile: "default".into(),
    });
    Arc::new(backend)
}

#[gpui::test]
fn coming_back_from_the_browser_opens_the_workspace(cx: &mut TestAppContext) {
    let backend = browser_backend();
    let mut form = Form::open(backend.clone(), "oauth", cx);
    form.enter(URL, "", cx);
    Form::pause(cx);
    assert_eq!(calls(&backend.sign_in_calls), 0);
    let label = form.state(cx, view::remote_view::main_label);
    assert_eq!(label.as_ref(), "Sign in with Nous");
    // The only press of the whole flow.
    form.press(cx);
    let conn = form.assert_opened(cx);
    assert!(conn.oauth && conn.token == "oauth-syn-1" && conn.url == URL);
    let given = (URL.to_owned(), true, "oauth-syn-1".to_owned());
    assert_eq!(*backend.tested.lock().unwrap(), [given]);
    assert!(form.saved().is_some_and(|c| c.oauth));
}

#[gpui::test]
fn a_press_before_the_pause_finds_the_sign_in_and_goes_on(cx: &mut TestAppContext) {
    let backend = browser_backend();
    let mut form = Form::open(backend.clone(), "early", cx);
    form.enter(URL, "", cx);
    form.press(cx);
    form.assert_opened(cx);
    Form::pause(cx);
    assert_eq!(calls(&backend.probe_calls), 1);
    assert_eq!(calls(&backend.sign_in_calls), 1);
}

#[gpui::test]
fn one_press_checks_saves_and_opens_with_a_token(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::default());
    let mut form = Form::open(backend.clone(), "token", cx);
    form.enter(URL, "", cx);
    form.press(cx);
    cx.run_until_parked();
    // The machine wants a token: the form asks for it and nothing was checked.
    assert_eq!(form.error(cx), copy::TOKEN_NEEDED);
    assert_eq!(calls(&backend.test_calls), 0);
    form.enter(URL, TOKEN, cx);
    Form::pause(cx);
    form.press(cx);
    let conn = form.assert_opened(cx);
    assert_eq!((conn.url.as_str(), conn.token.as_str()), (URL, TOKEN));
    assert_eq!(form.saved().unwrap().token, TOKEN);
    // Disconnecting later never brings the chooser back.
    form.w
        .update(cx, |ws, _, cx| {
            ws.connection_mode = ConnectionMode::Disconnected;
            assert!(!should_show_chooser(ws, cx));
        })
        .unwrap();
}

#[gpui::test]
fn a_wrong_token_says_so_and_the_same_button_tries_again(cx: &mut TestAppContext) {
    let refused = "Authentication failed. Check your sign-in or session token.";
    let backend = Arc::new(FakeBackend::default());
    *backend.test.lock().unwrap() = Err(refused.into());
    let mut form = Form::open(backend.clone(), "wrong", cx);
    form.enter(URL, TOKEN, cx);
    Form::pause(cx);
    form.press(cx);
    form.assert_untouched(cx);
    assert_eq!(form.error(cx), refused);
    assert_eq!(form.texts(cx), (URL.to_owned(), TOKEN.to_owned()));
    *backend.test.lock().unwrap() = Ok(passed());
    form.press(cx);
    form.assert_opened(cx);
}

#[gpui::test]
fn an_unreachable_machine_keeps_the_form_and_can_be_tried_again(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::default());
    let answers = backend.probe.lock().unwrap().clone();
    *backend.probe.lock().unwrap() = ProbeResult {
        error: Some("Could not reach the gateway.".into()),
        ..ProbeResult::default()
    };
    let mut form = Form::open(backend.clone(), "down", cx);
    form.enter(URL, TOKEN, cx);
    Form::pause(cx);
    form.press(cx);
    form.assert_untouched(cx);
    assert_eq!(form.error(cx), "Could not reach the gateway.");
    assert_eq!(form.texts(cx), (URL.to_owned(), TOKEN.to_owned()));
    // The token never went to a machine that did not answer.
    assert_eq!(calls(&backend.test_calls), 0);
    *backend.probe.lock().unwrap() = answers;
    form.press(cx);
    form.assert_opened(cx);
}

#[gpui::test]
fn an_expired_ticket_offers_the_sign_in_again(cx: &mut TestAppContext) {
    let backend = browser_backend();
    *backend.test.lock().unwrap() = Err(EXPIRED.into());
    let mut form = Form::open(backend.clone(), "expired", cx);
    form.enter(URL, "", cx);
    form.press(cx);
    form.assert_untouched(cx);
    assert_eq!(form.error(cx), EXPIRED);
    let label = form.state(cx, view::remote_view::main_label);
    assert_eq!(label.as_ref(), "Sign in with Nous");
    *backend.test.lock().unwrap() = Ok(passed());
    form.press(cx);
    form.assert_opened(cx);
    assert_eq!(calls(&backend.sign_in_calls), 2);

    // Any other failure keeps the sign-in: only the check runs again.
    let backend = browser_backend();
    *backend.test.lock().unwrap() = Err("WebSocket blocked".into());
    let mut form = Form::open(backend.clone(), "blocked", cx);
    form.enter(URL, "", cx);
    form.press(cx);
    form.assert_untouched(cx);
    *backend.test.lock().unwrap() = Ok(passed());
    form.press(cx);
    form.assert_opened(cx);
    assert_eq!(calls(&backend.sign_in_calls), 1);
}

#[gpui::test]
fn a_late_answer_never_counts_for_a_changed_form(cx: &mut TestAppContext) {
    type Change = fn(&Form, &mut TestAppContext);
    let changes: [(&str, Change); 4] = [
        ("address", |f, cx| {
            f.enter("https://other.example.test", TOKEN, cx);
        }),
        ("token", |f, cx| f.enter(URL, "tok-syn-other", cx)),
        ("cancel", |f, cx| f.w.update(cx, cancel).unwrap()),
        ("back", |f, cx| f.w.update(cx, go_back).unwrap()),
    ];
    for (name, change) in changes {
        // With a token the check is running; with a browser the sign-in is.
        for backend in [Arc::new(FakeBackend::default()), browser_backend()] {
            let browser = backend.sign_in.lock().unwrap().is_ok();
            if browser && name == "token" {
                continue; // The field is not on that form.
            }
            let mut form = Form::open(backend.clone(), "late", cx);
            form.enter(URL, TOKEN, cx);
            Form::pause(cx);
            form.press(cx);
            assert!(form.state(cx, |st| st.busy()), "{name}");
            change(&form, cx);
            form.assert_untouched(cx);
            assert_eq!(form.error(cx), "", "{name}");
        }
    }
}

#[gpui::test]
fn a_connection_made_elsewhere_outlives_a_running_check(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::default());
    let mut form = Form::open(backend.clone(), "elsewhere", cx);
    form.enter(URL, TOKEN, cx);
    Form::pause(cx);
    form.press(cx);
    let other = "https://other.example.test";
    form.w
        .update(cx, |ws, win, cx| {
            let conn = Connection {
                url: other.into(),
                token: "tok-syn-other".into(),
                ..Connection::default()
            };
            ws.connect_connection(conn, win, cx);
        })
        .unwrap();
    assert_eq!(form.assert_opened(cx).url, other);
}

#[gpui::test]
fn enter_plus_double_click_connects_once(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::default());
    let mut form = Form::open(backend.clone(), "double", cx);
    form.enter(URL, TOKEN, cx);
    Form::pause(cx);
    let mut vcx = gpui::VisualTestContext::from_window(form.w.into(), cx);
    // No step of its own and no second main button.
    assert!(vcx.debug_bounds("first-run-test").is_none());
    assert!(vcx.debug_bounds("first-run-apply").is_none());
    let at = vcx.debug_bounds("first-run-connect").unwrap().center();
    // A real click first: it reaches the button's handler.
    *backend.test.lock().unwrap() = Err("no".into());
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(calls(&backend.test_calls), 1);
    *backend.test.lock().unwrap() = Ok(passed());
    form.w
        .update(cx, |ws, win, cx| {
            for _ in 0..3 {
                submit(ws, win, cx);
            }
        })
        .unwrap();
    assert_eq!(
        form.state(cx, view::remote_view::main_label).as_ref(),
        copy::CHECKING
    );
    form.assert_opened(cx);
    assert_eq!(calls(&backend.test_calls), 2);
    form.press(cx);
    cx.run_until_parked();
    assert!(drain_connects(&mut form.rx).is_empty());
}

#[gpui::test]
fn typing_asks_once_after_a_pause_and_sends_no_token(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::default());
    let mut form = Form::open(backend.clone(), "typing", cx);
    for end in 9..=URL.len() {
        form.enter(&URL[..end], TOKEN, cx);
        cx.run_until_parked();
    }
    assert_eq!(calls(&backend.probe_calls), 0);
    Form::pause(cx);
    assert_eq!(calls(&backend.probe_calls), 1);
    assert_eq!(calls(&backend.test_calls), 0);
    form.assert_untouched(cx);
}

#[gpui::test]
fn ssh_checks_saves_and_opens_with_one_press(cx: &mut TestAppContext) {
    let refused = "SSH authentication failed.";
    let backend = Arc::new(FakeBackend::default());
    *backend.ssh.lock().unwrap() = Err(refused.into());
    let mut form = Form::open(backend.clone(), "ssh", cx);
    let typed = "ssh://demo@box.example.test:2222";
    form.enter(typed, "", cx);
    Form::pause(cx);
    assert_eq!(calls(&backend.probe_calls), 0);
    form.press(cx);
    form.assert_untouched(cx);
    assert_eq!(form.error(cx), refused);
    assert_eq!(form.texts(cx).0, typed);

    // Left while it runs: the answer is dropped.
    *backend.ssh.lock().unwrap() = Ok(());
    form.press(cx);
    form.w.update(cx, cancel).unwrap();
    form.assert_untouched(cx);

    form.press(cx);
    form.press(cx);
    let conn = form.assert_opened(cx);
    assert_eq!(calls(&backend.ssh_calls), 3);
    let machine = wings_protocol::ssh_remote::machine_at(&conn.url);
    assert_eq!(machine.unwrap().1, "box.example.test");
    // The next launch opens the same machine.
    assert_eq!(form.saved().unwrap().url, conn.url);
    let mut store = ConnectionStore::with_dir(form.dir.clone());
    let id = store.primary_id();
    let ext = store.extras_for(&id);
    assert_eq!(
        (ext.ssh_user.as_deref(), ext.ssh_port),
        (Some("demo"), Some(2222))
    );
}

#[gpui::test]
fn a_bad_ssh_address_is_named_before_anything_runs(cx: &mut TestAppContext) {
    let backend = Arc::new(FakeBackend::default());
    let mut form = Form::open(backend.clone(), "sshbad", cx);
    for typed in ["ssh://demo@", "ssh -oProxyCommand=x box", "demo@box:0"] {
        form.enter(typed, "", cx);
        form.press(cx);
        form.assert_untouched(cx);
        assert_ne!(form.error(cx), "", "{typed}");
    }
    assert_eq!(calls(&backend.ssh_calls), 0);
    assert_eq!(ssh::address(" SSH://demo@box/ "), Some("demo@box"));
    for web in [URL, "https://demo@box", "localhost:9119", "box/demo@x"] {
        assert_eq!(ssh::address(web), None, "{web}");
    }
}

#[gpui::test]
fn the_mock_gateway_takes_its_token_and_refuses_another(cx: &mut TestAppContext) {
    let gateway = MockGateway::spawn_with(4, 1);
    let url = format!("http://127.0.0.1:{}", gateway.port);
    assert!(probe_remote_auth(&url, &[]).reachable);
    let mut form = Form::open(Arc::new(RealFirstRunBackend), "mock", cx);
    form.enter(&url, "tok-syn-wrong", cx);
    form.press(cx);
    form.assert_untouched(cx);
    assert!(form.error(cx).starts_with("Authentication failed."));
    form.enter(&url, &gateway.token, cx);
    form.press(cx);
    let conn = form.assert_opened(cx);
    assert_eq!((conn.url, conn.token), (url, gateway.token.clone()));

    // Nobody listens there any more.
    let gone = format!("http://127.0.0.1:{}", gateway.port);
    drop(gateway);
    let mut form = Form::open(Arc::new(RealFirstRunBackend), "gone", cx);
    form.enter(&gone, TOKEN, cx);
    form.press(cx);
    form.assert_untouched(cx);
    assert_eq!(form.error(cx), "Could not reach the gateway.");
}
