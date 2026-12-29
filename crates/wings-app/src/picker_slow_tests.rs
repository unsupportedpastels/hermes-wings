//! What the model menu offers while Hermes is slow: the last list of the same agent, never an
//! empty menu, and never the list of another agent, machine or account.
use super::super::sync_picker_lifecycle;
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction as CA, ComposerMenu};
use wings_protocol::api::{Command, Connection, Event};

const TIMED_OUT: &str = "Gateway request timed out; outcome unknown";

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
    rx: UnboundedReceiver<Command>,
}

fn list() -> Value {
    json!({"model": "a1", "provider": "acme", "providers": [
        {"slug": "acme", "name": "Acme", "models": ["a1", "a2"]},
        {"slug": "zeta", "name": "Zeta", "models": ["z1"]}]})
}

fn account(url: &str) -> Connection {
    Connection {
        url: url.into(),
        profile: "default".into(),
        ..Default::default()
    }
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let opts = RuntimeOptions::default();
        let (tx, rx) = unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.connect(account("wss://one.example.test/api/ws"));
            client.event(Event::Connecting(String::new()));
            client.event(Event::Connected);
            cx.set_global(ProtocolClientGlobal(client));
        });
        let base = LoadedWorkspace::empty(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx)
        });
        let v = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self { win, v, rx };
        rig.sync();
        rig
    }

    fn client<R>(&mut self, act: impl FnOnce(&mut Client) -> R) -> R {
        self.v
            .update(|_, cx| cx.update_global::<ProtocolClientGlobal, _>(|g, _| act(&mut g.0)))
    }

    fn sync(&mut self) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                ws.project_client_now(cx);
                ws.sync_from_client(w, cx);
                sync_picker_lifecycle(ws, cx);
                ws.project_client_now(cx);
                cx.notify();
            })
            .unwrap();
        self.v.run_until_parked();
    }

    /// The reads of the model list sent since the last call.
    fn reads(&mut self) -> Vec<(u64, Value)> {
        let sent = std::iter::from_fn(|| self.rx.try_recv().ok());
        sent.filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params }
                if method == "model.options" && params["picker_usage"] != true =>
            {
                Some((id, params))
            }
            _ => None,
        })
        .collect()
    }

    fn answer(&mut self, id: u64, result: Result<Value, &str>) {
        let result = result.map_err(str::to_owned);
        self.client(|c| c.event(Event::Result { id, result }));
        self.sync();
    }

    /// The list is known, as after an ordinary start.
    fn known(&mut self) {
        self.client(|c| c.load_models());
        let (id, _) = self.reads().pop().expect("a read of the list");
        self.answer(id, Ok(list()));
        self.client(|c| c.new_tab());
        self.sync();
        self.reads();
    }

    fn act(&mut self, action: CA) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                ws.handle_composer_action_in(action, w, cx);
            })
            .unwrap();
        self.sync();
    }

    fn toggle(&mut self) {
        self.act(CA::ToggleMenu(ComposerMenu::Model));
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.v.refresh().unwrap();
        self.v.run_until_parked();
        self.v.debug_bounds(selector).is_some()
    }

    fn rows(&mut self) -> usize {
        [
            "composer-model-chevron-0",
            "composer-model-chevron-1",
            "composer-model-chevron-2",
        ]
        .into_iter()
        .filter(|row| self.shows(row))
        .count()
    }
}

/// Everything a menu with rows must still offer while the list may be old.
fn assert_usable(r: &mut Rig, path: &str) {
    assert_eq!(r.rows(), 3, "{path}: the rows");
    assert!(!r.shows("composer-model-error"), "{path}: no error row");
    assert!(r.shows("composer-model-outdated"), "{path}: the quiet line");
}

#[gpui::test]
fn refresh_without_an_answer_keeps_the_rows(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.known();
    r.toggle();
    assert_eq!(r.rows(), 3, "the list before");
    assert!(!r.shows("composer-model-outdated"));
    r.act(CA::RefreshModels);
    let (id, params) = r.reads().pop().expect("a read");
    assert_eq!(params["refresh"], true);
    assert_eq!(r.rows(), 3, "while it is read");
    r.answer(id, Err(TIMED_OUT));
    assert_usable(&mut r, "refresh");
    // The answer comes after all.
    r.answer(id, Ok(list()));
    assert_eq!(r.rows(), 3);
    assert!(!r.shows("composer-model-outdated"));
}

#[gpui::test]
fn another_chat_of_the_same_agent_keeps_the_rows(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.known();
    r.client(|c| {
        c.new_tab();
        c.load_models();
    });
    let (id, _) = r.reads().pop().expect("a read");
    r.answer(id, Err(TIMED_OUT));
    r.toggle();
    assert_usable(&mut r, "another chat");
}

#[gpui::test]
fn a_new_line_with_a_failing_gateway_keeps_the_rows(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.known();
    r.client(|c| {
        c.event(Event::Disconnected(
            "Gateway network connection interrupted".into(),
        ));
        c.reconnect();
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        c.load_models();
    });
    r.sync();
    let (id, _) = r.reads().pop().expect("a read");
    r.answer(id, Err("Internal error"));
    r.toggle();
    assert_usable(&mut r, "a new line");
}

#[gpui::test]
fn opening_after_a_failure_asks_again_once(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.known();
    r.client(|c| c.load_models());
    let (id, _) = r.reads().pop().expect("a read");
    r.answer(id, Err("Internal error"));
    r.toggle();
    let sent = r.reads();
    assert_eq!(sent.len(), 1, "opening asks again: {sent:?}");
    // The gateway is slow: opening again and again waits for the same answer.
    r.answer(sent[0].0, Err(TIMED_OUT));
    for _ in 0..6 {
        r.toggle();
    }
    assert!(r.reads().is_empty());
    r.answer(sent[0].0, Ok(list()));
    r.toggle();
    r.toggle();
    assert!(r.reads().is_empty(), "nothing is wrong any more");
}

#[gpui::test]
fn without_any_list_the_menu_says_so_plainly_and_can_be_tried_again(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.reads();
    r.client(|c| {
        c.load_models_refresh(true);
    });
    let (id, _) = r.reads().pop().expect("a read");
    r.toggle();
    assert!(r.shows("composer-model-loading"));
    r.answer(id, Err(TIMED_OUT));
    assert!(!r.shows("composer-model-loading") && r.shows("composer-model-error"));
    let said = r
        .win
        .read_with(&r.v, |ws, _| {
            ws.workspace.composer.model_picker.error.clone()
        })
        .unwrap();
    assert_eq!(
        said.as_deref(),
        Some("Hermes is taking too long to send the model list.")
    );
    let button = r.v.debug_bounds("composer-model-retry").expect("Try again");
    r.v.simulate_click(button.center(), gpui::Modifiers::default());
    r.sync();
    let sent = r.reads();
    assert_eq!(sent.len(), 1);
    assert_ne!(
        sent[0].1["refresh"], true,
        "a slow gateway is not told to forget what it has"
    );
    assert!(r.shows("composer-model-loading"));
    // The first answer is as good as the second.
    r.answer(id, Ok(list()));
    assert_eq!(r.rows(), 3);
}

#[gpui::test]
fn a_model_from_the_kept_list_is_sent_with_its_provider_and_a_refusal_is_shown(
    cx: &mut TestAppContext,
) {
    let mut r = Rig::new(cx);
    r.known();
    r.client(|c| {
        c.open_session_in_place("s1");
    });
    r.sync();
    let sent = std::iter::from_fn(|| r.rx.try_recv().ok()).find_map(|cmd| match cmd {
        Command::Rpc { id, method, .. } if method == "session.resume" => Some(id),
        _ => None,
    });
    let chat = json!({"session_id": "s1", "stored_session_id": "s1", "subscription_id": "sub",
        "messages": [], "message_count": 0, "running": false, "replay_epoch": "e",
        "last_sequence": 1, "revision": 1, "execution_generation": 1,
        "info": {"model": "a1", "provider": "acme"}});
    r.answer(sent.expect("the chat is opened"), Ok(chat));
    r.reads();
    r.client(|c| c.load_models());
    let (id, _) = r.reads().pop().expect("a read");
    r.answer(id, Err(TIMED_OUT));
    r.toggle();
    assert_usable(&mut r, "before the pick");
    let row = r.v.debug_bounds("composer-model-chevron-2").unwrap();
    let mut at = row.center();
    at.x -= gpui::px(120.0);
    r.v.simulate_click(at, gpui::Modifiers::default());
    r.sync();
    let pick = std::iter::from_fn(|| r.rx.try_recv().ok()).find_map(|cmd| match cmd {
        Command::Rpc { id, method, params } if params["operation"] == "model" => {
            Some((id, method, params))
        }
        _ => None,
    });
    let (id, method, params) = pick.expect("the pick is sent");
    assert_eq!(
        (method.as_str(), &params["session_id"]),
        ("session.mutate", &json!("s1"))
    );
    let sent = params.to_string();
    assert!(
        sent.contains("\"z1\"") && sent.contains("\"zeta\""),
        "{sent}"
    );
    r.answer(id, Err("4001: model not available"));
    let said = r.client(|c| c.error.clone());
    assert!(said.contains("Could not change the model"), "{said}");
    let shown = r
        .win
        .read_with(&r.v, |ws, _| ws.workspace.transcript.error_banner.clone())
        .unwrap();
    assert!(shown.is_some_and(|s| s.contains("model not available")));
}
