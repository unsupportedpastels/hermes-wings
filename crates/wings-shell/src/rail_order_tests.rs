use super::*;
use crate::model::UpdatePhase;

fn prefs(hide: &[&str], order: &[&str]) -> NavPrefs {
    let own = |ids: &[&str]| ids.iter().map(|s| (*s).to_owned()).collect();
    NavPrefs {
        hide: own(hide),
        order: own(order),
    }
}

fn plugin(id: &str, route: &str) -> PluginNavItem {
    PluginNavItem {
        id: id.into(),
        plugin_id: "p".into(),
        label: id.into(),
        icon: None,
        route: route.into(),
        order: 0,
        badge: None,
    }
}

fn names(rows: &[RailRow]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            let s = r.selector.as_str();
            s.trim_start_matches("portal-nav-item-")
                .trim_start_matches("portal-plugin-nav-")
                .to_owned()
        })
        .collect()
}

#[test]
fn plugins_move_and_hide_entries_as_in_desktop() {
    let mut state = ShellState {
        plugin_nav_items: vec![plugin("a", "/a"), plugin("b", "/b")],
        ..ShellState::default()
    };
    let rows = rail_rows(&state);
    let built_in = [
        "chats",
        "agents",
        "connections",
        "market",
        "library",
        "routines",
        "inbox",
    ];
    assert_eq!(names(&rows.core), built_in);
    assert_eq!(names(&rows.plugins), ["p-a", "p-b"]);

    // Chats and Agents have no id a preference could move; Capabilities is never hidden.
    state.nav_prefs = vec![
        prefs(
            &["artifacts", "capabilities", "chats", "gone"],
            &["cron", "p:b", "agents"],
        ),
        prefs(&["connections"], &["inbox", "cron", "capabilities"]),
    ];
    let rows = rail_rows(&state);
    assert_eq!(
        names(&rows.core),
        ["chats", "agents", "routines", "p-b", "inbox", "market"]
    );
    assert_eq!(names(&rows.plugins), ["p-a"]);
}

#[test]
fn a_plugin_entry_is_open_for_everything_below_its_route() {
    let mut state = ShellState {
        plugin_nav_items: vec![plugin("a", "/board")],
        ..ShellState::default()
    };
    for (route, open) in [
        ("/board", true),
        ("/board/settings", true),
        ("/boards", false),
        ("/other", false),
    ] {
        state.active_plugin_route = Some(route.into());
        let rows = rail_rows(&state);
        assert_eq!(rows.plugins[0].active, open, "{route}");
        assert!(!rows.core.iter().any(|r| r.active), "{route}");
    }
}

#[test]
fn hints_and_badges_say_what_waits() {
    let mut state = ShellState {
        inbox_unread: 120,
        unread_notifications: 3,
        routines_attention: 2,
        update_phase: Some(UpdatePhase::Available),
        update_machines: vec!["Mini".into()],
        ..ShellState::default()
    };
    let tip = |rows: &[RailRow], name: &str| {
        let at = names(rows).iter().position(|n| n == name).expect("row");
        (rows[at].tip.text.to_string(), rows[at].clone())
    };
    let rows = rail_rows(&state);
    let (text, inbox) = tip(&rows.core, "inbox");
    assert_eq!(text, "Inbox · 120 unread");
    assert_eq!(inbox.count.as_deref(), Some("120"));
    let (text, routines) = tip(&rows.core, "routines");
    assert_eq!(text, "Routines · 2 routines need attention");
    assert!(routines.alert && routines.count.is_none());
    let (text, bell) = tip(&rows.foot, "notifications");
    assert_eq!(
        (text.as_str(), bell.count.as_deref()),
        ("Notifications", Some("3"))
    );
    let (text, update) = tip(&rows.foot, "updates");
    assert_eq!(text, "Mini: update available");
    assert!(update.tip.always && update.news && !update.spinning);

    // This gateway's own update needs no name.
    state.update_machines.clear();
    let (text, update) = tip(&rail_rows(&state).foot, "updates");
    assert!(text == *update.label && !update.tip.always);
    state.update_phase = Some(UpdatePhase::Installing);
    let (_, update) = tip(&rail_rows(&state).foot, "updates");
    assert!(update.spinning && !update.news);
    state.update_phase = None;
    state.active_nav = NavDestination::Updates;
    assert_eq!(
        names(&rail_rows(&state).foot),
        ["notifications", "settings"]
    );
}

#[test]
fn the_open_chats_entry_says_what_a_click_does() {
    let mut state = ShellState::default();
    let chats = |state: &ShellState| rail_rows(state).core[0].clone();
    assert_eq!(chats(&state).tip.text, "Hide chats");
    assert_eq!(chats(&state).action, ShellAction::ToggleSidebar);
    assert_eq!(chats(&state).tip.shortcut, Some("view.toggleSidebar"));
    state.sidebar_open = false;
    assert_eq!(chats(&state).tip.text, "Show chats");
    state.active_nav = NavDestination::Library;
    assert_eq!(chats(&state).tip.text, "Chats");
    assert_eq!(
        chats(&state).action,
        ShellAction::SelectNav(NavDestination::Chats)
    );
}
