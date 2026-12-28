use super::*;
use crate::model::encode_fleet_agent_target;

fn state() -> SidebarState {
    let machine = |id: &str| FleetMachineGroup {
        connection_id: id.into(),
        label: id.to_uppercase(),
        ..FleetMachineGroup::default()
    };
    let mut state = SidebarState {
        host_label: Some("Home".into()),
        host_status: HostConnectionState::Connected,
        fleet_groups: vec![machine("lab"), machine("nas")],
        ..SidebarState::default()
    };
    state.fleet.own.id = "home".into();
    state.fleet.own.address = "home.invalid".into();
    state
}

fn ids(menu: &DeviceMenu) -> Vec<&'static str> {
    let rows = menu.groups.iter().flat_map(|(_, rows)| rows);
    rows.map(|e| e.id).collect()
}

#[test]
fn the_connected_machine_shows_address_state_and_whether_a_model_answers() {
    let mut state = state();
    let values = |state: &SidebarState| {
        let menu = own_machine(state);
        let values = menu.details.iter().map(|d| d.value.clone());
        (values.collect::<Vec<_>>(), menu.note)
    };
    let checking = s::SHELL_GATEWAY_MENU_CHECKING_INFERENCE;
    assert_eq!(values(&state).0, ["home.invalid", "Connected", checking]);
    state.fleet.own.inference = Some(crate::fleet_state::Inference {
        ready: true,
        reason: None,
    });
    assert_eq!(values(&state).0[2], "Inference ready");
    state.fleet.own.inference = Some(crate::fleet_state::Inference {
        ready: false,
        reason: Some("No key".into()),
    });
    let (shown, note) = values(&state);
    assert_eq!(
        (shown[2].as_str(), note.as_deref()),
        ("Inference not ready", Some("No key"))
    );

    // Offline, an old answer says nothing.
    state.host_status = HostConnectionState::Disconnected;
    state.fleet.own.inference = Some(crate::fleet_state::Inference {
        ready: true,
        reason: None,
    });
    assert_eq!(values(&state).0[1..], ["Offline", "Inference not ready"]);
}

#[test]
fn simple_mode_leaves_out_the_address_system_and_restart() {
    let mut state = state();
    assert!(ids(&own_machine(&state)).contains(&"sidebar-gw-ctx-restart"));
    state.fleet.simple = true;
    let menu = own_machine(&state);
    assert_eq!(menu.details.len(), 2);
    for gone in ["sidebar-gw-ctx-restart", "sidebar-gw-ctx-system"] {
        assert!(!ids(&menu).contains(&gone));
    }
    state.fleet.own.restarting = true;
    state.fleet.simple = false;
    let menu = own_machine(&state);
    let mut rows = menu.groups.iter().flat_map(|(_, rows)| rows);
    let restart = rows.find(|e| e.id == "sidebar-gw-ctx-restart").unwrap();
    assert!(restart.disabled && restart.danger);
}

#[test]
fn a_machine_that_needs_it_offers_sign_in_first() {
    let mut state = state();
    let lab = state.fleet_groups[0].clone();
    assert!(!ids(&other_machine(&lab, &state)).contains(&"sidebar-fleet-ctx-sign-in"));
    state.fleet.needs_sign_in.insert("lab".into());
    assert_eq!(
        ids(&other_machine(&lab, &state))[0],
        "sidebar-fleet-ctx-sign-in"
    );
    let nas = state.fleet_groups[1].clone();
    assert!(!ids(&other_machine(&nas, &state)).contains(&"sidebar-fleet-ctx-sign-in"));
}

#[test]
fn the_connected_machine_moves_among_the_others() {
    let mut state = state();
    let order = crate::fleet_state::machine_order;
    let moved = |state: &mut SidebarState, id: &str, up: bool| {
        let connection_id = id.to_owned();
        state.apply(SidebarAction::Fleet(FleetAction::Move {
            connection_id,
            up,
        }));
    };
    assert_eq!(order(&state), ["home", "lab", "nas"]);
    // Moving another machine leaves the connected one first.
    moved(&mut state, "nas", true);
    assert_eq!(order(&state), ["home", "nas", "lab"]);
    moved(&mut state, "home", false);
    assert_eq!(order(&state), ["nas", "home", "lab"]);
    moved(&mut state, "home", false);
    assert_eq!(order(&state), ["nas", "lab", "home"]);
    let ends = |state: &SidebarState| {
        let menu = own_machine(state);
        let rows = menu.groups.iter().flat_map(|(_, rows)| rows.clone());
        let ends = rows.filter(|e| e.disabled).map(|e| e.id);
        ends.collect::<Vec<_>>()
    };
    assert_eq!(ends(&state), ["sidebar-fleet-ctx-down"]);
    moved(&mut state, "home", true);
    assert!(ends(&state).is_empty());
}

#[test]
fn arrows_skip_rows_that_are_off_and_wrap() {
    let row = |disabled| Entry {
        disabled,
        ..entry("r", "r", None, SidebarAction::NewAgent)
    };
    let step = |rows: &[Entry], cur, down| {
        wings_ui::menu_nav::step_in(rows.len(), cur, down, |i| rows[i].disabled)
    };
    let rows = [row(true), row(false), row(false), row(true)];
    assert_eq!(step(&rows, None, true), Some(1));
    assert_eq!(step(&rows, Some(1), true), Some(2));
    assert_eq!(step(&rows, Some(2), true), Some(1));
    assert_eq!(step(&rows, Some(1), false), Some(2));
    assert_eq!(step(&rows, None, false), Some(2));
    assert_eq!(step(&[row(true)], None, true), None);
}

#[test]
fn a_chat_of_another_machine_is_not_a_machine_menu() {
    let mut state = state();
    let agent = encode_fleet_agent_target("lab", "default");
    let anchor = gpui::Point::default();
    let session = "s".to_owned();
    state.apply(SidebarAction::Fleet(FleetAction::OpenChatMenu {
        agent,
        session,
        anchor,
    }));
    assert!(state.gateway_menu.is_none() && state.context_menu.is_some());
}
