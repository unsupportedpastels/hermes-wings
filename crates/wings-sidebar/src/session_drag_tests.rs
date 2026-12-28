use std::any::{Any, TypeId};
use std::rc::Rc;

use gpui::{IntoElement, SharedString, StyleRefinement, Styled, div, point, px};
use wings_ui::Theme;

use super::*;
use crate::agents::agent_order::{
    AGENT_DRAG_GHOST_OPACITY, AgentDragPayload, can_drop_agent_payload,
};
use crate::model::{BranchClusterModel, SidebarContextMenu};

fn sample_row(id: &str, title: &str, pinned: bool) -> ChatRowModel {
    ChatRowModel {
        id: id.into(),
        title: title.into(),
        pinned,
        ..ChatRowModel::default()
    }
}

fn sample_payload(from_pinned: bool, already_pinned: bool, machine: &str) -> SessionDragPayload {
    SessionDragPayload {
        session_id: "s-1".into(),
        label: "Session 1".into(),
        from_pinned,
        already_pinned,
        machine_key: machine.into(),
    }
}

#[test]
fn drop_predicates_enforce_pin_state_and_machine_scope() {
    let unpinned_local = sample_payload(false, false, "local");
    let from_pinned_local = sample_payload(true, true, "local");
    let already_pinned_elsewhere = sample_payload(false, true, "local");
    let unpinned_remote = sample_payload(false, false, "remote-1");
    let from_pinned_remote = sample_payload(true, true, "remote-1");

    assert!(can_drop_session_to_pin(&unpinned_local, "local"));
    assert!(!can_drop_session_to_pin(&from_pinned_local, "local"));
    assert!(!can_drop_session_to_pin(&already_pinned_elsewhere, "local"));
    assert!(!can_drop_session_to_pin(&unpinned_remote, "local"));
    assert!(!can_drop_session_to_pin(&unpinned_local, "remote-1"));

    assert!(can_drop_session_to_unpin(&from_pinned_local, "local"));
    assert!(!can_drop_session_to_unpin(&unpinned_local, "local"));
    assert!(!can_drop_session_to_unpin(
        &already_pinned_elsewhere,
        "local"
    ));
    assert!(!can_drop_session_to_unpin(&from_pinned_remote, "local"));
    assert!(!can_drop_session_to_unpin(&from_pinned_local, "remote-1"));
}

#[test]
fn apply_set_pinned_is_idempotent_and_dismisses_menus() {
    let mut state = SidebarState {
        clusters: vec![BranchClusterModel::leaf(sample_row("s-1", "One", false))],
        context_menu: Some(SidebarContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            archived: false,
            anchor: point(px(12.0), px(20.0)),
        }),
        ..SidebarState::default()
    };

    // Unpinning an already-unpinned session only dismisses the open menu; second call is false.
    assert!(state.apply(SidebarAction::SetPinned {
        session_id: "s-1".into(),
        pinned: false,
    }));
    assert!(state.context_menu.is_none());
    assert!(state.pinned.is_empty());
    assert!(!apply_set_pinned(&mut state, "s-1", false));

    // Pinning transitions once; repeated pin is a no-op and never unpins.
    assert!(state.apply(SidebarAction::SetPinned {
        session_id: "s-1".into(),
        pinned: true,
    }));
    assert_eq!(state.pinned.len(), 1);
    assert_eq!(state.pinned[0].id, "s-1");
    assert!(state.clusters[0].parent.pinned);
    assert!(!apply_set_pinned(&mut state, "s-1", true));
    assert_eq!(state.pinned.len(), 1);

    // Unpinning transitions once; repeated unpin is a no-op.
    assert!(apply_set_pinned(&mut state, "s-1", false));
    assert!(state.pinned.is_empty());
    assert!(!state.clusters[0].parent.pinned);
    assert!(!apply_set_pinned(&mut state, "s-1", false));

    // Unknown session never mutates state.
    assert!(!apply_set_pinned(&mut state, "missing", true));
    assert!(state.pinned.is_empty());

    // OpenSessionInTerminal dismisses open menus without altering pinned rows.
    state.filter.menu_open = true;
    assert!(state.apply(SidebarAction::OpenSessionInTerminal("s-1".into())));
    assert!(!state.filter.menu_open);
    assert!(!state.apply(SidebarAction::OpenSessionInTerminal("s-1".into())));
}

#[test]
fn drag_over_style_draws_inset_ring_without_layout_shift() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        for (pad_y, pad_l, pad_r) in [pin_drop_padding(), unpin_drop_padding()] {
            let styled = apply_session_drag_over_style(
                StyleRefinement::default(),
                theme.focus_ring(),
                pad_y,
                pad_l,
                pad_r,
            );
            assert_eq!(styled.border_widths.top, None);
            assert_eq!(styled.border_widths.left, None);
            let shadows = styled.box_shadow.as_ref().expect("inset drag ring");
            assert_eq!(shadows.len(), 1);
            assert!(shadows[0].inset);
            assert_eq!(shadows[0].color, theme.focus_ring());
            assert_eq!(shadows[0].spread_radius, px(2.0));
            assert_eq!(shadows[0].blur_radius, px(0.0));
        }

        let mut pin_zone = attach_pin_drop_zone(div(), Some("local"), &theme, &handler);
        assert_eq!(pin_zone.style().border_widths.top, None);
        let _ = pin_zone.into_any_element();

        let mut unpin_zone = attach_unpin_drop_zone(div(), Some("local"), &theme, &handler);
        assert_eq!(unpin_zone.style().border_widths.top, None);
        let _ = unpin_zone.into_any_element();

        let mut ghost = session_drag_ghost_surface(SharedString::from("Very long session"), &theme);
        assert_eq!(ghost.style().background, Some(theme.floating().into()));
        assert_eq!(ghost.style().opacity, Some(AGENT_DRAG_GHOST_OPACITY));
        let _ = ghost.into_any_element();
    }
}

#[test]
fn pin_drop_zone_has_zero_resting_inset_matching_css_outline() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    for theme in [Theme::dark(), Theme::light()] {
        let mut pin_zone = attach_pin_drop_zone(div(), Some("local"), &theme, &handler);
        let style = pin_zone.style();
        assert_eq!(style.border_widths.top.unwrap_or_default(), px(0.0).into());
        assert_eq!(style.border_widths.left.unwrap_or_default(), px(0.0).into());
        assert_eq!(style.padding.top.unwrap_or_default(), px(0.0).into());
        assert_eq!(style.padding.left.unwrap_or_default(), px(0.0).into());
        assert_eq!(style.padding.right.unwrap_or_default(), px(0.0).into());
        let _ = pin_zone.into_any_element();
    }
}

#[test]
fn agent_and_session_drag_payloads_are_distinct_types() {
    assert_ne!(
        TypeId::of::<AgentDragPayload>(),
        TypeId::of::<SessionDragPayload>()
    );
    let agent: Box<dyn Any> = Box::new(AgentDragPayload {
        machine_key: "local".into(),
        profile: "alpha".into(),
        label: "Alpha".into(),
    });
    let session: Box<dyn Any> = Box::new(sample_payload(false, false, "local"));

    assert!(
        !agent
            .downcast_ref::<SessionDragPayload>()
            .is_some_and(|p| can_drop_session_to_pin(p, "local"))
    );
    assert!(
        !agent
            .downcast_ref::<SessionDragPayload>()
            .is_some_and(|p| can_drop_session_to_unpin(p, "local"))
    );
    assert!(
        !session
            .downcast_ref::<AgentDragPayload>()
            .is_some_and(|p| can_drop_agent_payload(p, "local", "beta"))
    );
}
