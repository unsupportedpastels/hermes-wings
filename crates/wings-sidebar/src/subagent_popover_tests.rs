use std::collections::HashSet;
use std::rc::Rc;

use gpui::{
    Bounds, CursorStyle, Display, Element, IntoElement, Overflow, Refineable, Style, point, px,
    size,
};
use wings_protocol::sidebar_model::{ActiveProjectSummary, PortalProject};
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::theme::FONT_BODY;

use super::*;
use crate::filter::encode_sort_f64;
use crate::group_chat_section::{GroupChatSidebarState, group_chat_action_handler};
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, ProjectRowModel, SessionDotState,
    SidebarAction, SidebarActionHandler, SidebarSection, SidebarState,
};
use crate::rows::{format_more_branches, render_branch_cluster, render_project_row};
use crate::view::{
    pinned_scroll_container, render_sidebar_with_groups, render_sidebar_with_handler,
    render_sidebar_with_overlays, sidebar_sections_container,
};

fn noop_handler() -> SidebarActionHandler {
    Rc::new(|_, _, _| {})
}

fn chat(id: &str, title: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.to_owned(),
        title: title.to_owned(),
        relative_time: "2m".to_owned(),
        ..ChatRowModel::default()
    }
}

fn task(id: &str, session_id: Option<&str>, running: bool, done: bool) -> SubagentPopoverTask {
    SubagentPopoverTask {
        id: id.to_owned(),
        session_id: session_id.map(str::to_owned),
        goal: format!("Inspect {id}"),
        running,
        queued: false,
        done,
    }
}

fn sample_popover(dot_state: SessionDotState, active_count: usize) -> SubagentPopoverState {
    SubagentPopoverState {
        session_id: "sess-live".to_owned(),
        anchor_y: px(160.0),
        dot_state,
        active_count,
        tasks: vec![
            task("t-1", Some("child-1"), true, false),
            task("t-2", Some("child-2"), false, true),
            task("t-3", None, false, false),
        ],
        simple: false,
    }
}

fn base_sidebar_state() -> SidebarState {
    let mut live = chat("sess-live", "Primary active chat");
    live.dot_state = SessionDotState::Delegating;
    SidebarState {
        host_label: Some("local".to_owned()),
        agents: vec![AgentCardModel {
            profile: "default".to_owned(),
            display_name: "Hermes".to_owned(),
            selected: true,
            dot_state: SessionDotState::Delegating,
            ..AgentCardModel::default()
        }],
        selected_agent: Some("default".to_owned()),
        clusters: vec![BranchClusterModel::leaf(live)],
        ..SidebarState::default()
    }
}

#[test]
fn visibility_gate_hides_inactive_empty_or_unanchored_popovers() {
    let theme = Theme::dark();
    let handler = noop_handler();

    for active_dot in [SessionDotState::Working, SessionDotState::Delegating] {
        let pop = sample_popover(active_dot, 2);
        assert!(should_show_subagent_popover(&pop, true));
        assert!(!should_show_subagent_popover(&pop, false));
        assert!(render_subagent_popover(&pop, &theme, &handler).is_some());
    }

    let zero_active = sample_popover(SessionDotState::Working, 0);
    assert!(!should_show_subagent_popover(&zero_active, true));
    assert!(render_subagent_popover(&zero_active, &theme, &handler).is_none());

    let mut empty_tasks = sample_popover(SessionDotState::Delegating, 1);
    empty_tasks.tasks.clear();
    assert!(!should_show_subagent_popover(&empty_tasks, true));
    assert!(render_subagent_popover(&empty_tasks, &theme, &handler).is_none());

    let mut blank_session = sample_popover(SessionDotState::Working, 1);
    blank_session.session_id = "   ".to_owned();
    assert!(!should_show_subagent_popover(&blank_session, true));
    assert!(render_subagent_popover(&blank_session, &theme, &handler).is_none());

    for ineligible in [
        SessionDotState::Idle,
        SessionDotState::Unread,
        SessionDotState::Draft,
        SessionDotState::Background,
        SessionDotState::NeedsInput,
        SessionDotState::Stalled,
    ] {
        let pop = sample_popover(ineligible, 3);
        assert!(!is_popover_dot_state(ineligible));
        assert!(!should_show_subagent_popover(&pop, true));
        assert!(render_subagent_popover(&pop, &theme, &handler).is_none());
    }
}

#[test]
fn anchor_visibility_tracks_collapse_search_project_and_branch_caps() {
    let mut state = base_sidebar_state();
    assert!(is_popover_anchor_visible(&state, "sess-live"));
    assert!(!is_popover_anchor_visible(&state, "sess-missing"));
    assert!(!is_popover_anchor_visible(&state, "   "));

    state.collapsed_agents.insert("default".to_owned());
    assert!(!is_popover_anchor_visible(&state, "sess-live"));
    state.collapsed_agents.clear();

    state.gateway_collapsed = true;
    assert!(!is_popover_anchor_visible(&state, "sess-live"));
    state.gateway_collapsed = false;

    state.collapsed_sections.insert(SidebarSection::Agents);
    assert!(!is_popover_anchor_visible(&state, "sess-live"));
    state.collapsed_sections.clear();

    state.search_query = "zzz-nomatch".to_owned();
    assert!(!is_popover_anchor_visible(&state, "sess-live"));
    state.search_query.clear();

    // Pinned row visibility honors Pinned section collapse.
    let mut pin = chat("sess-pin", "Pinned live");
    pin.pinned = true;
    state.pinned.push(pin);
    assert!(is_popover_anchor_visible(&state, "sess-pin"));
    state.collapsed_sections.insert(SidebarSection::Pinned);
    assert!(!is_popover_anchor_visible(&state, "sess-pin"));
    state.collapsed_sections.clear();

    // Project cluster: hidden when project collapsed, hidden for folded branch child.
    let mut hidden_child = chat("br-3", "Branch 3");
    hidden_child.is_branch_child = true;
    let project_cluster = BranchClusterModel {
        parent: chat("p-root", "Project root"),
        children: vec![
            chat("br-1", "Branch 1"),
            chat("br-2", "Branch 2"),
            hidden_child,
        ],
        expanded: false,
        nesting: Default::default(),
    };
    state.projects.push(ProjectRowModel {
        id: "proj-1".to_owned(),
        name: "Core".to_owned(),
        count: 4,
        expanded: false,
        clusters: vec![project_cluster],
        ..ProjectRowModel::default()
    });
    assert!(!is_popover_anchor_visible(&state, "p-root"));
    assert!(!is_popover_anchor_visible(&state, "br-1"));

    state.projects[0].expanded = true;
    assert!(is_popover_anchor_visible(&state, "p-root"));
    assert!(is_popover_anchor_visible(&state, "br-1"));
    assert!(is_popover_anchor_visible(&state, "br-2"));
    assert!(!is_popover_anchor_visible(&state, "br-3"));

    state.projects[0].clusters[0].expanded = true;
    assert!(is_popover_anchor_visible(&state, "br-3"));
}

#[test]
fn header_copy_and_more_branches_use_i18n_plurals() {
    assert_eq!(
        format_popover_header(SessionDotState::Working, 1, true),
        "Writing reply \u{00b7} 1 subagent running"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Working, 3, true),
        "Writing reply \u{00b7} 3 subagents running"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Working, 1, false),
        "Writing reply \u{00b7} 1 task running"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Working, 3, false),
        "Writing reply \u{00b7} 3 tasks running"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Delegating, 1, true),
        "1 subagent running"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Delegating, 3, true),
        "3 subagents running"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Delegating, 1, false),
        "Finishing up \u{00b7} 1 task left"
    );
    assert_eq!(
        format_popover_header(SessionDotState::Delegating, 3, false),
        "Finishing up \u{00b7} 3 tasks left"
    );

    assert_eq!(format_more_branches(1), "1 more branch");
    assert_eq!(format_more_branches(3), "3 more branches");
    assert!(!format_more_branches(2).starts_with('+'));

    let rows_src = include_str!("rows.rs");
    assert!(!rows_src.contains("+{hidden} more"));
}

#[test]
fn task_click_action_status_labels_and_hover_payloads() {
    let running = task("t-1", Some("child-1"), true, false);
    let done = task("t-2", Some("  child-2  "), false, true);
    let failed = task("t-3", None, false, false);
    let blank = task("t-4", Some("   "), true, false);

    assert_eq!(
        task_click_action(&running),
        Some(SidebarAction::OpenSessionInNewTab("child-1".to_owned()))
    );
    assert_eq!(
        task_click_action(&done),
        Some(SidebarAction::OpenSessionInNewTab("child-2".to_owned()))
    );
    assert_eq!(task_click_action(&failed), None);
    assert_eq!(task_click_action(&blank), None);

    assert_eq!(task_status_label(&running), "Running");
    assert_eq!(task_status_label(&done), "Done");
    assert_eq!(task_status_label(&failed), "Failed");
    let queued = SubagentPopoverTask {
        queued: true,
        ..running.clone()
    };
    assert_eq!(task_status_label(&queued), "Queued");

    assert_eq!(
        hover_action_payload(true, "sess-1", px(142.0), SubagentHoverSource::Row),
        SubagentHoverEvent::Enter {
            session_id: "sess-1".to_owned(),
            anchor_y: px(142.0),
            source: SubagentHoverSource::Row,
        }
    );
    assert_eq!(
        hover_action_payload(true, "sess-1", px(f32::NAN), SubagentHoverSource::Popover),
        SubagentHoverEvent::Enter {
            session_id: "sess-1".to_owned(),
            anchor_y: px(0.0),
            source: SubagentHoverSource::Popover,
        }
    );
    assert_eq!(
        hover_action_payload(false, "sess-1", px(142.0), SubagentHoverSource::Row),
        SubagentHoverEvent::Leave {
            session_id: "sess-1".to_owned(),
            source: SubagentHoverSource::Row,
        }
    );
    assert_eq!(
        hover_action_payload(false, "sess-1", px(142.0), SubagentHoverSource::Popover),
        SubagentHoverEvent::Leave {
            session_id: "sess-1".to_owned(),
            source: SubagentHoverSource::Popover,
        }
    );

    let mut state = base_sidebar_state();
    assert!(
        !state.apply(SidebarAction::HoverSubagentRow(SubagentHoverEvent::Enter {
            session_id: "sess-live".to_owned(),
            anchor_y: px(120.0),
            source: SubagentHoverSource::Row,
        }))
    );
    assert!(
        !state.apply(SidebarAction::HoverSubagentRow(SubagentHoverEvent::Leave {
            session_id: "sess-live".to_owned(),
            source: SubagentHoverSource::Row,
        }))
    );
}

#[test]
fn surface_tokens_scroll_block_layout_and_anchor_sanitization() {
    let handler = noop_handler();
    let pop = sample_popover(SessionDotState::Delegating, 1);

    for theme in [Theme::dark(), Theme::light()] {
        let mut surface = build_subagent_popover_surface(&pop, &theme, &handler);
        let style = surface.style();
        assert_eq!(style.size.width, Some(px(288.0).into()));
        assert_eq!(style.background, Some(theme.elevated().into()));
        assert_eq!(style.border_color, Some(theme.border_floating()));
        assert_eq!(
            style.corner_radii.top_left,
            Some(px(radius::PORTAL_SIDEBAR_POPOVER_RADIUS).into())
        );
        assert_eq!(style.text.font_family, Some(FONT_BODY.into()));
        assert_eq!(
            style.text.font_size,
            Some(px(font_size::PORTAL_TYPE_META_SIZE).into())
        );
        let _ = surface.into_any_element();

        let mut scroll = subagent_popover_scroll_container(&theme);
        let mut resolved = Style::default();
        resolved.refine(scroll.style());
        assert_eq!(
            (resolved.display, resolved.overflow.y),
            (Display::Block, Overflow::Scroll)
        );
        assert_eq!(
            (resolved.flex_shrink, resolved.min_size.height),
            (1.0, px(0.0).into())
        );
        assert_eq!(
            resolved.max_size.height,
            px(SUBAGENT_POPOVER_MAX_LIST_HEIGHT_PX).into()
        );
        assert_eq!(scroll.style().border_color, Some(theme.border_divider()));
        let _ = scroll.into_any_element();
    }

    assert_eq!(
        popover_anchor_point(px(100.0), 340.0),
        point(
            px(340.0 + SUBAGENT_POPOVER_GAP_PX),
            px(100.0 - SUBAGENT_POPOVER_HEADER_OFFSET_PX),
        )
    );
    assert_eq!(
        popover_anchor_point(px(f32::NAN), f32::INFINITY),
        point(
            px(spacing::SESSIONS_PANE_WIDTH + SUBAGENT_POPOVER_GAP_PX),
            px(SUBAGENT_POPOVER_VIEWPORT_MARGIN_PX),
        )
    );
    assert_eq!(
        popover_anchor_point(px(-50.0), 10.0),
        point(
            px(10.0 + SUBAGENT_POPOVER_GAP_PX),
            px(SUBAGENT_POPOVER_VIEWPORT_MARGIN_PX),
        )
    );
}

#[test]
fn static_group_name_unique_row_ids_and_clickable_cursor() {
    let src = include_str!("subagent_popover.rs");
    assert!(src.contains("SharedString::new_static(SUBAGENT_POPOVER_ROW_GROUP)"));
    assert_eq!(SUBAGENT_POPOVER_ROW_GROUP, "sidebar-subagent-popover-row");
    for line in src.lines().map(str::trim) {
        if line.starts_with(".group(") {
            assert_eq!(
                line, ".group(row_group)",
                "unexpected dynamic .group(...) call: {line}"
            );
        }
    }

    let theme = Theme::dark();
    let handler = noop_handler();
    let group = SharedString::new_static(SUBAGENT_POPOVER_ROW_GROUP);
    let mut ids = IdCounter::default();
    let mut seen = HashSet::new();
    let tasks = [
        task("dup", Some("c-1"), true, false),
        task("dup", None, false, true),
        task("other", Some("c-2"), false, false),
    ];
    for (idx, item) in tasks.iter().enumerate() {
        let mut row = render_popover_task_row(
            "sess-1",
            item,
            ids.next(&item.id),
            group.clone(),
            &theme,
            &handler,
        );
        if idx == 1 {
            assert_eq!(row.style().mouse_cursor, None);
        } else {
            assert_eq!(row.style().mouse_cursor, Some(CursorStyle::PointingHand));
        }
        assert!(seen.insert(Element::id(&row).expect("task row id")));
        let _ = row.into_any_element();
    }
    assert_eq!(seen.len(), 3);
}

#[test]
fn project_branch_clusters_render_filter_and_preserve_compat() {
    let summary = ActiveProjectSummary {
        project: PortalProject {
            id: "proj-alpha".to_owned(),
            name: "Alpha".to_owned(),
            ..PortalProject::default()
        },
        visible_count: 5,
    };
    let cluster = BranchClusterModel {
        parent: chat("root-1", "Deploy fix"),
        children: vec![
            chat("b-1", "Branch one"),
            chat("b-2", "Branch two"),
            chat("b-3", "Branch needle"),
            chat("b-4", "Branch four"),
        ],
        expanded: false,
        nesting: Default::default(),
    };
    let project = ProjectRowModel::from_summary(&summary, true, Vec::new())
        .with_clusters(vec![cluster.clone()]);
    assert_eq!(project.clusters.len(), 1);
    assert!(project.sessions.is_empty());

    let mut state = base_sidebar_state();
    state.projects = vec![project.clone()];
    state.search_query = "needle".to_owned();
    let filtered = state.visible_projects();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].clusters.len(), 1);
    assert_eq!(filtered[0].clusters[0].children.len(), 1);
    assert_eq!(filtered[0].clusters[0].children[0].id, "b-3");
    assert_eq!(filtered[0].count, 2);

    // Distinct projects sharing identical cluster parent IDs render without collision.
    let mut second = project.clone();
    second.id = "proj-beta".to_owned();
    state.search_query.clear();
    state.projects.push(second);

    let groups = GroupChatSidebarState::default();
    let g_handler = group_chat_action_handler(|_, _, _| {});
    let s_handler = noop_handler();
    let visible_pop = sample_popover(SessionDotState::Delegating, 2);
    let hidden_pop = sample_popover(SessionDotState::Delegating, 0);
    let mut missing_pop = sample_popover(SessionDotState::Working, 1);
    missing_pop.session_id = "sess-absent".to_owned();

    for theme in [Theme::dark(), Theme::light()] {
        let _ = render_project_row(&project, 0, &theme, |_, _, _| {}).into_any_element();
        let _ = render_branch_cluster(&cluster, None, &theme, |_, _, _| {}).into_any_element();
        let _ = render_sidebar_with_handler(&state, &theme, &s_handler).into_any_element();
        let _ = render_sidebar_with_groups(&state, Some((&groups, &g_handler)), &theme, &s_handler)
            .into_any_element();
        let _ = render_sidebar_with_overlays(
            &state,
            Some((&groups, &g_handler)),
            &theme,
            &s_handler,
            Some(&visible_pop),
        )
        .into_any_element();
        let _ = render_sidebar_with_overlays(&state, None, &theme, &s_handler, Some(&hidden_pop))
            .into_any_element();
        let _ = render_sidebar_with_overlays(&state, None, &theme, &s_handler, Some(&missing_pop))
            .into_any_element();
    }

    // Core scroll containers remain block layout.
    let mut main = sidebar_sections_container();
    let mut pinned = pinned_scroll_container();
    let (mut ms, mut ps) = (Style::default(), Style::default());
    ms.refine(main.style());
    ps.refine(pinned.style());
    assert_eq!(
        (ms.display, ms.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
    assert_eq!(
        (ps.display, ps.overflow.y),
        (Display::Block, Overflow::Scroll)
    );
}

#[test]
fn scoped_hover_leave_does_not_clear_other_session_or_surface() {
    let mut active = None;
    let leave_a_row = SubagentHoverEvent::Leave {
        session_id: "sess-a".to_owned(),
        source: SubagentHoverSource::Row,
    };
    assert!(!apply_subagent_hover(&mut active, &leave_a_row));

    let enter_a_row = SubagentHoverEvent::Enter {
        session_id: "sess-a".to_owned(),
        anchor_y: px(100.0),
        source: SubagentHoverSource::Row,
    };
    assert!(apply_subagent_hover(&mut active, &enter_a_row));
    assert!(!apply_subagent_hover(&mut active, &enter_a_row));

    // Moving to row B: Enter(B) may arrive before Leave(A); Leave(A) must not clear B.
    let enter_b_row = SubagentHoverEvent::Enter {
        session_id: "sess-b".to_owned(),
        anchor_y: px(140.0),
        source: SubagentHoverSource::Row,
    };
    assert!(apply_subagent_hover(&mut active, &enter_b_row));
    assert!(!apply_subagent_hover(&mut active, &leave_a_row));
    assert_eq!(
        active,
        Some(ActiveSubagentHover {
            session_id: "sess-b".to_owned(),
            anchor_y: px(140.0),
            source: SubagentHoverSource::Row,
        })
    );

    // Moving from row B onto its deferred popover: Popover Enter arrives before Row Leave.
    let enter_b_pop = SubagentHoverEvent::Enter {
        session_id: "sess-b".to_owned(),
        anchor_y: px(140.0),
        source: SubagentHoverSource::Popover,
    };
    let leave_b_row = SubagentHoverEvent::Leave {
        session_id: "sess-b".to_owned(),
        source: SubagentHoverSource::Row,
    };
    assert!(apply_subagent_hover(&mut active, &enter_b_pop));
    assert!(!apply_subagent_hover(&mut active, &leave_b_row));
    assert_eq!(
        active.as_ref().map(|a| a.source),
        Some(SubagentHoverSource::Popover)
    );

    // Leaving the popover surface clears the matching active target.
    let leave_b_pop = SubagentHoverEvent::Leave {
        session_id: "sess-b".to_owned(),
        source: SubagentHoverSource::Popover,
    };
    assert!(apply_subagent_hover(&mut active, &leave_b_pop));
    assert_eq!(active, None);

    // Non-finite anchor_y is sanitized on Enter.
    assert!(apply_subagent_hover(
        &mut active,
        &SubagentHoverEvent::Enter {
            session_id: "sess-c".to_owned(),
            anchor_y: px(f32::INFINITY),
            source: SubagentHoverSource::Row,
        }
    ));
    assert_eq!(active.as_ref().map(|a| a.anchor_y), Some(px(0.0)));
}

#[test]
fn hover_anchor_y_uses_painted_row_bounds_over_cursor_jitter() {
    assert_eq!(row_anchor_y_from_children(&[]), None);
    let invalid = [
        Bounds::new(point(px(0.0), px(f32::NAN)), size(px(100.0), px(20.0))),
        Bounds::new(point(px(0.0), px(50.0)), size(px(100.0), px(-4.0))),
        Bounds::new(point(px(0.0), px(50.0)), size(px(100.0), px(0.0))),
    ];
    assert_eq!(row_anchor_y_from_children(&invalid), None);

    // Row spanning [107, 141] with inner [108, 140]: center is 124 regardless of cursor Y.
    let children = [
        Bounds::new(point(px(12.0), px(120.0)), size(px(8.0), px(8.0))),
        Bounds::new(point(px(28.0), px(114.0)), size(px(200.0), px(20.0))),
        Bounds::new(point(px(300.0), px(108.0)), size(px(22.0), px(32.0))),
        Bounds::new(point(px(0.0), px(f32::INFINITY)), size(px(10.0), px(10.0))),
    ];
    let center = row_anchor_y_from_children(&children);
    assert_eq!(center, Some(px(124.0)));
    for cursor_y in [px(109.0), px(124.0), px(139.0), px(f32::NAN)] {
        assert_eq!(resolve_hover_anchor_y(center, cursor_y), px(124.0));
    }

    // Cursor Y is used only when the row has not been prepainted yet (or bounds are non-finite).
    assert_eq!(resolve_hover_anchor_y(None, px(131.5)), px(131.5));
    assert_eq!(resolve_hover_anchor_y(None, px(f32::NAN)), px(0.0));
    assert_eq!(
        resolve_hover_anchor_y(Some(px(f32::INFINITY)), px(131.5)),
        px(131.5)
    );

    let rows_src = include_str!("rows.rs");
    assert!(rows_src.contains("on_children_prepainted"));
    assert!(rows_src.contains("row_anchor_y_from_children"));
    assert!(rows_src.contains("resolve_hover_anchor_y"));
    assert!(rows_src.contains("SubagentHoverSource::Row"));
    assert!(!rows_src.contains("HoverSubagentRow(None)"));
    let pop_src = include_str!("subagent_popover.rs");
    assert!(pop_src.contains("SubagentHoverSource::Popover"));
    assert!(!pop_src.contains("HoverSubagentRow(None)"));
}

#[test]
fn project_clusters_state_actions_and_render_flags() {
    let mut archived_child = chat("p-c2", "Archived branch");
    archived_child.archived = true;
    archived_child.is_branch_child = true;
    let mut child1 = chat("p-c1", "Active branch");
    child1.is_branch_child = true;
    let proj_cluster = BranchClusterModel {
        parent: chat("p-root", "Project root"),
        children: vec![child1, archived_child],
        expanded: false,
        nesting: Default::default(),
    };
    let mut state = base_sidebar_state();
    state.clusters[0].parent.selected = true;
    state.projects.push(ProjectRowModel {
        id: "proj-1".to_owned(),
        name: "Core".to_owned(),
        count: 3,
        expanded: true,
        clusters: vec![proj_cluster],
        ..ProjectRowModel::default()
    });
    let mut agent_child = chat("ap-c1", "Agent proj child");
    agent_child.source = "telegram".to_owned();
    agent_child.cost_usd_bits = encode_sort_f64(0.75);
    state.agent_projects.insert(
        "ops".to_owned(),
        vec![ProjectRowModel {
            id: "proj-ops".to_owned(),
            name: "Ops".to_owned(),
            count: 2,
            expanded: true,
            clusters: vec![BranchClusterModel {
                parent: chat("ap-root", "Ops root"),
                children: vec![agent_child],
                expanded: false,
                nesting: Default::default(),
            }],
            ..ProjectRowModel::default()
        }],
    );

    // Render flags detect archived, cost, and messaging exclusively inside project.clusters.
    let flags = SidebarRenderFlags::compute(&state);
    assert!(flags.has_archived);
    assert!(flags.has_cost);
    assert!(flags.has_messaging);
    assert!(state.has_any_archived());
    assert!(state.has_any_cost());
    assert!(state.has_any_messaging_source());
    assert!(state.is_session_archived("p-c2"));
    let render_flags = SidebarRenderFlags::for_render(&state);
    assert!(render_flags.has_archived);
    assert!(!render_flags.has_cost);
    assert!(!render_flags.has_messaging);
    assert!(state.needs_row_transform_with(render_flags));
    let visible = state.visible_projects_for_render_with("default", true, render_flags);
    assert_eq!(visible[0].clusters[0].children.len(), 1);
    assert_eq!(visible[0].clusters[0].children[0].id, "p-c1");

    // ToggleBranchCluster toggles project.clusters and agent_projects.clusters without touching ungrouped.
    assert!(state.apply(SidebarAction::ToggleBranchCluster("p-root".to_owned())));
    assert!(state.projects[0].clusters[0].expanded);
    assert!(!state.clusters[0].expanded);
    assert!(state.apply(SidebarAction::ToggleBranchCluster("ap-root".to_owned())));
    assert!(state.agent_projects["ops"][0].clusters[0].expanded);
    assert!(state.apply(SidebarAction::ToggleBranchCluster("sess-live".to_owned())));
    assert!(state.clusters[0].expanded);

    // SelectSession updates rows inside project.clusters, selected_session_id, and flags.selected_id.
    assert!(state.apply(SidebarAction::SelectSession("p-c1".to_owned())));
    assert!(!state.clusters[0].parent.selected);
    assert!(state.projects[0].clusters[0].children[0].selected);
    assert_eq!(state.selected_session_id(), Some("p-c1"));
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("p-c1")
    );
    assert_eq!(
        SidebarRenderFlags::for_render(&state).selected_id,
        Some("p-c1")
    );

    // Agent project cluster selection also matches between selected_session_id and render flags.
    assert!(state.apply(SidebarAction::SelectSession("ap-c1".to_owned())));
    assert_eq!(state.selected_session_id(), Some("ap-c1"));
    assert_eq!(
        SidebarRenderFlags::compute(&state).selected_id,
        Some("ap-c1")
    );

    // ToggleUnread, TogglePin, OpenContextMenu, and visit_all_rows_mut reach project.clusters.
    assert!(state.apply(SidebarAction::ToggleUnread("p-root".to_owned())));
    assert!(state.is_session_unread("p-root"));
    assert!(state.apply(SidebarAction::ToggleUnread("p-root".to_owned())));
    assert!(!state.is_session_unread("p-root"));

    assert!(state.apply(SidebarAction::TogglePin("p-c1".to_owned())));
    assert!(state.projects[0].clusters[0].children[0].pinned);
    assert!(state.pinned.iter().any(|r| r.id == "p-c1"));
    assert!(state.apply(SidebarAction::TogglePin("p-c1".to_owned())));
    assert!(!state.projects[0].clusters[0].children[0].pinned);
    assert!(state.pinned.is_empty());

    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "p-c2".to_owned(),
        pinned: false,
        anchor: point(px(10.0), px(20.0)),
    }));
    assert!(state.context_menu.as_ref().is_some_and(|m| m.archived));

    let mut visited = Vec::new();
    state.visit_all_rows_mut(|r| {
        visited.push(r.id.clone());
        if r.id == "p-root" {
            r.title = "Renamed root".to_owned();
        }
    });
    assert!(visited.iter().any(|id| id == "p-root"));
    assert!(visited.iter().any(|id| id == "p-c1"));
    assert!(visited.iter().any(|id| id == "ap-c1"));
    assert_eq!(state.projects[0].clusters[0].parent.title, "Renamed root");

    // DeleteSession removes child (count - 1) and parent (count - (1 + children)), keeping no stale session.
    state.projects[0].sessions.push(chat("p-root", "Shadow"));
    assert!(state.apply(SidebarAction::DeleteSession("p-c2".to_owned())));
    assert_eq!(state.projects[0].clusters[0].children.len(), 1);
    assert_eq!(state.projects[0].count, 2);
    assert!(!state.has_any_archived());

    assert!(state.apply(SidebarAction::DeleteSession("p-root".to_owned())));
    assert!(state.projects[0].clusters.is_empty());
    assert!(state.projects[0].sessions.is_empty());
    assert_eq!(state.projects[0].count, 0);
}
