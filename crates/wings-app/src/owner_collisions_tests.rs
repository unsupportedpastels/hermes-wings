use std::collections::HashSet;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui::{
    Keystroke, Modifiers, MouseButton, MouseUpEvent, Pixels, PlatformInput, Point, TestAppContext,
    VisualTestContext, WindowHandle, point,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::fleet_roster::{FleetRoster, FleetRosterSource};
use wings_protocol::sidebar_model::{SidebarSession, pin_intent_key};
use wings_shell::model::{ShellAction, TabItem};
use wings_sidebar::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, SessionMenuOwner, SidebarAction,
};
use wings_ui::{Theme, menu_nav};

use super::owner_collisions::PinWriteHookGuard;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::drain_rpcs;
use crate::pin_sync_glue;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::{RuntimeOptions, install_test_guards};

const HOME_URL: &str = "http://127.0.0.1:18643";
type WriteRec = (String, String, String, bool);
type WriteGate = (
    mpsc::Sender<WriteRec>,
    Arc<Mutex<mpsc::Receiver<Result<bool, String>>>>,
);

#[path = "owner_collisions_extra_tests.rs"]
mod extra_tests;

fn owner(conn: &str, profile: &str) -> SessionMenuOwner {
    SessionMenuOwner {
        connection_id: Some(conn.into()),
        profile: Some(profile.into()),
    }
}

fn row(id: &str, profile: &str, pinned: bool) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: format!("{profile}-{id}"),
        relative_time: "5m".into(),
        profile: Some(profile.into()),
        connection_id: Some("local".into()),
        pinned,
        ..Default::default()
    }
}

fn agent(profile: &str, selected: bool) -> AgentCardModel {
    AgentCardModel {
        profile: profile.into(),
        display_name: profile.to_owned(),
        selected,
        ..Default::default()
    }
}

fn midpoint(
    vcx: &mut VisualTestContext,
    above: &'static str,
    below: &'static str,
) -> Point<Pixels> {
    let top = vcx.debug_bounds(above).unwrap().center();
    let bot = vcx.debug_bounds(below).unwrap().center();
    point(top.x, (top.y + bot.y) * 0.5)
}

fn drain_cmds(rx: &mut UnboundedReceiver<Command>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            Command::Rpc { method, .. } => out.push(method),
            Command::Fork { .. } => out.push("fork".into()),
            Command::Connect { .. } => out.push("connect".into()),
            _ => {}
        }
    }
    out
}

fn wait_for(vcx: &mut VisualTestContext, mut pred: impl FnMut(&mut VisualTestContext) -> bool) {
    for _ in 0..400 {
        vcx.run_until_parked();
        if pred(vcx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("condition not reached");
}

struct Rig {
    win: WindowHandle<Ws>,
    vcx: VisualTestContext,
    cmds: UnboundedReceiver<Command>,
    writes: Arc<Mutex<Vec<WriteRec>>>,
    _hook: PinWriteHookGuard,
}

impl Rig {
    fn open(cx: &mut TestAppContext, alpha_pinned: bool, gamma_pinned: bool) -> Self {
        Self::open_with_gate(cx, alpha_pinned, gamma_pinned, None)
    }

    fn open_with_gate(
        cx: &mut TestAppContext,
        alpha_pinned: bool,
        gamma_pinned: bool,
        gate: Option<WriteGate>,
    ) -> Self {
        install_test_guards();
        let writes: Arc<Mutex<Vec<WriteRec>>> = Arc::new(Mutex::new(Vec::new()));
        let rec = Arc::clone(&writes);
        let hook = PinWriteHookGuard::install(Arc::new(move |url, profile, sid, pinned| {
            let entry = (url.to_owned(), profile.to_owned(), sid.to_owned(), pinned);
            rec.lock().unwrap().push(entry.clone());
            if let Some((tx, rx)) = &gate {
                let _ = tx.send(entry);
                rx.lock().unwrap().recv().unwrap_or(Ok(pinned))
            } else {
                Ok(pinned)
            }
        }));
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: HOME_URL.into(),
            profile: "alpha".into(),
            token: "synthetic".into(),
            ..Default::default()
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        let rpcs = drain_rpcs(&mut rx);
        if let Some(roster) = rpcs.iter().find(|r| r.1 == "profiles.list") {
            c.event(Event::Result {
                id: roster.0,
                result: Ok(json!({
                    "profiles": [
                        {"name": "alpha", "last_session": null, "worker_session": null, "canonical_session": null},
                        {"name": "beta", "last_session": null, "worker_session": null, "canonical_session": null},
                        {"name": "gamma", "last_session": null, "worker_session": null, "canonical_session": null},
                    ]
                })),
            });
        }
        if let Some(list) = rpcs.iter().find(|r| r.1 == "session.list") {
            c.event(Event::Result {
                id: list.0,
                result: Ok(json!({"sessions": []})),
            });
        }
        let _ = drain_cmds(&mut rx);
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            cx.set_global(Pcg(c));
        });
        let win = cx.add_window(|w, cx| {
            let mut ws = Ws::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Connected,
                RuntimeOptions::default(),
                cx,
            );
            w.activate_window();
            ws.focus_composer(w, cx);
            ws.workspace.active_profile = "alpha".into();
            ws.workspace.connection_id = "local".into();
            ws.secondary.upstream().set_connection(Some(Connection {
                url: HOME_URL.into(),
                token: "synthetic".into(),
                ..Default::default()
            }));
            ws.live.connection_generation = 4;
            ws.live
                .cached_pinned
                .insert("beta".into(), HashSet::from(["twin".into()]));
            if alpha_pinned {
                ws.live.cached_pinned.insert(
                    "alpha".into(),
                    HashSet::from(["twin".into(), "pin-a".into(), "pin-b".into()]),
                );
            } else {
                ws.live.cached_pinned.insert(
                    "alpha".into(),
                    HashSet::from(["pin-a".into(), "pin-b".into()]),
                );
            }
            if gamma_pinned {
                ws.live
                    .cached_pinned
                    .insert("gamma".into(), HashSet::from(["twin".into()]));
            }
            let sb = &mut ws.workspace.sidebar;
            sb.connection_id = Some("local".into());
            sb.selected_agent = Some("alpha".into());
            sb.agents = vec![
                agent("alpha", true),
                agent("beta", false),
                agent("gamma", false),
            ];
            sb.pinned = vec![row("pin-a", "alpha", true), row("twin", "beta", true)];
            if gamma_pinned {
                sb.pinned.push(row("pin-mid", "alpha", true));
                sb.pinned.push(row("twin", "gamma", true));
            }
            sb.pinned.push(row("pin-b", "alpha", true));
            sb.agent_clusters.insert(
                "alpha".into(),
                vec![
                    BranchClusterModel::leaf(row("a-top", "alpha", false)),
                    BranchClusterModel::leaf(row("twin", "alpha", alpha_pinned)),
                    BranchClusterModel::leaf(row("a-bot", "alpha", false)),
                ],
            );
            sb.row_actions.generation = 4;
            pin_sync_glue::on_sync(&mut ws, cx);
            ws
        });
        let vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.background_executor.allow_parking();
        vcx.run_until_parked();
        let _ = drain_cmds(&mut rx);
        Self {
            win,
            vcx,
            cmds: rx,
            writes,
            _hook: hook,
        }
    }

    fn take_writes(&self) -> Vec<WriteRec> {
        std::mem::take(&mut *self.writes.lock().unwrap())
    }

    fn open_beta_unpin_menu(&mut self) -> Point<Pixels> {
        let pt = midpoint(
            &mut self.vcx,
            "sidebar-chat-row-pin-a",
            "sidebar-chat-row-pin-b",
        );
        self.vcx
            .simulate_mouse_down(pt, MouseButton::Right, Modifiers::none());
        self.vcx.run_until_parked();
        pt
    }

    fn key(&mut self, spec: &str) {
        let os = self.vcx.update(|_, cx| cx.platform_info().os);
        let ks = Keystroke::parse_with_os(spec, os).expect("keystroke");
        self.vcx.dispatch_keystroke(self.win.into(), ks);
        self.vcx.run_until_parked();
    }
}

#[gpui::test]
fn sideactions_app_red_pinned_twin_menu_is_unpin_only_and_unpinned_has_no_menu(
    cx: &mut TestAppContext,
) {
    let mut rig = Rig::open(cx, true, false);
    let unpinned_twin = midpoint(
        &mut rig.vcx,
        "sidebar-chat-row-a-top",
        "sidebar-chat-row-a-bot",
    );
    // Positive control: unique row keeps More on hover.
    let solo = rig
        .vcx
        .debug_bounds("sidebar-chat-row-a-top")
        .unwrap()
        .center();
    rig.vcx.simulate_mouse_move(solo, None, Modifiers::none());
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("sidebar-chat-more-a-top").is_some());

    // Unpinned twin: no More, no right-click menu, no Shift/Alt+Shift mutation.
    rig.vcx
        .simulate_mouse_move(unpinned_twin, None, Modifiers::none());
    rig.vcx.run_until_parked();
    assert!(rig.vcx.debug_bounds("sidebar-chat-more-twin").is_none());
    rig.vcx
        .simulate_mouse_down(unpinned_twin, MouseButton::Right, Modifiers::none());
    rig.vcx.simulate_click(unpinned_twin, Modifiers::shift());
    rig.vcx.simulate_click(
        unpinned_twin,
        Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::none()
        },
    );
    rig.vcx.run_until_parked();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .context_menu
                .is_none())
            .unwrap()
    );
    assert!(rig.take_writes().is_empty());
    assert!(drain_cmds(&mut rig.cmds).is_empty());

    // Direct OpenOwnedContextMenu for ambiguous ID before redraw is also refused.
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::OpenOwnedContextMenu(
                    "twin".into(),
                    false,
                    unpinned_twin,
                    owner("local", "alpha"),
                ),
                w,
                cx,
            );
        })
        .unwrap();
    rig.vcx.run_until_parked();
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .context_menu
                .is_none())
            .unwrap()
    );

    // Pinned twin (beta): Unpin-only menu, clicking Unpin sends ONLY beta to HOME_URL, keeping alpha's pin.
    rig.open_beta_unpin_menu();
    let unpin_btn = rig.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
    for forbidden in [
        "sidebar-ctx-rename",
        "sidebar-ctx-branch",
        "sidebar-ctx-archive",
        "sidebar-ctx-delete",
        "sidebar-ctx-open-tab",
    ] {
        assert!(
            rig.vcx.debug_bounds(forbidden).is_none(),
            "{forbidden} shown"
        );
    }
    let _ = drain_cmds(&mut rig.cmds);
    rig.vcx.simulate_click(unpin_btn, Modifiers::none());
    let writes_ref = Arc::clone(&rig.writes);
    wait_for(&mut rig.vcx, |_| !writes_ref.lock().unwrap().is_empty());
    assert_eq!(
        rig.take_writes(),
        vec![(HOME_URL.into(), "beta".into(), "twin".into(), false)]
    );
    rig.win
        .read_with(&rig.vcx, |ws, _| {
            assert!(ws.live.cached_pinned["alpha"].contains("twin"));
            assert!(!ws.live.cached_pinned["beta"].contains("twin"));
        })
        .unwrap();
}

#[gpui::test]
fn sideactions_app_keyboard_unpin_and_pending_disable(cx: &mut TestAppContext) {
    // Keyboard path: typeahead 'r' does nothing, Down selects Unpin, Enter unpins beta only.
    let mut rig = Rig::open(cx, false, false);
    rig.open_beta_unpin_menu();
    rig.key("r");
    assert_eq!(
        rig.vcx
            .update(|w, cx| menu_nav::active_cursor("sidebar-context-menu", w, cx)),
        None
    );
    rig.key("enter");
    assert!(rig.take_writes().is_empty());

    rig.key("down");
    assert_eq!(
        rig.vcx
            .update(|w, cx| menu_nav::active_label("sidebar-context-menu", w, cx)),
        Some("Unpin".into())
    );
    rig.key("down");
    assert_eq!(
        rig.vcx
            .update(|w, cx| menu_nav::active_label("sidebar-context-menu", w, cx)),
        Some("Unpin".into())
    );
    rig.key("escape");
    assert!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .workspace
                .sidebar
                .context_menu
                .is_none())
            .unwrap()
    );

    rig.open_beta_unpin_menu();
    rig.key("down");
    rig.key("enter");
    let writes_ref = Arc::clone(&rig.writes);
    wait_for(&mut rig.vcx, |_| !writes_ref.lock().unwrap().is_empty());
    assert_eq!(
        rig.take_writes(),
        vec![(HOME_URL.into(), "beta".into(), "twin".into(), false)]
    );

    // Pending pin write disables Unpin for both pointer and keyboard (both themes), sibling gamma stays enabled.
    let (sent_tx, sent_rx) = mpsc::channel();
    let (ack_tx, ack_rx) = mpsc::channel();
    let mut prig = Rig::open_with_gate(
        cx,
        false,
        true,
        Some((sent_tx, Arc::new(Mutex::new(ack_rx)))),
    );
    prig.win
        .update(&mut prig.vcx, |ws, _, cx| {
            ws.workspace
                .sidebar
                .row_actions
                .pending_pin_keys
                .insert(pin_intent_key(Some("local"), Some("beta"), "twin"));
            cx.notify();
        })
        .unwrap();
    prig.vcx.run_until_parked();
    let beta_pt = midpoint(
        &mut prig.vcx,
        "sidebar-chat-row-pin-a",
        "sidebar-chat-row-pin-mid",
    );
    for theme in [Theme::dark(), Theme::light()] {
        prig.win
            .update(&mut prig.vcx, |ws, _, cx| {
                ws.theme = theme;
                cx.notify();
            })
            .unwrap();
        prig.vcx
            .simulate_mouse_down(beta_pt, MouseButton::Right, Modifiers::none());
        prig.vcx.run_until_parked();
        assert!(prig.vcx.debug_bounds("sidebar-ctx-pin").is_none());
        let dis = prig
            .vcx
            .debug_bounds("sidebar-ctx-pin-disabled")
            .unwrap()
            .center();
        prig.vcx.simulate_click(dis, Modifiers::none());
        prig.key("down");
        prig.key("u");
        prig.key("enter");
        assert_eq!(
            prig.vcx
                .update(|w, cx| menu_nav::active_cursor("sidebar-context-menu", w, cx)),
            None
        );
        // Direct dispatch while pending is also ignored.
        prig.win
            .update(&mut prig.vcx, |ws, w, cx| {
                ws.handle_sidebar_action(
                    SidebarAction::UnpinOwnedSession {
                        session_id: "twin".into(),
                        owner: owner("local", "beta"),
                        generation: 4,
                    },
                    w,
                    cx,
                );
            })
            .unwrap();
        assert!(prig.take_writes().is_empty());
    }
    // Sibling gamma/twin stays enabled while beta/twin is pending.
    let gamma_pt = midpoint(
        &mut prig.vcx,
        "sidebar-chat-row-pin-mid",
        "sidebar-chat-row-pin-b",
    );
    prig.vcx
        .simulate_mouse_down(gamma_pt, MouseButton::Right, Modifiers::none());
    prig.vcx.run_until_parked();
    let en = prig.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
    prig.vcx.simulate_click(en, Modifiers::none());
    let got = sent_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(got, (HOME_URL.into(), "gamma".into(), "twin".into(), false));
    // While gamma's write is in flight, sidebar pending_pin_keys includes gamma's route key.
    let gkey = pin_intent_key(Some("local"), Some("gamma"), "twin");
    assert!(
        prig.win
            .read_with(&prig.vcx, |ws, _| {
                ws.workspace
                    .sidebar
                    .row_actions
                    .pending_pin_keys
                    .contains(&gkey)
            })
            .unwrap()
    );
    let _ = ack_tx.send(Ok(false));
    wait_for(&mut prig.vcx, |vcx| {
        prig.win
            .read_with(vcx, |ws, _| {
                ws.workspace.sidebar.row_actions.pending_pin_keys.is_empty()
            })
            .unwrap()
    });
}

#[gpui::test]
fn sideactions_app_retained_frame_and_authority_revalidation(cx: &mut TestAppContext) {
    // 0. Positive control: unchanged single-update MouseUp fires the pin write once.
    {
        let mut ctrl = Rig::open(cx, false, true);
        let bpt = midpoint(
            &mut ctrl.vcx,
            "sidebar-chat-row-pin-a",
            "sidebar-chat-row-pin-mid",
        );
        ctrl.vcx
            .simulate_mouse_down(bpt, MouseButton::Right, Modifiers::none());
        ctrl.vcx.run_until_parked();
        let upt = ctrl.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
        ctrl.vcx
            .simulate_mouse_down(upt, MouseButton::Left, Modifiers::none());
        ctrl.vcx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: upt,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                cx,
            );
        });
        let wref = Arc::clone(&ctrl.writes);
        wait_for(&mut ctrl.vcx, |_| !wref.lock().unwrap().is_empty());
        assert_eq!(
            ctrl.take_writes(),
            vec![(HOME_URL.into(), "beta".into(), "twin".into(), false)]
        );
    }
    #[derive(Clone, Copy)]
    enum Mutation {
        BumpGen,
        UnpinCache,
        RemoveSidebarRow,
        ArchiveMeta,
        DismissMenu,
        ReplaceWithGamma,
        DropAlias,
    }
    for m in [
        Mutation::BumpGen,
        Mutation::UnpinCache,
        Mutation::RemoveSidebarRow,
        Mutation::ArchiveMeta,
        Mutation::DismissMenu,
        Mutation::ReplaceWithGamma,
        Mutation::DropAlias,
    ] {
        let mut rig = Rig::open(cx, false, true);
        if matches!(m, Mutation::DropAlias) {
            rig.win
                .update(&mut rig.vcx, |ws, _, cx| {
                    ws.workspace.sidebar.pinned[1].connection_id = Some("home-alias".into());
                    ws.live.cached_fleet_roster = Some(FleetRoster {
                        sources: vec![
                            FleetRosterSource {
                                connection_id: "local".into(),
                                install_id: Some("gw-1".into()),
                                ..Default::default()
                            },
                            FleetRosterSource {
                                connection_id: "home-alias".into(),
                                install_id: Some("gw-1".into()),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    });
                    pin_sync_glue::on_sync(ws, cx);
                    cx.notify();
                })
                .unwrap();
            rig.vcx.run_until_parked();
        }
        let beta_pt = midpoint(
            &mut rig.vcx,
            "sidebar-chat-row-pin-a",
            "sidebar-chat-row-pin-mid",
        );
        rig.vcx
            .simulate_mouse_down(beta_pt, MouseButton::Right, Modifiers::none());
        rig.vcx.run_until_parked();
        let unpin_pt = rig.vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
        rig.vcx
            .simulate_mouse_down(unpin_pt, MouseButton::Left, Modifiers::none());

        // Single update closure without redraw: mutate root entity, confirm selector retained, release.
        rig.vcx.update(|w, cx| {
            let root = w.root::<Ws>().flatten().unwrap();
            root.update(cx, |ws, _| match m {
                Mutation::BumpGen => ws.live.connection_generation += 1,
                Mutation::UnpinCache => {
                    ws.live
                        .cached_pinned
                        .get_mut("beta")
                        .unwrap()
                        .remove("twin");
                }
                Mutation::RemoveSidebarRow => {
                    ws.workspace.sidebar.pinned.remove(1);
                }
                Mutation::ArchiveMeta => {
                    let meta = SidebarSession {
                        id: "twin".into(),
                        archived: true,
                        ..Default::default()
                    };
                    ws.live
                        .dirty_refresh
                        .session_meta
                        .replace("beta", vec![meta]);
                }
                Mutation::DismissMenu => {
                    ws.workspace.sidebar.dismiss_context_menu();
                }
                Mutation::ReplaceWithGamma => {
                    ws.workspace
                        .sidebar
                        .apply(SidebarAction::OpenUnpinContextMenu {
                            session_id: "twin".into(),
                            owner: owner("local", "gamma"),
                            generation: 4,
                            anchor: beta_pt,
                        });
                }
                Mutation::DropAlias => {
                    ws.live.cached_fleet_roster = None;
                }
            });
            w.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: unpin_pt,
                    modifiers: Modifiers::none(),
                    click_count: 1,
                }),
                cx,
            );
        });
        rig.vcx.run_until_parked();
        assert!(
            rig.take_writes().is_empty(),
            "stale retained release must send zero writes"
        );
    }

    // Foreign machine pinned twin direct dispatch is rejected; tab menu stays unaffected.
    let mut rig = Rig::open(cx, false, false);
    rig.win
        .update(&mut rig.vcx, |ws, w, cx| {
            ws.handle_sidebar_action(
                SidebarAction::UnpinOwnedSession {
                    session_id: "twin".into(),
                    owner: owner("remote-b", "beta"),
                    generation: 4,
                },
                w,
                cx,
            );
            ws.shell.tabs.push(TabItem::new("twin", "Twin"));
            ws.handle_shell_action(
                ShellAction::OpenTabMenu("twin".into(), Some((10.0, 10.0))),
                w,
                cx,
            );
        })
        .unwrap();
    rig.vcx.run_until_parked();
    assert!(rig.take_writes().is_empty());
    assert_eq!(
        rig.win
            .read_with(&rig.vcx, |ws, _| ws
                .shell
                .tab_context_menu
                .as_deref()
                .map(str::to_owned))
            .unwrap()
            .as_deref(),
        Some("twin")
    );
}
