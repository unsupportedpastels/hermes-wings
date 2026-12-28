use gpui::{
    Modifiers, MouseButton, TestAppContext, VisualTestContext as Vcx, WindowHandle, point, px,
};
use wings_sidebar::model::{
    BranchClusterModel, ChatRowModel, SessionDotState, SidebarAction as Sa,
};

use super::tests::{Rx, click, project, sent, window};
use super::*;

type Win = WindowHandle<WingsWorkspace>;

fn chat(id: &str, at: f64) -> BranchClusterModel {
    BranchClusterModel {
        parent: ChatRowModel {
            id: id.into(),
            title: format!("Chat {id}"),
            profile: Some("default".into()),
            updated_at_bits: at.to_bits(),
            ..ChatRowModel::default()
        },
        ..BranchClusterModel::default()
    }
}

/// Shows `clusters` as the active agent's loose chats, with no project.
fn show(win: Win, vcx: &mut Vcx, clusters: Vec<BranchClusterModel>, projects: bool) {
    win.update(vcx, |ws, _, cx| {
        let sidebar = &mut ws.workspace.sidebar;
        sidebar.agent_clusters.clear();
        if !projects {
            sidebar.projects.clear();
            sidebar.agent_projects.clear();
        }
        for agent in &mut sidebar.agents {
            if agent.selected {
                sidebar
                    .agent_clusters
                    .insert(agent.profile.clone(), clusters.clone());
            }
        }
        sidebar.clusters = clusters;
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
}

fn order(win: Win, vcx: &mut Vcx, ids: &[&'static str]) -> Vec<&'static str> {
    let mut rows: Vec<(f32, &'static str)> = ids
        .iter()
        .map(|id| {
            let name: &'static str = Box::leak(format!("sidebar-chat-row-{id}").into_boxed_str());
            let bounds = vcx.debug_bounds(name).expect(name);
            (f32::from(bounds.top()), *id)
        })
        .collect();
    let _ = win;
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, id)| id).collect()
}

fn drag(vcx: &mut Vcx, from: &'static str, to: &'static str) {
    let start = vcx.debug_bounds(from).expect(from).center();
    let end = vcx.debug_bounds(to).expect(to).center();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        start + point(px(6.0), px(6.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
}

#[gpui::test]
fn chats_are_arranged_by_drag_and_by_keyboard(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    show(
        win,
        &mut vcx,
        vec![chat("a", 3.0), chat("b", 2.0), chat("c", 1.0)],
        false,
    );
    let ids = ["a", "b", "c"];
    assert_eq!(order(win, &mut vcx, &ids), ["a", "b", "c"]);
    drag(&mut vcx, "sidebar-chat-row-c", "sidebar-chat-row-a");
    assert_eq!(order(win, &mut vcx, &ids), ["c", "a", "b"]);

    win.update(&mut vcx, |ws, w, cx| {
        let action = LayoutAction::NudgeChat {
            profile: Some("default".into()),
            session: "c".into(),
            pins: false,
            up: false,
        };
        ws.handle_sidebar_action(Sa::Layout(action), w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(order(win, &mut vcx, &ids), ["a", "c", "b"]);
    assert!(
        sent(&mut rx).is_empty(),
        "an order is kept on this computer"
    );
}

#[gpui::test]
fn projects_are_arranged_by_drag_within_their_agent(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    let (from, onto) = ("sidebar-project-row-p_2", "sidebar-project-row-p_1");
    // The last row called p_1 belongs to the other agent, which refuses the drop.
    drag(&mut vcx, from, onto);
    win.update(&mut vcx, |ws, _, cx| {
        assert!(ws.workspace.sidebar.layout.projects.is_empty());
        ws.workspace.sidebar.agent_projects.remove("ops");
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    drag(&mut vcx, from, onto);
    win.read_with(&vcx, |ws, _| {
        let orders = &ws.workspace.sidebar.layout.projects;
        assert_eq!(orders.values().next().unwrap(), &["p_2", "p_1"]);
    })
    .unwrap();
    assert!(sent(&mut rx).is_empty());
}

#[gpui::test]
fn a_chat_from_another_machine_is_not_filed_here(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    let file = |vcx: &mut Vcx, machine: &str, profile: &str| {
        win.update(vcx, |ws, w, cx| {
            ws.shell.toasts.clear();
            let action = LayoutAction::FileChat {
                profile: Some(profile.into()),
                session: "s".into(),
                machine: machine.into(),
                project: ProjectTarget {
                    owner: Some(ProjectOwner {
                        connection_id: None,
                        profile: "default".into(),
                    }),
                    id: "p_1".into(),
                },
            };
            ws.handle_sidebar_action(Sa::Layout(action), w, cx);
            ws.shell.toasts.len()
        })
        .unwrap()
    };
    let own = win
        .read_with(&vcx, |ws, _| {
            let id = ws.workspace.sidebar.connection_id.clone();
            wings_sidebar::agents::agent_order::machine_order_key(id.as_deref())
        })
        .unwrap();
    assert_eq!(file(&mut vcx, "lab", "default"), 0);
    assert_eq!(file(&mut vcx, &own, "ops"), 0);
    // Its own chat reaches the move, which says it is offline here.
    assert_eq!(file(&mut vcx, &own, "default"), 1);
    assert!(sent(&mut rx).is_empty());
}

#[gpui::test]
fn show_more_opens_one_agent_and_goes_back(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    let many = (0..40).map(|i| chat(&format!("n{i}"), 40.0 - f64::from(i)));
    show(win, &mut vcx, many.collect(), false);
    let last = "sidebar-chat-row-n39";
    assert!(vcx.debug_bounds(last).is_none());
    use wings_sidebar::chat_list::ChatListAction as Act;
    for shown in [true, false] {
        win.update(&mut vcx, |ws, w, cx| {
            let steps = if shown { 4 } else { 1 };
            for _ in 0..steps {
                let profile = "default".to_owned();
                let act = if shown {
                    Act::ShowMore(profile)
                } else {
                    Act::ShowLess(profile)
                };
                ws.handle_sidebar_action(Sa::ChatList(act), w, cx);
            }
        })
        .unwrap();
        vcx.run_until_parked();
        assert_eq!(vcx.debug_bounds(last).is_some(), shown);
    }
    assert!(sent(&mut rx).is_empty(), "Show more reads nothing");
}

#[gpui::test]
fn loading_failed_and_no_match_are_said(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    let set = |vcx: &mut Vcx, list: ListState, query: &str| {
        win.update(vcx, |ws, _, cx| {
            let sidebar = &mut ws.workspace.sidebar;
            sidebar.projects.clear();
            sidebar.agent_projects.clear();
            sidebar.clusters.clear();
            sidebar.agent_clusters.clear();
            sidebar.layout.list = list;
            sidebar.search_query = query.into();
            cx.notify();
        })
        .unwrap();
        vcx.run_until_parked();
    };
    set(&mut vcx, ListState::Loading, "");
    assert!(vcx.debug_bounds("sidebar-skeleton").is_some());
    set(&mut vcx, ListState::Ready, "zzz");
    assert!(vcx.debug_bounds("sidebar-no-match").is_some());
    assert!(vcx.debug_bounds("sidebar-skeleton").is_none());
    assert!(
        vcx.debug_bounds("portal-agent-card-default").is_none(),
        "only the note"
    );

    // The client's own failure is shown, and Retry reads the chat list and nothing else.
    set(&mut vcx, ListState::Ready, "");
    let list = |rx: &mut Rx| {
        let calls = sent(rx);
        let lists = calls.iter().all(|c| c.1 == "session.list");
        assert!(lists, "only the chat list: {calls:?}");
        calls
    };
    let _ = sent(&mut rx);
    vcx.update(|_, cx| {
        cx.update_global::<Pcg, _>(|g, _| {
            for id in 1..20 {
                let result = Err("unavailable".into());
                g.0.event(wings_protocol::api::Event::Result { id, result });
            }
        });
    });
    win.update(&mut vcx, |ws, _, cx| {
        sync_list_state(ws, cx);
        assert_eq!(ws.workspace.sidebar.layout.list, ListState::Failed);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    let _ = sent(&mut rx);
    click(&mut vcx, "sidebar-load-retry");
    assert!((1..=2).contains(&list(&mut rx).len()));
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.sidebar.layout.list, ListState::Loading);
    })
    .unwrap();
}

#[gpui::test]
fn mark_all_read_clears_every_mark_and_sends_nothing(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    assert!(vcx.debug_bounds("sidebar-mark-all-read").is_none());
    let mut unread = chat("u", 1.0);
    unread.parent.unread = true;
    unread.parent.dot_state = SessionDotState::Unread;
    show(win, &mut vcx, vec![unread], true);
    click(&mut vcx, "sidebar-mark-all-read");
    assert!(vcx.debug_bounds("sidebar-mark-all-read").is_none());
    assert!(sent(&mut rx).is_empty());
}

#[gpui::test]
fn a_local_project_edit_leaves_the_others_alone(cx: &mut TestAppContext) {
    let (win, mut vcx, _rx) = window(cx);
    win.update(&mut vcx, |ws, _, _| {
        let undo = local::edit(ws, "default", "p_1", |p| p.name = "New".into());
        let list = ws.live.cached_projects.get_mut("default").unwrap();
        list.push(project("p_3", "Added meanwhile", None));
        undo.restore(ws);
        let names = super::tests::names(ws, "default");
        assert_eq!(names, ["Alpha", "Beta", "Added meanwhile"]);
    })
    .unwrap();
}

#[gpui::test]
fn pinned_hides_its_details_and_resizes(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = window(cx);
    win.update(&mut vcx, |ws, _, cx| {
        let pins = (0..12).map(|i| ChatRowModel {
            pinned: true,
            agent_label: Some("Hermes".into()),
            ..chat(&format!("p{i}"), 20.0 - f64::from(i)).parent
        });
        ws.workspace.sidebar.pinned = pins.collect();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    click(&mut vcx, "sidebar-pinned-details");
    let layout = |vcx: &Vcx| {
        win.read_with(vcx, |ws, _| ws.workspace.sidebar.layout.clone())
            .unwrap()
    };
    assert!(layout(&vcx).pins_compact);
    let folded = win.read_with(&vcx, |ws, _| {
        ws.workspace.sidebar.collapsed_sections.clone()
    });
    assert!(folded.unwrap().is_empty(), "the eye does not fold Pinned");

    let handle = "sidebar-pinned-resize";
    let before = vcx.debug_bounds("sidebar-pinned").unwrap().size.height;
    let start = vcx.debug_bounds(handle).expect(handle).center();
    let up = |vcx: &mut Vcx, y: f32| {
        let left = MouseButton::Left;
        vcx.simulate_mouse_move(start + point(px(0.0), px(y)), left, Modifiers::none());
    };
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    up(&mut vcx, -10.0);
    up(&mut vcx, -80.0);
    vcx.run_until_parked();
    let end = start + point(px(0.0), px(-80.0));
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    let after = vcx.debug_bounds("sidebar-pinned").unwrap().size.height;
    let moved = f32::from(before - after);
    assert!((70.0..=90.0).contains(&moved), "{moved}");
    assert!(layout(&vcx).pins_height.is_some());
    assert!(sent(&mut rx).is_empty());
}
