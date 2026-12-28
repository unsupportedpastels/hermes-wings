use std::rc::Rc;

use gpui::{IntoElement, Styled, px};
use wings_i18n::generated::strings;
use wings_protocol::sidebar_model::{PinnedEntry, SessionDotState, SidebarSession};
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;

use crate::filter::{
    SidebarFilterState, SidebarOrdering, SidebarStatusBucket, decode_sort_f64, encode_sort_f64,
};
use crate::filter_menu::{
    FILTER_MENU_MIN_WIDTH_PX, HEAD_ACTIONS_GAP_PX, build_filter_menu_surface,
    filter_tooltip_surface, render_active_filter_bar, render_filter_toggle,
};
use crate::model::{
    BranchClusterModel, ChatListAction, ChatRowModel, ProjectRowModel, SidebarAction,
    SidebarActionHandler, SidebarState,
};
use crate::view::render_sidebar_with_handler;

fn mk_row(id: &str, title: &str) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        ..ChatRowModel::default()
    }
}

#[test]
fn sort_f64_codec_normalizes_non_finite_and_negative_zero() {
    assert_eq!(encode_sort_f64(0.0), 0);
    assert_eq!(encode_sort_f64(-0.0), 0);
    assert_eq!(encode_sort_f64(f64::NAN), 0);
    assert_eq!(encode_sort_f64(f64::INFINITY), 0);
    assert_eq!(encode_sort_f64(f64::NEG_INFINITY), 0);
    assert_eq!(decode_sort_f64(f64::NAN.to_bits()), 0.0);
    assert_eq!(decode_sort_f64(encode_sort_f64(12.345)), 12.345);
}

#[test]
fn from_session_and_from_pinned_forward_metadata_fields() {
    let session = SidebarSession {
        id: "s-1".into(),
        title: Some("Hello".into()),
        source: "telegram".into(),
        started_at: 100.0,
        last_active: Some(250.0),
        unread: true,
        archived: false,
        ..SidebarSession::default()
    };
    let row = ChatRowModel::from_session(&session, SessionDotState::Idle, "1m", false, false);
    assert_eq!(row.source, "telegram");
    assert_eq!(row.created_at(), 100.0);
    assert_eq!(row.updated_at(), 250.0);
    assert_eq!(row.tokens, 0);
    assert_eq!(row.cost_usd(), 0.0);
    assert_eq!(row.effective_dot_state(), SessionDotState::Unread);

    let entry = PinnedEntry {
        session: SidebarSession {
            source: String::new(),
            ..session
        },
        is_branch_child: false,
        parent_session_id: None,
        source: "discord".into(),
        connection_id: None,
        profile: "default".into(),
        unread: true,
        dot_state: SessionDotState::Unread,
    };
    assert_eq!(
        ChatRowModel::from_pinned(&entry, "1m", false).source,
        "discord"
    );
}

#[test]
fn status_bucket_folding_and_all_selected_no_narrowing() {
    use SessionDotState as D;
    use SidebarStatusBucket as B;
    assert_eq!(B::from_dot_state(D::NeedsInput), B::NeedsInput);
    for working in [D::Working, D::Stalled, D::Delegating, D::Background] {
        assert_eq!(B::from_dot_state(working), B::Working);
    }
    assert_eq!(B::from_dot_state(D::Unread), B::Unread);
    assert_eq!(B::from_dot_state(D::Draft), B::Draft);
    assert_eq!(B::from_dot_state(D::Idle), B::Idle);

    let mut filter = SidebarFilterState::default();
    for &bucket in B::ALL {
        assert!(filter.apply(SidebarAction::ToggleStatusFilter(bucket)));
    }
    assert!(filter.narrowing_statuses().is_empty());
    assert!(!filter.has_active_filter(false));
    assert!(!filter.is_customized(false));
    assert!(filter.apply(SidebarAction::ToggleStatusFilter(B::Idle)));
    assert_eq!(filter.narrowing_statuses().len(), 4);
    assert!(filter.is_customized(false));
}

pub(crate) fn branch_cluster(active_at: f64, selected: Option<&str>) -> BranchClusterModel {
    use wings_protocol::sidebar_model::group_portal_branches;

    wings_protocol::credentials::deny_os_keychain();
    let branch = |id: &str, parent: &str, started_at| SidebarSession {
        id: id.into(),
        branched_from: Some(parent.into()),
        started_at,
        profile: Some("alpha".into()),
        ..Default::default()
    };
    // The incoming sibling order differs from creation order at both levels.
    let sessions = [
        branch("root", "", 1.0),
        SidebarSession {
            lineage_root_id: Some("original".into()),
            source: "telegram".into(),
            ..branch("ancestor", "root", 2.0)
        },
        branch("sibling", "ancestor", 3.0),
        SidebarSession {
            lineage_ids: vec!["old-tip".into()],
            ..branch("active", "original", active_at)
        },
        branch("two", "root", 5.0),
        branch("one", "root", 6.0),
    ];
    let grouped = group_portal_branches(&sessions, None, &Default::default());
    BranchClusterModel::from_protocol(&grouped[0], &Default::default(), selected, false, |_| {
        String::new()
    })
}

fn created_sidebar() -> SidebarState {
    let mut state = SidebarState::default();
    state.clusters.push(branch_cluster(4.0, Some("active")));
    assert!(state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Created)));
    state
}

#[test]
fn created_order_keeps_the_selected_path_before_folding() {
    let state = created_sidebar();
    let (clusters, hidden) = state.visible_clusters();
    assert_eq!(hidden, 0);
    let (visible, hidden) = clusters[0].visible_children(None);
    assert_eq!(
        visible
            .iter()
            .map(|(r, d)| (r.id.as_str(), *d, r.selected))
            .collect::<Vec<_>>(),
        [
            ("one", 1, false),
            ("two", 1, false),
            ("ancestor", 1, false),
            ("active", 2, true)
        ]
    );
    assert_eq!(hidden, 1);
    assert_eq!(clusters[0].children.last().unwrap().id, "sibling");
}

#[test]
fn created_order_keeps_a_project_path_even_when_the_selected_alias_is_newest() {
    let mut state = SidebarState::default();
    assert!(state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Created)));
    state.projects.push(ProjectRowModel {
        count: 6,
        expanded: true,
        clusters: vec![branch_cluster(7.0, None)],
        ..Default::default()
    });
    let projects = state.visible_projects();
    assert_eq!(projects[0].count, 6);
    let (visible, hidden) = projects[0].clusters[0].visible_children(Some("old-tip"));
    assert_eq!(
        visible
            .iter()
            .map(|(r, _)| r.id.as_str())
            .collect::<Vec<_>>(),
        ["one", "two", "ancestor", "active"]
    );
    assert_eq!(hidden, 1);
}

#[test]
fn created_order_only_groups_retained_rows_and_preserves_ties() {
    let mut state = created_sidebar();
    for row in &mut state.clusters[0].children {
        row.created_at_bits = encode_sort_f64(5.0);
        row.updated_at_bits = encode_sort_f64(match row.id.as_str() {
            "one" => 9.0,
            "two" => 1.0,
            "ancestor" => 5.0,
            _ => 7.0,
        });
    }
    let ids = |state: &SidebarState| {
        state
            .visible_clusters()
            .0
            .remove(0)
            .children
            .into_iter()
            .map(|r| r.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&state), ["one", "ancestor", "sibling", "active", "two"]);
    state.search_query = "active".into();
    assert_eq!(ids(&state), ["active"]);
    state.search_query.clear();
    assert!(state.apply(SidebarAction::ToggleHideMessaging));
    assert_eq!(ids(&state), ["one", "sibling", "active", "two"]);
}

#[test]
fn filtering_and_sorting_cover_all_real_options() {
    let mut state = SidebarState::default();
    let r_idle = ChatRowModel {
        id: "idle".into(),
        title: "Idle chat".into(),
        created_at_bits: encode_sort_f64(300.0),
        updated_at_bits: encode_sort_f64(100.0),
        tokens: 500,
        cost_usd_bits: encode_sort_f64(0.05),
        source: "desktop".into(),
        ..Default::default()
    };
    let r_unread = ChatRowModel {
        id: "unread".into(),
        title: "Unread chat".into(),
        unread: true,
        created_at_bits: encode_sort_f64(100.0),
        updated_at_bits: encode_sort_f64(400.0),
        tokens: 1_500,
        cost_usd_bits: encode_sort_f64(0.25),
        source: "telegram".into(),
        ..Default::default()
    };
    let r_work = ChatRowModel {
        id: "work".into(),
        title: "Working chat".into(),
        dot_state: SessionDotState::Stalled,
        created_at_bits: encode_sort_f64(200.0),
        updated_at_bits: encode_sort_f64(300.0),
        tokens: 1_500,
        cost_usd_bits: encode_sort_f64(0.10),
        source: "cli".into(),
        ..Default::default()
    };
    let r_arch = ChatRowModel {
        id: "arch".into(),
        title: "Archived chat".into(),
        archived: true,
        updated_at_bits: encode_sort_f64(500.0),
        ..Default::default()
    };
    state.clusters = vec![
        r_idle.clone(),
        r_unread.clone(),
        r_work.clone(),
        r_arch.clone(),
    ]
    .into_iter()
    .map(BranchClusterModel::leaf)
    .collect();
    state.projects = vec![ProjectRowModel {
        id: "p1".into(),
        name: "Core".into(),
        count: 2,
        sessions: vec![r_idle, r_unread],
        ..Default::default()
    }];
    state.chat_list.extra.insert(String::new(), 100);

    let ids = |s: &SidebarState| -> Vec<String> {
        s.visible_clusters()
            .0
            .into_iter()
            .map(|c| c.parent.id)
            .collect()
    };

    // Default excludes archived rows when not searching.
    assert_eq!(ids(&state), vec!["idle", "unread", "work"]);
    assert!(state.has_any_cost());
    assert!(state.has_any_messaging_source());

    // Searching includes archived rows, trailing non-archived matches.
    state.search_query = "chat".into();
    assert_eq!(ids(&state), vec!["idle", "unread", "work", "arch"]);
    state.search_query.clear();

    // Ordering: Created (newest first).
    assert!(state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Created)));
    assert_eq!(ids(&state), vec!["idle", "work", "unread"]);

    // Ordering: Status (loudest first: working/stalled < unread < idle).
    assert!(state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Status)));
    assert_eq!(ids(&state), vec!["work", "unread", "idle"]);

    // Ordering: Tokens (highest first, tie broken by updated_at desc).
    assert!(state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Tokens)));
    assert_eq!(ids(&state), vec!["unread", "work", "idle"]);

    // Ordering: Cost (highest first).
    assert!(state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Cost)));
    assert_eq!(ids(&state), vec!["unread", "work", "idle"]);

    // Hide messaging keeps messaging_eligible true and filters out telegram.
    assert!(state.apply(SidebarAction::ToggleHideMessaging));
    assert!(state.has_any_messaging_source());
    assert_eq!(ids(&state), vec!["work", "idle"]);

    // Status filter: Unread alone intersects with hide_messaging -> empty; unhide -> unread only.
    assert!(state.apply(SidebarAction::ToggleStatusFilter(
        SidebarStatusBucket::Unread
    )));
    assert!(ids(&state).is_empty());
    assert!(state.apply(SidebarAction::ToggleHideMessaging));
    assert_eq!(ids(&state), vec!["unread"]);
    assert_eq!(state.visible_projects().len(), 1);
    assert_eq!(state.visible_projects()[0].count, 1);
    assert_eq!(state.visible_projects()[0].sessions[0].id, "unread");

    // Reset clears filters and ordering; archived toggle shows archived only.
    assert!(state.apply(SidebarAction::ResetSidebarFilters));
    assert!(!state.filter.is_customized(true));
    assert!(state.apply(SidebarAction::ToggleShowArchived));
    assert_eq!(ids(&state), vec!["arch"]);

    // Opening context menu closes filter menu and vice versa.
    assert!(state.apply(SidebarAction::ToggleFilterMenu));
    assert!(state.filter.menu_open);
    assert!(state.apply(SidebarAction::OpenContextMenu {
        session_id: "arch".into(),
        pinned: false,
        anchor: gpui::point(px(0.0), px(0.0)),
    }));
    assert!(!state.filter.menu_open);
    assert!(state.context_menu.is_some());
    assert!(state.apply(SidebarAction::ToggleFilterMenu));
    assert!(state.filter.menu_open);
    assert!(state.context_menu.is_none());
}

#[test]
fn toggle_button_surface_and_active_bar_match_tokens() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut rest = render_filter_toggle(false, &theme);
        assert_eq!(
            rest.style().size.width,
            Some(px(spacing::PORTAL_SIDEBAR_SEARCH_BUTTON).into())
        );
        assert_eq!(
            rest.style().size.height,
            Some(px(spacing::PORTAL_SIDEBAR_SEARCH_BUTTON).into())
        );
        assert_eq!(
            rest.style().corner_radii.top_left,
            Some(px(radius::PORTAL_RADIUS_CONTROL).into())
        );
        assert_eq!(rest.style().background, Some(theme.sidebar_action().into()));

        let mut active = render_filter_toggle(true, &theme);
        assert_eq!(
            active.style().background,
            Some(theme.sidebar_press().into())
        );

        let mut surface = build_filter_menu_surface(
            &SidebarFilterState::default(),
            false,
            false,
            400.0,
            &theme,
            None,
            &handler,
        );
        assert_eq!(
            surface.style().min_size.width,
            Some(px(FILTER_MENU_MIN_WIDTH_PX).into())
        );
        assert_eq!(surface.style().background, Some(theme.floating().into()));
        let _ = (
            rest.into_any_element(),
            active.into_any_element(),
            surface.into_any_element(),
            filter_tooltip_surface(&theme).into_any_element(),
        );
    }

    let mut state = SidebarState::default();
    state.clusters.push(BranchClusterModel::leaf(ChatRowModel {
        source: "telegram".into(),
        ..mk_row("m", "Msg")
    }));
    let dark = Theme::dark();
    assert!(render_active_filter_bar(&state, &dark, &handler).is_none());
    state.apply(SidebarAction::ToggleHideMessaging);
    state.apply(SidebarAction::SetSidebarOrdering(SidebarOrdering::Tokens));
    let bar = render_active_filter_bar(&state, &dark, &handler).expect("active filter bar");
    let _ = bar.into_any_element();
    assert_eq!(
        state.filter.summary_parts(true),
        vec![
            strings::SIDEBAR_FILTER_MESSAGING_CHATS_HIDDEN.to_owned(),
            format!(
                "{}: {}",
                strings::SIDEBAR_FILTER_ORDERING,
                strings::SIDEBAR_FILTER_TOKENS
            ),
        ]
    );
    assert_eq!(HEAD_ACTIONS_GAP_PX, 4.0);

    // Default render_sidebar_with_handler builds cleanly with closed and open filter menu.
    for open in [false, true] {
        state.filter.menu_open = open;
        let _ = render_sidebar_with_handler(&state, &dark, &handler).into_any_element();
    }
}

#[test]
fn filter_menu_closes_on_focus_search_collapse_navigation_and_helper() {
    use crate::model::SidebarSection;

    let mut state = SidebarState::default();
    assert!(!state.close_filter_menu());

    state.filter.menu_open = true;
    assert!(state.close_filter_menu());
    assert!(!state.filter.menu_open);

    // FocusSearch closes menu even when search is already open and focused.
    state.search_open = true;
    state.search_focused = true;
    state.filter.menu_open = true;
    assert!(state.apply(SidebarAction::FocusSearch));
    assert!(!state.filter.menu_open);

    for action in [
        SidebarAction::ToggleGateway,
        SidebarAction::ToggleSection(SidebarSection::Chats),
        SidebarAction::ToggleProject("p1".into()),
        SidebarAction::ToggleBranchCluster("c1".into()),
        SidebarAction::ChatList(ChatListAction::ShowMore("a".into())),
        SidebarAction::SetSearch("q".into()),
        SidebarAction::SetSearch("q".into()),
        SidebarAction::SelectAgent("ops".into()),
        SidebarAction::NewChat,
        SidebarAction::SelectSession("s1".into()),
        SidebarAction::DeleteSession("s1".into()),
        SidebarAction::ResetSidebarFilters,
        SidebarAction::OpenContextMenu {
            session_id: "s1".into(),
            pinned: false,
            anchor: gpui::point(px(0.0), px(0.0)),
        },
    ] {
        state.filter.menu_open = true;
        assert!(state.apply(action));
        assert!(!state.filter.menu_open);
    }

    // DismissContextMenu alone leaves filter menu intact.
    state.context_menu = None;
    state.filter.menu_open = true;
    assert!(!state.apply(SidebarAction::DismissContextMenu));
    assert!(state.filter.menu_open);
}
