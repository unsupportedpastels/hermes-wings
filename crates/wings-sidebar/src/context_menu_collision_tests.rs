use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    Context, IntoElement, Modifiers, MouseButton, ParentElement, Pixels, Point, Render, Styled,
    TestAppContext, VisualTestContext, Window, WindowHandle, div, point, size,
};
use wings_protocol::sidebar_model::{SessionDotState, pin_intent_key};
use wings_ui::Theme;
use wings_ui::scale::px;

use crate::chat_list::{ChatListAction, SearchDestination};
use crate::context_menu::context_menu_extra::SessionMenuOwner;
use crate::filter::{SidebarOrdering, SidebarStatusBucket};
use crate::fleet_state::{FleetAction, RemoteChats};
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, FleetAgentRow, FleetMachineGroup,
    HostConnectionState, ProjectRowModel, SidebarAction, SidebarState, encode_fleet_agent_target,
};

type Log = Rc<RefCell<Vec<SidebarAction>>>;

pub(super) struct Host {
    pub(super) state: SidebarState,
    theme: Theme,
    log: Log,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let host = cx.entity().downgrade();
        div().size_full().child(crate::view::render_sidebar(
            &self.state,
            &self.theme,
            move |action, window, cx| {
                let _ = host.update(cx, |host, cx| {
                    if !matches!(
                        action,
                        SidebarAction::PointAtAgent(..) | SidebarAction::PointAtChat(..)
                    ) {
                        host.log.borrow_mut().push(action.clone());
                    }
                    match &action {
                        SidebarAction::OpenOwnedContextMenu(sid, pinned, anchor, _) => {
                            host.state.apply(SidebarAction::OpenContextMenu {
                                session_id: sid.clone(),
                                pinned: *pinned,
                                anchor: *anchor,
                            });
                        }
                        _ => {
                            host.state.apply(action);
                        }
                    }
                    cx.notify();
                });
                window.refresh();
            },
        ))
    }
}

pub(super) fn open(
    cx: &mut TestAppContext,
    state: SidebarState,
    theme: Theme,
) -> (WindowHandle<Host>, VisualTestContext, Log) {
    let log = Log::default();
    let sink = Rc::clone(&log);
    let win = cx.open_window(size(px(360.0), px(900.0)), move |_, _| Host {
        state,
        theme,
        log: sink,
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();
    (win, vcx, log)
}

pub(super) fn agent(profile: &str, selected: bool) -> AgentCardModel {
    AgentCardModel {
        profile: profile.into(),
        display_name: profile.to_owned(),
        selected,
        ..Default::default()
    }
}

pub(super) fn chat(id: &str, profile: &str, pinned: bool) -> ChatRowModel {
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

pub(super) fn owner(conn: &str, profile: &str) -> SessionMenuOwner {
    SessionMenuOwner {
        connection_id: Some(conn.into()),
        profile: Some(profile.into()),
    }
}

pub(super) fn base_state() -> SidebarState {
    SidebarState {
        connection_id: Some("local".into()),
        selected_agent: Some("alpha".into()),
        agents: vec![agent("alpha", true), agent("beta", false)],
        ..Default::default()
    }
}

fn twin_state(alpha_pinned: bool, beta_pinned: bool) -> SidebarState {
    use crate::filter::encode_sort_f64;
    let at = |id: &str, profile: &str, pinned: bool, ts: f64| ChatRowModel {
        updated_at_bits: encode_sort_f64(ts),
        created_at_bits: encode_sort_f64(ts),
        ..chat(id, profile, pinned)
    };
    let mut sb = base_state();
    let mut a_list = vec![BranchClusterModel::leaf(at(
        "above-a", "alpha", false, 300.0,
    ))];
    if alpha_pinned {
        sb.pinned.push(at("twin", "alpha", true, 200.0));
    } else {
        a_list.push(BranchClusterModel::leaf(at("twin", "alpha", false, 200.0)));
    }
    a_list.push(BranchClusterModel::leaf(at(
        "below-a", "alpha", false, 100.0,
    )));
    sb.agent_clusters.insert("alpha".into(), a_list);
    if beta_pinned {
        sb.pinned.push(at("twin", "beta", true, 200.0));
    } else {
        sb.agent_clusters.insert(
            "beta".into(),
            vec![BranchClusterModel::leaf(at("twin", "beta", false, 200.0))],
        );
    }
    sb
}

pub(super) fn midpoint(
    vcx: &mut VisualTestContext,
    above: &'static str,
    below: &'static str,
) -> Point<Pixels> {
    let top = vcx
        .debug_bounds(above)
        .unwrap_or_else(|| panic!("missing {above}"))
        .center();
    let bot = vcx
        .debug_bounds(below)
        .unwrap_or_else(|| panic!("missing {below}"))
        .center();
    point(top.x, (top.y + bot.y) * 0.5)
}

pub(super) fn hover(vcx: &mut VisualTestContext, at: Point<Pixels>) {
    vcx.simulate_mouse_move(at, None, Modifiers::none());
    vcx.run_until_parked();
}

fn start_drag(vcx: &mut VisualTestContext, at: Point<Pixels>) -> bool {
    let to = point(at.x + px(40.0), at.y);
    vcx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    vcx.run_until_parked();
    let active = vcx.update(|_, cx| cx.has_active_drag());
    vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    active
}

const NON_UNPIN_SELECTORS: [&str; 11] = [
    "sidebar-ctx-open-tab",
    "sidebar-ctx-new-window",
    "sidebar-ctx-rename",
    "sidebar-ctx-read",
    "sidebar-ctx-appearance",
    "sidebar-ctx-copy-id",
    "sidebar-ctx-branch",
    "sidebar-ctx-export",
    "sidebar-ctx-move-project",
    "sidebar-ctx-archive",
    "sidebar-ctx-delete",
];

#[gpui::test]
fn sideactions_red_unpinned_twins_hide_more_and_block_right_click_mutations_and_drag(
    cx: &mut TestAppContext,
) {
    for ordering in [SidebarOrdering::Updated, SidebarOrdering::Created] {
        for theme in [Theme::dark(), Theme::light()] {
            let mut sb = twin_state(false, false);
            sb.filter.ordering = ordering;
            let (win, mut vcx, log) = open(cx, sb, theme);

            // Positive control: unique row keeps More, full menu, Shift/Alt+Shift, and drag.
            let solo = vcx
                .debug_bounds("sidebar-chat-row-above-a")
                .unwrap()
                .center();
            hover(&mut vcx, solo);
            assert!(
                vcx.debug_bounds("sidebar-chat-more-above-a").is_some(),
                "unique row must keep More on hover"
            );
            assert!(start_drag(&mut vcx, solo), "unique row must initiate drag");
            let _ = log.take();

            let at = midpoint(
                &mut vcx,
                "sidebar-chat-row-above-a",
                "sidebar-chat-row-below-a",
            );
            hover(&mut vcx, at);
            assert!(
                vcx.debug_bounds("sidebar-chat-more-twin").is_none(),
                "unpinned twin must not mount More on hover ({ordering:?})"
            );
            vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            vcx.run_until_parked();
            let got = log.take();
            assert!(got.is_empty(), "right-click must emit nothing, got {got:?}");
            assert!(
                win.read_with(&vcx, |h, _| h.state.context_menu.is_none())
                    .unwrap()
            );

            // Shift-click and Alt+Shift-click emit nothing.
            vcx.simulate_click(at, Modifiers::shift());
            vcx.run_until_parked();
            assert!(log.take().is_empty(), "Shift-click must not emit SetPinned");
            let alt_shift = Modifiers {
                alt: true,
                shift: true,
                ..Modifiers::none()
            };
            vcx.simulate_click(at, alt_shift);
            vcx.run_until_parked();
            assert!(
                log.take().is_empty(),
                "Alt+Shift-click must not emit ArchiveSession"
            );

            // Drag does not start.
            assert!(!start_drag(&mut vcx, at), "ambiguous row must not drag");
            let _ = log.take();

            // Navigation gestures stay enabled (plain, Ctrl, middle, Ctrl+Shift).
            vcx.simulate_click(at, Modifiers::none());
            vcx.run_until_parked();
            assert!(matches!(
                log.take().as_slice(),
                [SidebarAction::SelectSession(id)] if id == "twin"
            ));
            vcx.simulate_click(at, Modifiers::control());
            vcx.run_until_parked();
            assert!(matches!(
                log.take().as_slice(),
                [SidebarAction::OpenSessionInNewTab(id)] if id == "twin"
            ));
            vcx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
            vcx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
            vcx.run_until_parked();
            assert!(matches!(
                log.take().as_slice(),
                [SidebarAction::OpenSessionInNewTab(id)] if id == "twin"
            ));
            let ctrl_shift = Modifiers {
                control: true,
                shift: true,
                ..Modifiers::none()
            };
            vcx.simulate_click(at, ctrl_shift);
            vcx.run_until_parked();
            assert!(matches!(
                log.take().as_slice(),
                [SidebarAction::OpenSessionInNewWindow(id)] if id == "twin"
            ));
        }
    }
}

#[gpui::test]
fn sideactions_red_pinned_twin_opens_unpin_only_menu(cx: &mut TestAppContext) {
    for theme in [Theme::dark(), Theme::light()] {
        let mut sb = twin_state(false, true);
        sb.row_actions.generation = 7;
        sb.pinned.insert(0, chat("pin-above", "alpha", true));
        sb.pinned.push(chat("pin-below", "alpha", true));
        let (win, mut vcx, log) = open(cx, sb, theme);

        let pin_row = midpoint(
            &mut vcx,
            "sidebar-chat-row-pin-above",
            "sidebar-chat-row-pin-below",
        );
        // Shift-click, Alt+Shift-click, and drag are gated on pinned twins too.
        vcx.simulate_click(pin_row, Modifiers::shift());
        vcx.simulate_click(
            pin_row,
            Modifiers {
                alt: true,
                shift: true,
                ..Modifiers::none()
            },
        );
        vcx.run_until_parked();
        assert!(log.take().is_empty());
        assert!(!start_drag(&mut vcx, pin_row));
        let _ = log.take();

        // Hover reveals More button on the pinned twin.
        hover(&mut vcx, pin_row);
        let more = vcx
            .debug_bounds("sidebar-chat-more-twin")
            .expect("pinned twin must keep More")
            .center();
        assert!((more.y - pin_row.y).abs() < px(16.0));

        // Clicking More emits OpenUnpinContextMenu for beta and opens Unpin-only menu.
        vcx.simulate_click(more, Modifiers::none());
        vcx.run_until_parked();
        let emitted = log.take();
        assert!(matches!(
            emitted.as_slice(),
            [SidebarAction::OpenUnpinContextMenu {
                session_id,
                owner: ow,
                generation: 7,
                ..
            }] if session_id == "twin" && *ow == owner("local", "beta")
        ));
        assert!(
            win.read_with(&vcx, |h, _| h.state.context_menu.is_some())
                .unwrap()
        );
        let unpin_btn = vcx
            .debug_bounds("sidebar-ctx-pin")
            .expect("Unpin must be present")
            .center();
        for sel in NON_UNPIN_SELECTORS {
            assert!(vcx.debug_bounds(sel).is_none(), "{sel} must be absent");
        }

        // Clicking Unpin emits UnpinOwnedSession for beta and leaves alpha untouched.
        vcx.simulate_click(unpin_btn, Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            log.take(),
            vec![SidebarAction::UnpinOwnedSession {
                session_id: "twin".into(),
                owner: owner("local", "beta"),
                generation: 7,
            }]
        );
        assert!(
            win.read_with(&vcx, |h, _| {
                !h.state.pinned.iter().any(|r| r.id == "twin")
                    && h.state.agent_clusters["alpha"]
                        .iter()
                        .any(|c| c.parent.id == "twin")
            })
            .unwrap()
        );
    }
}

#[gpui::test]
fn sideactions_red_unique_menu_dismisses_when_row_removed_or_twin_arrives(cx: &mut TestAppContext) {
    let mut sb = base_state();
    sb.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel::leaf(chat("solo", "alpha", false))],
    );
    let (win, mut vcx, _) = open(cx, sb, Theme::dark());
    let at = vcx.debug_bounds("sidebar-chat-row-solo").unwrap().center();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-rename").is_some());

    // Late twin arrives.
    win.update(&mut vcx, |h, _, cx| {
        h.state.agent_clusters.insert(
            "beta".into(),
            vec![BranchClusterModel::leaf(chat("solo", "beta", false))],
        );
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-rename").is_none());
    assert!(
        win.read_with(&vcx, |h, _| h.state.context_menu.is_none())
            .unwrap()
    );

    // Remove twin, reopen menu, then remove the unique row itself.
    win.update(&mut vcx, |h, _, cx| {
        h.state.agent_clusters.remove("beta");
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-rename").is_some());
    win.update(&mut vcx, |h, _, cx| {
        h.state.agent_clusters.clear();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-rename").is_none());
    assert!(
        win.read_with(&vcx, |h, _| h.state.context_menu.is_none())
            .unwrap()
    );
}

#[gpui::test]
fn sideactions_pre_windowing_filtering_folding_and_aliases(cx: &mut TestAppContext) {
    // 1. Twin hidden past WINDOW_ROWS_AT and inside collapsed agent/project/cluster/filter.
    let mut sb = base_state();
    sb.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel::leaf(chat(
            "hidden-twin",
            "alpha",
            false,
        ))],
    );
    let mut beta_rows: Vec<_> = (0..120)
        .map(|i| BranchClusterModel::leaf(chat(&format!("b-{i}"), "beta", false)))
        .collect();
    beta_rows.push(BranchClusterModel::leaf(chat("hidden-twin", "beta", false)));
    sb.agent_clusters.insert("beta".into(), beta_rows);
    sb.collapsed_agents.insert("beta".into());
    sb.filter.status_filter = vec![SidebarStatusBucket::Working];
    sb.agent_clusters.get_mut("alpha").unwrap()[0]
        .parent
        .dot_state = SessionDotState::Working;
    let (_, mut vcx, log) = open(cx, sb, Theme::dark());
    let at = vcx
        .debug_bounds("sidebar-chat-row-hidden-twin")
        .unwrap()
        .center();
    hover(&mut vcx, at);
    let _ = log.take();
    assert!(vcx.debug_bounds("sidebar-chat-more-hidden-twin").is_none());
    vcx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    let got = log.take();
    assert!(got.is_empty(), "hidden-twin right-click got {got:?}");

    // 2. Twin in collapsed branch child and collapsed project + non-archived telegram under hide_messaging.
    let mut sb2 = base_state();
    sb2.filter.hide_messaging = true;
    let mut tg = chat("tg-twin", "beta", false);
    tg.source = "telegram".into();
    sb2.agent_clusters.insert(
        "alpha".into(),
        vec![
            BranchClusterModel::leaf(chat("tg-twin", "alpha", false)),
            BranchClusterModel::leaf(chat("proj-twin", "alpha", false)),
            BranchClusterModel::leaf(chat("branch-twin", "alpha", false)),
        ],
    );
    let mut parent = BranchClusterModel::leaf(chat("bp", "beta", false));
    parent.expanded = false;
    parent.children.push(chat("branch-twin", "beta", false));
    sb2.agent_clusters
        .insert("beta".into(), vec![BranchClusterModel::leaf(tg), parent]);
    sb2.agent_projects.insert(
        "beta".into(),
        vec![ProjectRowModel {
            id: "p1".into(),
            name: "P1".into(),
            expanded: false,
            sessions: vec![chat("proj-twin", "beta", false)],
            ..Default::default()
        }],
    );
    let (_, mut vcx2, log2) = open(cx, sb2, Theme::dark());
    for sel in [
        "sidebar-chat-row-tg-twin",
        "sidebar-chat-row-proj-twin",
        "sidebar-chat-row-branch-twin",
    ] {
        let p = vcx2.debug_bounds(sel).unwrap().center();
        vcx2.simulate_mouse_down(p, MouseButton::Right, Modifiers::none());
    }
    vcx2.run_until_parked();
    assert!(log2.take().is_empty());

    // 3. Connection install_id aliases (home+alias and remote+remote) fold to one owner.
    let mut sb3 = SidebarState {
        connection_id: Some("home".into()),
        selected_agent: Some("alpha".into()),
        agents: vec![agent("alpha", true)],
        ..Default::default()
    };
    sb3.row_actions.connection_install_ids = HashMap::from([
        ("home".into(), "gw-1".into()),
        ("home-alias".into(), "gw-1".into()),
        ("lan-direct".into(), "gw-lan".into()),
        ("lan-ssh".into(), "gw-lan".into()),
    ]);
    let mut r1 = chat("same-gw", "alpha", false);
    r1.connection_id = Some("home".into());
    let mut r2 = chat("same-gw", "alpha", false);
    r2.connection_id = Some("home-alias".into());
    let mut r3 = chat("same-lan", "alpha", false);
    r3.connection_id = Some("lan-direct".into());
    let mut r4 = chat("same-lan", "alpha", false);
    r4.connection_id = Some("lan-ssh".into());
    // Subagent twin and archived (when !show_archived && !searching) are ignored.
    let mut sub = chat("sub-ok", "beta", false);
    sub.source = "subagent".into();
    let mut arch = chat("arch-ok", "beta", false);
    arch.archived = true;
    sb3.agent_clusters.insert(
        "alpha".into(),
        vec![
            BranchClusterModel::leaf(r1),
            BranchClusterModel::leaf(r3),
            BranchClusterModel::leaf(chat("sub-ok", "alpha", false)),
            BranchClusterModel::leaf(chat("arch-ok", "alpha", false)),
        ],
    );
    sb3.pinned.push(ChatRowModel { pinned: true, ..r2 });
    sb3.pinned.push(ChatRowModel { pinned: true, ..r4 });
    sb3.agent_clusters.insert(
        "beta".into(),
        vec![
            BranchClusterModel::leaf(sub),
            BranchClusterModel::leaf(arch),
        ],
    );
    assert!(!sb3.has_any_ambiguous());

    // 4. Bare None vs explicit "local": same when ambient=local, twin when ambient=remote-a.
    let mut sb4 = SidebarState {
        connection_id: Some("local".into()),
        selected_agent: Some("alpha".into()),
        agents: vec![agent("alpha", true)],
        ..Default::default()
    };
    let bare = ChatRowModel {
        connection_id: None,
        ..chat("amb", "alpha", false)
    };
    let explicit = chat("amb", "alpha", false);
    sb4.agent_clusters
        .insert("alpha".into(), vec![BranchClusterModel::leaf(bare)]);
    sb4.pinned.push(ChatRowModel {
        pinned: true,
        ..explicit
    });
    assert!(!sb4.has_any_ambiguous());
    sb4.connection_id = Some("remote-a".into());
    assert!(sb4.has_any_ambiguous());

    // 5. Lineage alias across distinct owners is ambiguous, including via the new live ID.
    let mut sb5 = base_state();
    let mut rotated = chat("new-id", "alpha", false);
    rotated.lineage_root_id = Some("old-id".into());
    rotated.lineage_ids = vec!["old-id".into()];
    sb5.agent_clusters
        .insert("alpha".into(), vec![BranchClusterModel::leaf(rotated)]);
    sb5.agent_clusters.insert(
        "beta".into(),
        vec![BranchClusterModel::leaf(chat("old-id", "beta", false))],
    );
    assert!(!sb5.apply(SidebarAction::OpenContextMenu {
        session_id: "new-id".into(),
        pinned: false,
        anchor: point(px(10.0), px(10.0)),
    }));
    assert!(sb5.context_menu.is_none());
}

#[gpui::test]
fn sideactions_pending_foreign_two_pins_search_and_fleet(cx: &mut TestAppContext) {
    // Two pinned twins + one foreign pinned twin.
    let mut sb = base_state();
    sb.agents.push(agent("gamma", false));
    sb.pinned = vec![
        chat("p0", "alpha", true),
        chat("twin", "beta", true),
        chat("p1", "alpha", true),
        chat("twin", "gamma", true),
        chat("p2", "alpha", true),
        ChatRowModel {
            connection_id: Some("remote-b".into()),
            ..chat("twin", "alpha", true)
        },
        chat("p3", "alpha", true),
    ];
    sb.row_actions
        .pending_pin_keys
        .insert(pin_intent_key(Some("local"), Some("beta"), "twin"));

    let (win, mut vcx, log) = open(cx, sb, Theme::dark());
    let beta_pt = midpoint(&mut vcx, "sidebar-chat-row-p0", "sidebar-chat-row-p1");
    let gamma_pt = midpoint(&mut vcx, "sidebar-chat-row-p1", "sidebar-chat-row-p2");
    let remote_pt = midpoint(&mut vcx, "sidebar-chat-row-p2", "sidebar-chat-row-p3");

    // Foreign machine pinned twin is ineligible (no menu).
    vcx.simulate_mouse_down(remote_pt, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(log.take().is_empty());

    // Beta pinned twin is pending -> disabled Unpin button, click does nothing.
    vcx.simulate_mouse_down(beta_pt, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    let _ = log.take();
    assert!(vcx.debug_bounds("sidebar-ctx-pin").is_none());
    let dis = vcx
        .debug_bounds("sidebar-ctx-pin-disabled")
        .expect("pending Unpin must render disabled")
        .center();
    vcx.simulate_click(dis, Modifiers::none());
    vcx.run_until_parked();
    assert!(log.take().is_empty());

    // Same in light theme.
    win.update(&mut vcx, |h, _, cx| {
        h.theme = Theme::light();
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("sidebar-ctx-pin-disabled").is_some());

    // Gamma pinned twin is NOT pending -> enabled Unpin unpins only gamma, keeping beta.
    vcx.simulate_mouse_down(gamma_pt, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    let _ = log.take();
    let en = vcx.debug_bounds("sidebar-ctx-pin").unwrap().center();
    vcx.simulate_click(en, Modifiers::none());
    vcx.run_until_parked();
    let _ = log.take();
    win.read_with(&vcx, |h, _| {
        let owners: Vec<_> = h
            .state
            .pinned
            .iter()
            .filter(|r| r.id == "twin")
            .map(|r| (r.connection_id.as_deref(), r.profile.as_deref()))
            .collect();
        assert_eq!(
            owners,
            vec![
                (Some("local"), Some("beta")),
                (Some("remote-b"), Some("alpha"))
            ]
        );
    })
    .unwrap();

    // Fleet drawer row with colliding ID still opens Fleet menu with all items.
    let fkey = encode_fleet_agent_target("lab", "ops");
    let mut fsb = twin_state(false, false);
    fsb.fleet_groups.push(FleetMachineGroup {
        connection_id: "lab".into(),
        label: "Lab".into(),
        status: HostConnectionState::Connected,
        agents: vec![FleetAgentRow {
            connection_id: "lab".into(),
            profile: "ops".into(),
            target_profile: "ops".into(),
            display_name: "Ops".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    fsb.fleet.open_agents.insert(fkey.clone());
    fsb.fleet.chats.insert(
        fkey.clone(),
        RemoteChats::Loaded(vec![
            ChatRowModel {
                id: "f-top".into(),
                title: "Fleet top".into(),
                relative_time: "1m".into(),
                connection_id: Some("lab".into()),
                profile: Some("ops".into()),
                ..Default::default()
            },
            ChatRowModel {
                id: "twin".into(),
                title: "Fleet twin".into(),
                relative_time: "1m".into(),
                connection_id: Some("lab".into()),
                profile: Some("ops".into()),
                ..Default::default()
            },
            ChatRowModel {
                id: "f-bot".into(),
                title: "Fleet bot".into(),
                relative_time: "1m".into(),
                connection_id: Some("lab".into()),
                profile: Some("ops".into()),
                ..Default::default()
            },
        ]),
    );
    let (_, mut fvcx, flog) = open(cx, fsb, Theme::dark());
    let fleet_row = midpoint(
        &mut fvcx,
        "sidebar-chat-row-f-top",
        "sidebar-chat-row-f-bot",
    );
    hover(&mut fvcx, fleet_row);
    assert!(fvcx.debug_bounds("sidebar-chat-more-twin").is_some());
    fvcx.simulate_mouse_down(fleet_row, MouseButton::Right, Modifiers::none());
    fvcx.run_until_parked();
    assert!(flog.take().iter().any(|a| matches!(
        a,
        SidebarAction::Fleet(FleetAction::OpenChatMenu { agent, session, .. })
            if agent == &fkey && session == "twin"
    )));
    assert!(fvcx.debug_bounds("sidebar-ctx-rename").is_some());
    assert!(fvcx.debug_bounds("sidebar-ctx-branch").is_some());

    // Search row preserves OpenSearchResult navigation while gating Shift/Alt+Shift.
    let mut ssb = twin_state(false, true);
    ssb.apply(SidebarAction::SetSearch("twin".into()));
    ssb.pinned.insert(0, chat("twin-top", "alpha", true));
    ssb.pinned.push(chat("twin-bot", "alpha", true));
    let (_, mut svcx, slog) = open(cx, ssb, Theme::dark());
    let mid = midpoint(
        &mut svcx,
        "sidebar-chat-row-twin-top",
        "sidebar-chat-row-twin-bot",
    );
    svcx.simulate_click(mid, Modifiers::shift());
    svcx.run_until_parked();
    assert!(slog.take().is_empty());
    svcx.simulate_click(mid, Modifiers::control());
    svcx.run_until_parked();
    assert!(matches!(
        slog.take().as_slice(),
        [SidebarAction::ChatList(ChatListAction::OpenSearchResult {
            target,
            destination: SearchDestination::NewTab,
            ..
        })] if target.profile == "beta" && target.id == "twin"
    ));
}
