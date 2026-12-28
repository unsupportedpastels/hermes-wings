use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Event};
use wings_protocol::core::Client;
use wings_shell::model::NavDestination as D;

use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::direct_conn;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};

struct Rig {
    win: WindowHandle<Ws>,
    calls: UnboundedReceiver<Command>,
    /// Model reads without an answer yet.
    models: Vec<u64>,
    cx: VisualTestContext,
}

type Call = (u64, String, Value);

impl Rig {
    fn new(cx: &mut TestAppContext, path: Option<PathBuf>) -> Self {
        install_test_guards();
        let (tx, calls) = unbounded_channel();
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(ProviderSetup {
                path,
                ..ProviderSetup::default()
            });
            let mut client = Client::new(tx);
            client.connect(direct_conn("http://127.0.0.1:9".into(), "tok".into()));
            client.event(Event::Connecting(String::new()));
            client.event(Event::Connected);
            cx.set_global(Pcg(client));
        });
        let base = LoadedWorkspace::empty(None);
        let win = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
        let cx = VisualTestContext::from_window(win.into(), cx);
        cx.run_until_parked();
        let mut rig = Self {
            win,
            calls,
            models: Vec::new(),
            cx,
        };
        rig.redraw();
        rig
    }

    fn asked(&mut self) -> Vec<Call> {
        let mut asked = Vec::new();
        while let Ok(command) = self.calls.try_recv() {
            let Command::Rpc { id, method, params } = command else {
                continue;
            };
            if method == "model.options" {
                self.models.push(id);
            } else if method.starts_with("setup.") || method.starts_with("free_tier.") {
                asked.push((id, method.to_string(), params));
            }
        }
        asked
    }

    /// The model reads so far are over.
    fn finish_models(&mut self) {
        self.asked();
        let models = std::mem::take(&mut self.models);
        self.cx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                for id in models {
                    let result = Ok(json!({ "providers": [] }));
                    g.0.event(Event::Result { id, result });
                }
            });
        });
    }

    /// Answers the one question that is open, which has to be `method`.
    fn answer(&mut self, method: &str, result: Result<Value, String>) {
        let asked = self.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0].1, method);
        assert_eq!(asked[0].2["profile"], "default");
        let id = asked[0].0;
        self.cx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
        });
        self.redraw();
    }

    fn missing(&mut self) {
        self.answer("setup.status", Ok(json!({ "provider_configured": false })));
        self.answer("setup.runtime_check", Ok(json!({ "ok": false })));
    }

    fn redraw(&mut self) {
        self.wake(&[]);
        self.update(|_, _, cx| cx.notify());
    }

    /// What the pump does after an event.
    fn wake(&mut self, events: &[Value]) {
        let win = self.win;
        self.cx.cx.update(|cx| on_wake(events, false, &[win], cx));
        self.cx.run_until_parked();
    }

    fn phase(&mut self, events: Vec<Event>) {
        self.cx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| events.into_iter().for_each(|e| g.0.event(e)));
        });
        self.redraw();
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut Ws, &mut Window, &mut Context<Ws>) -> R) -> R {
        let out = self.win.update(&mut self.cx, f).unwrap();
        self.cx.run_until_parked();
        out
    }

    /// The event, through the pump every event takes.
    fn event(&mut self, kind: &str) {
        let params = json!({ "type": kind, "payload": {} });
        self.cx.update(|_, cx| {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.event(Event::Notification {
                    method: "event".into(),
                    params,
                });
            });
        });
        let take = |cx: &mut App| cx.global::<Pcg>().0.take_upstream_events();
        let events = self.cx.cx.update(take);
        assert_eq!(events.len(), 1, "{kind}");
        self.wake(&events);
    }

    fn nav(&mut self) -> D {
        self.update(|ws, _, _| ws.shell.active_nav)
    }
}

#[gpui::test]
fn a_new_hermes_opens_the_page_after_two_clear_answers(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    assert_eq!(rig.nav(), D::Chats);
    rig.answer("setup.status", Ok(json!({ "provider_configured": false })));
    assert_eq!(rig.nav(), D::Chats, "one answer is not enough");
    rig.answer("setup.runtime_check", Ok(json!({ "ok": false })));
    assert_eq!(rig.nav(), D::Onboarding);
    let script = rig.update(|ws, _, _| {
        ws.secondary
            .last_init_options()
            .map(|o| o.user_scripts.concat())
    });
    assert!(script.unwrap().contains("var SETUP_PAGE = \"open\""));

    // Leaving it counts as an answer: it does not come back by itself, and nothing is asked.
    rig.update(|ws, w, cx| ws.navigate_to(D::Chats, Instant::now(), w, cx));
    rig.redraw();
    assert_eq!(rig.nav(), D::Chats);
    assert!(rig.asked().is_empty());
}

#[gpui::test]
fn someone_with_a_provider_never_sees_it(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    rig.answer("setup.status", Ok(json!({ "provider_configured": true })));
    rig.answer("free_tier.status", Ok(json!({ "notice_pending": false })));
    (0..5).for_each(|_| rig.redraw());
    assert_eq!(rig.nav(), D::Chats);
    assert!(rig.asked().is_empty(), "drawing asks nothing");
    rig.update(|ws, w, cx| ws.navigate_to(D::Settings, Instant::now(), w, cx));
    let mode = rig.cx.update(|_, cx| page_mode(D::Settings, cx));
    assert_eq!(mode, SetupPage::Settled);
}

#[gpui::test]
fn a_question_without_a_clear_answer_opens_nothing(cx: &mut TestAppContext) {
    for (status, check) in [
        (Err("still starting".to_owned()), None),
        (Ok(json!({})), None),
        (
            Ok(json!({ "provider_configured": false })),
            Some(Err("permission denied".to_owned())),
        ),
        (
            Ok(json!({ "provider_configured": false })),
            Some(Ok(json!({ "ok": true }))),
        ),
        (
            Ok(json!({ "provider_configured": false })),
            Some(Ok(json!({ "ok": false, "error_code": LOCAL_MODEL_DOWN }))),
        ),
    ] {
        let mut rig = Rig::new(cx, None);
        rig.answer("setup.status", status);
        if let Some(check) = check {
            rig.answer("setup.runtime_check", check);
        }
        assert_eq!(rig.nav(), D::Chats);
        assert!(rig.asked().is_empty());
    }
    // Not connected: not even asked. Back again: once more.
    let mut rig = Rig::new(cx, None);
    rig.answer("setup.status", Err("still starting".to_owned()));
    rig.phase(vec![Event::Disconnected(
        "The proxy did not answer in time.".into(),
    )]);
    assert!(rig.asked().is_empty());
    rig.cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.phase = Phase::Connecting);
    });
    rig.phase(vec![Event::Connected]);
    assert!(rig.cx.update(|_, cx| online(cx)));
    rig.redraw();
    let asked = rig.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
}

#[gpui::test]
fn the_free_model_is_welcomed_once(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    rig.answer("setup.status", Ok(json!({ "provider_configured": true })));
    let free = json!({ "notice_pending": true, "available": true });
    rig.answer("free_tier.status", Ok(free));
    rig.answer(
        "setup.runtime_check",
        Ok(json!({ "ok": true, "free_tier_route": true })),
    );
    assert_eq!(rig.nav(), D::Onboarding);
}

#[gpui::test]
fn later_is_remembered_until_a_provider_is_there(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("wings-setup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("provider-setup.json");
    let mut rig = Rig::new(cx, Some(path.clone()));
    rig.missing();
    rig.update(|ws, w, cx| closed(ws, true, w, cx));
    assert_eq!(rig.nav(), D::Chats);
    assert!(rig.asked().is_empty());

    // The next start.
    let mut rig = Rig::new(cx, Some(path.clone()));
    rig.missing();
    assert_eq!(rig.nav(), D::Chats);
    let mode = rig.cx.update(|_, cx| page_mode(D::Settings, cx));
    assert_eq!(mode, SetupPage::Later);

    // A provider was connected in Settings: "later" is over.
    rig.event("setup.ready");
    rig.answer("setup.status", Ok(json!({ "provider_configured": true })));
    rig.answer("free_tier.status", Ok(json!({})));
    assert_eq!(device_flags::read_json(&path)["skipped"], false);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn finished_elsewhere(kind: &str, cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    rig.missing();
    assert_eq!(rig.nav(), D::Onboarding);
    rig.finish_models();
    rig.event(kind);
    let mut sent = Vec::new();
    while let Ok(Command::Rpc { id, method, .. }) = rig.calls.try_recv() {
        sent.push((id, method.to_string()));
    }
    let of = |name: &str| sent.iter().filter(|(_, m)| m == name).count();
    assert_eq!(
        (of("setup.status"), of("model.options")),
        (1, 1),
        "{sent:?}"
    );
    let id = sent.iter().find(|(_, m)| m == "setup.status").unwrap().0;
    rig.cx.update(|_, cx| {
        let result = Ok(json!({ "provider_configured": true }));
        cx.update_global::<Pcg, _>(|g, _| g.0.event(Event::Result { id, result }));
    });
    rig.redraw();
    rig.answer("free_tier.status", Ok(json!({})));
    assert_eq!(rig.nav(), D::Chats, "{kind}");
}

#[gpui::test]
fn a_finished_boot_closes_the_page_and_reads_the_models(cx: &mut TestAppContext) {
    finished_elsewhere("setup.ready", cx);
}

#[gpui::test]
fn setup_finished_on_another_device_closes_the_page_and_reads_the_models(cx: &mut TestAppContext) {
    finished_elsewhere("onboarding.ended", cx);
}

#[gpui::test]
fn a_hermes_that_had_a_provider_gets_a_second_look(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    rig.answer("setup.status", Ok(json!({ "provider_configured": true })));
    rig.answer("free_tier.status", Ok(json!({})));
    rig.update(|_, _, cx| look_again(cx));
    rig.missing();
    assert_eq!(rig.nav(), D::Chats, "it may still be reading its secrets");
    rig.cx.executor().advance_clock(SECOND_LOOK);
    rig.cx.run_until_parked();
    rig.missing();
    assert_eq!(rig.nav(), D::Onboarding);
}

#[gpui::test]
fn it_waits_while_another_page_is_open(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    rig.update(|ws, w, cx| ws.navigate_to(D::Settings, Instant::now(), w, cx));
    rig.missing();
    assert_eq!(rig.nav(), D::Settings);
    rig.update(|ws, w, cx| ws.navigate_to(D::Chats, Instant::now(), w, cx));
    rig.redraw();
    assert_eq!(rig.nav(), D::Onboarding);
}

#[gpui::test]
fn with_two_windows_in_the_background_one_asks(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, None);
    rig.answer("setup.status", Ok(json!({ "provider_configured": true })));
    rig.answer("free_tier.status", Ok(json!({})));
    let base = LoadedWorkspace::empty(None);
    let opts = RuntimeOptions::default();
    let other = cx.add_window(|_, cx| Ws::from_loaded(base, ConnectionMode::Connected, opts, cx));
    cx.run_until_parked();
    let windows = [rig.win, other];
    for window in windows {
        let active = window.update(cx, |_, window, _| window.is_window_active());
        assert!(!active.unwrap());
    }
    cx.update(|cx| on_wake(&[json!({ "type": "setup.ready" })], false, &windows, cx));
    cx.run_until_parked();
    let asked = rig.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
}
