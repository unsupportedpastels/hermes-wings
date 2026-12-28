//! Drive the mounted search rows, not the id-only menu actions.
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::live_client::refetch_tests::harness::drain_rpcs;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use gpui::{BorrowAppContext, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_protocol::api::{Command, Connection, Event};
use wings_protocol::core::Client;
use wings_protocol::core::saved_tabs::SavedTab;
use wings_sidebar::filter::SidebarOrdering::{self, Created, Updated};
use wings_sidebar::model::{BranchClusterModel, ChatRowModel, SidebarAction};

const URL: &str = "http://127.0.0.1:18643";

fn client() -> (Client, UnboundedReceiver<Command>) {
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.connect(Connection {
        url: URL.into(),
        profile: "alpha".into(),
        token: "synthetic".into(),
        ..Default::default()
    });
    c.event(Event::Connecting(String::new()));
    c.event(Event::Connected);
    let roster = drain_rpcs(&mut rx)
        .into_iter()
        .find(|r| r.1 == "profiles.list")
        .unwrap();
    let profiles = ["alpha", "beta"].map(|name| {
        json!({ "name":name, "last_session":null, "worker_session":null, "canonical_session":null })
    });
    c.event(Event::Result {
        id: roster.0,
        result: Ok(json!({"profiles": profiles})),
    });
    (c, rx)
}

fn row(profile: &str) -> ChatRowModel {
    ChatRowModel {
        id: "tip".into(),
        title: "Quartz".into(),
        profile: Some(profile.into()),
        connection_id: Some("local".into()),
        ..Default::default()
    }
}

fn calls(rx: &mut UnboundedReceiver<Command>) -> Vec<String> {
    let mut list = vec![];
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            Command::Rpc { method, params, .. } if method == "session.resume" => {
                println!("resume {params}");
                list.push(format!(
                    "resume:{}:{}",
                    params["profile"].as_str().unwrap(),
                    params["session_id"].as_str().unwrap()
                ));
            }
            Command::Rpc { method, .. } => list.push(method),
            Command::Fork { .. } => list.push("fork".into()),
            _ => panic!("unexpected command"),
        }
    }
    list
}

#[derive(Clone, Copy, Debug)]
enum Gesture {
    Ctrl,
    Cmd,
    Middle,
    CtrlShift,
    CmdShift,
}
use Gesture::*;

#[derive(Clone, Copy, Debug)]
enum Case {
    Pin,
    Nested,
    Dormant,
    Selected,
    Repaint,
    Reassigned,
    Reconnected,
    Rotated,
    Gone,
    Unknown,
    AfterRelease,
    Machine,
    ServerOnly,
}
use Case::*;

fn mount(
    cx: &mut TestAppContext,
    c: Client,
    case: Case,
    order: SidebarOrdering,
    reverse: bool,
) -> gpui::WindowHandle<Ws> {
    cx.update(|cx| {
        register_globals(cx, Default::default(), None);
        cx.set_global(Pcg(c));
    });
    cx.add_window(|w, cx| {
        let mut ws = Ws::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Connected,
            Default::default(),
            cx,
        );
        ws.live.connection_generation += 1;
        ws.sync_live_after(w, cx);
        crate::workspace::workspace_panes::on_composer_changed(&mut ws, "keep this draft", cx);
        ws.sync_composer_input(cx);
        ws.workspace
            .sidebar
            .apply(SidebarAction::SetSearch("quartz".into()));
        crate::chat_search::sync_with_http(&mut ws, None, cx);
        let sb = &mut ws.workspace.sidebar;
        sb.filter.ordering = order;
        sb.pinned.push(ChatRowModel {
            pinned: true,
            ..row(match case {
                Unknown => "missing",
                ServerOnly => "alpha",
                _ => "beta",
            })
        });
        let mut cluster = BranchClusterModel::leaf(ChatRowModel {
            id: "root".into(),
            ..row("alpha")
        });
        cluster.children.push(ChatRowModel {
            is_branch_child: true,
            parent_session_id: Some("root".into()),
            title: "Other".into(),
            ..row("alpha")
        });
        sb.clusters.push(cluster);
        let hits = &mut sb.chat_list.search.rows;
        *hits = vec![row("alpha"), row("beta")];
        if reverse {
            hits.reverse();
        }
        ws
    })
}

fn press(
    v: &mut VisualTestContext,
    win: gpui::WindowHandle<Ws>,
    case: Case,
    button: MouseButton,
    mods: Modifiers,
    draw: bool,
) {
    let pin = v.debug_bounds("sidebar-pinned-scroll").unwrap();
    let pos = if matches!(case, ServerOnly) {
        let point = v.debug_bounds("sidebar-cluster-tip").unwrap().center();
        assert!(!pin.contains(&point));
        point
    } else if matches!(case, Nested | Selected) {
        let root = v.debug_bounds("sidebar-chat-row-root").unwrap();
        let cluster = v.debug_bounds("sidebar-cluster-root").unwrap();
        let point = gpui::point(root.center().x, cluster.bottom() - pin.size.height / 2.0);
        assert!(point.y > root.bottom() && !pin.contains(&point));
        point
    } else {
        pin.center()
    };
    if matches!(case, AfterRelease) {
        // The visual test driver's mouse-up also drains deferred window creation.
        // Dispatch inside the update to reconnect between those two operations.
        win.update(v, |ws, w, cx| {
            use wings_sidebar::chat_list::{ChatListAction, SearchDestination};
            let target = ws.workspace.sidebar.owned_search_target().unwrap();
            assert_eq!(target.profile, "beta");
            let open = ChatListAction::OpenSearchResult {
                destination: SearchDestination::NewWindow,
                target,
                generation: ws.live.connection_generation,
                pinned: true,
            };
            ws.handle_sidebar_action(SidebarAction::ChatList(open), w, cx);
            assert!(ws.live.multi_window_pinned);
            ws.live.connection_generation += 1;
            crate::chat_search::sync_with_http(ws, None, cx);
        })
        .unwrap();
    } else {
        v.simulate_mouse_down(pos, button, mods);
        win.update(v, |ws, _, cx| {
            let pin = &mut ws.workspace.sidebar.pinned[0];
            match case {
                Repaint => pin.title = "Quartz updated".into(),
                Reassigned => pin.profile = Some("alpha".into()),
                Reconnected => {
                    ws.live.connection_generation += 1;
                    crate::chat_search::sync_with_http(ws, None, cx);
                }
                Rotated => {
                    pin.id = "latest".into();
                    pin.lineage_ids.push("tip".into());
                }
                Machine => {
                    ws.workspace.connection_id = "away".into();
                    crate::workspace_mutations::agent_order_glue::sync_connection_id(ws);
                }
                Gone => {
                    ws.workspace.sidebar.pinned.clear();
                }
                _ => {}
            }
            if draw {
                cx.notify();
            }
        })
        .unwrap();
        if draw {
            v.run_until_parked();
        }
        v.simulate_mouse_up(pos, button, mods);
    }
    v.run_until_parked();
}

fn connect_beta(v: &mut VisualTestContext, rx: &mut UnboundedReceiver<Command>, window: bool) {
    let (slot, mut commands) = match rx.try_recv() {
        Ok(Command::Fork { slot, commands }) => (slot, commands),
        Ok(Command::Rpc { method, params, .. }) => {
            panic!("alpha got {method} {params}; expected beta fork")
        }
        _ => panic!("expected beta fork"),
    };
    let Ok(Command::Connect(account)) = commands.try_recv() else {
        panic!("expected beta connection")
    };
    assert_eq!(
        (account.url.as_str(), account.profile.as_str()),
        (URL, "beta")
    );
    assert!(calls(&mut commands).is_empty());
    v.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for e in [Event::Connecting(String::new()), Event::Connected] {
                g.0.event(Event::Agent {
                    slot,
                    event: Box::new(e),
                });
            }
        })
    });
    let beta = calls(&mut commands);
    println!("beta={beta:?}");
    // A new window restores the global selection before Connected; list and
    // settings reads then wait for that window's normal read_when_shown.
    if window {
        assert_eq!(beta, ["resume:beta:tip"]);
    } else {
        assert_eq!(
            beta,
            [
                "resume:beta:tip",
                "session.list",
                "session.list",
                "model.options",
                "config.get",
                "inbox.list",
                "provider.auth.status",
                "config.get"
            ]
        );
    }
}

fn exercise(
    cx: &mut TestAppContext,
    gesture: Gesture,
    case: Case,
    order: SidebarOrdering,
    reverse: bool,
    draw: bool,
) {
    crate::install_test_guards();
    let (mut c, mut rx) = client();
    let window = matches!(gesture, CtrlShift | CmdShift);
    let nested = matches!(case, Nested | Selected);
    let original = c.tabs[c.selected].view_id;
    if matches!(case, Selected | Dormant) {
        c.tabs[0].chat.stored = "tip".into();
        c.tabs[0].chat.id = "alpha-runtime".into();
    }
    let sleeper = matches!(case, Dormant).then(|| {
        let saved = SavedTab {
            agent: "beta".into(),
            chat: "tip".into(),
            ..Default::default()
        };
        let view = c.restore_tabs(&[saved])[0].unwrap();
        assert!(c.tabs[1].is_asleep());
        c.tabs[1].draft = "beta draft".into();
        view
    });
    let count = c.tabs.len();
    let win = mount(cx, c, case, order, reverse);
    let mut v = VisualTestContext::from_window(win.into(), cx);
    v.run_until_parked();
    let startup = calls(&mut rx);
    println!("{gesture:?} {case:?} {order:?} reverse={reverse} draw={draw} startup={startup:?}");
    if matches!(case, Selected | Dormant) {
        assert_eq!(
            startup,
            [
                "session.control.read",
                "subagent.roster",
                "subagent.list",
                "process.list",
                "projects.tree",
                // The Inbox button counts both agents.
                "inbox.list",
                "inbox.list"
            ]
        );
    } else {
        let lists = [
            "subagent.roster",
            "projects.tree",
            "inbox.list",
            "inbox.list",
        ];
        assert_eq!(startup, lists);
    }
    let mods = Modifiers {
        control: matches!(gesture, Ctrl | CtrlShift),
        platform: matches!(gesture, Cmd | CmdShift),
        shift: window,
        ..Modifiers::none()
    };
    let button = if matches!(gesture, Middle) {
        MouseButton::Middle
    } else {
        MouseButton::Left
    };
    press(&mut v, win, case, button, mods, draw);
    let windows = v.update(|_, cx| {
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<Ws>())
            .filter(|h| h.window_id() != win.window_id())
            .collect::<Vec<_>>()
    });
    if matches!(
        case,
        Reassigned | Reconnected | Rotated | Gone | Unknown | Machine | AfterRelease
    ) {
        assert_eq!(calls(&mut rx), Vec::<String>::new());
        assert!(windows.is_empty());
        v.read(|cx| {
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs.len(), count);
            assert_eq!(c.tabs[c.selected].view_id, original);
            assert_eq!(c.tabs[c.selected].draft, "keep this draft");
        });
        win.update(&mut v, |ws, _, cx| {
            assert_eq!(ws.workspace.composer.text, "keep this draft");
            assert_eq!(ws.composer_input.read(cx).text(), "keep this draft");
            cx.notify();
        })
        .unwrap();
        if matches!(case, Reassigned) {
            v.run_until_parked();
            let point = v.debug_bounds("sidebar-pinned-scroll").unwrap().center();
            v.simulate_mouse_down(point, button, mods);
            v.simulate_mouse_up(point, button, mods);
            assert_eq!(calls(&mut rx), ["resume:alpha:tip"]);
        }
        return;
    }
    if !nested {
        connect_beta(&mut v, &mut rx, window);
    }
    let alpha = calls(&mut rx);
    println!("alpha={alpha:?}");
    assert_eq!(windows.len(), usize::from(window));
    let target = if window { windows[0] } else { win };
    let expected = if nested { "alpha" } else { "beta" };
    target
        .update(&mut v, |ws, _, cx| {
            let c = &cx.global::<Pcg>().0;
            let view = displayed_view_id(ws).unwrap();
            let tab = &c.tabs[c.index_of(view).unwrap()];
            assert_eq!(ws.workspace.active_profile, expected);
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("tip"));
            println!(
                "selected={} displayed={view} profile={} draft={}",
                c.selected, tab.profile, tab.draft
            );
            assert_eq!(
                (tab.profile.as_str(), tab.chat.stored.as_str()),
                (expected, "tip")
            );
            assert_eq!(
                c.tabs[c.selected].view_id,
                if window { original } else { view }
            );
            assert_eq!(
                c.tabs.len(),
                count + usize::from(matches!(case, Pin | Nested | Repaint | ServerOnly))
            );
            assert_eq!(c.tabs[0].draft, "keep this draft");
            if let Some(sleep) = sleeper {
                assert_eq!(view, sleep);
                assert!(!tab.is_asleep());
                assert_eq!(ws.workspace.composer.text, "beta draft");
                assert_eq!(ws.composer_input.read(cx).text(), "beta draft");
            }
        })
        .unwrap();
    if window {
        win.update(&mut v, |ws, _, _| {
            assert_eq!(displayed_view_id(ws), Some(original));
            assert_eq!(ws.workspace.active_profile, "alpha");
            assert_eq!(ws.workspace.composer.text, "keep this draft");
        })
        .unwrap();
    }
    let expected_calls = if matches!(case, Nested) {
        vec!["resume:alpha:tip"]
    } else {
        vec![]
    };
    assert_eq!(alpha, expected_calls);
}

macro_rules! mounted {
    ($name:ident,$gesture:ident,$case:ident,$order:ident,$reverse:literal,$draw:literal) => {
        #[gpui::test]
        fn $name(cx: &mut TestAppContext) {
            exercise(cx, $gesture, $case, $order, $reverse, $draw);
        }
    };
}
mounted!(ctrl_pin, Ctrl, Pin, Updated, false, false);
mounted!(
    window_unavailable,
    CtrlShift,
    Unknown,
    Updated,
    false,
    false
);
mounted!(tab_unavailable, Ctrl, Unknown, Updated, false, false);
mounted!(ctrl_window_pin, CtrlShift, Pin, Created, false, false);
mounted!(
    cmd_window_selected,
    CmdShift,
    Selected,
    Updated,
    true,
    false
);
mounted!(cmd_pin, Cmd, Pin, Created, true, false);
mounted!(middle_pin, Middle, Pin, Updated, true, false);
mounted!(ctrl_window_nested, CtrlShift, Nested, Updated, false, false);
mounted!(cmd_window_nested, CmdShift, Nested, Created, true, false);
mounted!(ctrl_dormant, Ctrl, Dormant, Created, false, false);
mounted!(cmd_window_dormant, CmdShift, Dormant, Updated, true, false);
mounted!(middle_selected, Middle, Selected, Updated, false, false);
mounted!(cmd_repaint, Cmd, Repaint, Updated, true, true);
mounted!(middle_stale, Middle, Reassigned, Updated, true, false);
mounted!(middle_redrawn, Middle, Reassigned, Updated, true, true);
mounted!(cmd_stale, CmdShift, Reconnected, Created, false, false);
mounted!(cmd_redrawn, CmdShift, Reconnected, Created, false, true);
mounted!(ctrl_stale, Ctrl, Rotated, Updated, true, false);
mounted!(ctrl_redrawn, Ctrl, Rotated, Updated, true, true);
mounted!(window_removed, CtrlShift, Gone, Updated, false, false);
mounted!(late_window, CmdShift, AfterRelease, Updated, false, false);
mounted!(machine, Ctrl, Machine, Created, false, false);
mounted!(machine_redrawn, Ctrl, Machine, Created, false, true);
mounted!(middle_server, Middle, ServerOnly, Updated, true, false);
mounted!(window_server, CtrlShift, ServerOnly, Created, false, false);
