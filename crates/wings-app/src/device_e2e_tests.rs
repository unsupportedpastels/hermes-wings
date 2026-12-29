//! From the gateway's request to the reply, through the real broker and the card the user clicks.
//! The gateway is a pair of channels, the settings and the one command stay in a scratch folder.
use super::*;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::live_client::live_pump::pump_once;
use crate::runtime::{Inbox, RuntimeHandle};
use crate::secret_prompt_modal::tests::click;
use crate::workspace::ConnectionMode;
use crate::{RuntimeOptions, install_test_guards};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_webview::embed::{PortalUpstream, UpstreamError};

const URL: &str = "https://gateway.invalid";

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct Gateway {
    events: mpsc::Sender<Event>,
    pub(crate) wire: UnboundedReceiver<Command>,
    device: String,
}

impl Gateway {
    fn ask(&self, id: &str, method: &str, mut params: Value) {
        params["device_id"] = json!(self.device);
        params["session_id"] = json!("s1");
        params["profile"] = json!("work");
        let (id, method) = (json!(id), method.to_owned());
        self.events
            .send(Event::Request { id, method, params })
            .unwrap();
    }

    pub(crate) fn reply(&mut self, wanted: &str) -> Option<Result<Value, String>> {
        while let Ok(command) = self.wire.try_recv() {
            match command {
                Command::Reply { id, result } if id == wanted => return Some(result),
                _ => {}
            }
        }
        None
    }
}

#[track_caller]
fn wait<T>(
    cx: &mut VisualTestContext,
    mut look: impl FnMut(&mut VisualTestContext) -> Option<T>,
) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        cx.update(|_, cx| pump_once(cx));
        cx.run_until_parked();
        if let Some(found) = look(cx) {
            return found;
        }
        assert!(Instant::now() < end, "nothing happened");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An agent that asked, and the window that shows its card.
pub(crate) struct Asked {
    pub(crate) win: WindowHandle<Ws>,
    pub(crate) cx: VisualTestContext,
    pub(crate) gateway: Gateway,
    dir: Scratch,
    wake: Box<dyn Fn()>,
}

impl Asked {
    /// Fails when anything said yes or no in the agent's place, or hid the card.
    #[track_caller]
    pub(crate) fn assert_open(&mut self, what: &str) {
        for _ in 0..20 {
            self.cx.update(|_, cx| pump_once(cx));
            std::thread::sleep(Duration::from_millis(5));
        }
        self.cx.run_until_parked();
        let answer = self.gateway.reply("srq-1");
        assert!(answer.is_none(), "{what} answered: {answer:?}");
        self.cx.update(|_, cx| {
            let view = &cx.global::<DeviceGlobal>().0;
            assert_eq!(view.asks.len(), 1, "{what}");
            assert!(view.answers.is_empty() && view.allowed.is_empty(), "{what}");
        });
    }
}

/// A connected window whose chat `s1` shows the card of `work`, drawn by the real broker.
pub(crate) fn asked(cx: &mut TestAppContext) -> Asked {
    install_test_guards();
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("wings-device-e2e-{}-{next}", std::process::id());
    let dir = Scratch(std::env::temp_dir().join(name));
    std::fs::create_dir_all(&dir.0).unwrap();
    let (wire_tx, wire) = unbounded_channel();
    let (events, incoming) = mpsc::channel();
    let signal = services::Signal::with_store(dir.0.join("user-device.json"));
    let wake = signal.waker();
    let (tx, rx, broker) = signal.wrap((wire_tx, incoming), || {});
    let (inbox, ready) = Inbox::from_channel(rx);
    let handle = RuntimeHandle::from_parts(tx, inbox, ready, broker);
    let opts = RuntimeOptions {
        fixture_mode: true,
        ..RuntimeOptions::default()
    };
    cx.update(|cx| {
        register_globals(cx, opts.clone(), Some(handle));
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.connect(Connection {
                url: URL.into(),
                token: "synthetic-key-1".into(),
                profile: "default".into(),
                ..Default::default()
            });
        });
    });
    let win = cx.add_window(|_, cx| {
        let loaded = LoadedWorkspace::empty(None);
        Ws::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let cx = &mut vcx;
    let mut gateway = Gateway {
        events,
        wire,
        device: String::new(),
    };
    for event in [
        Event::Connecting(String::new()),
        Event::Connected,
        Event::Notification {
            method: "native.capabilities".into(),
            params: json!({"device_bridge": true, "device_bridge_profiles": true}),
        },
    ] {
        gateway.events.send(event).unwrap();
        wake();
    }
    gateway.device = wait(cx, |_| {
        std::iter::from_fn(|| gateway.wire.try_recv().ok()).find_map(|command| match command {
            Command::Rpc { params, .. } => {
                params["device"]["device_id"].as_str().map(str::to_owned)
            }
            _ => None,
        })
    });
    cx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            // The chat the window already shows.
            let tab = &mut g.0.tabs[0];
            (tab.chat.id, tab.chat.stored) = ("s1".into(), "s1".into());
        });
    });

    gateway.ask("srq-1", "device.authorize", json!({"summary": "echo hi"}));
    wake();
    wait(cx, |cx| cx.debug_bounds("device-consent-card").map(|_| ()));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let wake = Box::new(wake);
    Asked {
        win,
        cx: vcx,
        gateway,
        dir,
        wake,
    }
}

#[gpui::test]
fn a_click_on_the_card_lets_the_agent_run_a_command_and_the_switch_ends_it(
    cx: &mut TestAppContext,
) {
    let Asked {
        win,
        mut cx,
        mut gateway,
        dir,
        wake,
    } = asked(cx);
    let cx = &mut cx;
    click(cx, "device-consent-allow");
    let quiet = |cx: &mut VisualTestContext, gateway: &mut Gateway| {
        for _ in 0..20 {
            cx.update(|_, cx| pump_once(cx));
            std::thread::sleep(Duration::from_millis(5));
        }
        gateway.reply("srq-1").is_none()
    };
    assert!(quiet(cx, &mut gateway), "a click at once says nothing");
    cx.executor().advance_clock(Duration::from_millis(500));
    click(cx, "device-consent-allow");
    let grant = wait(cx, |_| gateway.reply("srq-1")).unwrap()["grant"].clone();
    wait(cx, |cx| {
        cx.debug_bounds("device-consent-card")
            .is_none()
            .then_some(())
    });

    let cwd = dir.0.to_str().unwrap();
    let run = json!({"grant": grant, "exec_id": "e1", "command": "pwd", "cwd": cwd});
    gateway.ask("srq-2", "device.exec", run);
    wake();
    let result = wait(cx, |_| gateway.reply("srq-2")).unwrap();
    assert_eq!(result["exit_code"], 0);
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .contains("wings-device-e2e")
    );

    win.update(cx, |ws, window, cx| {
        crate::device_page::open(ws, "work", window, cx)
    })
    .unwrap();
    wait(cx, |cx| cx.debug_bounds("device-page-switch").map(|_| ()));
    click(cx, "device-page-switch");
    let off = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let view = &cx.global::<DeviceGlobal>().0;
            let mut answers = view.answers.values();
            answers
                .any(|mode| *mode == services::UserDeviceMode::Off)
                .then_some(())
        })
    };
    wait(cx, off);
    let run = json!({"grant": grant, "exec_id": "e2", "command": "true"});
    gateway.ask("srq-3", "device.exec", run);
    wake();
    assert!(wait(cx, |_| gateway.reply("srq-3")).is_err());
    cx.update(|_, cx| cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown()));
}

/// A broker with "work" allowed, on settings of its own.
fn broker(dir: &Scratch) -> services::Services {
    let (wire, _) = unbounded_channel();
    let (events, incoming) = mpsc::channel();
    let store = dir.0.join("user-device.json");
    std::fs::create_dir_all(&dir.0).unwrap();
    let agents = json!({"[\"https://gateway.invalid\",\"work\"]": "on"});
    std::fs::write(&store, json!({"agents": agents}).to_string()).unwrap();
    std::fs::write(store.with_extension("runs"), "").unwrap();
    let signal = services::Signal::with_store(store);
    let (commands, _, broker) = signal.wrap((wire, incoming), || {});
    // It ends when either side hangs up.
    std::mem::forget((commands, events));
    broker
}

fn answers(broker: &services::Services) -> Vec<(String, services::UserDeviceMode)> {
    let answers = broker.device().answers.into_iter();
    answers.map(|((_, agent), mode)| (agent, mode)).collect()
}

#[test]
fn renames_deletions_and_listings_reach_the_answers() {
    use services::UserDeviceMode::On;
    install_test_guards();
    let settle = |broker: &services::Services, wanted: &[(String, services::UserDeviceMode)]| {
        let end = Instant::now() + Duration::from_secs(30);
        while answers(broker) != wanted {
            assert!(Instant::now() < end, "{:?}", answers(broker));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let dir = |n: u32| {
        let name = format!("wings-device-names-{}-{n}", std::process::id());
        Scratch(std::env::temp_dir().join(name))
    };
    let work = [("work".to_owned(), On)];
    let path = "/api/profiles/work";
    let renamed = br#"{"ok":true,"name":"office"}"#;

    let first = dir(1);
    let own = broker(&first);
    settle(&own, &work);
    after_request("DELETE", path, Some(URL), Some((404, b"")));
    after_request("PATCH", path, Some(URL), Some((200, br#"{"name":"work"}"#)));
    after_request(
        "DELETE",
        path,
        Some("https://other.invalid"),
        Some((200, b"{}")),
    );
    assert_eq!(answers(&own), work);
    after_request("PATCH", path, Some(URL), Some((200, renamed)));
    settle(&own, &[("office".to_owned(), On)]);
    crate::live_rest::cond::take_listing(URL, &json!({"profiles": [{"name": "office"}]}));
    crate::live_rest::cond::take_listing(URL, &json!({"error": "busy"}));
    assert_eq!(answers(&own).len(), 1);
    crate::live_rest::cond::take_listing(URL, &json!({"profiles": [{"name": "default"}]}));
    settle(&own, &[]);
    drop(own);

    // Through the door pages and plugins use. No answer comes.
    let second = dir(2);
    let own = broker(&second);
    settle(&own, &work);
    let connection = Connection {
        url: URL.into(),
        token: "synthetic".into(),
        ..Default::default()
    };
    let (tx, _rx) = unbounded_channel();
    let upstream = crate::upstream::GatewayPortalUpstream::connected(connection, tx);
    let header = [("X-Hermes-Connection-Id".to_owned(), "nobody".to_owned())];
    let sent = upstream.api_request("DELETE", path, None, &header, b"");
    assert!(matches!(sent, Err(UpstreamError::InvalidRequest(_))));
    assert_eq!(answers(&own), work, "an unknown machine is asked nothing");
    // Fails before anything is dialed.
    let _ = upstream.api_request("DELETE", path, Some("#"), &[], b"");
    settle(&own, &[]);
}
