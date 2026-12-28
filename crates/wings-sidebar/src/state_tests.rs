use super::*;
use crate::model::SessionDotState;
use crate::model::{ChatListAction, StatusIndicatorKind, classify_status_indicator};
use gpui::{point, px};
use std::collections::HashMap;
use wings_protocol::sidebar_model::{
    ActiveProjectSummary, GroupBranchesOptions, PinnedEntry, PortalProject, SidebarSession,
    group_portal_branches,
};

fn make_row(id: &str, title: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        relative_time: "2m".into(),
        ..ChatRowModel::default()
    }
}

#[test]
fn agent_card_subtitle_formats_singular_plural_and_zero_projects() {
    let mut card = AgentCardModel {
        profile: "default".into(),
        display_name: "Hermes".into(),
        project_count: 5,
        active_chat_count: 138,
        ..AgentCardModel::default()
    };
    assert_eq!(card.subtitle(), "5 projects · 138 chats");

    card.project_count = 1;
    card.active_chat_count = 1;
    assert_eq!(card.subtitle(), "1 project · 1 chat");

    card.project_count = 0;
    card.active_chat_count = 2;
    assert_eq!(card.subtitle(), "2 chats");

    card.active_chat_count = 1;
    assert_eq!(card.subtitle(), "1 chat");
}

#[test]
fn needs_input_never_shows_running_arc() {
    assert!(!SessionDotState::NeedsInput.shows_running_arc());
    assert!(!classify_status_indicator(SessionDotState::NeedsInput, false).is_running_arc());
    assert_eq!(
        classify_status_indicator(SessionDotState::NeedsInput, false),
        StatusIndicatorKind::NeedsInputDot
    );
    assert!(classify_status_indicator(SessionDotState::Working, false).is_running_arc());
    assert_eq!(
        classify_status_indicator(SessionDotState::Delegating, false),
        StatusIndicatorKind::BackgroundGlyph
    );
    assert!(SessionDotState::Delegating.shows_running_arc());
    assert!(classify_status_indicator(SessionDotState::Stalled, false).is_running_arc());
    assert_eq!(
        classify_status_indicator(SessionDotState::Background, false),
        StatusIndicatorKind::BackgroundGlyph
    );
    assert_eq!(
        classify_status_indicator(SessionDotState::Idle, true),
        StatusIndicatorKind::BackgroundGlyph
    );
    assert_eq!(
        classify_status_indicator(SessionDotState::Unread, false),
        StatusIndicatorKind::UnreadDot
    );
    assert_eq!(
        classify_status_indicator(SessionDotState::Draft, false),
        StatusIndicatorKind::DraftDot
    );
    assert_eq!(
        classify_status_indicator(SessionDotState::Idle, false),
        StatusIndicatorKind::None
    );
}

#[test]
fn sidebar_state_transitions_and_search_filtering() {
    let mut unread_row = make_row("s-pin", "Release checklist");
    unread_row.pinned = true;
    unread_row.unread = true;
    unread_row.dot_state = SessionDotState::Unread;

    let mut working_child = make_row("s-branch", "Investigate panic");
    working_child.is_branch_child = true;
    working_child.dot_state = SessionDotState::Working;

    let mut state = SidebarState {
        agents: vec![
            AgentCardModel {
                profile: "default".into(),
                display_name: "Hermes".into(),
                selected: true,
                ..AgentCardModel::default()
            },
            AgentCardModel {
                profile: "ops".into(),
                display_name: "Ops Bot".into(),
                is_bot: true,
                ..AgentCardModel::default()
            },
        ],
        selected_agent: Some("default".into()),
        projects: vec![ProjectRowModel {
            id: "p-1".into(),
            name: "wings".into(),
            count: 1,
            expanded: false,
            sessions: vec![make_row("s-proj", "Sidebar tokens")],
            ..ProjectRowModel::default()
        }],
        pinned: vec![unread_row],
        clusters: vec![
            BranchClusterModel::leaf(make_row("s-1", "First")),
            BranchClusterModel::leaf(make_row("s-2", "Second")),
            BranchClusterModel::leaf(make_row("s-3", "Third")),
            BranchClusterModel {
                parent: make_row("s-old", "Older parent"),
                children: vec![working_child],
                expanded: false,
                nesting: HashMap::new(),
            },
            BranchClusterModel::leaf(make_row("s-5", "Folded away")),
        ],
        ..SidebarState::default()
    };

    let (vis, hidden) = state.visible_clusters();
    assert_eq!(vis.len(), 4);
    assert_eq!(hidden, 1);
    let more = SidebarAction::ChatList(ChatListAction::ShowMore("default".into()));
    state.selected_agent = Some("default".into());
    assert!(state.apply(more.clone()) && !state.apply(more));
    assert_eq!(state.visible_clusters().1, 0);

    assert!(state.apply(SidebarAction::SelectAgent("ops".into())));
    assert_eq!(state.selected_agent.as_deref(), Some("ops"));
    assert!(!state.agents[0].selected && state.agents[1].selected);

    assert!(state.apply(SidebarAction::ToggleSection(SidebarSection::Projects)));
    assert!(state.is_section_collapsed(SidebarSection::Projects));
    assert!(state.apply(SidebarAction::ToggleProject("p-1".into())));
    assert!(state.projects[0].expanded);
    assert!(!state.apply(SidebarAction::ToggleProject("missing".into())));

    assert!(state.apply(SidebarAction::SetSearch("panic".into())));
    assert!(!state.is_section_collapsed(SidebarSection::Projects));
    assert!(state.visible_projects().is_empty());
    assert!(state.visible_pinned().is_empty());
    let (search_clusters, _) = state.visible_clusters();
    assert_eq!(search_clusters.len(), 1);
    assert_eq!(search_clusters[0].parent.id, "s-old");
    assert!(search_clusters[0].expanded);
    assert!(state.apply(SidebarAction::SetSearch("tokens".into())));
    assert_eq!(state.visible_projects().len(), 1);
    assert!(state.apply(SidebarAction::SetSearch(String::new())));
    assert!(!state.search_focused);
    assert!(state.apply(SidebarAction::FocusSearch));
    assert!(state.search_focused);
    assert!(!state.apply(SidebarAction::FocusSearch));
    assert!(state.apply(SidebarAction::BlurSearch));
    assert!(!state.search_focused);
    assert!(!state.apply(SidebarAction::BlurSearch));

    let anchor = point(px(120.0), px(240.0));
    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "s-1".into(),
        pinned: false,
        anchor,
    }));
    assert_eq!(
        state.context_menu,
        Some(SidebarContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            archived: false,
            anchor,
        })
    );
    assert!(state.apply(SidebarAction::DismissContextMenu));
    assert!(state.context_menu.is_none());

    assert!(state.apply(SidebarAction::SelectSession("s-pin".into())));
    assert!(state.pinned[0].selected);
    assert!(!state.pinned[0].unread);
    assert_eq!(state.pinned[0].dot_state, SessionDotState::Idle);
    assert_eq!(state.selected_session_id(), Some("s-pin"));

    assert!(state.apply(SidebarAction::TogglePin("s-1".into())));
    assert_eq!(state.pinned.len(), 2);
    assert!(state.clusters[0].parent.pinned);
    assert!(state.apply(SidebarAction::TogglePin("s-1".into())));
    assert_eq!(state.pinned.len(), 1);
    assert!(!state.clusters[0].parent.pinned);

    assert!(state.apply(SidebarAction::ToggleBranchCluster("s-old".into())));
    assert!(state.clusters[3].expanded);
    assert!(state.apply(SidebarAction::DeleteSession("s-proj".into())));
    assert_eq!(state.projects[0].count, 0);
    assert!(state.projects[0].sessions.is_empty());
}

#[test]
fn protocol_adapters_preserve_branch_depth_pinned_and_project_counts() {
    let parent = SidebarSession {
        id: "p".into(),
        title: Some("Root".into()),
        ..SidebarSession::default()
    };

    let mut all = vec![parent];
    for idx in 0..4 {
        all.push(SidebarSession {
            id: format!("b-{idx}"),
            title: Some(format!("Branch {idx}")),
            parent_session_id: Some(if idx == 0 {
                "p".into()
            } else {
                format!("b-{}", idx - 1)
            }),
            ..SidebarSession::default()
        });
    }
    let grouped = group_portal_branches(&all, None, &GroupBranchesOptions::default());
    assert_eq!(grouped.len(), 1);

    let cluster =
        BranchClusterModel::from_protocol(&grouped[0], &HashMap::new(), Some("b-3"), false, |_| {
            "5m".into()
        });
    assert_eq!(cluster.depth_of("b-0"), 1);
    assert_eq!(cluster.depth_of("b-3"), 4);
    let (vis, hidden) = cluster.visible_children(Some("b-3"));
    let path: Vec<_> = vis.iter().map(|(r, d)| (r.id.as_str(), *d)).collect();
    assert_eq!(path, [("b-0", 1), ("b-1", 2), ("b-2", 3), ("b-3", 4)]);
    assert_eq!(hidden, 0);
    assert!(vis.iter().any(|(r, _)| r.id == "b-3"));
    let pinned_entry = PinnedEntry {
        session: all[1].clone(),
        is_branch_child: true,
        parent_session_id: Some("p".into()),
        source: "desktop".into(),
        connection_id: None,
        profile: "default".into(),
        unread: true,
        dot_state: SessionDotState::Unread,
    };
    let pinned_row = ChatRowModel::from_pinned(&pinned_entry, "1h", false);
    assert!(pinned_row.pinned && pinned_row.is_branch_child && pinned_row.unread);

    let summary = ActiveProjectSummary {
        project: PortalProject {
            id: "proj-1".into(),
            name: "wings".into(),
            ..PortalProject::default()
        },
        visible_count: 8,
    };
    let proj = ProjectRowModel::from_summary(&summary, false, Vec::new());
    assert_eq!(proj.count, 8);
    assert_eq!(proj.name, "wings");
}

#[test]
fn toggle_search_and_hidden_agents_filter_behave_deterministically() {
    let mut state = SidebarState {
        agents: vec![
            AgentCardModel {
                profile: "primary-agent".into(),
                display_name: "Hermes".into(),
                ..AgentCardModel::default()
            },
            AgentCardModel {
                profile: "scout".into(),
                display_name: "Scout".into(),
                ..AgentCardModel::default()
            },
        ],
        ..SidebarState::default()
    };
    assert!(!state.search_open);
    assert!(!state.is_search_visible());

    assert!(state.apply(SidebarAction::ToggleSearch));
    assert!(state.search_open && state.search_focused && state.is_search_visible());

    assert!(state.apply(SidebarAction::SetSearch("alpha".into())));
    assert!(state.apply(SidebarAction::BlurSearch));
    assert!(state.search_open && !state.search_focused && state.is_search_visible());

    assert!(state.apply(SidebarAction::ToggleSearch));
    assert!(!state.search_open && !state.search_focused && state.search_query.is_empty());
    assert!(!state.is_search_visible());

    assert!(state.is_agent_visible("primary-agent"));
    assert!(state.is_agent_visible("scout"));
    assert_eq!(state.visible_agents().len(), 2);

    state.hidden_agents.push("scout".into());
    assert!(state.is_agent_visible("primary-agent"));
    assert!(!state.is_agent_visible("scout"));
    assert_eq!(
        state
            .visible_agents()
            .iter()
            .map(|a| a.profile.as_str())
            .collect::<Vec<_>>(),
        vec!["primary-agent"]
    );
}

#[test]
fn delete_session_prunes_agent_projects_and_agent_clusters() {
    let mut state = SidebarState {
        pinned: vec![make_row("s-pin", "Pinned")],
        projects: vec![ProjectRowModel {
            id: "p-main".into(),
            name: "main".into(),
            count: 2,
            expanded: true,
            sessions: vec![make_row("s-shared", "Shared"), make_row("s-keep", "Keep")],
            ..ProjectRowModel::default()
        }],
        clusters: vec![BranchClusterModel {
            parent: make_row("s-c-parent", "Parent"),
            children: vec![make_row("s-c-child", "Child")],
            expanded: true,
            nesting: HashMap::new(),
        }],
        ..SidebarState::default()
    };
    state.agent_projects.insert(
        "scout".into(),
        vec![ProjectRowModel {
            id: "p-scout".into(),
            name: "scout-proj".into(),
            count: 3,
            expanded: false,
            sessions: vec![make_row("s-ap", "Agent project chat")],
            ..ProjectRowModel::default()
        }],
    );
    state.agent_clusters.insert(
        "scout".into(),
        vec![
            BranchClusterModel::leaf(make_row("s-ac-parent", "Agent cluster parent")),
            BranchClusterModel {
                parent: make_row("s-ac-keep", "Agent cluster keep"),
                children: vec![
                    make_row("s-ac-child", "Agent cluster child"),
                    make_row("s-ac-child-keep", "Still here"),
                ],
                expanded: true,
                nesting: HashMap::new(),
            },
        ],
    );

    assert!(!state.apply(SidebarAction::DeleteSession("missing".into())));
    assert!(state.apply(SidebarAction::DeleteSession("s-ap".into())));
    assert!(state.agent_projects["scout"][0].sessions.is_empty());
    assert_eq!(state.agent_projects["scout"][0].count, 2);

    assert!(state.apply(SidebarAction::DeleteSession("s-ac-parent".into())));
    assert_eq!(state.agent_clusters["scout"].len(), 1);
    assert_eq!(state.agent_clusters["scout"][0].parent.id, "s-ac-keep");

    assert!(state.apply(SidebarAction::DeleteSession("s-ac-child".into())));
    assert_eq!(state.agent_clusters["scout"][0].children.len(), 1);
    assert_eq!(
        state.agent_clusters["scout"][0].children[0].id,
        "s-ac-child-keep"
    );

    assert!(state.apply(SidebarAction::DeleteSession("s-pin".into())));
    assert!(state.pinned.is_empty());
    assert!(state.apply(SidebarAction::DeleteSession("s-shared".into())));
    assert_eq!(state.projects[0].sessions.len(), 1);
    assert_eq!(state.projects[0].count, 1);
    assert!(state.apply(SidebarAction::DeleteSession("s-c-child".into())));
    assert!(state.clusters[0].children.is_empty());
}

#[test]
fn archive_session_only_dismisses_context_menu() {
    let mut state = SidebarState {
        pinned: vec![make_row("s-1", "One")],
        clusters: vec![BranchClusterModel::leaf(make_row("s-1", "One"))],
        context_menu: Some(SidebarContextMenu {
            session_id: "s-1".into(),
            pinned: true,
            archived: false,
            anchor: point(px(10.0), px(20.0)),
        }),
        ..SidebarState::default()
    };
    state.agent_clusters.insert(
        "ops".into(),
        vec![BranchClusterModel::leaf(make_row("s-1", "One"))],
    );

    assert!(state.apply(SidebarAction::ArchiveSession("s-1".into())));
    assert!(state.context_menu.is_none());
    assert_eq!(state.pinned.len(), 1);
    assert_eq!(state.clusters.len(), 1);
    assert_eq!(state.agent_clusters["ops"].len(), 1);

    assert!(!state.apply(SidebarAction::ArchiveSession("s-1".into())));
    assert_eq!(state.pinned.len(), 1);

    state.context_menu = Some(SidebarContextMenu {
        session_id: "s-1".into(),
        pinned: true,
        archived: true,
        anchor: point(px(10.0), px(20.0)),
    });
    assert!(state.apply(SidebarAction::UnarchiveSession("s-1".into())));
    assert!(state.context_menu.is_none());
    assert_eq!(state.pinned.len(), 1);
    assert_eq!(state.clusters.len(), 1);
    assert_eq!(state.agent_clusters["ops"].len(), 1);
    assert!(!state.apply(SidebarAction::UnarchiveSession("s-1".into())));
}

#[test]
fn toggle_gateway_and_project_behave_deterministically() {
    let mut state = SidebarState::default();
    state.agent_projects.insert(
        "ops".into(),
        vec![ProjectRowModel {
            id: "p-ops".into(),
            name: "ops".into(),
            count: 0,
            expanded: false,
            sessions: Vec::new(),
            ..ProjectRowModel::default()
        }],
    );

    assert!(!state.gateway_collapsed);
    assert!(!state.is_gateway_collapsed());
    assert!(state.apply(SidebarAction::ToggleGateway));
    assert!(state.gateway_collapsed);
    assert!(state.is_gateway_collapsed());
    assert!(!state.collapsed_sections.contains(&SidebarSection::Agents));

    assert!(state.apply(SidebarAction::SetSearch("ops".into())));
    assert!(!state.is_gateway_collapsed());
    assert!(state.apply(SidebarAction::SetSearch(String::new())));
    assert!(state.is_gateway_collapsed());

    assert!(state.apply(SidebarAction::ToggleGateway));
    assert!(!state.gateway_collapsed);

    assert!(state.apply(SidebarAction::ToggleProject("p-ops".into())));
    assert!(state.agent_projects["ops"][0].expanded);
    assert!(!state.apply(SidebarAction::ToggleProject("does-not-exist".into())));
}

#[test]
fn toggle_branch_cluster_updates_agent_clusters_and_search_preserves_flags() {
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        gateway_collapsed: true,
        clusters: vec![BranchClusterModel {
            parent: make_row("s-shared", "Shared parent"),
            children: vec![make_row("s-shared-child", "Shared child")],
            expanded: false,
            nesting: HashMap::new(),
        }],
        ..SidebarState::default()
    };
    state.agent_projects.insert(
        "ops".into(),
        vec![
            ProjectRowModel {
                id: "p-open".into(),
                name: "open-proj".into(),
                count: 1,
                expanded: true,
                sessions: vec![make_row("s-open", "Needle alpha")],
                ..ProjectRowModel::default()
            },
            ProjectRowModel {
                id: "p-closed".into(),
                name: "closed-proj".into(),
                count: 1,
                expanded: false,
                sessions: vec![make_row("s-closed", "Needle beta")],
                ..ProjectRowModel::default()
            },
        ],
    );
    state.agent_clusters.insert(
        "default".into(),
        vec![BranchClusterModel {
            parent: make_row("s-shared", "Shared parent"),
            children: vec![make_row("s-shared-child", "Shared child")],
            expanded: false,
            nesting: HashMap::new(),
        }],
    );
    state.agent_clusters.insert(
        "ops".into(),
        vec![
            BranchClusterModel {
                parent: make_row("s-ops-parent", "Ops parent"),
                children: vec![make_row("s-ops-child", "Needle ops")],
                expanded: false,
                nesting: HashMap::new(),
            },
            BranchClusterModel {
                parent: make_row("s-ops-open", "Ops open"),
                children: vec![make_row("s-ops-open-child", "Other")],
                expanded: true,
                nesting: HashMap::new(),
            },
        ],
    );

    assert!(state.apply(SidebarAction::ToggleBranchCluster("s-ops-parent".into())));
    assert!(state.agent_clusters["ops"][0].expanded);
    assert!(state.apply(SidebarAction::ToggleBranchCluster("s-ops-parent".into())));
    assert!(!state.agent_clusters["ops"][0].expanded);

    assert!(state.apply(SidebarAction::ToggleBranchCluster("s-shared".into())));
    assert!(state.clusters[0].expanded);
    assert!(state.agent_clusters["default"][0].expanded);

    assert!(!state.apply(SidebarAction::ToggleBranchCluster("missing".into())));
    assert!(!state.agent_clusters["ops"][0].expanded);
    assert!(state.agent_clusters["ops"][1].expanded);

    assert!(!state.apply(SidebarAction::SetSearch(String::new())));
    assert!(state.is_gateway_collapsed());
    assert!(state.apply(SidebarAction::SetSearch("needle".into())));
    assert!(!state.is_gateway_collapsed());
    assert!(state.visible_projects_for("ops", false)[1].expanded);
    assert!(state.visible_clusters_for("ops", false).0[0].expanded);

    assert!(state.apply(SidebarAction::SetSearch("   ".into())));
    assert!(state.is_gateway_collapsed());
    assert!(state.apply(SidebarAction::SetSearch(String::new())));
    assert!(state.is_gateway_collapsed());
    assert!(state.agent_projects["ops"][0].expanded);
    assert!(!state.agent_projects["ops"][1].expanded);
    assert!(!state.agent_clusters["ops"][0].expanded);
    assert!(state.agent_clusters["ops"][1].expanded);
    assert!(state.agent_clusters["default"][0].expanded);
}

#[test]
fn host_connection_state_and_avatar_spec_defaults_and_parsers() {
    use crate::avatar::{
        AvatarContentKind, PortalOrbMask, classify_avatar_content, classify_avatar_content_for,
        parse_avatar_image, resolve_avatar_mask,
    };
    use wings_icons::generated::Icon;

    let state = SidebarState::default();
    assert_eq!(state.host_status, HostConnectionState::Connected);
    assert!(state.agent_avatars.is_empty());

    let empty = AgentAvatarSpec::default();
    assert_eq!(resolve_avatar_mask(&empty), None);
    assert_eq!(
        classify_avatar_content(None),
        AvatarContentKind::DefaultRobot
    );
    assert_eq!(
        classify_avatar_content(Some(&empty)),
        AvatarContentKind::Orb {
            index: 30,
            inverted: false,
        }
    );

    let violet = AgentAvatarSpec {
        mask_id: Some("Violet".into()),
        color_key: Some("red".into()),
        ..AgentAvatarSpec::default()
    };
    assert_eq!(resolve_avatar_mask(&violet), Some(PortalOrbMask::Violet));

    let hex_pink = format!("#{}", "b0124f");
    let hex_short_green = format!("#{}", "0f8");
    let hex_gray = format!("#{}", "808080");
    assert_eq!(
        resolve_avatar_mask(&AgentAvatarSpec {
            color_key: Some(hex_pink),
            ..AgentAvatarSpec::default()
        }),
        Some(PortalOrbMask::Pink)
    );
    assert_eq!(
        resolve_avatar_mask(&AgentAvatarSpec {
            color_key: Some(hex_short_green),
            ..AgentAvatarSpec::default()
        }),
        Some(PortalOrbMask::Green)
    );
    assert_eq!(
        resolve_avatar_mask(&AgentAvatarSpec {
            color_key: Some("hsl(25, 80%, 50%)".into()),
            ..AgentAvatarSpec::default()
        }),
        Some(PortalOrbMask::Orange)
    );
    assert_eq!(
        resolve_avatar_mask(&AgentAvatarSpec {
            color_key: Some("hsla(180, 90%, 40%, 0.9)".into()),
            ..AgentAvatarSpec::default()
        }),
        Some(PortalOrbMask::Cyan)
    );
    assert_eq!(
        resolve_avatar_mask(&AgentAvatarSpec {
            color_key: Some(hex_gray),
            ..AgentAvatarSpec::default()
        }),
        Some(PortalOrbMask::Blue)
    );

    assert!(parse_avatar_image("https://cdn.example.test/a.png").is_some());
    assert!(parse_avatar_image("http://127.0.0.1:8080/a.jpg").is_some());
    assert!(parse_avatar_image("data:image/png;base64,iVBORw==").is_some());
    assert!(parse_avatar_image("data:image/jpeg;base64,/9j/").is_some());
    assert!(parse_avatar_image("data:image/webp;base64,UklG").is_some());
    assert!(parse_avatar_image("data:image/gif;base64,R0lG").is_some());

    for bad in [
        "",
        "   ",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:image/svg+xml;base64,PHN2Zz4=",
        "data:text/html;base64,PGI+",
        "data:image/png;base64,",
        "data:image/png;base64,!!!",
        "data:image/png;base64,A===",
        "https://",
        "https://cdn.example.test/a b.png",
        "https://cdn.example.test/a\nb.png",
    ] {
        assert!(parse_avatar_image(bad).is_none(), "must reject {bad:?}");
    }

    assert_eq!(
        classify_avatar_content(Some(&AgentAvatarSpec {
            image_url: Some("javascript:alert(1)".into()),
            emoji: Some("  🦊  ".into()),
            ..AgentAvatarSpec::default()
        })),
        AvatarContentKind::Emoji("🦊".into())
    );
    assert_eq!(
        classify_avatar_content(Some(&AgentAvatarSpec {
            icon_name: Some("git_branch".into()),
            ..AgentAvatarSpec::default()
        })),
        AvatarContentKind::Icon(Icon::GitBranch)
    );
    assert_eq!(
        classify_avatar_content(Some(&AgentAvatarSpec {
            icon_name: Some("nonexistent-glyph".into()),
            ..AgentAvatarSpec::default()
        })),
        AvatarContentKind::Icon(Icon::AgentRobot)
    );
    assert_eq!(
        classify_avatar_content_for(
            "fable",
            Some(&AgentAvatarSpec {
                icon_name: Some("orb:12:inv".into()),
                mask_id: Some("violet".into()),
                ..AgentAvatarSpec::default()
            }),
        ),
        AvatarContentKind::Orb {
            index: 12,
            inverted: true,
        }
    );
    assert_eq!(
        classify_avatar_content_for(
            "fable",
            Some(&AgentAvatarSpec {
                mask_id: Some("orb:7".into()),
                color_key: Some("cyan".into()),
                icon_name: Some("terminal".into()),
                ..AgentAvatarSpec::default()
            }),
        ),
        AvatarContentKind::Orb {
            index: 7,
            inverted: false,
        }
    );
    assert_eq!(
        classify_avatar_content_for(
            "fable",
            Some(&AgentAvatarSpec {
                icon_name: Some("orb".into()),
                ..AgentAvatarSpec::default()
            }),
        ),
        AvatarContentKind::Orb {
            index: 137,
            inverted: false,
        }
    );
    assert_eq!(
        classify_avatar_content_for(
            "fable",
            Some(&AgentAvatarSpec {
                image_url: Some("https://cdn.example.test/a.png".into()),
                icon_name: Some("orb:12".into()),
                ..AgentAvatarSpec::default()
            }),
        ),
        AvatarContentKind::Image
    );
    assert_eq!(
        classify_avatar_content_for(
            "fable",
            Some(&AgentAvatarSpec {
                emoji: Some("⚡".into()),
                icon_name: Some("orb:12".into()),
                ..AgentAvatarSpec::default()
            }),
        ),
        AvatarContentKind::Emoji("⚡".into())
    );
    assert_eq!(
        classify_avatar_content_for(
            "fable",
            Some(&AgentAvatarSpec {
                icon_name: Some("orb:256".into()),
                ..AgentAvatarSpec::default()
            }),
        ),
        AvatarContentKind::Orb {
            index: 137,
            inverted: false,
        }
    );
}

#[test]
fn selecting_pinned_chat_keeps_collapsed_groups_closed() {
    let mut pin = make_row("s-pin", "Pinned inside collapsed");
    pin.pinned = true;
    pin.unread = true;
    pin.dot_state = SessionDotState::Unread;
    let collapsed = HashSet::from([
        SidebarSection::Agents,
        SidebarSection::Projects,
        SidebarSection::Chats,
    ]);
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        gateway_collapsed: true,
        collapsed_sections: collapsed.clone(),
        pinned: vec![pin.clone()],
        projects: vec![ProjectRowModel {
            id: "p-1".into(),
            name: "alpha-core".into(),
            count: 1,
            expanded: false,
            sessions: vec![pin.clone()],
            ..ProjectRowModel::default()
        }],
        clusters: vec![BranchClusterModel {
            parent: make_row("s-root", "Root"),
            children: vec![pin.clone()],
            expanded: false,
            nesting: HashMap::new(),
        }],
        ..SidebarState::default()
    };
    state
        .agent_projects
        .insert("ops".into(), state.projects.clone());
    state
        .agent_clusters
        .insert("ops".into(), state.clusters.clone());

    assert!(state.apply(SidebarAction::SelectSession("s-pin".into())));
    assert_eq!(state.selected_session_id(), Some("s-pin"));
    assert!(state.pinned[0].selected && !state.pinned[0].unread);
    assert!(state.gateway_collapsed);
    assert_eq!(state.collapsed_sections, collapsed);
    assert!(!state.projects[0].expanded && !state.agent_projects["ops"][0].expanded);
    assert!(!state.clusters[0].expanded && !state.agent_clusters["ops"][0].expanded);
    assert!(state.chat_list.extra.is_empty());
    assert_eq!(state.selected_agent.as_deref(), Some("default"));
}
