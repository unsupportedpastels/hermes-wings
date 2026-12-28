//! What the model menu says about a login whose usage is read only when the menu opens, for each
//! way the gateway answers: without a chat, for a chat with a running agent, and for a chat whose
//! agent was unloaded. The rig answers `model.options` by the gateway's own rules.
use super::super::sync_picker_lifecycle;
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::{ComposerAction as CA, ComposerMenu};
use wings_i18n::generated::strings::SHELL_MODEL_MENU_USAGE_UNAVAILABLE as UNAVAILABLE;
use wings_protocol::api::{Command, Connection, Event};

const ULTRA: &str = "ultra";
const SHOWN: &str = "85.7% remaining";

/// The gateway: which chats have a running agent, on which login.
struct Rig {
    win: WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
    rx: UnboundedReceiver<Command>,
    /// The model login each chat was set to.
    chats: HashMap<&'static str, &'static str>,
    loaded: HashMap<&'static str, &'static str>,
    used: f64,
    fails: bool,
    /// The usage reads, by the chat they named.
    asked: Vec<String>,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let opts = RuntimeOptions::default();
        let (tx, rx) = unbounded_channel();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            let mut client = Client::new(tx);
            client.connect(Connection {
                url: "wss://example.invalid/api/ws".into(),
                profile: "default".into(),
                ..Default::default()
            });
            client.phase = Phase::Online;
            client.load_models();
            cx.set_global(ProtocolClientGlobal(client));
        });
        let base = LoadedWorkspace::empty(None);
        let win = cx.add_window(|_, cx| {
            WingsWorkspace::from_loaded(base, ConnectionMode::Connected, opts, cx)
        });
        let v = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self {
            win,
            v,
            rx,
            chats: HashMap::from([("plain", "acme"), ("own", ULTRA), ("other", "acme")]),
            loaded: HashMap::new(),
            used: 14.3,
            fails: false,
            asked: Vec::new(),
        };
        rig.serve();
        rig
    }

    fn client<R>(&mut self, act: impl FnOnce(&mut Client) -> R) -> R {
        self.v
            .update(|_, cx| cx.update_global::<ProtocolClientGlobal, _>(|g, _| act(&mut g.0)))
    }

    /// `inventory.py`: a chat without a proven route takes the usage off its own row, and off
    /// every row if its agent is not running.
    fn list(&self, sid: Option<&str>) -> Value {
        let ultra = json!({"on_demand": true, "display_mode": "persistent"});
        let mut rows = vec![
            json!({"slug": "acme", "name": "Acme", "models": ["a1", "a2"]}),
            json!({"slug": ULTRA, "name": "Ultra plan", "models": ["u1"], "usage": ultra}),
        ];
        let route = sid.map(|sid| self.loaded.get(sid).copied().unwrap_or_default());
        for row in &mut rows {
            if route.is_some_and(|r| r.is_empty() || row["slug"] == r) {
                row.as_object_mut().unwrap().remove("usage");
            }
        }
        json!({"model": "a1", "provider": "acme", "providers": rows})
    }

    /// `model_picker_usage.py`: every login but the chat's own, and none if that is not known.
    fn usage(&self, sid: Option<&str>) -> Value {
        let route = sid.map(|sid| self.loaded.get(sid).copied().unwrap_or_default());
        if route.is_some_and(|r| r.is_empty() || r == ULTRA) {
            return json!({"providers": []});
        }
        let window = json!([{"label": "Month", "used_percent": self.used}]);
        json!({"providers": [{"slug": ULTRA, "name": "Ultra plan", "models": [],
            "usage": {"on_demand": true, "display_mode": "persistent", "unavailable": false,
                "windows": window}}]})
    }

    fn answer(&mut self, method: &str, params: &Value) -> Option<Result<Value, String>> {
        let sid = params["session_id"].as_str();
        Some(Ok(match method {
            "model.options" if params["picker_usage"] == true => {
                self.asked.push(sid.unwrap_or("-").to_owned());
                if self.fails {
                    return Some(Err("timed out".into()));
                }
                self.usage(sid)
            }
            "model.options" => self.list(sid),
            "session.resume" => {
                let sid = sid?;
                json!({"session_id": sid, "stored_session_id": sid,
                    "subscription_id": format!("sub-{sid}"), "messages": [], "message_count": 0,
                    "running": false, "replay_epoch": "e", "last_sequence": 1, "revision": 1,
                    "execution_generation": 1,
                    "info": {"model": "a1", "provider": self.chats[sid]}})
            }
            _ => return None,
        }))
    }

    fn sync(&mut self) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                ws.project_client_now(cx);
                ws.sync_from_client(w, cx);
                sync_picker_lifecycle(ws, cx);
                ws.project_client_now(cx);
            })
            .unwrap();
        self.v.run_until_parked();
    }

    /// Takes the requests that wait, without an answer.
    fn requests(&mut self) -> Vec<(u64, String, Value)> {
        let sent = std::iter::from_fn(|| self.rx.try_recv().ok());
        sent.filter_map(|cmd| match cmd {
            Command::Rpc { id, method, params } => Some((id, method, params)),
            _ => None,
        })
        .collect()
    }

    /// Answers until the app asks nothing more.
    fn serve(&mut self) {
        self.sync();
        for _ in 0..20 {
            let sent = self.requests();
            if sent.is_empty() {
                return;
            }
            for (id, method, params) in sent {
                if let Some(result) = self.answer(&method, &params) {
                    self.client(|c| c.event(Event::Result { id, result }));
                }
            }
            self.sync();
        }
        panic!("the app keeps asking");
    }

    fn open_chat(&mut self, sid: &str) {
        self.client(|c| c.open_session_in_place(sid));
        self.serve();
        assert_eq!(self.client(|c| c.chat.id.clone()), sid);
    }

    fn toggle(&mut self) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                let toggle = CA::ToggleMenu(ComposerMenu::Model);
                ws.handle_composer_action_in(toggle, w, cx);
            })
            .unwrap();
        self.sync();
    }

    /// Opens the menu and returns what it says at the login once all answers are there.
    fn menu(&mut self) -> Option<String> {
        self.asked.clear();
        self.toggle();
        assert_eq!(self.label(), None, "nothing is known before the answer");
        self.serve();
        self.label()
    }

    fn label(&mut self) -> Option<String> {
        self.win
            .update(&mut self.v, |ws, _, _| {
                let picker = &ws.workspace.composer.model_picker;
                picker.provider_chips.get(ULTRA).map(|c| c.label.clone())
            })
            .unwrap()
    }

    fn wait(&mut self, time: Duration) {
        self.v.executor().advance_clock(time);
        self.v.run_until_parked();
    }
}

#[gpui::test]
fn picker_usage_of_an_idle_chat_is_shown_with_one_more_read(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    // The list came when the window connected, without a chat.
    r.open_chat("plain");
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    assert_eq!(r.asked, ["plain", "-"]);
    r.wait(Duration::from_secs(120));
    r.serve();
    assert_eq!(r.asked.len(), 2, "an open menu does not ask again");
    r.toggle();
    r.wait(Duration::from_secs(120));
    r.serve();
    assert_eq!(r.asked.len(), 2, "a closed menu asks nothing");
}

#[gpui::test]
fn picker_usage_of_a_running_chat_takes_one_read(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.loaded.insert("plain", "acme");
    r.open_chat("plain");
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    assert_eq!(r.asked, ["plain"]);
    // The agent is unloaded while the chat stays open.
    r.toggle();
    r.loaded.clear();
    r.used = 40.0;
    assert_eq!(r.menu().as_deref(), Some("60.0% remaining"));
    assert_eq!(r.asked, ["plain", "-"]);
}

#[gpui::test]
fn picker_usage_without_a_chat_takes_one_read(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    assert_eq!(r.asked, ["-"]);
}

#[gpui::test]
fn picker_usage_of_the_chats_own_login_is_never_taken_from_the_profile(cx: &mut TestAppContext) {
    for running in [false, true] {
        let mut r = Rig::new(cx);
        if running {
            r.loaded.insert("own", ULTRA);
        }
        r.open_chat("own");
        assert_eq!(r.menu(), None, "running: {running}");
        assert_eq!(r.asked, ["own"], "running: {running}");
    }
}

#[gpui::test]
fn picker_usage_survives_a_list_kept_from_when_the_agent_ran(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.loaded.insert("plain", "acme");
    r.open_chat("plain");
    r.open_chat("other");
    // The general list lost the login of the first chat, so its kept list is used again.
    r.client(|c| c.model_catalog.retain(|p| p.slug != "acme"));
    r.loaded.clear();
    r.client(|c| c.open_session_in_place("plain"));
    r.serve();
    assert!(r.client(|c| c.has_on_demand_picker_usage()));
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
}

#[gpui::test]
fn picker_usage_survives_a_list_read_for_the_unloaded_chat(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.open_chat("plain");
    // Such a list carries no usage at any row.
    r.client(Client::load_models);
    r.serve();
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    // And the same while the menu is open.
    r.client(Client::load_models);
    r.serve();
    assert_eq!(r.label().as_deref(), Some(SHOWN));
}

#[gpui::test]
fn picker_usage_is_unavailable_only_while_the_last_read_failed(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.open_chat("plain");
    r.fails = true;
    assert_eq!(r.menu().as_deref(), Some(UNAVAILABLE));
    assert_eq!(r.asked, ["plain"], "a failed read is not repeated");
    r.toggle();
    r.fails = false;
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    // A second read that fails is a failed read too.
    r.toggle();
    r.toggle();
    let (id, ..) = r.requests().pop().unwrap();
    let empty = Ok(json!({"providers": []}));
    r.client(|c| c.event(Event::Result { id, result: empty }));
    r.sync();
    assert_eq!(r.label(), None);
    r.fails = true;
    r.serve();
    assert_eq!(r.label().as_deref(), Some(UNAVAILABLE));
}

#[gpui::test]
fn picker_usage_follows_the_chat_that_is_shown(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.loaded.insert("plain", "acme");
    r.open_chat("plain");
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    // The menu stays open while the window shows a chat that runs on this very login.
    r.open_chat("own");
    assert_eq!(r.label(), None, "that number is of the profile's login");
    r.open_chat("plain");
    assert_ne!(r.label().as_deref(), Some(UNAVAILABLE));
}

#[gpui::test]
fn picker_usage_ends_quietly_with_the_connection(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.open_chat("plain");
    r.toggle();
    let sent = r.requests();
    assert!(sent.iter().any(|(_, _, p)| p["picker_usage"] == true));
    r.client(|c| c.event(Event::Disconnected("gone".into())));
    r.sync();
    assert_eq!(r.label(), None);
}

#[gpui::test]
fn picker_usage_answers_leave_the_open_menu_as_it_is(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.open_chat("plain");
    r.toggle();
    let open = |r: &mut Rig| {
        r.win
            .update(&mut r.v, |ws, _, _| {
                let cp = &ws.workspace.composer;
                let rows: Vec<_> = cp.available_models.iter().map(|m| m.id.clone()).collect();
                (
                    cp.open_menu,
                    cp.model_cursor,
                    cp.model_picker.refreshing,
                    cp.model_picker.p2.open_submenu_key.clone(),
                    rows,
                )
            })
            .unwrap()
    };
    r.win
        .update(&mut r.v, |ws, w, cx| {
            use wings_composer::model::PickerAction as PA;
            ws.handle_composer_action_in(CA::Picker(PA::OpenActiveSubmenu), w, cx);
        })
        .unwrap();
    r.sync();
    let before = open(&mut r);
    // Where the headings and the models are, above and below the number.
    let places = |r: &mut Rig| {
        r.v.refresh().unwrap();
        r.v.run_until_parked();
        [
            "composer-provider-heading-0",
            "composer-provider-heading-1",
            "composer-model-star-0",
            "composer-model-star-1",
            "composer-model-star-2",
        ]
        .map(|name| r.v.debug_bounds(name).unwrap())
    };
    let placed = places(&mut r);
    r.serve();
    assert_eq!(r.label().as_deref(), Some(SHOWN));
    assert_eq!(open(&mut r), before);
    assert_eq!(places(&mut r), placed, "the list does not jump");
    assert!(r.v.debug_bounds("composer-provider-usage-1").is_some());
}

#[gpui::test]
fn picker_usage_past_its_reset_is_neither_shown_nor_called_unavailable(cx: &mut TestAppContext) {
    let mut r = Rig::new(cx);
    r.open_chat("plain");
    assert_eq!(r.menu().as_deref(), Some(SHOWN));
    r.client(|c| {
        let row = c.model_catalog.iter_mut().find(|p| p.slug == ULTRA);
        let usage = row.and_then(|p| p.usage.as_mut()).unwrap();
        usage.windows[0].resets_at = Some("2020-01-01T00:00:00Z".into());
    });
    r.sync();
    assert_eq!(r.label(), None);
}
