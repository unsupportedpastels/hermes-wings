use std::any::{Any, TypeId};
use std::rc::Rc;

use gpui::{IntoElement, Styled, px};
use wings_tokens::generated::z_index;
use wings_ui::Theme;

use super::*;
use crate::agents::agent_order::AgentDragPayload;
use crate::filter::SidebarStatusBucket;
use crate::model::BranchClusterModel;
use crate::state::render_flags::SidebarRenderFlags;

fn row_for(id: &str, profile: Option<&str>, pinned: bool) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: format!("Title {id}"),
        profile: profile.map(str::to_owned),
        pinned,
        ..ChatRowModel::default()
    }
}

#[test]
fn empty_pin_shelf_gate_matches_search_and_status_archived_filters() {
    let mut state = SidebarState::default();
    assert!(should_mount_empty_pin_shelf(&state));

    // Empty or whitespace-only search still allows the empty pin shelf.
    state.search_open = true;
    assert!(should_mount_empty_pin_shelf(&state));
    state.search_query = "   ".into();
    assert!(should_mount_empty_pin_shelf(&state));

    state.search_query = "alpha".into();
    assert!(!should_mount_empty_pin_shelf(&state));
    state.search_query.clear();

    // Narrowing status filter hides the shelf; all statuses ticked narrows nothing.
    state.filter.status_filter = vec![SidebarStatusBucket::Working];
    assert!(!should_mount_empty_pin_shelf(&state));
    state.filter.status_filter = SidebarStatusBucket::ALL.to_vec();
    assert!(should_mount_empty_pin_shelf(&state));
    state.filter.status_filter.clear();

    // Archived filter hides the shelf; hide_messaging alone does not (`portal-sidebar.tsx:757`).
    state.filter.show_archived = true;
    assert!(!should_mount_empty_pin_shelf(&state));
    state.filter.show_archived = false;
    state.filter.hide_messaging = true;
    assert!(should_mount_empty_pin_shelf(&state));
}

#[test]
fn scoped_session_drag_is_distinct_from_agent_drag_and_preserves_profile() {
    assert_ne!(
        TypeId::of::<ScopedSessionDrag>(),
        TypeId::of::<AgentDragPayload>()
    );
    assert_ne!(
        TypeId::of::<ScopedSessionDrag>(),
        TypeId::of::<SessionDragPayload>()
    );

    let scoped = ScopedSessionDrag {
        payload: SessionDragPayload {
            session_id: "ops-pin".into(),
            label: "Ops pin".into(),
            from_pinned: true,
            already_pinned: true,
            machine_key: "local".into(),
        },
        profile: Some("ops".into()),
    };
    let boxed: Box<dyn Any> = Box::new(scoped.clone());
    assert_eq!(drop_payload(boxed.as_ref()), Some(&scoped.payload));
    assert_eq!(scoped.profile.as_deref(), Some("ops"));

    let plain: Box<dyn Any> = Box::new(scoped.payload.clone());
    assert_eq!(drop_payload(plain.as_ref()), Some(&scoped.payload));

    let agent: Box<dyn Any> = Box::new(AgentDragPayload {
        machine_key: "local".into(),
        profile: "ops".into(),
        label: "Ops".into(),
    });
    assert_eq!(drop_payload(agent.as_ref()), None);
}

#[test]
fn empty_pin_shelf_surface_uses_tokens_and_dock_priority() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    assert_eq!(
        EMPTY_PIN_SHELF_PRIORITY,
        z_index::PORTAL_LAYER_DOCK as usize
    );
    for theme in [Theme::dark(), Theme::light()] {
        let bg = crate::view::sidebar_background(&theme);
        let mut shelf =
            build_empty_pin_shelf_surface(Some("local"), px(240.0), bg, &theme, &handler);
        assert_eq!(
            shelf.style().min_size.height,
            Some(px(EMPTY_PIN_SHELF_MIN_H_PX).into())
        );
        assert_eq!(shelf.style().border_widths.top, None);
        assert_eq!(shelf.style().background, Some(bg.into()));
        let _ = shelf.into_any_element();
    }
}

#[test]
fn apply_set_pinned_for_profile_isolates_colliding_session_ids() {
    let mut state = SidebarState {
        selected_agent: Some("default".into()),
        pinned: vec![
            row_for("shared", Some("default"), true),
            row_for("shared", Some("ops"), true),
        ],
        clusters: vec![BranchClusterModel::leaf(row_for(
            "shared",
            Some("default"),
            true,
        ))],
        ..SidebarState::default()
    };
    state.agent_clusters.insert(
        "ops".into(),
        vec![BranchClusterModel::leaf(row_for(
            "shared",
            Some("ops"),
            true,
        ))],
    );

    // Unpinning `ops` leaves `default`'s colliding `shared` row pinned.
    assert!(apply_set_pinned_for_profile(
        &mut state,
        "shared",
        Some("ops"),
        false
    ));
    assert_eq!(state.pinned.len(), 1);
    assert_eq!(state.pinned[0].profile.as_deref(), Some("default"));
    assert!(state.clusters[0].parent.pinned);
    assert!(!state.agent_clusters["ops"][0].parent.pinned);

    // Repeating unpin is idempotent.
    assert!(!apply_set_pinned_for_profile(
        &mut state,
        "shared",
        Some("ops"),
        false
    ));
    assert_eq!(state.pinned.len(), 1);

    // Re-pinning `ops` restores `ops`'s row without duplicating `default`.
    assert!(apply_set_pinned_for_profile(
        &mut state,
        "shared",
        Some("ops"),
        true
    ));
    assert_eq!(state.pinned.len(), 2);
    assert!(state.agent_clusters["ops"][0].parent.pinned);

    // Unknown profile never mutates existing rows.
    assert!(!apply_set_pinned_for_profile(
        &mut state,
        "shared",
        Some("other"),
        false
    ));
    assert_eq!(state.pinned.len(), 2);
}

#[test]
fn visible_pinned_handles_empty_and_filtered_states() {
    let mut state = SidebarState::default();
    let flags = SidebarRenderFlags::for_render(&state);
    assert!(visible_pinned(&state, flags).is_empty());

    state.pinned.push(row_for("p-1", Some("default"), true));
    let flags = SidebarRenderFlags::for_render(&state);
    assert_eq!(visible_pinned(&state, flags).len(), 1);

    state.filter.status_filter = vec![SidebarStatusBucket::Working];
    let flags = SidebarRenderFlags::for_render(&state);
    assert!(visible_pinned(&state, flags).is_empty());
}
