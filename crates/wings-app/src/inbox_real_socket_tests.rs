//! The counts of all agents over a real socket. The transport refuses a request about another
//! agent than its own, so a test that takes the requests before they reach it proves nothing.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use wings_protocol::api::{Connection, Event, Rx};
use wings_protocol::remote_rpc::stub;

use super::*;
use crate::globals::register_globals;
use crate::live_client::refetch_tests::harness::scoped_sessions_changed;
use crate::live_client::sync::rest::drain_network_dirty_at;
use crate::workspace::ConnectionMode;
use crate::workspace_actions::session_actions::archive_undo::tests::wait_until;
use crate::{LoadedWorkspace, RuntimeOptions, install_test_guards};

/// What each agent has unread, and which agents were asked for it since the last look.
#[derive(Default)]
struct Machine {
    unread: BTreeMap<&'static str, usize>,
    asked: Vec<String>,
    checked: Vec<String>,
    waiting: bool,
    recovered: bool,
}

struct Rig {
    win: WindowHandle<WingsWorkspace>,
    v: VisualTestContext,
    news: Rx,
    machine: Arc<Mutex<Machine>>,
}

impl Rig {
    fn new(cx: &mut TestAppContext, unread: [(&'static str, usize); 3]) -> Self {
        Self::with_wait(cx, unread, false)
    }

    fn with_wait(
        cx: &mut TestAppContext,
        unread: [(&'static str, usize); 3],
        waiting: bool,
    ) -> Self {
        install_test_guards();
        let machine = Arc::new(Mutex::new(Machine {
            unread: unread.into(),
            waiting,
            ..Default::default()
        }));
        let served = Arc::clone(&machine);
        let url = stub::serve(Box::new(move |method, params| {
            let mut m = served.lock().unwrap();
            match method {
                "profiles.list" => {
                    let row = |name: &&str| {
                        json!({"name": name, "is_default": *name == "default",
                        "last_session": null, "canonical_session": null, "worker_session": null})
                    };
                    json!({"profiles": m.unread.keys().map(row).collect::<Vec<_>>()})
                }
                "session.active_list" => {
                    let agent = params["profile"].as_str().unwrap_or_default();
                    m.checked.push(agent.to_owned());
                    if m.waiting && agent == "research" {
                        json!({"sessions": [{"id":"s7", "session_key":"s7", "status":"waiting"}]})
                    } else {
                        json!({"sessions": []})
                    }
                }
                "projects.tree" if m.recovered && params["profile"] == "ops" => {
                    json!({"projects":[{"id":"p2","name":"After reconnect","primary_path":"/new","folders":["/new"]}]})
                }
                "free_tier.status" if m.recovered && params["profile"] == "ops" => {
                    json!({"has_guest":false,"notices":[{"id":"plan","title":"New plan","placement":"tray"}]})
                }
                "inbox.list" => {
                    let agent = params["profile"].as_str().unwrap_or("nobody").to_owned();
                    let unread = m.unread.get(agent.as_str()).copied();
                    m.asked.push(agent);
                    json!({"items": [], "unread_count": unread})
                }
                _ => json!({}),
            }
        }));
        let (tx, news) = wings_protocol::transport::start(|| {});
        let mut client = Client::new(tx);
        client.connect(Connection {
            url,
            token: "synthetic".into(),
            profile: "default".into(),
            ..Default::default()
        });
        let opts = RuntimeOptions::default();
        cx.update(|cx| {
            register_globals(cx, opts.clone(), None);
            cx.set_global(Pcg(client));
        });
        let win = cx.add_window(|_, cx| {
            let empty = LoadedWorkspace::empty(None);
            WingsWorkspace::from_loaded(empty, ConnectionMode::Connecting, opts, cx)
        });
        let v = VisualTestContext::from_window(win.into(), cx);
        Self {
            win,
            v,
            news,
            machine,
        }
    }

    /// Hands the client what the socket said until the button counts `unread`.
    fn wait_for(&mut self, unread: usize) {
        let (win, news) = (self.win, &self.news);
        wait_until(&mut self.v, |v| {
            // One by one, as when they arrive: the window sees every state in between.
            for event in news.try_iter() {
                v.update_global::<Pcg, _>(|g, _| g.0.event(event));
                win.update(v, |ws, w, cx| ws.sync_from_client(w, cx))
                    .unwrap();
                v.run_until_parked();
            }
            let read =
                |ws: &WingsWorkspace, _: &App| ws.shell.show_inbox.then_some(ws.shell.inbox_unread);
            win.read_with(v, read).unwrap() == Some(unread)
        });
    }

    fn set(&self, agent: &'static str, unread: usize) {
        self.machine.lock().unwrap().unread.insert(agent, unread);
    }

    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut self.machine.lock().unwrap().asked);
        asked.sort_unstable();
        asked.dedup();
        asked
    }

    fn tick(&mut self, now: Instant) {
        self.win
            .update(&mut self.v, |ws, w, cx| {
                drain_network_dirty_at(ws, false, true, now, None, w, cx);
            })
            .unwrap();
        self.v.run_until_parked();
    }

    fn client(&mut self, f: impl FnOnce(&mut Client)) {
        self.v.update_global::<Pcg, _>(|g, _| f(&mut g.0));
    }
}

#[gpui::test]
fn every_agent_is_counted_over_the_socket_of_the_first(cx: &mut TestAppContext) {
    let start = Instant::now();
    let after = |secs| start + Duration::from_secs(secs);
    let mut rig = Rig::new(cx, [("default", 3), ("ops", 4), ("research", 5)]);
    rig.wait_for(12);
    assert_eq!(rig.asked(), ["default", "ops", "research"], "first read");

    // The gateway tells of a change at one agent.
    rig.set("ops", 5);
    rig.client(|c| c.event(scoped_sessions_changed("ops", 1, &["cron_9"], &[])));
    rig.tick(after(20));
    rig.wait_for(13);
    assert_eq!(rig.asked(), ["ops"], "change");

    // It says nothing about another one; the read once a minute finds it.
    rig.set("research", 7);
    rig.tick(after(90));
    rig.wait_for(15);
    assert_eq!(rig.asked(), ["default", "ops", "research"], "once a minute");

    // A new connection asks all of them again.
    for agent in ["default", "ops", "research"] {
        rig.set(agent, 1);
    }
    rig.client(Client::force_reconnect);
    rig.wait_for(3);
    assert_eq!(rig.asked(), ["default", "ops", "research"], "reconnect");
}

/// Opens a result of `agent` as the Inbox page does, and hands on what its new socket says.
fn open_result(rig: &mut Rig, agent: &str, id: &str) {
    rig.client(|c| assert!(c.open_agent_session_in_place(agent, id)));
    let (win, news) = (rig.win, &rig.news);
    wait_until(&mut rig.v, |v| {
        for event in news.try_iter() {
            v.update_global::<Pcg, _>(|g, _| g.0.event(event));
            win.update(v, |ws, w, cx| ws.sync_from_client(w, cx))
                .unwrap();
            v.run_until_parked();
        }
        v.update_global::<Pcg, _>(|g, _| {
            let c = &g.0;
            c.profile() == agent && c.phase == Phase::Online
        })
    });
}

/// The agent of an opened result is in front when the result is marked as read.
#[gpui::test]
fn the_count_falls_when_a_result_of_another_agent_is_read(cx: &mut TestAppContext) {
    let start = Instant::now();
    let after = |secs| start + Duration::from_secs(secs);
    let heard = |slot, seq, id: &str| Event::Agent {
        slot,
        event: Box::new(scoped_sessions_changed("ops", seq, &[id], &[])),
    };
    let mut rig = Rig::new(cx, [("default", 3), ("ops", 3), ("research", 3)]);
    rig.wait_for(9);
    open_result(&mut rig, "ops", "cron_ops_0");
    rig.wait_for(9);

    // The socket of `ops` tells of it.
    rig.set("ops", 2);
    rig.client(|c| c.event(heard(c.agent_slot(), 1, "cron_ops_0")));
    rig.tick(after(20));
    rig.wait_for(8);

    // Only the main socket does.
    rig.set("ops", 1);
    rig.client(|c| c.event(heard(0, 2, "cron_ops_1")));
    rig.tick(after(40));
    rig.wait_for(7);

    // Nobody does.
    rig.set("ops", 0);
    rig.tick(after(110));
    rig.wait_for(6);
}

#[gpui::test]
fn unopened_agent_waits_over_the_home_socket(cx: &mut TestAppContext) {
    use wings_sidebar::model::SessionDotState;
    let mut rig = Rig::with_wait(cx, [("default", 3), ("ops", 4), ("research", 5)], true);
    rig.wait_for(12);
    let start = Instant::now();
    let win = rig.win;
    let notice = "waiting-local-research-s7";
    let check = |rig: &mut Rig, secs, waiting| {
        let now = start + Duration::from_secs(secs);
        win.update(&mut rig.v, |ws, w, cx| {
            crate::live_client::attention::tick_at(ws, true, now, None, w, cx);
        })
        .unwrap();
        wait_until(&mut rig.v, |v| {
            for event in rig.news.try_iter() {
                if let Event::Result {
                    result: Err(why), ..
                } = &event
                {
                    assert!(
                        !why.starts_with("Request profile does not match"),
                        "{why}; live reads received: {:?}",
                        rig.machine.lock().unwrap().checked
                    );
                }
                v.update_global::<Pcg, _>(|g, _| g.0.event(event));
                v.run_until_parked();
            }
            win.update(v, |ws, _, _| {
                ws.sync_notifications(None);
                let sidebar = &ws.workspace.sidebar;
                let card = sidebar
                    .agents
                    .iter()
                    .find(|a| a.profile == "research")
                    .unwrap();
                (card.dot_state == SessionDotState::NeedsInput) == waiting
                    && sidebar.attention_chats.contains_key("research") == waiting
                    && ws.shell.agents_waiting == usize::from(waiting)
                    && ws.shell.notification_items.iter().any(|n| n.id == notice) == waiting
            })
            .unwrap()
        });
    };
    rig.client(|c| assert!(c.tabs.iter().all(|t| t.profile != "research")));
    check(&mut rig, 1, true);
    // Another agent takes the front socket; the home socket still reads the wait.
    open_result(&mut rig, "ops", "other");
    rig.machine.lock().unwrap().waiting = false;
    check(&mut rig, 26, false);
    rig.machine.lock().unwrap().waiting = true;
    rig.client(|c| c.event(scoped_sessions_changed("research", 1, &["s7"], &[])));
    check(&mut rig, 52, true);
    win.update(&mut rig.v, |ws, w, cx| {
        ws.open_notifications(Instant::now(), w, cx)
    })
    .unwrap();
    rig.v.run_until_parked();
    let button = rig
        .v
        .debug_bounds("portal-notif-activate-waiting-local-research-s7")
        .expect("Open chat");
    rig.v.simulate_click(button.center(), Default::default());
    rig.v.run_until_parked();
    win.update(&mut rig.v, |_, _, cx| {
        let c = &cx.global::<Pcg>().0;
        let tab = &c.tabs[c.selected];
        assert_eq!(tab.profile, "research");
        assert!(tab.owns_session("s7"));
    })
    .unwrap();
    assert_eq!(
        rig.machine
            .lock()
            .unwrap()
            .checked
            .iter()
            .filter(|p| *p == "research")
            .count(),
        3
    );
}

#[gpui::test]
fn inbox_recovers_when_the_main_socket_returns_after_ops(cx: &mut TestAppContext) {
    let mut rig = Rig::new(cx, [("default", 3), ("ops", 4), ("research", 5)]);
    rig.wait_for(12);
    open_result(&mut rig, "ops", "cron_ops_0");
    rig.wait_for(12);
    rig.asked();
    rig.set("research", 8);
    {
        let mut machine = rig.machine.lock().unwrap();
        machine.recovered = true;
        machine.waiting = true;
    }
    // Ops is online first. Only the main slot reconnects now; it has no selected tab.
    rig.client(|c| {
        assert_eq!(c.profile(), "ops");
        let front = c.agent_slot();
        c.focus_slot(0);
        c.force_reconnect();
        c.focus_slot(front);
    });
    let (win, news) = (rig.win, &rig.news);
    let start = Instant::now();
    wait_until(&mut rig.v, |v| {
        for e in news.try_iter() {
            v.update_global::<Pcg, _>(|g, _| g.0.event(e));
            win.update(v, |ws, w, cx| ws.sync_from_client(w, cx))
                .unwrap();
            v.run_until_parked();
        }
        win.read_with(v, |ws, _| {
            ws.shell.show_inbox && ws.shell.inbox_unread == 15
        })
        .unwrap()
            || start.elapsed() > std::time::Duration::from_secs(4)
    });
    assert_eq!(
        rig.asked(),
        ["default", "ops", "research"],
        "all counts belong to the new main connection"
    );
    assert_eq!(
        win.read_with(&rig.v, |ws, _| ws
            .shell
            .show_inbox
            .then_some(ws.shell.inbox_unread))
            .unwrap(),
        Some(15)
    );
    rig.v
        .update_global::<Pcg, _>(|g, _| assert_eq!(g.0.profile(), "ops"));
    win.update(&mut rig.v, |ws, w, cx| {
        let now = Instant::now() + Duration::from_secs(35);
        crate::live_client::attention::tick_at(ws, true, now, None, w, cx);
        ws.open_notifications(now, w, cx);
    })
    .unwrap();
    wait_until(&mut rig.v, |v| {
        for e in news.try_iter() {
            v.update_global::<Pcg, _>(|g, _| g.0.event(e));
            v.run_until_parked();
        }
        win.update(v, |ws, _, cx| {
            ws.sync_account_notifications(cx);
            let waiting = ws.shell.agents_waiting == 1
                && ws
                    .shell
                    .notification_items
                    .iter()
                    .any(|n| n.id == "waiting-local-research-s7");
            let account = ws
                .shell
                .free_tier_notice
                .as_ref()
                .is_some_and(|n| n.title == "New plan");
            let project = ws
                .live
                .cached_projects
                .get("ops")
                .is_some_and(|ps| ps.iter().any(|p| p.id == "p2"));
            if start.elapsed() > Duration::from_secs(8) {
                panic!("waiting: {waiting}, account: {account}, project: {project}");
            }
            waiting && account && project
        })
        .unwrap()
    });
}
