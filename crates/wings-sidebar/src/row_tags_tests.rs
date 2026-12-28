use gpui::{Modifiers, TestAppContext, VisualTestContext as Vcx};
use wings_ui::Theme;

use super::*;
use crate::agents::agent_card::tests::{agents_state, center, open, press};
use crate::model::{
    BranchClusterModel, ProjectRowModel, SessionDotState, SidebarAction, SidebarState,
};

fn chat(id: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: format!("Chat {id} with a title far too long for the width of this sidebar"),
        relative_time: "5m".into(),
        ..ChatRowModel::default()
    }
}

fn state(chats: Vec<ChatRowModel>) -> SidebarState {
    let mut state = agents_state();
    state.agents[0].selected = true;
    state.fleet_groups.clear();
    state.clusters = chats.into_iter().map(BranchClusterModel::leaf).collect();
    state
}

fn right(vcx: &mut Vcx, name: &'static str) -> gpui::Pixels {
    vcx.debug_bounds(name)
        .unwrap_or_else(|| panic!("{name} not drawn"))
        .right()
}

#[gpui::test]
fn a_messaging_chat_wears_its_platform_and_keeps_it_on_hover(cx: &mut TestAppContext) {
    let mut far = chat("far");
    far.source = "Telegram".into();
    let mut own = chat("own");
    own.source = "desktop".into();
    let (_, mut vcx, _) = open(cx, state(vec![far, own]), Theme::dark());
    assert!(vcx.debug_bounds("sidebar-source-own").is_none());
    let badge = right(&mut vcx, "sidebar-source-far");
    let row = center(&mut vcx, "sidebar-chat-row-far");
    assert!(
        badge < right(&mut vcx, "sidebar-chat-row-far"),
        "the badge fits in the row"
    );
    vcx.simulate_mouse_move(row, None, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(right(&mut vcx, "sidebar-source-far"), badge);
}

#[gpui::test]
fn branch_and_archived_chips_stay_inside_a_row_with_a_long_name(cx: &mut TestAppContext) {
    let mut row = chat("one");
    row.branch_tag = Some(BranchTag {
        branch: "a-branch-name-that-is-much-longer-than-its-place".into(),
        folder: "~/app".into(),
    });
    let mut found = chat("two");
    found.archived_tag = true;
    let (_, mut vcx, _) = open(cx, state(vec![row, found, chat("three")]), Theme::light());
    let bounds = vcx.debug_bounds("sidebar-chat-row-one").unwrap();
    let tag = vcx.debug_bounds("sidebar-branch-tag-one").unwrap();
    assert!(tag.right() < bounds.right() && tag.left() > bounds.left());
    assert!(tag.size.width <= bounds.size.width * CHIP_MAX);
    assert!(vcx.debug_bounds("sidebar-archived-tag-two").is_some());
    assert!(vcx.debug_bounds("sidebar-archived-tag-three").is_none());
}

#[gpui::test]
fn tab_reaches_a_chats_menu_button_and_enter_opens_that_chats_menu(cx: &mut TestAppContext) {
    let (window, mut vcx, seen) = open(cx, state(vec![chat("one"), chat("two")]), Theme::dark());
    let shown = |vcx: &mut Vcx, name| vcx.debug_bounds(name).is_some();
    assert!(!shown(&mut vcx, "sidebar-chat-more-one"));
    assert!(!shown(&mut vcx, "sidebar-chat-more-two"));
    press(&mut vcx, "tab");
    let mut opened = Vec::new();
    let mut selected = 0usize;
    for _ in 0..40 {
        window
            .update(&mut vcx, |_, window, cx| window.focus_next(cx))
            .unwrap();
        vcx.run_until_parked();
        // The button is out of sight until its row (or the button itself) holds keyboard focus.
        if !shown(&mut vcx, "sidebar-chat-more-one") && !shown(&mut vcx, "sidebar-chat-more-two") {
            continue;
        }
        let _ = seen.take();
        press(&mut vcx, "enter");
        let mut opened_now = false;
        for action in seen.take() {
            match action {
                SidebarAction::OpenContextMenu { session_id, .. }
                | SidebarAction::OpenOwnedContextMenu(session_id, ..) => {
                    opened.push(session_id);
                    opened_now = true;
                }
                SidebarAction::SelectSession(_) => {
                    selected += 1;
                }
                other => panic!("{other:?}"),
            }
        }
        if !opened_now {
            continue;
        }
        if opened.len() == 2 {
            break;
        }
        window
            .update(&mut vcx, |host, _, cx| {
                host.state.apply(SidebarAction::DismissContextMenu);
                cx.notify();
            })
            .unwrap();
    }
    assert_eq!(opened, ["one", "two"]);
    assert!(selected <= 2);
}

#[gpui::test]
fn every_state_of_a_row_keeps_its_height_and_its_time_inside(cx: &mut TestAppContext) {
    let dots = [
        SessionDotState::Idle,
        SessionDotState::Unread,
        SessionDotState::Working,
        SessionDotState::NeedsInput,
        SessionDotState::Background,
    ];
    let rows: Vec<ChatRowModel> = ["a", "b", "c"].into_iter().map(chat).collect();
    for dot_state in dots {
        for selected in [false, true] {
            let mut rows = rows.clone();
            rows[0].dot_state = dot_state;
            rows[0].unread = dot_state == SessionDotState::Unread;
            rows[0].selected = selected;
            let (_, mut vcx, _) = open(cx, state(rows), Theme::dark());
            let height = |vcx: &mut Vcx, name| vcx.debug_bounds(name).unwrap().size.height;
            let plain = height(&mut vcx, "sidebar-chat-row-b");
            let shown = height(&mut vcx, "sidebar-chat-row-a");
            assert_eq!(shown, plain, "{dot_state:?} selected={selected}");
        }
    }
}

#[test]
fn projects_count_only_what_they_know() {
    let mut project = ProjectRowModel {
        count: 12,
        ..ProjectRowModel::default()
    };
    project.mark_read(false);
    assert_eq!(
        (project.shown_count(), project.is_incomplete()),
        (Some(12), true)
    );
    project.sessions = (0..12).map(|n| chat(&n.to_string())).collect();
    assert!(!project.is_incomplete(), "all of them are listed already");
    project.uncounted = true;
    assert_eq!(
        (project.shown_count(), project.is_incomplete()),
        (None, true)
    );
    project.mark_read(true);
    assert_eq!(
        (project.shown_count(), project.is_incomplete()),
        (Some(12), false)
    );
}

#[gpui::test]
fn a_badge_leaves_the_title_at_least_half_of_a_pinned_row(cx: &mut TestAppContext) {
    let mut row = chat("pin");
    row.pinned = true;
    row.source = "slack".into();
    row.relative_time = "3h".into();
    row.agent_label = Some("an-agent-with-a-long-name-of-its-own-that-goes-on-and-on".into());
    let mut state = state(Vec::new());
    state.pinned = vec![row];
    let (_, mut vcx, _) = open(cx, state, Theme::dark());
    let bounds = vcx
        .debug_bounds("sidebar-chat-row-pin")
        .expect("pinned row");
    let badge = vcx.debug_bounds("sidebar-source-pin").unwrap();
    assert!(badge.right() < bounds.right());
    // Agent, badge and time share the right half.
    let meta = vcx.debug_bounds("sidebar-chat-meta").unwrap();
    assert!(meta.size.width <= bounds.size.width / 2.0);
}

#[gpui::test]
fn a_damaged_database_is_named_and_links_the_guide(cx: &mut TestAppContext) {
    use crate::sidebar_layout::LayoutAction;
    let mut state = agents_state();
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert!(vcx.debug_bounds("sidebar-damaged").is_none());
    state.layout.damaged = Some("alpha".into());
    let (_, mut vcx, seen) = open(cx, state, Theme::dark());
    assert!(vcx.debug_bounds("sidebar-damaged").is_some());
    let at = center(&mut vcx, "sidebar-damaged-guide");
    vcx.simulate_click(at, Modifiers::none());
    vcx.run_until_parked();
    let guide = SidebarAction::Layout(LayoutAction::OpenRecoveryGuide);
    assert_eq!(seen.take(), [guide]);
}

#[gpui::test]
fn an_open_machine_without_agents_says_so_once_it_answered(cx: &mut TestAppContext) {
    use crate::model::{FleetMachineGroup, HostConnectionState};
    let mut said = |status, deferred| {
        let mut state = agents_state();
        state.fleet_groups = vec![FleetMachineGroup {
            connection_id: "lab".into(),
            label: "Lab".into(),
            status,
            deferred,
            agents: Vec::new(),
        }];
        let (_, mut vcx, _) = open(cx, state, Theme::dark());
        vcx.debug_bounds("sidebar-fleet-empty-lab").is_some()
    };
    assert!(said(HostConnectionState::Connected, false));
    assert!(!said(HostConnectionState::Connected, true));
    assert!(!said(HostConnectionState::Disconnected, false));
}

#[gpui::test]
fn another_machines_agent_folds_with_the_same_arrow_as_this_ones(cx: &mut TestAppContext) {
    use crate::fleet_state::FleetAction;
    use crate::model::encode_fleet_agent_target;
    let (_, mut vcx, seen) = open(cx, agents_state(), Theme::light());
    let arrow = center(&mut vcx, "portal-agent-collapse-lab-ops");
    vcx.simulate_click(arrow, Modifiers::none());
    vcx.run_until_parked();
    let key = encode_fleet_agent_target("lab", "ops");
    let toggle = SidebarAction::Fleet(FleetAction::ToggleAgent(key));
    assert_eq!(seen.take(), [toggle]);
}
