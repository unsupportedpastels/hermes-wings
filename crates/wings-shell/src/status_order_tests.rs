use super::*;

fn ids(all: &[&str]) -> Vec<String> {
    all.iter().map(|id| (*id).to_owned()).collect()
}

/// Folder, plan and approval are on the bar.
fn state() -> ShellState {
    ShellState {
        status_bar: StatusBarModel {
            cwd_is_home: true,
            plan_usage: Some("Today 4%".into()),
            mode_label: Some("Smart".into()),
            ..StatusBarModel::default()
        },
        ..ShellState::default()
    }
}

#[test]
fn an_unknown_chip_keeps_its_shipped_place() {
    let ships = ids(&["a", "b", "new", "c"]);
    assert_eq!(ordered(&ships, &[]), ships);
    let saved = ids(&["c", "gone", "a", "b", "a"]);
    assert_eq!(ordered(&ships, &saved), ids(&["c", "a", "new", "b"]));
}

#[test]
fn a_move_keeps_the_places_of_what_is_not_on_screen() {
    let all = ids(&["a", "hidden", "b", "c"]);
    let saved = ids(&["a", "hidden", "b", "c", "plugin"]);
    let next = moved(&all, &ids(&["c", "a", "b"]), &saved);
    assert_eq!(next, ids(&["c", "hidden", "a", "b", "plugin"]));
    // Back where it ships, nothing is left to reset.
    assert!(moved(&all, &ids(&["a", "b", "c"]), &next).is_empty());
}

#[test]
fn a_chip_is_carried_dropped_and_put_back() {
    let mut s = state();
    let start = ids(&["workspace-cwd", "plan-usage", "approval-mode"]);
    assert_eq!(s.shown_status_chips(), start);
    assert!(
        !s.lift_status_chip("version-client"),
        "it always closes the bar"
    );
    assert!(s.lift_status_chip("approval-mode"));
    assert!(!s.carry_status_chip(1), "it is the last");
    assert!(s.carry_status_chip(-1) && s.carry_status_chip(-1) && !s.carry_status_chip(-1));
    let first = ids(&["approval-mode", "workspace-cwd", "plan-usage"]);
    assert_eq!(s.shown_status_chips(), first);
    assert!(
        s.status_order.is_empty(),
        "nothing is saved before the drop"
    );
    s.status_lift = None;
    assert_eq!(s.shown_status_chips(), start, "Escape puts it back");
    assert!(s.lift_status_chip("approval-mode") && s.carry_status_chip_to("workspace-cwd"));
    assert!(s.drop_status_chip() && !s.drop_status_chip());
    assert_eq!(s.shown_status_chips(), first);
}
