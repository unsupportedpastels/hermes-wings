use std::collections::HashMap;
use std::rc::Rc;

use gpui::{IntoElement, SharedString, StyleRefinement, Styled, div, px};
use wings_icons::generated::Icon;
use wings_ui::Theme;

use super::*;
use crate::agents::{AGENT_CARD_BORDER_PX, render_agents_section_with_bodies};
use crate::model::{AgentCardModel, SidebarAction, SidebarState};

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn card(profile: &str, display_name: &str, chats: usize) -> AgentCardModel {
    AgentCardModel {
        profile: profile.into(),
        display_name: display_name.into(),
        active_chat_count: chats,
        ..AgentCardModel::default()
    }
}

#[test]
fn machine_order_key_defaults_empty_to_local() {
    assert_eq!(machine_order_key(None), AGENT_ORDER_LOCAL_KEY);
    assert_eq!(machine_order_key(Some("")), AGENT_ORDER_LOCAL_KEY);
    assert_eq!(machine_order_key(Some("   \t ")), AGENT_ORDER_LOCAL_KEY);
    assert_eq!(machine_order_key(Some("  remote-1  ")), "remote-1");
}

#[test]
fn reorder_agent_list_splices_forward_backward_and_ignores_noops_or_missing() {
    let list = sv(&["a", "b", "c"]);
    assert_eq!(reorder_agent_list(&list, "a", "c"), sv(&["b", "c", "a"]));
    assert_eq!(reorder_agent_list(&list, "c", "a"), sv(&["c", "a", "b"]));
    assert_eq!(reorder_agent_list(&list, "b", "c"), sv(&["a", "c", "b"]));
    assert_eq!(reorder_agent_list(&list, "b", "a"), sv(&["b", "a", "c"]));
    assert_eq!(reorder_agent_list(&list, "b", "b"), list);
    assert_eq!(reorder_agent_list(&list, "missing", "a"), list);
    assert_eq!(reorder_agent_list(&list, "a", "missing"), list);
    assert_eq!(reorder_agent_list(&[], "a", "b"), Vec::<String>::new());
    let single = sv(&["only"]);
    assert_eq!(reorder_agent_list(&single, "only", "only"), single);
    assert_eq!(reorder_agent_list(&single, "only", "oob"), single);
}

#[test]
fn sort_agents_with_order_places_custom_first_and_alphabetizes_new_entries() {
    let mango = card("mango", "Mango", 1);
    let apple = card("apple", "apple", 2);
    let pinned = card("pinned", "Pinned", 3);
    let blank_b = card("beta", "   ", 0);
    let tie_a = card("alpha-a", "Shared", 0);
    let tie_b = card("alpha-b", "Shared", 0);

    let default_sorted = sort_agents_with_order(
        vec![&mango, &apple, &pinned, &blank_b, &tie_b, &tie_a],
        None,
    );
    let default_ids: Vec<&str> = default_sorted.iter().map(|a| a.profile.as_str()).collect();
    assert_eq!(
        default_ids,
        vec!["apple", "beta", "mango", "pinned", "alpha-a", "alpha-b"]
    );

    let order = sv(&["removed-agent", "pinned", "pinned", "mango"]);
    let custom_sorted = sort_agents_with_order(
        vec![&mango, &apple, &pinned, &blank_b],
        Some(order.as_slice()),
    );
    let custom_ids: Vec<&str> = custom_sorted.iter().map(|a| a.profile.as_str()).collect();
    assert_eq!(custom_ids, vec!["pinned", "mango", "apple", "beta"]);
}

#[test]
fn merge_visible_order_preserves_hidden_and_removed_slots_without_duplicates() {
    assert_eq!(
        merge_visible_order(
            &sv(&["x", "hidden", "y"]),
            &sv(&["x", "y"]),
            &sv(&["y", "x"])
        ),
        sv(&["y", "hidden", "x"])
    );
    assert_eq!(
        merge_visible_order(
            &sv(&["removed", "b", "a"]),
            &sv(&["b", "a", "new"]),
            &sv(&["new", "b", "a"]),
        ),
        sv(&["removed", "new", "b", "a"])
    );
    assert_eq!(
        merge_visible_order(
            &sv(&["a", "a", "b"]),
            &sv(&["a", "b"]),
            &sv(&["b", "b", "a"]),
        ),
        sv(&["b", "a"])
    );
    assert_eq!(
        merge_visible_order(&[], &sv(&["a", "b", "c"]), &sv(&["c", "a", "b"])),
        sv(&["c", "a", "b"])
    );
}

#[test]
fn sanitize_agent_order_map_dedupes_drops_invalid_and_enforces_caps() {
    let mut raw = HashMap::new();
    raw.insert("  ".into(), sv(&["a"]));
    raw.insert("bad\0key".into(), sv(&["a"]));
    raw.insert("empty".into(), sv(&["", "  ", "x\ny", "z\0w"]));
    raw.insert(
        " local ".into(),
        sv(&[" beta ", "alpha", "beta", "", "bad\tentry"]),
    );
    raw.insert("local".into(), sv(&["alpha", "gamma"]));

    let clean = sanitize_agent_order_map(&raw);
    assert_eq!(clean.len(), 1);
    assert_eq!(clean["local"], sv(&["alpha", "gamma", "beta"]));

    let mut huge = HashMap::new();
    let many_entries: Vec<String> = (0..MAX_AGENT_ORDER_ENTRIES + 40)
        .map(|i| format!("agent-{i:04}"))
        .collect();
    for m in 0..MAX_AGENT_ORDER_MACHINES + 20 {
        huge.insert(format!("machine-{m:04}"), many_entries.clone());
    }
    let capped = sanitize_agent_order_map(&huge);
    assert_eq!(capped.len(), MAX_AGENT_ORDER_MACHINES);
    assert!(capped.contains_key("machine-0000"));
    assert!(capped.contains_key("machine-0255"));
    assert!(!capped.contains_key("machine-0256"));
    assert_eq!(capped["machine-0000"].len(), MAX_AGENT_ORDER_ENTRIES);
}

#[test]
fn drop_predicate_and_drag_over_style_scope_to_machine_without_shift() {
    let payload = AgentDragPayload {
        machine_key: "node-a".into(),
        profile: "alpha".into(),
        label: "Alpha".into(),
    };
    assert!(can_drop_agent_payload(&payload, "node-a", "beta"));
    assert!(!can_drop_agent_payload(&payload, "node-a", "alpha"));
    assert!(!can_drop_agent_payload(&payload, "node-b", "beta"));

    let (pad_y, pad_l, pad_r) = agent_card_padding();
    for theme in [Theme::dark(), Theme::light()] {
        let styled = apply_agent_drag_over_style(
            StyleRefinement::default(),
            theme.focus_ring(),
            pad_y,
            pad_l,
            pad_r,
        );
        assert_eq!(styled.border_color, Some(theme.focus_ring()));
        assert_eq!(styled.border_widths.top, Some(px(2.0).into()));
        assert_eq!(styled.border_widths.left, Some(px(2.0).into()));
        assert_eq!(
            styled.padding.top,
            Some(px(pad_y - AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            styled.padding.left,
            Some(px(pad_l - AGENT_CARD_BORDER_PX).into())
        );
        assert_eq!(
            styled.padding.right,
            Some(px(pad_r - AGENT_CARD_BORDER_PX).into())
        );

        let mut ghost = agent_drag_ghost_surface(SharedString::from("Alpha"), &theme);
        assert_eq!(ghost.style().background, Some(theme.floating().into()));
        assert_eq!(ghost.style().opacity, Some(AGENT_DRAG_GHOST_OPACITY));
        let _ = ghost.into_any_element();
    }
}

#[test]
fn chevron_icon_hides_without_body_and_flips_on_toggle_agent() {
    assert_eq!(agent_chevron_icon(false, true), None);
    assert_eq!(agent_chevron_icon(false, false), None);
    assert_eq!(agent_chevron_icon(true, true), Some(Icon::ChevronUp));
    assert_eq!(agent_chevron_icon(true, false), Some(Icon::ChevronDown));

    let mut state = SidebarState {
        agents: vec![
            card("idle-agent", "Idle", 4),
            card("primary", "Primary", 12),
        ],
        ..SidebarState::default()
    };
    state.filter.menu_open = true;
    assert!(!state.is_agent_collapsed("primary"));
    assert!(state.apply(SidebarAction::ToggleAgent("primary".into())));
    assert!(state.is_agent_collapsed("primary"));
    assert!(!state.filter.menu_open);

    state.search_query = "hello".into();
    assert!(!state.is_agent_collapsed("primary"));
    assert!(!state.apply(SidebarAction::ToggleAgent("primary".into())));
    state.search_query.clear();
    assert!(state.is_agent_collapsed("primary"));

    assert!(state.apply(SidebarAction::ToggleAgent("primary".into())));
    assert!(!state.is_agent_collapsed("primary"));
}

#[test]
fn state_reorder_agent_respects_machine_scope_hidden_slots_and_render_order() {
    let mut state = SidebarState {
        connection_id: Some("remote-1".into()),
        agents: vec![
            card("alpha", "Alpha", 1),
            card("hidden", "Hidden", 2),
            card("beta", "Beta", 3),
        ],
        hidden_agents: sv(&["hidden"]),
        ..SidebarState::default()
    };
    state
        .agent_order_by_machine
        .insert("remote-1".into(), sv(&["alpha", "hidden", "beta"]));

    // Cross-machine and self drops are no-ops.
    assert!(!state.apply(SidebarAction::ReorderAgent {
        machine_key: "other".into(),
        from_profile: "alpha".into(),
        to_profile: "beta".into(),
    }));
    assert!(!state.agent_order_dirty);
    assert!(!state.apply(SidebarAction::ReorderAgent {
        machine_key: "remote-1".into(),
        from_profile: "alpha".into(),
        to_profile: "alpha".into(),
    }));
    assert!(!state.agent_order_dirty);

    // Valid reorder moves visible siblings while preserving hidden slot and setting dirty flag.
    assert!(state.apply(SidebarAction::ReorderAgent {
        machine_key: "remote-1".into(),
        from_profile: "alpha".into(),
        to_profile: "beta".into(),
    }));
    assert!(state.agent_order_dirty);
    assert_eq!(
        state.agent_order_by_machine["remote-1"],
        sv(&["beta", "hidden", "alpha"])
    );

    let handler: crate::model::SidebarActionHandler = Rc::new(|_, _, _| {});
    let mut rendered_order = Vec::new();
    let _ = render_agents_section_with_bodies(&state, &Theme::dark(), &handler, |agent, _| {
        rendered_order.push(agent.profile.clone());
        (agent.profile == "beta").then(div)
    })
    .into_any_element();
    assert_eq!(rendered_order, sv(&["beta", "alpha"]));
}
