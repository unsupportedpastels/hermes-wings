//! The Inbox button counts every agent of the machine, whichever chat a window shows, and a result
//! opened from the page is opened for its own agent.
use std::time::{Duration, Instant};

use gpui::{TestAppContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_shell::model::NavDestination;
use wings_webview::bridge::PORTAL_BRIDGE_HANDLER;
use wings_webview::{BrowserHost, RecordingWebView, SecondarySurface, WebViewConfig};

use super::*;
use crate::globals::{WebViewHostGlobal, register_globals};
use crate::live_client::refetch_tests::harness::{drain_rpcs, scoped_sessions_changed};
use crate::live_client::sync::rest::drain_network_dirty_at;
use crate::workspace::ConnectionMode;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

type Rpc = (u64, String, Value);

struct Rig {
    views: [WindowHandle<WingsWorkspace>; 4],
    rx: UnboundedReceiver<Command>,
    now: Instant,
}

fn on<T>(cx: &mut TestAppContext, f: impl FnOnce(&mut Client) -> T) -> T {
    cx.update(|cx| f(&mut cx.global_mut::<Pcg>().0))
}

fn roster(names: &[&str]) -> Value {
    let row = |name: &&str| json!({"name": name, "is_default": *name == "default", "last_session": null, "canonical_session": null, "worker_session": null});
    json!({"profiles": names.iter().map(row).collect::<Vec<_>>()})
}

fn page(unread: usize) -> Value {
    json!({"items": [], "unread_count": unread})
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        install_test_guards();
        let (tx, rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18652".into(),
            token: "synthetic".into(),
            profile: "default".into(),
            ..Default::default()
        });
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let views = std::array::from_fn(|_| {
            cx.add_window(|_, cx| {
                let empty = LoadedWorkspace::empty(None);
                WingsWorkspace::from_loaded(empty, ConnectionMode::Connecting, opts.clone(), cx)
            })
        });
        let mut rig = Self {
            views,
            rx,
            now: Instant::now(),
        };
        rig.connect(cx);
        rig
    }

    fn connect(&mut self, cx: &mut TestAppContext) {
        on(cx, |c| c.event(Event::Connecting("test".into())));
        on(cx, |c| c.event(Event::Connected));
        self.sync(cx);
    }

    fn sync(&mut self, cx: &mut TestAppContext) {
        for view in self.views {
            view.update(cx, |ws, w, cx| ws.sync_from_client(w, cx))
                .unwrap();
        }
        cx.run_until_parked();
    }

    /// Answers the agent list and hands back the counts asked for since.
    fn agents(&mut self, cx: &mut TestAppContext, names: &[&str]) -> Vec<Rpc> {
        on(cx, |c| c.refresh_agents());
        let (lists, mut rest): (Vec<_>, Vec<_>) = drain_rpcs(&mut self.rx)
            .into_iter()
            .partition(|r| r.1 == "profiles.list");
        for (id, ..) in lists {
            self.answer(cx, id, Ok(roster(names)));
        }
        self.sync(cx);
        rest.extend(drain_rpcs(&mut self.rx));
        rest.retain(|r| r.1 == "inbox.list" && r.2["limit"] == 1);
        rest
    }

    fn answer(&self, cx: &mut TestAppContext, id: u64, result: Result<Value, String>) {
        on(cx, |c| c.event(Event::Result { id, result }));
        cx.run_until_parked();
    }

    fn counts(&mut self) -> Vec<Rpc> {
        let mut calls = drain_rpcs(&mut self.rx);
        calls.retain(|r| r.1 == "inbox.list" && r.2["limit"] == 1);
        calls
    }

    /// One tick of every window, `after` from the start.
    fn tick(&mut self, cx: &mut TestAppContext, after: u64) -> Vec<Rpc> {
        let now = self.now + Duration::from_secs(after);
        for view in self.views {
            view.update(cx, |ws, w, cx| {
                drain_network_dirty_at(ws, false, true, now, None, w, cx);
            })
            .unwrap();
        }
        cx.run_until_parked();
        self.counts()
    }

    fn rails(&self, cx: &TestAppContext) -> [Option<usize>; 4] {
        self.views.map(|view| {
            view.read_with(cx, |ws, _| {
                ws.shell.show_inbox.then_some(ws.shell.inbox_unread)
            })
            .unwrap()
        })
    }
}

fn who(calls: &[Rpc]) -> Vec<&str> {
    let mut names: Vec<_> = calls
        .iter()
        .filter_map(|r| r.2["profile"].as_str())
        .collect();
    names.sort_unstable();
    names
}

#[gpui::test]
fn the_button_sums_every_agent_in_every_window(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let first = rig.agents(cx, &["default", "ops", "research"]);
    assert_eq!(who(&first), ["default", "ops", "research"]);
    for (id, _, params) in first {
        // One agent fails: the others still count.
        let result = match params["profile"].as_str().unwrap() {
            "default" => Ok(page(3)),
            "research" => Ok(page(4)),
            _ => Err("storage_unavailable".into()),
        };
        rig.answer(cx, id, result);
    }
    assert_eq!(rig.rails(cx), [Some(7); 4]);

    // Another agent in front changes nothing.
    rig.views[1]
        .update(cx, |ws, _, cx| {
            ws.workspace.active_profile = "research".into();
            crate::shell_links::sync_badges(ws, cx);
        })
        .unwrap();
    rig.sync(cx);
    assert_eq!(rig.rails(cx), [Some(7); 4]);
    // Within a minute nothing is read again. After it each agent once, so a failure mends itself.
    assert!(rig.tick(cx, 20).is_empty() && rig.tick(cx, 55).is_empty());
    let again = rig.tick(cx, 81);
    assert_eq!(who(&again), ["default", "ops", "research"]);
    for (id, _, params) in again {
        let unread = match params["profile"].as_str().unwrap() {
            "default" => 3,
            "ops" => 2,
            _ => 4,
        };
        rig.answer(cx, id, Ok(page(unread)));
    }
    assert_eq!(rig.rails(cx), [Some(9); 4]);
    assert!(rig.tick(cx, 82).is_empty());

    // An added agent is read once; a removed one no longer counts.
    let added = rig.agents(cx, &["default", "research", "sales"]);
    assert_eq!(who(&added), ["sales"]);
    rig.answer(cx, added[0].0, Ok(page(10)));
    assert_eq!(rig.rails(cx), [Some(17); 4]);
    assert!(rig.agents(cx, &["default", "sales"]).is_empty());
    assert_eq!(rig.rails(cx), [Some(13); 4]);
}

#[gpui::test]
fn many_agents_are_asked_a_few_at_a_time(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let names: Vec<String> = std::iter::once("default".into())
        .chain((0..9).map(|i| format!("agent{i}")))
        .collect();
    let mut open = rig.agents(cx, &names.iter().map(String::as_str).collect::<Vec<_>>());
    let mut asked = 0;
    while let Some((id, ..)) = open.pop() {
        assert!(open.len() < MAX_FIRST_READS, "{open:?}");
        asked += 1;
        rig.answer(cx, id, Ok(page(1)));
        open.extend(rig.counts());
    }
    assert_eq!((asked, rig.rails(cx)), (10, [Some(10); 4]));
}

#[gpui::test]
fn a_change_reads_only_the_agent_it_is_about(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    for (id, _, params) in rig.agents(cx, &["default", "ops", "research"]) {
        // `research` runs on an older gateway without an Inbox.
        let old = params["profile"] == "research";
        let old = old.then(|| Err("-32601: Method not found: inbox.list".into()));
        rig.answer(cx, id, old.unwrap_or_else(|| Ok(page(1))));
    }
    assert_eq!(rig.rails(cx), [Some(2); 4]);

    let run = |agent, seq| scoped_sessions_changed(agent, seq, &["local-9"], &[]);
    on(cx, |c| c.event(run("ops", 1)));
    on(cx, |c| c.event(run("ops", 2)));
    on(cx, |c| c.event(run("research", 1)));
    let calls = rig.tick(cx, 20);
    assert_eq!(who(&calls), ["ops"], "one read for four windows");
    rig.answer(cx, calls[0].0, Ok(page(5)));
    assert_eq!(rig.rails(cx), [Some(6); 4]);

    // The next change waits for its turn and is not lost.
    on(cx, |c| c.event(run("ops", 3)));
    assert!(rig.tick(cx, 25).is_empty());
    let calls = rig.tick(cx, 31);
    assert_eq!(who(&calls), ["ops"]);
    rig.answer(cx, calls[0].0, Ok(page(4)));
    assert_eq!(rig.rails(cx), [Some(5); 4]);

    // A plain chat of that agent is not about its Inbox.
    let rows = vec![SidebarSession {
        id: "talk".into(),
        source: "desktop".into(),
        ..Default::default()
    }];
    for view in rig.views {
        let rows = rows.clone();
        view.update(cx, |ws, _, _| {
            ws.live.dirty_refresh.session_meta.replace("ops", rows);
        })
        .unwrap();
    }
    on(cx, |c| {
        c.event(scoped_sessions_changed("ops", 4, &["talk"], &[]));
    });
    assert!(rig.tick(cx, 55).is_empty());

    // The gateway may say nothing about an agent it has not served yet: one read a minute for all
    // windows. The one without an Inbox stays out of it.
    let calls = rig.tick(cx, 81);
    assert_eq!(who(&calls), ["default", "ops"]);
    for (id, _, params) in calls {
        let unread = if params["profile"] == "ops" { 8 } else { 1 };
        rig.answer(cx, id, Ok(page(unread)));
    }
    assert_eq!(rig.rails(cx), [Some(9); 4]);
}

#[gpui::test]
fn the_minute_read_leaves_the_usage_read_of_an_open_model_menu_alone(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let usage = json!({"on_demand": true, "display_mode": "persistent"});
    let list = json!({"model": "u1", "provider": "acme", "providers": [
        {"slug": "ultra", "name": "Ultra", "models": ["u1"], "usage": usage}]});
    on(cx, |c| c.refresh_agents());
    // What the start asks for, then the counts of the other agents.
    for _ in 0..2 {
        for (id, method, _) in drain_rpcs(&mut rig.rx) {
            let result = match method.as_str() {
                "model.options" => list.clone(),
                "profiles.list" => roster(&["default", "ops", "research"]),
                "inbox.list" => page(1),
                _ => continue,
            };
            rig.answer(cx, id, Ok(result));
        }
        rig.sync(cx);
    }
    assert_eq!(rig.rails(cx), [Some(3); 4]);
    // The menu opens and its read is under way when the minute is over.
    assert!(on(cx, Client::load_picker_usage));
    let asked = drain_rpcs(&mut rig.rx);
    let [(usage_id, ..)] = &asked[..] else {
        panic!("one read: {asked:?}")
    };
    assert!(rig.tick(cx, 20).is_empty());
    let calls = rig.tick(cx, 81);
    assert_eq!(who(&calls), ["default", "ops", "research"]);
    for (id, _, params) in calls {
        let unread = if params["profile"] == "default" { 1 } else { 2 };
        rig.answer(cx, id, Ok(page(unread)));
    }
    assert!(on(cx, |c| c.picker_usage_loading()));
    let window = json!([{"label": "Month", "used_percent": 14.3}]);
    let reply = json!({"providers": [{"slug": "ultra", "name": "Ultra", "models": [],
        "usage": {"on_demand": true, "display_mode": "persistent", "windows": window}}]});
    rig.answer(cx, *usage_id, Ok(reply));
    let shown = on(cx, |c| {
        let row = c.model_catalog.iter().find(|p| p.slug == "ultra").unwrap();
        (
            row.usage.as_ref().unwrap().windows.len(),
            c.picker_usage_loading(),
        )
    });
    assert_eq!(shown, (1, false));
    assert_eq!(rig.rails(cx), [Some(5); 4]);
}

/// What the alert tracker says to a new result of `agent`, once its quiet start is over.
fn alert(cx: &mut TestAppContext, agent: &str, id: &str, unread: usize) -> Option<String> {
    use crate::live_bridge::native_notify::events::*;
    let page = json!({"items": [{"session_id": id, "job_name": "Report", "unread": true}]});
    let items = parse_inbox_items(&page);
    let gen_id = cx.update(|cx| observation_epoch(cx));
    let batch = InboxBatch {
        gen_id,
        scope_key: "http://127.0.0.1:18652",
        profile: agent,
        items: &items,
        unread_count: Some(unread),
        from_full_list: false,
    };
    let later = Instant::now() + Duration::from_secs(30);
    cx.update(|cx| {
        let tracker = cx.default_global::<EventNotifyTracker>();
        tracker.observe_inbox(batch, &[], later)?.profile
    })
}

#[gpui::test]
fn each_agent_alerts_once_per_result_and_not_again_after_a_reconnect(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let run = |id: &str, unread: usize| {
        json!({"unread_count": unread,
            "items": [{"session_id": id, "job_name": "Report", "unread": true}]})
    };
    for (id, _, params) in rig.agents(cx, &["default", "ops"]) {
        let name = params["profile"].as_str().unwrap().to_owned();
        rig.answer(cx, id, Ok(run(&format!("old-{name}"), 1)));
    }
    // What was there at the start is no news, at no agent.
    assert_eq!(alert(cx, "default", "old-default", 1), None);
    assert_eq!(alert(cx, "ops", "old-ops", 1), None);
    // The same id at two agents is two results. Each alerts once, in its agent's name.
    assert_eq!(alert(cx, "ops", "same", 2).as_deref(), Some("ops"));
    assert_eq!(alert(cx, "ops", "same", 2), None);
    assert_eq!(alert(cx, "default", "same", 2).as_deref(), Some("default"));
    assert_eq!(alert(cx, "default", "same", 2), None);

    on(cx, |c| c.event(Event::Disconnected("test".into())));
    rig.sync(cx);
    on(cx, |c| c.force_reconnect());
    rig.connect(cx);
    let again = rig.agents(cx, &["default", "ops"]);
    assert_eq!(who(&again), ["default", "ops"]);
    for (id, ..) in again {
        rig.answer(cx, id, Ok(run("same", 2)));
    }
    assert_eq!(alert(cx, "ops", "same", 2), None);
    assert_eq!(alert(cx, "default", "same", 2), None);
    assert_eq!(rig.rails(cx), [Some(4); 4]);
}

fn mount(rig: &Rig, cx: &mut TestAppContext) -> RecordingWebView {
    let host = BrowserHost::recording(Default::default(), Default::default(), None);
    let rec = RecordingWebView::new(&WebViewConfig::default(), host);
    let view = rec.clone();
    rig.views[0]
        .update(cx, |ws, w, cx| {
            let id = w.window_handle().window_id();
            ws.secondary.window_id = Some(id);
            let host = &mut cx
                .global_mut::<WebViewHostGlobal>()
                .slot_for_window_mut(id)
                .host;
            host.ensure_surface_with(SecondarySurface::Inbox, || Ok((Box::new(view), None)))
                .expect("mount");
            host.mark_ready();
            ws.shell.select_nav(NavDestination::Inbox);
        })
        .unwrap();
    rec
}

/// What the page heard about the chats it asked for: agent and whether the chat opened.
fn told(rec: &RecordingWebView) -> Vec<(String, bool)> {
    const PFX: &str = "evaluate_script window.__wingsRecv&&window.__wingsRecv(";
    let calls = rec.calls().into_iter();
    let msgs = calls.filter_map(|c| {
        serde_json::from_str::<Value>(c.strip_prefix(PFX)?.strip_suffix(')')?).ok()
    });
    msgs.filter(|m| m["payload"]["name"] == "wings.chatOpened")
        .map(|m| {
            let d = &m["payload"]["detail"];
            assert_eq!(d["sessionId"], "run");
            (d["profile"].as_str().unwrap().into(), d["ok"] == true)
        })
        .collect()
}

#[gpui::test]
fn a_result_opens_at_its_own_agent_and_the_page_hears_how_it_went(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    let _ = rig.agents(cx, &["default", "ops"]);
    let rec = mount(&rig, cx);
    let view = rig.views[0];
    let click = |cx: &mut TestAppContext, profile: &str| {
        let raw = json!({"type": "guest.navigateToChatSession", "payload":
            {"sessionId": "run", "connectionId": "local", "profile": profile}});
        view.update(cx, |ws, w, cx| {
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &raw.to_string(), w, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let nav = |cx: &TestAppContext| view.read_with(cx, |ws, _| ws.shell.active_nav).unwrap();

    // An agent that is gone: the page stays, no other chat comes up, nothing was asked.
    let before = on(cx, |c| (c.selected, c.tabs.len()));
    click(cx, "removed");
    assert_eq!(told(&rec), [("removed".to_owned(), false)]);
    assert_eq!(nav(cx), NavDestination::Inbox);
    assert_eq!(on(cx, |c| (c.selected, c.tabs.len())), before);
    let calls = drain_rpcs(&mut rig.rx);
    assert!(calls.iter().all(|r| r.1 != "session.resume"), "{calls:?}");

    // The home agent's chat fails to open, then opens.
    for ok in [false, true] {
        click(cx, "default");
        assert_eq!(nav(cx), NavDestination::Chats);
        let calls = drain_rpcs(&mut rig.rx);
        let resume = calls.iter().find(|r| r.1 == "session.resume").unwrap();
        assert_eq!(
            (&resume.2["session_id"], &resume.2["profile"]),
            (&json!("run"), &json!("default"))
        );
        rig.sync(cx);
        let known = told(&rec).len();
        let reply = json!({"session_id": "live", "stored_session_id": "run", "messages": []});
        rig.answer(
            cx,
            resume.0,
            if ok {
                Ok(reply)
            } else {
                Err("storage_unavailable".into())
            },
        );
        rig.sync(cx);
        assert_eq!(told(&rec)[known..], [("default".to_owned(), ok)]);
    }

    // The same chat id at another agent is another chat, on that agent's own socket.
    click(cx, "ops");
    let commands = std::iter::from_fn(|| rig.rx.try_recv().ok());
    let mut forks = commands.filter_map(|c| match c {
        Command::Fork { slot, commands } => Some((slot, commands)),
        _ => None,
    });
    let (slot, mut ops) = forks.next().expect("a socket for ops");
    drop(forks);
    for event in [Event::Connecting(String::new()), Event::Connected] {
        let event = Box::new(event);
        on(cx, |c| c.event(Event::Agent { slot, event }));
    }
    rig.sync(cx);
    let calls = drain_rpcs(&mut ops);
    let resume = calls.iter().find(|r| r.1 == "session.resume").unwrap();
    assert_eq!(
        (&resume.2["session_id"], &resume.2["profile"]),
        (&json!("run"), &json!("ops"))
    );
    let result = Ok(json!({"session_id": "live-2", "stored_session_id": "run", "messages": []}));
    let event = Box::new(Event::Result {
        id: resume.0,
        result,
    });
    on(cx, |c| c.event(Event::Agent { slot, event }));
    rig.sync(cx);
    assert_eq!(told(&rec).last(), Some(&("ops".to_owned(), true)));
    assert_eq!(on(cx, |c| c.profile().to_owned()), "ops");
}

#[gpui::test]
fn an_inbox_open_writes_on_the_owner_socket_even_without_the_page(cx: &mut TestAppContext) {
    use crate::workspace_actions::session_actions::session_move_fallback::wire::Wire;
    let mut wire = Wire::open(
        cx,
        json!({
            "profiles.list": roster(&["default", "ops"]),
            "session.resume": {"session_id":"rt:run","stored_session_id":"run","messages":[]},
            "inbox.read": {"session_id":"run","unread":false}
        }),
    );
    wire.cx
        .update(|_, cx| cx.global_mut::<Pcg>().0.refresh_agents());
    wire.wait(|s| {
        s.cx.update(|_, cx| cx.global::<Pcg>().0.agent_available("ops"))
    });
    wire.win
        .update(&mut wire.cx, |ws, w, cx| {
            let id = w.window_handle().window_id();
            ws.secondary.window_id = Some(id);
            ws.workspace.connection_id = "local".into();
            let host = &mut cx
                .global_mut::<WebViewHostGlobal>()
                .slot_for_window_mut(id)
                .host;
            let browser = BrowserHost::recording(Default::default(), Default::default(), None);
            let view = RecordingWebView::new(&WebViewConfig::default(), browser);
            host.ensure_surface_with(SecondarySurface::Inbox, || Ok((Box::new(view), None)))
                .unwrap();
            host.mark_ready();
            ws.shell.select_nav(NavDestination::Inbox);
            let msg = json!({
                "type": "guest.navigateToChatSession",
                "payload": {"sessionId":"run","profile":"ops","connectionId":"local","inboxRead":"click"}
            });
            ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &msg.to_string(), w, cx)
                .unwrap();
            cx.global_mut::<WebViewHostGlobal>()
                .slot_for_window_mut(id)
                .host = wings_webview::WebViewHost::new();
        })
        .unwrap();
    wire.wait(|s| {
        s.win
            .update(&mut s.cx, |ws, w, cx| {
                ws.sync_from_client(w, cx);
                !ws.secondary.push_state.waits_for_chats()
            })
            .unwrap()
    });
    assert_eq!(wire.peer.calls("session.resume")[0]["profile"], "ops");
    assert_eq!(
        wire.peer.calls("inbox.read"),
        [json!({"profile":"ops","session_id":"run","read":true})]
    );
}

#[gpui::test]
fn inbox_click_checks_machine_and_waits_for_chat_then_reports_refusal(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx);
    rig.agents(cx, &["default"]);
    let rec = mount(&rig, cx);
    let click = |cx: &mut TestAppContext, machine: &str| {
        let request = json!({
            "type": "guest.navigateToChatSession",
            "payload": { "sessionId": "run", "profile": "default", "connectionId": machine, "inboxRead": "test" }
        });
        rig.views[0]
            .update(cx, |ws, w, cx| {
                ws.workspace.connection_id = "here".into();
                ws.process_bridge_message(PORTAL_BRIDGE_HANDLER, &request.to_string(), w, cx)
                    .unwrap();
            })
            .unwrap();
    };
    click(cx, "away");
    assert_eq!(told(&rec), [("default".into(), false)]);
    assert!(
        drain_rpcs(&mut rig.rx)
            .iter()
            .all(|r| !matches!(r.1.as_str(), "session.resume" | "inbox.read"))
    );
    click(cx, "here");
    let asks = drain_rpcs(&mut rig.rx);
    assert!(!asks.iter().any(|r| r.1 == "inbox.read"));
    let id = asks.iter().find(|r| r.1 == "session.resume").unwrap().0;
    rig.answer(
        cx,
        id,
        Ok(json!({"session_id":"live","stored_session_id":"run","messages":[]})),
    );
    rig.sync(cx);
    let writes = drain_rpcs(&mut rig.rx);
    let read = writes.iter().find(|r| r.1 == "inbox.read").unwrap();
    assert_eq!(told(&rec).len(), 1);
    rig.answer(cx, read.0, Err("storage_unavailable".into()));
    rig.sync(cx);
    rig.sync(cx);
    assert_eq!(told(&rec).len(), 2);
    assert!(rec.calls().iter().any(|s| s.contains("wings.chatOpened")
        && s.contains(r#""read":false"#)
        && s.contains(r#""ok":true"#)));
    assert!(!drain_rpcs(&mut rig.rx).iter().any(|r| r.1 == "inbox.read"));
}
