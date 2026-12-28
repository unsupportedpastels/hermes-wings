use super::*;
use crate::workspace_mutations::group_chat_dialog::{
    RemoteSeat, UnseatableReason, filter_candidates,
};

fn bot(name: &str, machine: &str, label: Option<&str>) -> GroupDialogCandidate {
    GroupDialogCandidate {
        profile: name.into(),
        display_name: name.into(),
        handle: name.into(),
        connection_id: Some(machine.into()),
        unseatable: None,
        remote: label.map(|label| RemoteSeat {
            profile: name.into(),
            computer: label.into(),
            ..RemoteSeat::default()
        }),
    }
}

fn shown(state: &CreateGroupChatState) -> Vec<&str> {
    let (visible, _) = filter_candidates(&state.candidates, &state.search_query);
    let mine = in_scope(state);
    let names = visible.into_iter().filter(|b| mine(b));
    names.map(|b| b.profile.as_str()).collect()
}

#[test]
fn a_machine_narrows_the_list_and_keeps_what_was_picked() {
    let mut refused = bot("dora", "attic", Some("Attic"));
    refused.unseatable = Some(UnseatableReason::OtherConnection);
    let mut state = CreateGroupChatState {
        candidates: vec![
            bot("ada", "local", None),
            bot("bo", "lab", Some("Lab")),
            bot("cy", "lab", Some("Lab")),
            refused,
        ],
        ..CreateGroupChatState::default()
    };
    // A machine none of whose agents can join is no choice.
    let all = machines(&state.candidates);
    let all: Vec<_> = all.iter().map(|m| (m.id, m.label, m.count)).collect();
    assert_eq!(all, [("local", "This device", 1), ("lab", "Lab", 2)]);
    assert!(spans_machines(&state));
    assert_eq!(shown(&state), ["ada", "bo", "cy"]);

    assert!(state.toggle_profile("ada"));
    state.machine.id = Some("lab".into());
    assert_eq!(shown(&state), ["bo", "cy"]);
    state.search_query = "cy".into();
    assert_eq!(shown(&state), ["cy"]);
    assert!(state.is_selected("ada"));

    // The machine went away, so its choice does too.
    state.search_query.clear();
    state.candidates.truncate(1);
    assert_eq!(shown(&state), ["ada"]);
    assert!(!spans_machines(&state));
}
