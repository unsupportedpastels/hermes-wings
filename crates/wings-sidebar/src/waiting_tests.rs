use gpui::{Modifiers, TestAppContext, VisualTestContext};
use wings_protocol::core::elsewhere::Signal;

use super::*;
use crate::agents::agent_card::tests::{agents_state, open};
use crate::model::{FleetAgentRow, FleetMachineGroup, SidebarSection, encode_fleet_agent_target};

pub(crate) fn signal(chat: &str) -> Signal {
    Signal {
        attention: Attention::Input,
        chat: chat.into(),
        title: String::new(),
        since: Some(Since {
            at: 1_000,
            exact: true,
        }),
    }
}

/// `key` waits in chat `s7` since second 1000; the clock stands at 1300.
fn waiting(mut state: SidebarState, key: &str) -> SidebarState {
    state.agent_attention = [(key.to_owned(), Attention::Input)].into();
    state.attention_chats = [(key.to_owned(), signal("s7"))].into();
    state.waiting_now = 1_300;
    state
}

fn with_machine(status: HostConnectionState) -> (SidebarState, String) {
    let mut state = agents_state();
    state.fleet_groups = vec![FleetMachineGroup {
        connection_id: "east".into(),
        label: "East".into(),
        status,
        deferred: false,
        agents: vec![FleetAgentRow {
            connection_id: "east".into(),
            profile: "ops".into(),
            target_profile: "ops".into(),
            ..FleetAgentRow::default()
        }],
    }];
    state.heard_machines.insert("east".into());
    (state, encode_fleet_agent_target("east", "ops"))
}

fn has(vcx: &mut VisualTestContext, name: &'static str) -> bool {
    vcx.debug_bounds(name).is_some()
}

#[test]
fn the_time_is_short_and_says_when_it_is_only_a_floor() {
    let at = |ago: i64, exact: bool| age(Since { at: 0, exact }, ago);
    for (ago, exact, want) in [
        (59, true, Some("now")),
        (59, false, None),
        (300, true, Some("5m")),
        (300, false, Some("5m+")),
        (7_300, true, Some("2h")),
        (200_000, true, Some("2d")),
        (-5, true, Some("now")),
    ] {
        assert_eq!(at(ago, exact).as_deref(), want, "{ago}");
    }
    let state = waiting(agents_state(), "beta");
    let words = waits(&state, "beta").unwrap().1;
    assert_eq!(words, "Needs input \u{b7} 5m");
}

#[test]
fn the_clock_moves_only_when_a_shown_time_changes() {
    let mut state = waiting(agents_state(), "beta");
    assert!(!state.advance_waiting(1_330), "still 5m");
    assert!(state.advance_waiting(1_360) && state.waiting_now == 1_360);
    state.attention_chats.clear();
    assert!(!state.advance_waiting(9_999), "nobody waits");
}

#[gpui::test]
fn a_card_that_waits_opens_the_chat_and_others_open_the_agent(cx: &mut TestAppContext) {
    let state = waiting(agents_state(), "beta");
    let (_, mut vcx, seen) = open(cx, state, Theme::dark());
    for (card, want) in [
        (
            "portal-agent-chat-alpha",
            SidebarAction::SelectAgent("alpha".into()),
        ),
        (
            "portal-agent-chat-beta",
            SidebarAction::ProfileMenu(ProfileMenuAction {
                connection_id: None,
                profile: Some("beta".into()),
                kind: ProfileMenuKind::OpenChat("s7".into()),
            }),
        ),
    ] {
        let at = vcx.debug_bounds(card).unwrap().center();
        vcx.simulate_click(at, Modifiers::none());
        assert_eq!(seen.take(), [want], "{card}");
    }
}

#[gpui::test]
fn a_fold_says_that_someone_in_it_waits(cx: &mut TestAppContext) {
    const AGENTS: &str = "sidebar-agents-waiting";
    const MACHINE: &str = "sidebar-fleet-waiting-east";
    let (state, key) = with_machine(HostConnectionState::Connected);
    let mut state = waiting(state, &key);
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    let open_now = state.fleet.is_open("east");
    assert_eq!(has(&mut vcx, MACHINE), !open_now, "folded machine");
    crate::fleet_state::apply(&mut state, FleetAction::ToggleMachine("east".into()));
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert_eq!(has(&mut vcx, MACHINE), open_now);
    assert!(!has(&mut vcx, AGENTS));
    state.collapsed_sections.insert(SidebarSection::Agents);
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::light());
    assert!(has(&mut vcx, AGENTS), "all agents folded");
    state.agent_attention.insert(key, Attention::Running);
    let (_, mut vcx, _) = open(cx, state, Theme::light());
    assert!(!has(&mut vcx, AGENTS), "running is no question");
}

#[gpui::test]
fn a_hidden_agent_on_a_machine_nobody_hears_is_not_shown_as_calm(cx: &mut TestAppContext) {
    const UNKNOWN: &str = "sidebar-hidden-agents-unknown";
    let (mut state, key) = with_machine(HostConnectionState::Connected);
    state.hidden_agents = vec![key.clone()];
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert!(!has(&mut vcx, UNKNOWN));
    state.heard_machines.clear();
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert!(has(&mut vcx, UNKNOWN), "its connection is gone");
    state.heard_machines.insert("east".into());
    state.fleet_groups[0].status = HostConnectionState::Disconnected;
    let (_, mut vcx, _) = open(cx, state.clone(), Theme::dark());
    assert!(has(&mut vcx, UNKNOWN));
    // A click on one that waits goes to its own machine.
    let state = waiting(state, &key);
    let to = SidebarAction::Fleet(FleetAction::OpenChat {
        agent: key.clone(),
        session: "s7".into(),
    });
    assert_eq!(open_action(&state, &key), to);
}

#[test]
fn every_chat_that_waits_is_named_longest_first_without_the_one_on_screen() {
    let (state, key) = with_machine(HostConnectionState::Connected);
    let mut state = waiting(state, &key);
    let since = |at| Since { at, exact: true };
    let later = Signal {
        attention: Attention::Approval,
        since: Some(since(1_200)),
        ..signal("s8")
    };
    let beta = "beta".to_owned();
    // One agent can wait in two chats.
    state.waiting_chats = vec![
        (key.clone(), signal("s7")),
        (beta.clone(), later),
        (beta, signal("s9")),
    ];
    let room = "canonical:local:default:r1".to_owned();
    state.waiting_rooms = vec![WaitingRoom {
        key: room.clone(),
        name: "Launch".into(),
        since: since(1_250),
    }];
    let all = state.waiters(Some("s9"));
    let named: Vec<_> = all
        .iter()
        .map(|w| (w.label.as_str(), w.chat.as_str()))
        .collect();
    assert_eq!((named.len(), named[0]), (3, ("ops", "s7")));
    assert_eq!((named[1].1, named[2]), ("s8", ("Launch", room.as_str())));
    assert_eq!(all[1].words, "Waiting for your approval \u{b7} 1m");
    assert_eq!(all[0].open, Lead::Chat(open_action(&state, &key)));
    assert_eq!(all[2].open, Lead::Room(room));
}

#[test]
fn the_folded_heading_of_the_group_chats_says_that_one_needs_the_user() {
    let theme = Theme::dark();
    let row = |live_state| GroupChatRow {
        live_state,
        ..GroupChatRow::default()
    };
    let (calm, needs) = (
        row(GroupChatLiveState::Working),
        row(GroupChatLiveState::NeedsYou),
    );
    let marked = |rows: &[&GroupChatRow], open| folded_rooms(rows, open, &theme).is_some();
    assert!(marked(&[&calm, &needs], false));
    assert!(!marked(&[&calm], false) && !marked(&[&calm, &needs], true));
}
