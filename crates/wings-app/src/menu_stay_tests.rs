//! Regression tests verifying sidebar and workspace context menus stay open across live server
//! updates, streaming, subagent ticks, reconnects, and archived/off-page projections, and close
//! only on explicit user dismissal or target disappearance.

use std::sync::mpsc;
use std::time::Duration;

use gpui::{
    BorrowAppContext, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    TestAppContext, VisualTestContext, WindowHandle, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_platform::services;
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::sidebar_model::PortalProject;
use wings_sidebar::agents::agent_sections::{AgentFacts, AgentSection};
use wings_sidebar::model::SidebarAction;

use crate::globals::{ProtocolClientGlobal, RuntimeGlobal, register_globals};
use crate::runtime::{Inbox, RuntimeHandle, Wake};
use crate::workspace::WingsWorkspace;
use crate::{RuntimeOptions, install_test_guards};

#[path = "menu_stay_extra_tests.rs"]
mod extra;

pub(super) struct LiveRig {
    pub(super) win: WindowHandle<WingsWorkspace>,
    pub(super) vcx: VisualTestContext,
    wire_rx: tokio::sync::mpsc::UnboundedReceiver<Command>,
    events_tx: mpsc::Sender<Event>,
    wake: Wake,
    seq: u64,
}

impl LiveRig {
    pub(super) fn open(
        cx: &mut TestAppContext,
        profiles: &[(&str, &str)],
        active_session: &str,
    ) -> Self {
        install_test_guards();
        let (wire_tx, wire_rx) = unbounded_channel();
        let (events_tx, events_rx) = mpsc::channel();
        let (dummy_tx, _dummy_rx) = unbounded_channel();
        let (_dummy_ev_tx, dummy_ev_rx) = mpsc::channel();
        let (_, _, broker) = services::Signal::default().wrap((dummy_tx, dummy_ev_rx), || {});
        let (inbox, ready_rx) = Inbox::from_channel(events_rx);
        let wake = inbox.wake.clone();
        let handle = RuntimeHandle::from_parts(wire_tx, inbox, ready_rx, broker);

        let opts = RuntimeOptions {
            window_size: Some((1440, 900)),
            ..Default::default()
        };
        cx.update(|cx| register_globals(cx, opts.clone(), Some(handle)));
        let win = cx.open_window(size(px(1440.0), px(900.0)), |w, cx| {
            WingsWorkspace::new_for_options(opts, w, cx)
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        let mut rig = Self {
            win,
            vcx,
            wire_rx,
            events_tx,
            wake,
            seq: 0,
        };
        rig.connect(profiles, active_session, false);
        rig
    }

    pub(super) fn send(&self, event: Event) {
        self.events_tx.send(event).expect("send event");
        self.wake.signal();
    }

    fn drain_cmds(&mut self) -> Vec<Command> {
        std::iter::from_fn(|| self.wire_rx.try_recv().ok()).collect()
    }

    pub(super) fn answer_rpcs(
        &mut self,
        profiles: &[(&str, &str)],
        sessions: &[Value],
        resume_id: &str,
        next_cursor: &str,
    ) {
        for _ in 0..10 {
            let cmds = self.drain_cmds();
            if cmds.is_empty() {
                break;
            }
            for cmd in cmds {
                if let Command::Rpc { id, method, params } = cmd {
                    let res = match method.as_str() {
                        "profiles.list" => {
                            let list: Vec<Value> = profiles
                                .iter()
                                .map(|(n, d)| {
                                    json!({
                                        "name": n, "display_name": d, "is_default": *n == "default",
                                        "last_session": null, "canonical_session": null, "worker_session": null,
                                    })
                                })
                                .collect();
                            json!({ "profiles": list })
                        }
                        "session.list" if params["scope"] == "stored" => {
                            json!({ "sessions": sessions, "next_cursor": next_cursor })
                        }
                        "session.list" => json!({ "sessions": [] }),
                        "session.resume" | "session.attach" => {
                            let sid = params["session_id"].as_str().unwrap_or(resume_id);
                            json!({
                                "session_id": sid, "stored_session_id": sid,
                                "subscription_id": "sub-1", "replay_epoch": "ep-1",
                                "execution_generation": 1,
                                "messages": [
                                    { "role": "user", "content": "Hello Hermes", "id": "m-1" },
                                    { "role": "assistant", "content": "Working on it", "id": "m-2" }
                                ]
                            })
                        }
                        "model.options" => json!({
                            "model": "hermes-4", "provider": "nous",
                            "providers": [{ "slug": "nous", "name": "Nous", "models": ["hermes-4"],
                                "capabilities": { "hermes-4": { "context_window": 128000 } } }]
                        }),
                        "config.get" => json!({ "key": params["key"], "value": "medium" }),
                        "inbox.list" => json!({ "items": [], "unread_count": 0 }),
                        "projects.tree" => json!({ "projects": [] }),
                        "subagent.roster" => json!({ "entries": [] }),
                        "subagent.list" => json!({ "subagents": [] }),
                        "process.list" => json!({ "processes": [] }),
                        _ => json!({}),
                    };
                    self.send(Event::Result {
                        id,
                        result: Ok(res),
                    });
                }
            }
            self.vcx.executor().advance_clock(Duration::from_millis(25));
            self.vcx.run_until_parked();
        }
    }

    pub(super) fn default_sessions() -> Vec<Value> {
        vec![
            json!({ "session_id": "sess-1", "title": "Alpha thread", "last_active": 1_797_552_000.0, "project_id": "proj-1" }),
            json!({ "session_id": "sess-2", "title": "Beta thread", "last_active": 1_797_551_900.0 }),
        ]
    }

    fn seed_projects(&mut self) {
        self.win
            .update(&mut self.vcx, |ws, _, cx| {
                let projects: Vec<PortalProject> = (1..=5)
                    .map(|i| PortalProject {
                        id: format!("proj-{i}"),
                        connection_id: Some(ws.workspace.connection_id.clone()),
                        profile: Some("default".into()),
                        slug: format!("project-{i}"),
                        name: format!("project-{i}"),
                        primary_path: Some(format!("/tmp/project-{i}")),
                        session_count: Some(usize::from(i == 1)),
                        session_ids: if i == 1 {
                            vec!["sess-1".into()]
                        } else {
                            Vec::new()
                        },
                        ..PortalProject::default()
                    })
                    .collect();
                ws.live.cached_projects.insert("default".into(), projects);
                ws.live.cached_profile_usage.insert("default".into(), 1789);
                ws.workspace.sidebar.bots.sections = vec![AgentSection {
                    id: "sec-1".into(),
                    name: "Core".into(),
                }];
                ws.workspace.sidebar.bots.facts.insert(
                    "default".into(),
                    AgentFacts {
                        has_recent_chat: true,
                        ..AgentFacts::default()
                    },
                );
                ws.project_client_now(cx);
                cx.notify();
            })
            .expect("seed projects");
        self.vcx.run_until_parked();
    }

    pub(super) fn connect(
        &mut self,
        profiles: &[(&str, &str)],
        active_session: &str,
        reconnect: bool,
    ) {
        if !reconnect {
            self.win
                .update(&mut self.vcx, |ws, window, cx| {
                    let conn = Connection {
                        url: "http://127.0.0.1:18649".into(),
                        token: "synthetic-menustay-token".into(),
                        ..Default::default()
                    };
                    ws.connect_connection(conn, window, cx);
                })
                .expect("connect");
        }
        let _ = self.drain_cmds();
        self.send(Event::Connecting("dialing".into()));
        self.send(Event::Connected);
        self.vcx.run_until_parked();
        let sessions = Self::default_sessions();
        self.answer_rpcs(profiles, &sessions, active_session, "cursor-2");
        self.vcx.run_until_parked();
        if !reconnect && !active_session.is_empty() {
            self.win
                .update(&mut self.vcx, |ws, window, cx| {
                    // This in-memory peer answers inline, without a REST listener.
                    cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.one_use = true);
                    ws.handle_sidebar_action(
                        SidebarAction::SelectSession(active_session.into()),
                        window,
                        cx,
                    );
                    cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.one_use = false);
                })
                .expect("select session");
            self.answer_rpcs(profiles, &sessions, active_session, "cursor-2");
            self.vcx.run_until_parked();
            self.win
                .update(&mut self.vcx, |ws, _, cx| {
                    ws.shell.guidance.open = None;
                    cx.notify();
                })
                .expect("clear guidance");
            self.vcx.run_until_parked();
            self.seed_projects();
        }
        self.vcx.executor().advance_clock(Duration::from_millis(50));
        self.vcx.run_until_parked();
        self.answer_rpcs(profiles, &sessions, active_session, "cursor-2");
        self.redraw();
        let names: Vec<String> = self
            .win
            .read_with(&self.vcx, |ws, _| {
                ws.workspace
                    .sidebar
                    .agents
                    .iter()
                    .map(|a| a.profile.clone())
                    .collect()
            })
            .unwrap();
        if !reconnect {
            assert!(
                names.len() >= profiles.len(),
                "sidebar agents={names:?} expected={profiles:?}"
            );
        }
    }

    pub(super) fn redraw(&mut self) {
        let _ = self.win.update(&mut self.vcx, |_, w, cx| {
            w.refresh();
            cx.notify();
        });
        self.vcx.run_until_parked();
    }

    pub(super) fn notify_event(&mut self, sid: &str, kind: &str, payload: Value) {
        self.seq += 1;
        let params = json!({
            "type": kind, "session_id": sid, "subscription_id": "sub-1",
            "replay_epoch": "ep-1", "seq": self.seq, "execution_generation": 1,
            "payload": payload,
        });
        self.send(Event::Notification {
            method: "event".into(),
            params,
        });
        self.vcx.run_until_parked();
    }

    pub(super) fn right_click_at(&mut self, pos: gpui::Point<gpui::Pixels>) {
        self.vcx.simulate_event(MouseMoveEvent {
            position: pos,
            pressed_button: None,
            modifiers: Modifiers::none(),
        });
        self.vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Right,
            position: pos,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        self.vcx.run_until_parked();
        self.vcx.simulate_event(MouseUpEvent {
            button: MouseButton::Right,
            position: pos,
            modifiers: Modifiers::none(),
            click_count: 1,
        });
        self.vcx.executor().advance_clock(Duration::from_millis(25));
        self.vcx.run_until_parked();
        self.redraw();
    }

    pub(super) fn right_click_selector(&mut self, selector: &'static str) {
        let pos = self
            .vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing selector {selector}"))
            .center();
        self.right_click_at(pos);
    }

    fn move_into_selector(&mut self, selector: &'static str) {
        if let Some(bounds) = self.vcx.debug_bounds(selector) {
            self.vcx.simulate_event(MouseMoveEvent {
                position: bounds.center(),
                pressed_button: None,
                modifiers: Modifiers::none(),
            });
            self.vcx.run_until_parked();
        }
    }

    fn sidebar_misses(&mut self) -> usize {
        self.win
            .read_with(&self.vcx, |ws, _| {
                ws.live.project_cache.stats.sidebar_misses
            })
            .unwrap()
    }

    pub(super) fn emit_busy_wave(&mut self, profiles: &[(&str, &str)], sid: &str, round: u64) {
        let before = self.sidebar_misses();
        self.notify_event(
            sid,
            "message.delta",
            json!({ "text": format!(" chunk-{round}") }),
        );
        self.notify_event(
            sid,
            "session.updated",
            json!({
                "session_id": sid, "busy": true,
                "last_active": 1_797_552_100.0 + round as f64, "title": "Alpha thread",
            }),
        );
        self.win
            .update(&mut self.vcx, |_, _, cx| {
                cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                    if let Some(s) = g.0.sessions.iter_mut().find(|s| s.id == "sess-2") {
                        s.title = format!("Beta {round}");
                    }
                });
            })
            .expect("bump session title");
        self.notify_event(
            sid,
            "subagent.start",
            json!({
                "subagent_id": format!("sa-{round}"), "goal": "check logs",
                "status": "running", "started_at_ms": 1_797_552_000_000i64,
            }),
        );
        self.notify_event(
            sid,
            "subagent.progress",
            json!({
                "subagent_id": format!("sa-{round}"), "text": format!("step {round}"),
                "duration_ms": 1000 * round,
                "updated_at_ms": 1_797_552_000_000i64 + (1000 * round) as i64,
            }),
        );
        self.notify_event(
            sid,
            "process.updated",
            json!({ "id": "proc-1", "status": "running", "command": "cargo check" }),
        );
        self.send(Event::Notification {
            method: "event".into(),
            params: json!({ "type": "sessions.changed", "payload": { "profiles": ["default"] } }),
        });
        let updated_sessions = vec![
            json!({ "session_id": "sess-1", "title": "Alpha thread", "last_active": 1_797_552_100.0 + round as f64, "busy": true, "project_id": "proj-1" }),
            json!({ "session_id": "sess-2", "title": format!("Beta {round}"), "last_active": 1_797_551_950.0 }),
        ];
        self.win
            .update(&mut self.vcx, |_, _, cx| {
                cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
                    g.0.list(false);
                    g.0.refresh_agents();
                });
            })
            .expect("trigger list/roster refresh");
        self.answer_rpcs(profiles, &updated_sessions, sid, "cursor-2");
        self.vcx.run_until_parked();
        self.notify_event(
            sid,
            "subagent.complete",
            json!({ "subagent_id": format!("sa-{round}"), "status": "completed", "summary": "ok" }),
        );
        self.notify_event(
            sid,
            "message.complete",
            json!({ "content": format!("done {round}") }),
        );
        self.vcx.executor().advance_clock(Duration::from_millis(50));
        self.vcx.run_until_parked();
        self.answer_rpcs(profiles, &updated_sessions, sid, "cursor-2");
        self.redraw();
        let after = self.sidebar_misses();
        assert!(
            after > before,
            "busy wave {round} must rebuild sidebar (misses {before} -> {after})"
        );
    }

    pub(super) fn shutdown(&mut self) {
        let _ = self.win.update(&mut self.vcx, |_, _, cx| {
            if cx.has_global::<RuntimeGlobal>() {
                cx.update_global::<RuntimeGlobal, _>(|rt, _| rt.shutdown());
            }
        });
    }
}

#[gpui::test]
fn agent_menu_survives_busy_live_events_and_reconnect_and_65s_ticks(cx: &mut TestAppContext) {
    let profiles = [("default", "Hermes"), ("research", "Research")];
    let mut rig = LiveRig::open(cx, &profiles, "sess-1");
    let mut failures: Vec<String> = Vec::new();
    let check = |rig: &mut LiveRig, failures: &mut Vec<String>, label: &str| {
        rig.redraw();
        let state_open = rig
            .win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace
                    .sidebar
                    .gateway_menu
                    .as_ref()
                    .is_some_and(|m| format!("{m:?}").contains("\"default\""))
            })
            .unwrap();
        let drawn = rig.vcx.debug_bounds("sidebar-agent-menu").is_some();
        if !state_open || !drawn {
            failures.push(format!("{label}: state_open={state_open} drawn={drawn}"));
        }
    };

    rig.right_click_selector("portal-agent-chat-default");
    check(&mut rig, &mut failures, "after right press+release");

    rig.emit_busy_wave(&profiles, "sess-1", 1);
    check(&mut rig, &mut failures, "pointer still after busy wave 1");

    if rig.vcx.debug_bounds("sidebar-agent-menu").is_none() {
        rig.right_click_selector("portal-agent-chat-default");
    }
    rig.move_into_selector("sidebar-agent-menu");
    rig.emit_busy_wave(&profiles, "sess-1", 2);
    check(&mut rig, &mut failures, "pointer inside after busy wave 2");

    if rig.vcx.debug_bounds("sidebar-agent-menu").is_none() {
        rig.right_click_selector("portal-agent-chat-default");
    }
    rig.send(Event::Disconnected("network drop".into()));
    rig.vcx.run_until_parked();
    check(&mut rig, &mut failures, "while disconnected");
    rig.connect(&profiles, "sess-1", true);
    rig.answer_rpcs(
        &profiles,
        &LiveRig::default_sessions(),
        "sess-1",
        "cursor-2",
    );
    rig.vcx.run_until_parked();
    check(&mut rig, &mut failures, "after reconnect");

    if rig.vcx.debug_bounds("sidebar-agent-menu").is_none() {
        rig.right_click_selector("portal-agent-chat-default");
    }
    for sec in 1..=65u64 {
        rig.vcx.executor().advance_clock(Duration::from_secs(1));
        rig.vcx.run_until_parked();
        if sec % 15 == 0 {
            rig.emit_busy_wave(&profiles, "sess-1", 10 + sec);
        }
        rig.answer_rpcs(
            &profiles,
            &LiveRig::default_sessions(),
            "sess-1",
            "cursor-2",
        );
        rig.vcx.run_until_parked();
        let open = rig
            .win
            .read_with(&rig.vcx, |ws, _| {
                ws.workspace.sidebar.gateway_menu.is_some()
            })
            .unwrap();
        if !open {
            failures.push(format!("closed during 65s tick at sec={sec}"));
            break;
        }
    }
    check(&mut rig, &mut failures, "after 65s ticks");

    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(SidebarAction::DismissContextMenu, w, cx);
        })
        .unwrap();
    rig.redraw();
    rig.move_into_selector("portal-agent-chat-default");
    rig.redraw();
    let trigger = rig
        .vcx
        .debug_bounds("portal-agent-menu-trigger-default")
        .expect("three-dot trigger")
        .center();
    rig.vcx.simulate_click(trigger, Modifiers::none());
    rig.vcx.run_until_parked();
    rig.redraw();
    check(&mut rig, &mut failures, "after 3-dot click");
    rig.move_into_selector("sidebar-agent-ctx-section");
    rig.redraw();
    let sub_before = rig.vcx.debug_bounds("sidebar-agent-submenu").is_some();
    assert!(sub_before, "3-dot section submenu should open on hover");
    for round in 1..=6 {
        rig.vcx.executor().advance_clock(Duration::from_secs(10));
        rig.vcx.run_until_parked();
        rig.emit_busy_wave(&profiles, "sess-1", 99 + round);
        check(&mut rig, &mut failures, "3-dot menu during 60s refresh");
        assert!(rig.vcx.debug_bounds("sidebar-agent-submenu").is_some());
    }
    check(&mut rig, &mut failures, "3-dot menu after busy wave");
    if rig.vcx.debug_bounds("sidebar-agent-submenu").is_none() {
        failures.push("3-dot submenu vanished after busy wave".into());
    }

    rig.shutdown();
    assert!(
        failures.is_empty(),
        "agent menu failures:\n{}",
        failures.join("\n")
    );
}
