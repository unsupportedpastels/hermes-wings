use std::borrow::Cow;
use std::collections::HashSet;
use std::rc::Rc;

use gpui::{Element, IntoElement, Styled, point, px};
use wings_protocol::sidebar_model::{PinnedEntry, SidebarSession};
use wings_ui::Theme;
use wings_ui::menu::{MENU_ROW_MIN_HEIGHT, MENU_VIEWPORT_MARGIN};

use crate::agents::{render_agent_card, render_agents_section};
use crate::context_menu::{
    CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX, build_context_menu_surface_with_max_height,
    resolved_context_menu_max_height,
};
use crate::model::{
    AGENT_CHAT_CAP, AgentCardModel, BranchClusterModel, ChatRowModel, IdCounter,
    MAX_BRANCH_INDENT_DEPTH, PreparedQuery, ProjectRowModel, SessionDotState, SidebarAction,
    SidebarActionHandler, SidebarContextMenu, SidebarSection, SidebarState, item_id, scoped_id,
    search_text_matches_parity,
};
use crate::rows::{render_branch_toggle, render_chat_row_with_handler};
use crate::view::{group_pinned_rows, render_sidebar};

fn row(id: &str, title: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        ..ChatRowModel::default()
    }
}

fn noop_handler() -> SidebarActionHandler {
    Rc::new(|_, _, _| {})
}

#[test]
fn hover_more_button_uses_invisible_and_static_row_group() {
    let src = include_str!("rows.rs");
    assert!(
        src.contains("SharedString::new_static(\"sidebar-row\")"),
        "rows must reuse a single static hover group"
    );
    assert!(
        !src.contains("sidebar-row-group-"),
        "per-index row group names leak into GroupHitboxes"
    );
    let focus = include_str!("scroll_focus.rs");
    assert!(
        src.contains("RevealBar::new(")
            && src.contains("hide_meta_on_focus(")
            && focus.contains("HideWhileFocused::new("),
        "the more overlay must be reachable by keyboard and swap with the row's meta"
    );
}

#[test]
fn element_ids_are_stable_injective_and_collision_free_past_1024() {
    // R3: no fixed 1_024-stride flattening remains.
    assert!(!include_str!("rows.rs").contains("saturating_mul(1_024)"));
    assert!(!include_str!("view.rs").contains("saturating_mul(1_024)"));

    // Injective even with delimiter characters.
    assert_ne!(
        scoped_id("sidebar-row", "a:b", "c", 0),
        scoped_id("sidebar-row", "a", "b:c", 0)
    );
    assert_ne!(
        scoped_id("sidebar-row", "chat", "s", 0),
        scoped_id("sidebar-row", "chat", "s", 1)
    );
    assert_ne!(item_id("p", "a:0", 0), item_id("p", "a", 0));

    // >= 1,024 clusters across two agents never collide, even with shared or duplicate session IDs.
    let mut seen_paths = HashSet::new();
    let mut agent_ids = IdCounter::default();
    for (profile, count) in [("agent-a", 1_100usize), ("agent-b", 128usize)] {
        let ag_id = agent_ids.next_id("portal-agent-group", profile);
        let mut cluster_ids = IdCounter::default();
        let names: Vec<String> = (0..count).map(|i| format!("s-{}", i % 1_050)).collect();
        for sid in &names {
            let occ = cluster_ids.next(sid);
            let row_id = scoped_id("sidebar-row", "cluster-parent", sid, occ);
            let more_id = scoped_id("sidebar-more", "cluster-parent", sid, occ);
            let toggle_id = item_id("sidebar-cluster-toggle", sid, occ);
            assert!(seen_paths.insert((ag_id.clone(), row_id)));
            assert!(seen_paths.insert((ag_id.clone(), more_id)));
            assert!(seen_paths.insert((ag_id.clone(), toggle_id)));
        }
    }
    assert_eq!(seen_paths.len(), (1_100 + 128) * 3);

    // R2: different rows at the same occurrence slot never share an ElementId;
    // the same row keeps its ElementId when unique across reorder.
    let theme = Theme::dark();
    let handler = noop_handler();
    let r_a = row("alpha", "Alpha");
    let r_b = row("beta", "Beta");
    let id_a0 = render_chat_row_with_handler(&r_a, "pinned", 0, 0, false, &theme, &handler).id();
    let id_a_again =
        render_chat_row_with_handler(&r_a, "pinned", 0, 0, false, &theme, &handler).id();
    let id_b0 = render_chat_row_with_handler(&r_b, "pinned", 0, 0, false, &theme, &handler).id();
    let id_a_dup = render_chat_row_with_handler(&r_a, "pinned", 1, 0, false, &theme, &handler).id();
    assert!(id_a0.is_some());
    assert_eq!(id_a0, id_a_again);
    assert_ne!(id_a0, id_b0);
    assert_ne!(id_a0, id_a_dup);

    let t_a = render_branch_toggle(0, "p-a", "+1 more branch".into(), &theme, &handler).id();
    let t_b = render_branch_toggle(0, "p-b", "+1 more branch".into(), &theme, &handler).id();
    assert_ne!(t_a, t_b);

    let ag_a = AgentCardModel {
        profile: "alpha".into(),
        ..AgentCardModel::default()
    };
    let ag_b = AgentCardModel {
        profile: "beta".into(),
        ..AgentCardModel::default()
    };
    assert_ne!(
        render_agent_card(&ag_a, 0, &theme, |_, _, _| {}).id(),
        render_agent_card(&ag_b, 0, &theme, |_, _, _| {}).id()
    );
    assert_ne!(
        render_agent_card(&ag_a, 0, &theme, |_, _, _| {}).id(),
        render_agent_card(&ag_a, 1, &theme, |_, _, _| {}).id()
    );
}

#[test]
fn agents_collapsed_gates_primary_gateway_header() {
    let src = include_str!("agents.rs");
    assert!(
        src.contains("if !collapsed && let Some(host) = host_label {"),
        "primary gateway header must hide when Agents section is collapsed"
    );
    let mut state = SidebarState {
        host_label: Some("workstation".into()),
        agents: vec![AgentCardModel {
            profile: "default".into(),
            selected: true,
            ..AgentCardModel::default()
        }],
        ..SidebarState::default()
    };
    state.collapsed_sections.insert(SidebarSection::Agents);
    let _ = render_agents_section(&state, &Theme::dark(), |_, _, _| {}).into_any_element();
    assert!(!state.gateway_collapsed);
}

#[test]
fn toggle_unread_preserves_live_dot_states_and_flips_idle_unread() {
    for live in [
        SessionDotState::Working,
        SessionDotState::NeedsInput,
        SessionDotState::Stalled,
        SessionDotState::Delegating,
        SessionDotState::Background,
        SessionDotState::Draft,
    ] {
        let mut r = row("s-live", "Live");
        r.dot_state = live;
        let mut state = SidebarState {
            clusters: vec![BranchClusterModel::leaf(r)],
            ..SidebarState::default()
        };
        assert!(state.apply(SidebarAction::ToggleUnread("s-live".into())));
        assert!(state.clusters[0].parent.unread);
        assert_eq!(state.clusters[0].parent.dot_state, live, "{live:?}");
        assert!(state.is_session_unread("s-live"));

        assert!(state.apply(SidebarAction::ToggleUnread("s-live".into())));
        assert!(!state.clusters[0].parent.unread);
        assert_eq!(state.clusters[0].parent.dot_state, live, "{live:?}");
        assert!(!state.is_session_unread("s-live"));
    }

    let mut idle = row("s-idle", "Idle");
    idle.dot_state = SessionDotState::Idle;
    let mut state = SidebarState {
        clusters: vec![BranchClusterModel::leaf(idle)],
        ..SidebarState::default()
    };
    assert!(state.apply(SidebarAction::ToggleUnread("s-idle".into())));
    assert_eq!(state.clusters[0].parent.dot_state, SessionDotState::Unread);
    assert!(state.apply(SidebarAction::ToggleUnread("s-idle".into())));
    assert_eq!(state.clusters[0].parent.dot_state, SessionDotState::Idle);
}

#[test]
fn prepared_query_and_render_borrowing_avoid_extra_work() {
    let queries = [
        "",
        "   ",
        "CAFÉ_ÉLITE",
        "qwen3.8/flash",
        "---",
        "..",
        "alpha  beta",
    ];
    let haystacks = [
        "",
        "Café-Élite Notes",
        "Qwen3-8 Flash",
        "a---b",
        "ALPHA/BETA",
    ];
    for q in queries {
        let prepared = PreparedQuery::new(q);
        for h in haystacks {
            assert_eq!(
                prepared.matches(h),
                search_text_matches_parity(h, q),
                "q={q:?} h={h:?}"
            );
        }
    }

    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        projects: vec![ProjectRowModel {
            id: "p-1".into(),
            name: "Alpha".into(),
            count: 2,
            expanded: false,
            sessions: vec![row("s-a", "A"), row("s-b", "B")],
            ..ProjectRowModel::default()
        }],
        clusters: (0..2_000)
            .map(|i| BranchClusterModel::leaf(row(&format!("c-{i}"), "Chat")))
            .collect(),
        pinned: (0..2_000)
            .map(|i| row(&format!("pin-{i}"), "Pinned"))
            .collect(),
        ..SidebarState::default()
    };
    state.collapsed_sections.insert(SidebarSection::Pinned);

    assert!(matches!(
        state.visible_projects_for_render("default", true),
        Cow::Borrowed(_)
    ));
    let (folded, hidden) = state.visible_clusters_for_render("default", true);
    assert_eq!(folded.len(), AGENT_CHAT_CAP);
    assert_eq!(hidden, 2_000 - AGENT_CHAT_CAP);

    state.chat_list.extra.insert("default".into(), 2_000);
    let (all, hidden_all) = state.visible_clusters_for_render("default", true);
    assert!(matches!(all, Cow::Borrowed(_)));
    assert_eq!(all.len(), 2_000);
    assert_eq!(hidden_all, 0);

    // Collapsed pinned with 2,000 rows renders without cloning pinned.
    let _ = render_sidebar(&state, &Theme::dark(), |_, _, _| {}).into_any_element();
}

#[test]
fn group_pinned_rows_handles_deep_chain_cycle_and_preorder() {
    let preorder_rows = vec![
        row("r", "Root"),
        ChatRowModel {
            is_branch_child: true,
            parent_session_id: Some("r".into()),
            ..row("c0", "C0")
        },
        ChatRowModel {
            is_branch_child: true,
            parent_session_id: Some("r".into()),
            ..row("c1", "C1")
        },
        ChatRowModel {
            is_branch_child: true,
            parent_session_id: Some("c0".into()),
            ..row("g0", "G0")
        },
        ChatRowModel {
            is_branch_child: true,
            parent_session_id: Some("c0".into()),
            ..row("g1", "G1")
        },
    ];
    let grouped = group_pinned_rows(&preorder_rows);
    assert_eq!(grouped.len(), 1);
    let order: Vec<(&str, usize)> = grouped[0]
        .1
        .iter()
        .map(|(r, d)| (r.id.as_str(), *d))
        .collect();
    assert_eq!(order, vec![("c0", 0), ("g0", 1), ("g1", 1), ("c1", 0)]);

    // 10,000-deep chain on a small 512 KiB stack must not overflow.
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            const N: usize = 10_000;
            let chain: Vec<ChatRowModel> = (0..N)
                .map(|i| ChatRowModel {
                    is_branch_child: i > 0,
                    parent_session_id: (i > 0).then(|| format!("n-{}", i - 1)),
                    ..row(&format!("n-{i}"), "Node")
                })
                .collect();
            let out = group_pinned_rows(&chain);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].0.id, "n-0");
            assert_eq!(out[0].1.len(), N - 1);
            assert_eq!(out[0].1[0].1, 0);
            assert_eq!(out[0].1[N - 2].1, MAX_BRANCH_INDENT_DEPTH - 1);
            assert_eq!(out[0].1[N - 2].0.id, format!("n-{}", N - 1));

            let cycle: Vec<ChatRowModel> = (0..N)
                .map(|i| ChatRowModel {
                    is_branch_child: true,
                    parent_session_id: Some(format!("c-{}", (i + N - 1) % N)),
                    ..row(&format!("c-{i}"), "Cycle")
                })
                .collect();
            let cyc = group_pinned_rows(&cycle);
            assert_eq!(cyc.len(), 1);
            assert_eq!(cyc[0].1.len(), N - 1);
        })
        .expect("spawn stack-bounded test thread");
    handle.join().expect("iterative DFS must not overflow");
}

#[test]
fn group_pinned_rows_scopes_branches_by_connection_and_profile() {
    let scoped = |conn: &str, prof: &str, id: &str, parent: Option<&str>| ChatRowModel {
        connection_id: Some(conn.into()),
        profile: Some(prof.into()),
        pinned: true,
        is_branch_child: parent.is_some(),
        parent_session_id: parent.map(str::to_owned),
        ..row(id, id)
    };
    let rows = vec![
        scoped("c1", "default", "shared", None),
        scoped("c1", "ops", "shared", None),
        scoped("c1", "ops", "ops-child", Some("shared")),
        scoped("c2", "ops", "other-conn-child", Some("shared")),
    ];
    let summary: Vec<_> = group_pinned_rows(&rows)
        .into_iter()
        .map(|(r, cs)| {
            (
                r.connection_id.as_deref(),
                r.profile.as_deref(),
                r.id.as_str(),
                cs.into_iter().map(|(c, d)| (c.id.as_str(), d)).collect(),
            )
        })
        .collect::<Vec<(_, _, _, Vec<_>)>>();
    assert_eq!(
        summary,
        vec![
            (Some("c1"), Some("default"), "shared", vec![]),
            (Some("c1"), Some("ops"), "shared", vec![("ops-child", 0)]),
            (Some("c2"), Some("ops"), "other-conn-child", vec![]),
        ]
    );
}

#[test]
fn context_menu_max_height_clamps_viewport_and_handles_non_finite() {
    assert_eq!(
        resolved_context_menu_max_height(300.0, None),
        300.0 - 2.0 * MENU_VIEWPORT_MARGIN
    );
    assert_eq!(resolved_context_menu_max_height(300.0, Some(12.0)), 260.0);
    assert_eq!(resolved_context_menu_max_height(900.0, None), 884.0);
    assert_eq!(
        resolved_context_menu_max_height(10.0, None),
        MENU_ROW_MIN_HEIGHT
    );
    assert_eq!(
        resolved_context_menu_max_height(f32::NAN, None),
        CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX
    );
    assert_eq!(
        resolved_context_menu_max_height(f32::INFINITY, Some(f32::NAN)),
        CONTEXT_MENU_DEFAULT_MAX_HEIGHT_PX
    );

    let menu = SidebarContextMenu {
        session_id: "s-1".into(),
        pinned: false,
        archived: false,
        anchor: point(px(10.0), px(10.0)),
    };
    let handler = noop_handler();
    let mut surface =
        build_context_menu_surface_with_max_height(&menu, false, 284.0, &Theme::dark(), &handler);
    assert_eq!(surface.style().max_size.height, Some(px(284.0).into()));
    let _ = surface.into_any_element();
    assert!(include_str!("context_menu.rs").contains("menu_nav::scroll_box("));
}

#[test]
fn open_context_menu_propagates_archived_and_from_session() {
    let session = SidebarSession {
        id: "arch-1".into(),
        archived: true,
        ..SidebarSession::default()
    };
    assert!(
        ChatRowModel::from_session(&session, SessionDotState::Idle, "1m", false, false).archived
    );
    let pinned_entry = PinnedEntry {
        session: session.clone(),
        dot_state: SessionDotState::Idle,
        unread: false,
        is_branch_child: false,
        parent_session_id: None,
        source: "desktop".into(),
        connection_id: None,
        profile: "default".into(),
    };
    let pinned_row = ChatRowModel::from_pinned(&pinned_entry, "1m", false);
    assert!(pinned_row.archived);

    let mut state = SidebarState::default();
    state.agent_clusters.insert(
        "ops".into(),
        vec![BranchClusterModel::leaf(ChatRowModel {
            archived: true,
            ..row("arch-ops", "Old")
        })],
    );
    state
        .clusters
        .push(BranchClusterModel::leaf(row("act", "A")));

    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "arch-ops".into(),
        pinned: false,
        anchor: point(px(12.0), px(24.0)),
    }));
    assert!(state.context_menu.as_ref().is_some_and(|m| m.archived));

    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "act".into(),
        pinned: false,
        anchor: point(px(12.0), px(24.0)),
    }));
    assert!(state.context_menu.as_ref().is_some_and(|m| !m.archived));
}

#[test]
fn filter_projects_updates_count_when_name_and_subset_match() {
    let state = SidebarState {
        search_query: "alpha".into(),
        projects: vec![
            ProjectRowModel {
                id: "p-1".into(),
                name: "Alpha Workspace".into(),
                count: 10,
                expanded: false,
                sessions: vec![
                    row("s-1", "Alpha one"),
                    row("s-2", "Alpha two"),
                    row("s-3", "Beta unrelated"),
                ],
                ..ProjectRowModel::default()
            },
            ProjectRowModel {
                id: "p-2".into(),
                name: "Alpha Empty Match".into(),
                count: 7,
                expanded: false,
                sessions: vec![row("s-4", "Gamma")],
                ..ProjectRowModel::default()
            },
        ],
        ..SidebarState::default()
    };
    let visible = state.visible_projects();
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0].count, 2);
    assert_eq!(visible[0].sessions.len(), 2);
    assert!(visible[0].expanded);
    assert_eq!(visible[1].count, 7);
    assert!(!visible[1].expanded);
}

#[test]
fn selected_session_id_checks_agent_projects_and_clusters_deterministically() {
    let mut state = SidebarState::default();
    assert_eq!(state.selected_session_id(), None);

    let mut child = row("ac-child", "Child");
    child.selected = true;
    state.agent_clusters.insert(
        "zeta".into(),
        vec![BranchClusterModel {
            parent: row("ac-parent", "Parent"),
            children: vec![child],
            ..BranchClusterModel::default()
        }],
    );
    assert_eq!(state.selected_session_id(), Some("ac-child"));
    assert!(state.has_selected_session());

    let mut earlier_cluster = row("ac-alpha", "Alpha");
    earlier_cluster.selected = true;
    state.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel::leaf(earlier_cluster)],
    );
    assert_eq!(state.selected_session_id(), Some("ac-alpha"));

    let mut proj_sess = row("ap-sess", "Proj");
    proj_sess.selected = true;
    state.agent_projects.insert(
        "ops".into(),
        vec![ProjectRowModel {
            id: "p-ops".into(),
            name: "Ops".into(),
            count: 1,
            sessions: vec![proj_sess],
            ..ProjectRowModel::default()
        }],
    );
    assert_eq!(state.selected_session_id(), Some("ap-sess"));
}
