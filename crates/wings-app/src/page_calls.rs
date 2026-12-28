//! Calls of the embedded pages that reach the window itself: new windows, the agent in front and
//! the connection.

use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_i18n::host_bridge as copy;
use wings_protocol::core::Phase;

use crate::bootstrap::{open_main_window, open_session_from_workspace};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge_helpers::first_str;
use crate::workspace::WingsWorkspace as Ws;

fn refused(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

/// `connectionId` of a page's route; the page leaves out this computer's own.
fn is_here(ws: &Ws, route: &Value) -> bool {
    let id = |id: Option<&str>| match id.map(str::trim) {
        None | Some("") => "local".to_owned(),
        Some(id) => id.to_owned(),
    };
    id(first_str(route, &["connectionId"])) == id(Some(&ws.workspace.connection_id))
}

/// Opens a window on `route`'s agent, and on its chat `sid` unless that is empty.
fn open_window(
    ws: &mut Ws,
    sid: &str,
    route: &Value,
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> Value {
    // Every window shares one connection, so another machine would take this window along.
    if !is_here(ws, route) {
        return refused(copy::WINDOW_OTHER_MACHINE);
    }
    let profile = first_str(route, &["profile"]).map(str::trim);
    let profile = profile.filter(|p| !p.is_empty());
    if ws.is_live_mode() && !ws.is_live_online(cx) {
        return refused(copy::WINDOW_OFFLINE);
    }
    match profile {
        // Without an agent and a chat it is the plain New window.
        None if sid.is_empty() => cx.defer(open_main_window),
        profile => {
            let profile = profile.unwrap_or("default").to_owned();
            // Unlisted, its chat would be one of the agent in front instead.
            let known = |g: &Pcg| g.0.can_open_agent(&profile);
            if ws.is_live_mode() && !cx.try_global::<Pcg>().is_some_and(known) {
                return refused(copy::BAD_PROFILE);
            }
            let ok = if sid.is_empty() {
                open_session_from_workspace(ws, String::new(), profile, cx)
            } else {
                crate::live_client::helpers::open_or_focus(ws, sid.to_owned(), profile, window, cx)
                    != crate::live_client::helpers::OpenWindow::Failed
            };
            if !ok {
                return refused(copy::WINDOW_FAILED);
            }
        }
    }
    json!({ "ok": true })
}

/// The agent this window works with.
fn current(cx: &Context<Ws>) -> Value {
    let profile = cx.try_global::<Pcg>().map(|g| g.0.profile().to_owned());
    json!({ "profile": profile })
}

pub(crate) fn handle(
    ws: &mut Ws,
    method: &str,
    args: &[Value],
    window: &mut Window,
    cx: &mut Context<Ws>,
) -> Value {
    let text = |i: usize| args.get(i).and_then(Value::as_str).unwrap_or("").trim();
    let route = |i: usize| args.get(i).unwrap_or(&Value::Null);
    match method {
        "openWindow" => open_window(ws, "", route(0), window, cx),
        "openSessionWindow" if text(0).is_empty() => refused("invalid_session_id"),
        "openSessionWindow" => open_window(ws, text(0), route(1), window, cx),
        "profile.set" => {
            let wanted = if text(0).is_empty() {
                "default"
            } else {
                text(0)
            };
            if current(cx)["profile"] != wanted {
                ws.open_agent(wanted.to_owned(), false, window, cx);
            }
            let now = current(cx);
            if now["profile"] == wanted {
                now
            } else {
                refused(copy::BAD_PROFILE)
            }
        }
        // Launch follows the default agent and the last machine, not the agent used last, so
        // nothing is saved and the answer names the agent that stays.
        "profile.remember" => current(cx),
        // The window watches the connection itself. Lost, it dials again at once.
        "revalidateConnection" => {
            let lost = cx.has_global::<Pcg>()
                && cx.update_global::<Pcg, _>(|g, _| {
                    let lost = g.0.phase == Phase::Lost;
                    g.0.reconnect();
                    lost && g.0.phase != Phase::Lost
                });
            json!({ "ok": true, "rebuilt": lost })
        }
        _ => refused("unsupported_in_native_embed"),
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wings_protocol::api::{Command, Event};
    use wings_protocol::core::Client;

    use super::*;
    use crate::fixture_loader::LoadedWorkspace;
    use crate::globals::register_globals;
    use crate::workspace::ConnectionMode;
    use crate::{RuntimeOptions, install_test_guards};

    struct Rig {
        win: WindowHandle<Ws>,
        vcx: VisualTestContext,
        _rx: UnboundedReceiver<Command>,
    }

    impl Rig {
        fn open(cx: &mut TestAppContext) -> Self {
            install_test_guards();
            let opts = RuntimeOptions::default();
            let (tx, mut rx) = unbounded_channel();
            let mut client = Client::new(tx);
            client.connect(wings_protocol::api::Connection {
                url: "http://127.0.0.1:9".into(),
                token: "t".into(),
                profile: "default".into(),
                ..Default::default()
            });
            client.phase = Phase::Online;
            client.refresh_agents();
            let mut sent = std::iter::from_fn(|| rx.try_recv().ok());
            let asked = sent.find_map(|command| match command {
                Command::Rpc { id, method, .. } if method == "profiles.list" => Some(id),
                _ => None,
            });
            let agent = |name| {
                json!({ "name": name, "last_session": null, "canonical_session": null,
                    "worker_session": null })
            };
            let agents = json!({ "profiles": [agent("default"), agent("ops")] });
            client.event(Event::Result {
                id: asked.expect("the agents are asked for"),
                result: Ok(agents),
            });
            cx.update(|cx| {
                register_globals(cx, opts.clone(), None);
                cx.set_global(Pcg(client));
            });
            let win = cx.add_window(|_, cx| {
                let loaded = LoadedWorkspace::empty(None);
                Ws::from_loaded(loaded, ConnectionMode::Connected, opts, cx)
            });
            let vcx = VisualTestContext::from_window(win.into(), cx);
            Self { win, vcx, _rx: rx }
        }

        fn call(&mut self, method: &str, args: Value) -> Value {
            let args = args.as_array().expect("arguments");
            let run =
                |ws: &mut Ws, w: &mut Window, cx: &mut Context<Ws>| handle(ws, method, args, w, cx);
            let out = self.win.update(&mut self.vcx, run).expect("window");
            self.vcx.run_until_parked();
            out
        }

        fn windows(&mut self) -> usize {
            self.vcx.update(|_, cx| cx.windows().len())
        }

        fn client<R>(&mut self, f: impl FnOnce(&mut Client) -> R) -> R {
            let run =
                |_: &mut Window, cx: &mut gpui::App| cx.update_global::<Pcg, _>(|g, _| f(&mut g.0));
            self.vcx.update(run)
        }
    }

    #[gpui::test]
    fn an_agent_and_a_chat_open_in_a_window_of_their_own(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        let ok = json!({ "ok": true });
        let route = json!({ "connectionId": null, "profile": "ops" });
        assert_eq!(rig.call("openWindow", json!([route])), ok);
        assert_eq!(rig.windows(), 2);
        assert_eq!(rig.client(|c| c.profile().to_owned()), "default");
        assert!(rig.client(|c| c.tabs.len()) > 1, "the agent has a tab");
        assert_eq!(rig.call("openSessionWindow", json!(["s1", route])), ok);
        assert_eq!(rig.windows(), 3);
        assert_eq!(rig.call("openWindow", json!([])), ok);
        assert_eq!(rig.windows(), 4);
    }

    #[gpui::test]
    fn open_session_window_focuses_existing_while_open_window_spawns(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        let ok = json!({ "ok": true });
        let route = json!({ "connectionId": null, "profile": "ops" });
        assert_eq!(rig.call("openSessionWindow", json!(["s1", route])), ok);
        assert_eq!(rig.windows(), 2);
        // Repeat openSessionWindow focuses the existing window and returns ok: true.
        assert_eq!(rig.call("openSessionWindow", json!(["s1", route])), ok);
        assert_eq!(rig.windows(), 2);
        // openWindow (no session id) matches createInstanceWindow and still opens a new window.
        assert_eq!(rig.call("openWindow", json!([route])), ok);
        assert_eq!(rig.windows(), 3);
    }

    #[gpui::test]
    fn a_window_that_cannot_open_says_why(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        let away = json!([{ "connectionId": "office", "profile": "ops" }]);
        let got = rig.call("openWindow", away);
        assert_eq!(got, refused(copy::WINDOW_OTHER_MACHINE));
        let got = rig.call("openSessionWindow", json!([" "]));
        assert_eq!(got, refused("invalid_session_id"));
        let got = rig.call("openWindow", json!([{ "profile": "nobody" }]));
        assert_eq!(got, refused(copy::BAD_PROFILE));
        rig.client(|c| c.phase = Phase::Lost);
        let got = rig.call("openWindow", json!([{ "profile": "ops" }]));
        assert_eq!(got, refused(copy::WINDOW_OFFLINE));
        assert_eq!(rig.windows(), 1);
    }

    #[gpui::test]
    fn the_page_is_told_which_agent_is_really_in_front(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        let on = |name: &str| json!({ "profile": name });
        assert_eq!(rig.call("profile.remember", json!(["ops"])), on("default"));
        assert_eq!(rig.call("profile.set", json!(["ops"])), on("ops"));
        assert_eq!(rig.client(|c| c.profile().to_owned()), "ops");
        assert_eq!(rig.call("profile.remember", json!(["x"])), on("ops"));
        assert_eq!(rig.call("profile.set", json!(["../x"]))["ok"], false);
        assert_eq!(rig.client(|c| c.profile().to_owned()), "ops");
    }

    #[gpui::test]
    fn a_lost_connection_is_dialed_again(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        let answer = |rebuilt: bool| json!({ "ok": true, "rebuilt": rebuilt });
        assert_eq!(rig.call("revalidateConnection", json!([])), answer(false));
        rig.client(|c| {
            c.phase = Phase::Lost;
            c.recovery.retryable = true;
        });
        assert_eq!(rig.call("revalidateConnection", json!([])), answer(true));
        assert_ne!(rig.client(|c| c.phase), Phase::Lost);
    }
}
