use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use gpui::{Display, IntoElement, Overflow, Refineable, Style, Styled, px};
use wings_protocol::sidebar_model::SessionDotState;
use wings_ui::Theme;

use crate::filter::{SidebarFilterState, SidebarOrdering, SidebarStatusBucket, encode_sort_f64};
use crate::filter_menu::{
    render_active_filter_bar, render_active_filter_bar_with_flags, render_filter_menu,
    render_filter_menu_with_flags, resolve_active_filter_messaging, resolve_filter_menu_flags,
};
use crate::group_chat_section::{GroupChatActionHandler, GroupChatRow, GroupChatSidebarState};
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, ProjectRowModel, SidebarActionHandler,
    SidebarSection, SidebarState,
};
use crate::rows::render_branch_cluster_with_handler;
use crate::view::{
    pinned_scroll_container, render_sidebar_with_groups, sidebar_sections_container,
};

use super::SidebarRenderFlags;

fn row(id: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: format!("Title {id}"),
        ..ChatRowModel::default()
    }
}

fn project(id: &str, sessions: Vec<ChatRowModel>) -> ProjectRowModel {
    ProjectRowModel {
        id: id.into(),
        name: format!("Project {id}"),
        count: sessions.len(),
        sessions,
        ..ProjectRowModel::default()
    }
}

fn assert_matches_helpers(state: &SidebarState) {
    let flags = SidebarRenderFlags::compute(state);
    assert_eq!(flags.has_cost, state.has_any_cost(), "has_cost mismatch");
    assert_eq!(
        flags.has_messaging,
        state.has_any_messaging_source(),
        "has_messaging mismatch"
    );
    assert_eq!(
        flags.has_archived,
        state.has_any_archived(),
        "has_archived mismatch"
    );
    assert_eq!(
        flags.selected_id,
        state.selected_session_id(),
        "selected_id mismatch"
    );
}

fn assert_render_helpers_parity(state: &SidebarState, profile: &str) {
    let computed = SidebarRenderFlags::compute(state);
    let rendered = SidebarRenderFlags::for_render(state);
    assert_eq!(computed.selected_id, rendered.selected_id);
    for flags in [computed, rendered] {
        assert_eq!(
            state.needs_row_transform_with(flags),
            state.needs_row_transform()
        );
        assert_eq!(state.visible_pinned_with(flags), state.visible_pinned());
        assert_eq!(
            state.visible_projects_for_render_with(profile, true, flags),
            state.visible_projects_for_render(profile, true)
        );
        assert_eq!(
            state.visible_clusters_for_render_with(profile, true, flags),
            state.visible_clusters_for_render(profile, true)
        );
    }
}

#[test]
fn compute_matches_helpers_across_empty_tiers_and_precedence() {
    let empty = SidebarState::default();
    assert_matches_helpers(&empty);
    assert_eq!(
        SidebarRenderFlags::compute(&empty),
        SidebarRenderFlags::default()
    );

    // Pinned-only with non-positive / non-finite cost stays false.
    let mut pinned_only = SidebarState {
        pinned: vec![ChatRowModel {
            cost_usd_bits: encode_sort_f64(-0.0),
            source: "desktop".into(),
            ..row("p1")
        }],
        ..SidebarState::default()
    };
    assert_matches_helpers(&pinned_only);
    assert!(!SidebarRenderFlags::compute(&pinned_only).has_cost);
    assert!(!SidebarRenderFlags::compute(&pinned_only).has_messaging);

    pinned_only.pinned.push(ChatRowModel {
        cost_usd_bits: encode_sort_f64(0.01),
        source: "telegram".into(),
        archived: true,
        selected: true,
        ..row("p2")
    });
    assert_matches_helpers(&pinned_only);
    assert_eq!(
        SidebarRenderFlags::compute(&pinned_only).selected_id,
        Some("p2")
    );

    // Tier precedence: agent_clusters < agent_projects < clusters < projects < pinned,
    // while booleans in lower tiers still propagate even when selected is already found.
    let mut state = SidebarState::default();
    state.agent_clusters.insert(
        "zeta".into(),
        vec![BranchClusterModel {
            parent: row("ac-z-p"),
            children: vec![
                ChatRowModel {
                    selected: true,
                    archived: true,
                    ..row("ac-z-c1")
                },
                ChatRowModel {
                    selected: true,
                    cost_usd_bits: encode_sort_f64(1.25),
                    ..row("ac-z-c2")
                },
            ],
            ..BranchClusterModel::default()
        }],
    );
    state.agent_clusters.insert(
        "alpha".into(),
        vec![BranchClusterModel {
            parent: row("ac-a-p"),
            children: vec![
                ChatRowModel {
                    selected: true,
                    ..row("ac-a-c1")
                },
                ChatRowModel {
                    selected: true,
                    source: "discord".into(),
                    ..row("ac-a-c2")
                },
            ],
            ..BranchClusterModel::default()
        }],
    );
    state.agent_clusters.insert(
        "00-none".into(),
        vec![BranchClusterModel::leaf(row("ac-0"))],
    );
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("ac-a-c1")
    );
    assert!(SidebarRenderFlags::compute(&state).has_cost);
    assert!(SidebarRenderFlags::compute(&state).has_messaging);
    assert!(SidebarRenderFlags::compute(&state).has_archived);

    state.agent_projects.insert(
        "ops".into(),
        vec![project(
            "po",
            vec![
                ChatRowModel {
                    selected: true,
                    ..row("ap-ops-1")
                },
                ChatRowModel {
                    selected: true,
                    ..row("ap-ops-2")
                },
            ],
        )],
    );
    state.agent_projects.insert(
        "build".into(),
        vec![project(
            "pb",
            vec![ChatRowModel {
                selected: true,
                ..row("ap-build")
            }],
        )],
    );
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("ap-build")
    );

    state.clusters.push(BranchClusterModel {
        parent: row("cl-p"),
        children: vec![ChatRowModel {
            selected: true,
            ..row("cl-c")
        }],
        ..BranchClusterModel::default()
    });
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("cl-c")
    );

    state.projects.push(project(
        "pr",
        vec![ChatRowModel {
            selected: true,
            ..row("pr-1")
        }],
    ));
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("pr-1")
    );

    state.pinned.push(ChatRowModel {
        selected: true,
        ..row("pin-top")
    });
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("pin-top")
    );
}

#[test]
fn compute_handles_3000_plus_rows_tail_and_early_exit() {
    let mut state = SidebarState {
        clusters: (0..3_100)
            .map(|i| BranchClusterModel::leaf(row(&format!("c-{i}"))))
            .collect(),
        ..SidebarState::default()
    };
    assert_matches_helpers(&state);

    // Flags sitting in the final agent_clusters entry (full pass required).
    state.agent_clusters.insert(
        "tail".into(),
        vec![BranchClusterModel::leaf(ChatRowModel {
            cost_usd_bits: encode_sort_f64(0.5),
            source: "slack".into(),
            archived: true,
            selected: true,
            ..row("tail-row")
        })],
    );
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("tail-row")
    );

    // All flags satisfied on row 0 of pinned (early-exit path).
    state.pinned.push(ChatRowModel {
        cost_usd_bits: encode_sort_f64(2.0),
        source: "telegram".into(),
        archived: true,
        selected: true,
        ..row("head-row")
    });
    assert_matches_helpers(&state);
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("head-row")
    );

    // Large unarchived/unfiltered state stays borrowed for projects and expanded clusters.
    let mut clean = SidebarState {
        projects: vec![project("p", vec![row("ps-0")])],
        clusters: (0..3_200)
            .map(|i| BranchClusterModel::leaf(row(&format!("u-{i}"))))
            .collect(),
        ..SidebarState::default()
    };
    clean.chat_list.extra.insert("default".into(), 3_200);
    let flags = SidebarRenderFlags::for_render(&clean);
    assert!(matches!(
        clean.visible_projects_for_render_with("default", true, flags),
        Cow::Borrowed(_)
    ));
    let (vis, hidden) = clean.visible_clusters_for_render_with("default", true, flags);
    assert!(matches!(vis, Cow::Borrowed(_)));
    assert_eq!((vis.len(), hidden), (3_200, 0));

    clean.chat_list.extra.clear();
    assert_render_helpers_parity(&clean, "default");
}

#[test]
fn for_render_and_filter_menu_skip_scans_when_closed_or_default() {
    let mut state = SidebarState {
        pinned: vec![ChatRowModel {
            selected: true,
            cost_usd_bits: encode_sort_f64(0.42),
            source: "telegram".into(),
            archived: true,
            ..row("p")
        }],
        clusters: vec![
            BranchClusterModel::leaf(ChatRowModel {
                dot_state: SessionDotState::Working,
                ..row("w")
            }),
            BranchClusterModel::leaf(row("idle")),
        ],
        projects: vec![project("p1", vec![row("ps")])],
        ..SidebarState::default()
    };

    // Closed default filter skips cost and messaging scans.
    let closed = SidebarRenderFlags::for_render(&state);
    assert!(!closed.has_cost);
    assert!(!closed.has_messaging);
    assert!(closed.has_archived);
    assert_eq!(closed.selected_id, Some("p"));
    assert_render_helpers_parity(&state, "default");

    // Closed with hide_messaging still skips cost but checks messaging for toggle accuracy.
    state.filter.hide_messaging = true;
    let hide_msg = SidebarRenderFlags::for_render(&state);
    assert!(!hide_msg.has_cost);
    assert!(hide_msg.has_messaging);
    assert_render_helpers_parity(&state, "default");

    // Open filter menu computes both cost and messaging.
    state.filter.menu_open = true;
    let open = SidebarRenderFlags::for_render(&state);
    assert_eq!(open, SidebarRenderFlags::compute(&state));
    assert_render_helpers_parity(&state, "default");

    // Search or ordering skips archived scan because transform is already forced.
    state.filter = SidebarFilterState::default();
    state.search_query = "idle".into();
    assert!(!SidebarRenderFlags::for_render(&state).has_archived);
    assert_render_helpers_parity(&state, "default");
    state.search_query.clear();

    // Closure-invocation counts prove filter menu skips when closed and bar skips when default.
    let cost_calls = Cell::new(0usize);
    let msg_calls = Cell::new(0usize);
    let count_cost = || {
        cost_calls.set(cost_calls.get() + 1);
        true
    };
    let count_msg = || {
        msg_calls.set(msg_calls.get() + 1);
        true
    };

    let def = SidebarFilterState::default();
    assert_eq!(
        resolve_filter_menu_flags(&def, count_cost, count_msg),
        (false, false)
    );
    assert_eq!(resolve_active_filter_messaging(&def, count_msg), None);
    assert_eq!((cost_calls.get(), msg_calls.get()), (0, 0));

    let ordered_closed = SidebarFilterState {
        ordering: SidebarOrdering::Tokens,
        status_filter: vec![SidebarStatusBucket::Working],
        ..SidebarFilterState::default()
    };
    assert_eq!(
        resolve_filter_menu_flags(&ordered_closed, count_cost, count_msg),
        (false, false)
    );
    assert_eq!(
        resolve_active_filter_messaging(&ordered_closed, count_msg),
        Some(false)
    );
    assert_eq!((cost_calls.get(), msg_calls.get()), (0, 0));

    let menu_only = SidebarFilterState {
        menu_open: true,
        ..SidebarFilterState::default()
    };
    assert_eq!(resolve_active_filter_messaging(&menu_only, count_msg), None);
    assert_eq!(msg_calls.get(), 0);
    assert_eq!(
        resolve_filter_menu_flags(&menu_only, count_cost, count_msg),
        (true, true)
    );
    assert_eq!((cost_calls.get(), msg_calls.get()), (1, 1));

    let hide_closed = SidebarFilterState {
        hide_messaging: true,
        ..SidebarFilterState::default()
    };
    assert_eq!(
        resolve_filter_menu_flags(&hide_closed, count_cost, count_msg),
        (false, true)
    );
    assert_eq!((cost_calls.get(), msg_calls.get()), (1, 2));
    assert_eq!(
        resolve_active_filter_messaging(&hide_closed, || false),
        None
    );
    assert_eq!(
        resolve_active_filter_messaging(&hide_closed, || true),
        Some(true)
    );

    // Active filter bar matches with and without precomputed flags.
    let theme = Theme::dark();
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for filter in [def, ordered_closed, menu_only, hide_closed] {
        state.filter = filter;
        let flags = SidebarRenderFlags::for_render(&state);
        assert_eq!(
            render_active_filter_bar(&state, &theme, &handler).is_some(),
            render_active_filter_bar_with_flags(&state.filter, flags, &theme, &handler).is_some()
        );
        let _ = render_filter_menu(&state, &theme, &handler);
        let _ = render_filter_menu_with_flags(&state.filter, flags, &theme, &handler);
        assert_render_helpers_parity(&state, "default");
    }
}

#[test]
fn rows_avoid_redundant_id_and_child_clones_and_keep_scroll_and_groups() {
    let rows_src = include_str!("rows.rs");
    assert!(!rows_src.contains("row.id.clone()"));
    assert!(!rows_src.contains("child.clone()"));
    assert!(rows_src.contains("SharedString::new_static(\"sidebar-row\")"));

    // Scroll containers remain Display::Block + Overflow::Scroll + min_h(0).
    let mut main = sidebar_sections_container();
    let mut ms = Style::default();
    ms.refine(main.style());
    assert_eq!(
        (ms.display, ms.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
    assert_eq!(ms.min_size.height, px(0.0).into());

    let mut pinned = pinned_scroll_container();
    let mut ps = Style::default();
    ps.refine(pinned.style());
    assert_eq!(
        (ps.display, ps.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
    assert_eq!(ps.min_size.height, px(0.0).into());

    // Branch child with `is_branch_child = false` renders cleanly without cloning.
    let theme = Theme::dark();
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let cluster = BranchClusterModel {
        parent: row("parent"),
        children: vec![ChatRowModel {
            is_branch_child: false,
            ..row("child-unflagged")
        }],
        expanded: true,
        ..BranchClusterModel::default()
    };
    let _ = render_branch_cluster_with_handler(
        &cluster,
        0,
        Some("child-unflagged"),
        crate::SidebarStyle::Cards,
        None,
        &theme,
        &handler,
    )
    .into_any_element();

    // `render_sidebar_with_groups` works across closed/open/active filters and 3,000+ rows.
    let mut state = SidebarState {
        agents: vec![AgentCardModel {
            profile: "default".into(),
            display_name: "Hermes".into(),
            selected: true,
            ..AgentCardModel::default()
        }],
        selected_agent: Some("default".into()),
        pinned: vec![row("pin-1")],
        projects: vec![project("p-1", vec![row("ps-1")])],
        clusters: (0..3_005)
            .map(|i| BranchClusterModel::leaf(row(&format!("s-{i}"))))
            .collect(),
        ..SidebarState::default()
    };
    let groups = GroupChatSidebarState {
        bot_mode_loaded: true,
        rooms: vec![GroupChatRow {
            key: "r-1".into(),
            room_id: "r-1".into(),
            name: "Ops".into(),
            ..GroupChatRow::default()
        }],
        ..GroupChatSidebarState::default()
    };
    let g_handler: GroupChatActionHandler = Rc::new(|_, _, _| {});
    for collapsed in [false, true] {
        state.collapsed_sections.clear();
        if collapsed {
            state.collapsed_sections.insert(SidebarSection::Pinned);
        }
        let _ = render_sidebar_with_groups(&state, Some((&groups, &g_handler)), &theme, &handler)
            .into_any_element();
        let _ = render_sidebar_with_groups(&state, None, &theme, &handler).into_any_element();
    }
}
