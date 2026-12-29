use std::collections::{HashMap, HashSet};

use serde_json::json;
use tokio::sync::mpsc::unbounded_channel;
use wings_i18n::generated::{function_signature, strings};
use wings_protocol::core::mentions::RosterAgent;
use wings_protocol::core::subagents::{LiveWorkEntry, RosterTask, SubagentStatus};
use wings_protocol::core::{Client, Phase, Session, SessionExtras, Tab};
use wings_protocol::sidebar_model::{PortalProject, SessionDotState};
use wings_shell::model::ShellState;
use wings_sidebar::model::{ChatRowModel, SidebarState, encode_fleet_agent_target};

use super::live_sidebar_hydrate::row_work::{
    STATUS_DELEGATING_ADVANCED_KEY, format_delegating_label, running_label,
};
use super::live_sidebar_hydrate::{
    build_dot_map, hydrate_hidden_agents, hydrate_pinned_agent_labels,
};
use super::project_client;
use crate::fixture_loader::LoadedWorkspace;
use crate::install_test_guards;
use crate::live_client::LiveState;
use crate::upstream::GatewayPortalUpstream;

fn make_session(id: &str, title: &str, busy: bool) -> Session {
    Session {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        active_at: 1_797_550_200.0,
        busy,
    }
}

#[test]
fn format_delegating_label_uses_i18n_key_and_pluralizes() {
    assert!(function_signature(STATUS_DELEGATING_ADVANCED_KEY).is_some());
    assert_eq!(format_delegating_label(1, false), "1 subagent");
    assert_eq!(format_delegating_label(3, false), "3 subagents");
    assert_eq!(format_delegating_label(12, false), "12 subagents");
    assert_eq!(format_delegating_label(1, true), "1 running");
    assert_eq!(format_delegating_label(12, true), "12 running");
}

#[test]
fn live_subagents_speak_over_every_running_state_and_no_other() {
    use SessionDotState as Dot;
    let says = |dot_state, count, simple| {
        let mut row = ChatRowModel {
            dot_state,
            is_background_job: dot_state == Dot::Background,
            ..ChatRowModel::default()
        };
        row.status_label = running_label(row.effective_dot_state(), count, simple);
        row.effective_status_label().map(str::to_owned)
    };
    let some = |text: &str| Some(text.to_owned());
    for state in [Dot::Working, Dot::Stalled, Dot::Delegating, Dot::Background] {
        assert_eq!(says(state, 8, false), some("8 subagents"), "{state:?}");
        assert_eq!(says(state, 1, false), some("1 subagent"), "{state:?}");
        assert_eq!(says(state, 8, true), some("8 running"), "{state:?}");
        let working = some(strings::SIDEBAR_ROW_STATUS_WORKING);
        assert_eq!(says(state, 0, false), working, "{state:?}");
    }
    let asks = some(strings::SIDEBAR_ROW_STATUS_NEEDS_INPUT);
    assert_eq!(says(Dot::NeedsInput, 8, false), asks);
    for state in [Dot::Idle, Dot::Unread, Dot::Draft] {
        assert_eq!(says(state, 8, false), None, "{state:?}");
    }
}

#[test]
fn hydrate_pinned_agent_labels_resolves_display_name_and_default() {
    let mut names = HashMap::new();
    names.insert("default".into(), "Hermes".into());
    names.insert("research".into(), "Research Desk".into());
    let mut pinned = vec![
        ChatRowModel {
            id: "p1".into(),
            profile: Some("default".into()),
            ..ChatRowModel::default()
        },
        ChatRowModel {
            id: "p2".into(),
            profile: Some("research".into()),
            ..ChatRowModel::default()
        },
        ChatRowModel {
            id: "p3".into(),
            profile: Some("scout".into()),
            ..ChatRowModel::default()
        },
        ChatRowModel {
            id: "p4".into(),
            profile: None,
            ..ChatRowModel::default()
        },
    ];
    hydrate_pinned_agent_labels(&mut pinned, &names, "default");
    assert_eq!(pinned[0].agent_label.as_deref(), Some("Hermes"));
    assert_eq!(pinned[1].agent_label.as_deref(), Some("Research Desk"));
    assert_eq!(pinned[2].agent_label.as_deref(), Some("scout"));
    assert_eq!(pinned[3].agent_label.as_deref(), Some("Hermes"));
}

#[test]
fn project_client_hydrates_pinned_labels_subagent_counts_and_unread() {
    install_test_guards();
    let mut client = Client::new(unbounded_channel().0);
    client.phase = Phase::Online;
    let mut primary = RosterAgent::from_name("default".into());
    primary.display_name = "Hermes".into();
    client.roster_rows = vec![primary, RosterAgent::from_name("scout".into())];
    client.sessions = vec![
        make_session("pin-idle", "Pinned idle", false),
        make_session("pin-unread", "Pinned unread", false),
        make_session("chat-deleg", "Delegated", false),
        make_session("proj-deleg", "Project subagent", false),
        make_session("chat-need", "Approval wait", false),
        make_session("chat-tab-unread", "Tab unread", false),
    ];
    client.session_extras.insert(
        "pin-unread".into(),
        SessionExtras {
            unread: true,
            ..Default::default()
        },
    );
    client.session_extras.insert(
        "chat-deleg".into(),
        SessionExtras {
            delegating: 3,
            ..Default::default()
        },
    );
    client.session_extras.insert(
        "proj-deleg".into(),
        SessionExtras {
            project_id: Some("proj-1".into()),
            ..Default::default()
        },
    );
    client.live_work_roster.insert(
        "proj-deleg".into(),
        LiveWorkEntry {
            subagents: 1,
            background: 0,
            tasks: vec![RosterTask {
                id: "t-1".into(),
                goal: "Scan".into(),
                status: SubagentStatus::Running,
                started_at_ms: 1,
            }],
        },
    );
    let mut active_tab = Tab::new(0);
    active_tab.chat.stored = "pin-idle".into();
    let mut need_tab = Tab::new(1);
    need_tab.chat.stored = "chat-need".into();
    need_tab
        .chat
        .ask(json!("req-1"), None, true, json!({"command": "ls"}));
    let mut unread_tab = Tab::new(2);
    unread_tab.chat.stored = "chat-tab-unread".into();
    unread_tab.unread = true;
    client.tabs = vec![active_tab, need_tab, unread_tab];
    client.selected = 0;

    let mut live = LiveState::new(GatewayPortalUpstream::offline().shared_client());
    live.cached_pinned.insert(
        "default".into(),
        HashSet::from(["pin-idle".to_owned(), "pin-unread".to_owned()]),
    );
    live.cached_projects.insert(
        "default".into(),
        vec![PortalProject {
            id: "proj-1".into(),
            name: "Core".into(),
            profile: Some("default".into()),
            ..PortalProject::default()
        }],
    );

    let count = |id| client.chat_subagents("default", id, "", &[]).count;
    assert_eq!(count("chat-deleg"), 3);
    assert_eq!(count("proj-deleg"), 1);
    let dots = build_dot_map(&client);
    assert_eq!(dots.get("chat-need"), Some(&SessionDotState::NeedsInput));
    assert_eq!(dots.get("chat-tab-unread"), Some(&SessionDotState::Unread));

    let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());
    // Existing in-memory hidden agents are preserved when prefs returns None under isolation.
    ws.sidebar.hidden_agents = vec!["scout".into()];
    project_client(&client, &mut live, &mut ws, &mut shell);

    assert_eq!(ws.sidebar.hidden_agents, vec!["scout".to_owned()]);
    assert_eq!(ws.sidebar.visible_agents().len(), 1);

    let pin_idle = ws
        .sidebar
        .pinned
        .iter()
        .find(|r| r.id == "pin-idle")
        .expect("pin-idle");
    assert_eq!(pin_idle.agent_label.as_deref(), Some("Hermes"));
    let pin_unread = ws
        .sidebar
        .pinned
        .iter()
        .find(|r| r.id == "pin-unread")
        .expect("pin-unread");
    assert_eq!(pin_unread.agent_label.as_deref(), Some("Hermes"));
    assert!(pin_unread.unread);
    assert_eq!(pin_unread.effective_dot_state(), SessionDotState::Unread);

    let chat_deleg = ws
        .sidebar
        .clusters
        .iter()
        .find(|c| c.parent.id == "chat-deleg")
        .expect("chat-deleg");
    assert_eq!(chat_deleg.parent.dot_state, SessionDotState::Delegating);
    assert_eq!(
        chat_deleg.parent.status_label.as_deref(),
        Some("3 subagents")
    );
    let proj_deleg = ws
        .sidebar
        .projects
        .iter()
        .flat_map(|p| &p.sessions)
        .find(|r| r.id == "proj-deleg")
        .expect("proj-deleg");
    assert_eq!(proj_deleg.dot_state, SessionDotState::Delegating);
    assert_eq!(proj_deleg.status_label.as_deref(), Some("1 subagent"));
}

#[test]
fn hydrate_hidden_agents_applies_some_and_preserves_on_none() {
    let mut sidebar = SidebarState::default();
    let fleet_key = encode_fleet_agent_target("node-east", "alpha");
    hydrate_hidden_agents(&mut sidebar, None);
    assert!(sidebar.hidden_agents.is_empty());

    hydrate_hidden_agents(&mut sidebar, Some(vec!["scout".into(), fleet_key.clone()]));
    assert_eq!(sidebar.hidden_agents, vec!["scout".to_owned(), fleet_key]);

    hydrate_hidden_agents(&mut sidebar, None);
    assert_eq!(sidebar.hidden_agents.len(), 2);

    hydrate_hidden_agents(&mut sidebar, Some(Vec::new()));
    assert!(sidebar.hidden_agents.is_empty());
}
