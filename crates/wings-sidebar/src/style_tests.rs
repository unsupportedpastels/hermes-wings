use std::rc::Rc;

use gpui::{IntoElement, Styled, px};
use wings_tokens::generated::spacing;
use wings_ui::Theme;

use super::*;
use crate::agents::{
    AgentCardRenderOpts, render_agent_card_with_opts, render_gateway_header_with_style,
};
use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, FleetAgentRow, FleetMachineGroup,
    HostConnectionState, ProjectRowModel, SessionDotState, SidebarActionHandler, SidebarState,
};
use crate::rows::{render_chat_row_with_handler, render_chat_row_with_style};
use crate::view::render_sidebar;

#[test]
fn sidebar_style_pref_round_trip_and_default() {
    assert_eq!(SidebarStyle::default(), SidebarStyle::Cards);
    assert_eq!(SidebarStyle::Cards.as_pref_str(), "cards");
    assert_eq!(SidebarStyle::Slim.as_pref_str(), "slim");
    assert_eq!(SidebarStyle::Rows.as_pref_str(), "rows");

    for (raw, want) in [
        ("cards", SidebarStyle::Cards),
        ("slim", SidebarStyle::Slim),
        (" slim ", SidebarStyle::Slim),
        ("rows", SidebarStyle::Rows),
        (" rows ", SidebarStyle::Rows),
        ("", SidebarStyle::Cards),
        ("null", SidebarStyle::Cards),
        ("SLIM", SidebarStyle::Cards),
        ("compact", SidebarStyle::Cards),
        ("unknown", SidebarStyle::Cards),
    ] {
        assert_eq!(SidebarStyle::from_pref_str(raw), want, "raw={raw:?}");
    }

    assert!(!SidebarStyle::Cards.is_condensed());
    assert!(SidebarStyle::Slim.is_condensed());
    assert!(SidebarStyle::Rows.is_condensed());
    assert_eq!(condensed_chat_count(0, false), None);
    assert_eq!(condensed_chat_count(1, false).as_deref(), Some("1"));
    assert_eq!(condensed_chat_count(42, false).as_deref(), Some("42"));
    assert_eq!(condensed_chat_count(88, false).as_deref(), Some("88"));
    assert_eq!(condensed_chat_count(100, true).as_deref(), Some("100+"));
    assert_eq!(SidebarState::default().sidebar_style, SidebarStyle::Cards);

    let card = AgentCardModel {
        profile: "default".into(),
        project_count: 5,
        active_chat_count: 100,
        ..Default::default()
    };
    assert_eq!(card.subtitle_with_more(true), "5 projects · 100+ chats");
    assert_eq!(card.subtitle_with_more(false), "5 projects · 100 chats");
    assert_eq!(
        AgentCardModel {
            active_chat_count: 88,
            ..Default::default()
        }
        .subtitle_with_more(false),
        "88 chats"
    );
    assert_eq!(
        AgentCardModel {
            active_chat_count: 1,
            ..Default::default()
        }
        .subtitle_with_more(true),
        "1+ chats"
    );
    let empty = AgentCardModel::default();
    assert_eq!(empty.subtitle(), "No chats yet");
    let projects_only = AgentCardModel {
        project_count: 1,
        ..AgentCardModel::default()
    };
    assert_eq!(projects_only.subtitle(), "1 project · No chats yet");
}

#[test]
fn sidebar_style_metrics_match_desktop_tokens() {
    let cards = SidebarStyle::Cards.metrics();
    assert_eq!(cards.agent_row_h, 56.0);
    assert_eq!(cards.machine_head_h, spacing::PORTAL_SIDEBAR_MACHINE_HEAD);
    assert_eq!(cards.chat_row_h, spacing::PORTAL_SIDEBAR_CHAT_ROW);
    assert_eq!(cards.avatar_px, spacing::PORTAL_SIDEBAR_AGENT_AVATAR);
    assert_eq!(cards.agent_gap, spacing::PORTAL_SIDEBAR_AGENT_GAP);
    assert!(cards.show_connected_label);
    assert!(!cards.single_line_agent);
    assert!(!cards.right_align_chat_count);
    assert_eq!(cards.card_pad_x, spacing::PORTAL_SIDEBAR_AGENT_PAD_START);
    assert_eq!(
        cards.card_pad_end,
        spacing::PORTAL_SIDEBAR_AGENT_PAD_END - 8.0
    );
    assert_eq!(cards.card_pad_y, spacing::PORTAL_SIDEBAR_AGENT_PAD_BLOCK);
    assert_eq!(cards.row_pad_x, spacing::PORTAL_SIDEBAR_CHAT_START);
    assert_eq!(cards.row_pad_y, 2.0);
    assert_eq!(cards.section_gap, spacing::PORTAL_SIDEBAR_SECTION_GAP);
    assert_eq!(cards.caret_margin_y(), 0.0);

    let slim = SidebarStyle::Slim.metrics();
    assert_eq!(slim.agent_row_h, 36.0);
    assert_eq!(slim.machine_head_h, 32.0);
    assert_eq!(slim.chat_row_h, 40.0);
    assert_eq!(slim.avatar_px, 24.0);
    assert_eq!(slim.agent_gap, 10.0);
    assert!(!slim.show_connected_label);
    assert!(slim.single_line_agent);
    assert!(slim.right_align_chat_count);
    assert_eq!(slim.card_pad_y, 6.0);
    assert_eq!(slim.card_border_padding(), (5.0, 9.0, 7.0));
    assert_eq!(slim.caret_margin_y(), 0.0);

    let rows = SidebarStyle::Rows.metrics();
    assert_eq!(rows.agent_row_h, 28.0);
    assert_eq!(rows.machine_head_h, 28.0);
    assert_eq!(rows.chat_row_h, 32.0);
    assert_eq!(rows.avatar_px, 20.0);
    assert_eq!(rows.agent_gap, 8.0);
    assert!(!rows.show_connected_label);
    assert!(rows.single_line_agent);
    assert!(rows.right_align_chat_count);
    assert_eq!(rows.card_pad_y, 4.0);
    assert_eq!(rows.card_border_padding(), (3.0, 9.0, 7.0));
    assert_eq!(rows.row_pad_y, 1.0);
    assert_eq!(rows.caret_margin_y(), -2.0);

    for (style, status, want) in [
        (SidebarStyle::Cards, HostConnectionState::Connected, true),
        (SidebarStyle::Cards, HostConnectionState::Connecting, true),
        (SidebarStyle::Cards, HostConnectionState::Disconnected, true),
        (SidebarStyle::Slim, HostConnectionState::Connected, false),
        (SidebarStyle::Slim, HostConnectionState::Connecting, true),
        (SidebarStyle::Slim, HostConnectionState::Disconnected, true),
        (SidebarStyle::Rows, HostConnectionState::Connected, false),
        (SidebarStyle::Rows, HostConnectionState::Connecting, true),
        (SidebarStyle::Rows, HostConnectionState::Disconnected, true),
    ] {
        assert_eq!(style.metrics().show_host_status_label(status), want);
    }

    assert!(show_filter_in_header(
        SidebarStyle::Cards,
        false,
        false,
        false
    ));
    assert!(show_filter_in_header(
        SidebarStyle::Cards,
        false,
        false,
        true
    ));
    assert!(!show_filter_in_header(
        SidebarStyle::Slim,
        false,
        false,
        false
    ));
    assert!(show_filter_in_header(
        SidebarStyle::Slim,
        true,
        false,
        false
    ));
    assert!(show_filter_in_header(
        SidebarStyle::Slim,
        false,
        true,
        false
    ));
    assert!(!show_filter_in_header(
        SidebarStyle::Slim,
        true,
        false,
        true
    ));
    assert!(!show_filter_in_header(
        SidebarStyle::Rows,
        false,
        false,
        true
    ));
}

#[test]
fn sidebar_renders_cleanly_across_cards_slim_and_rows() {
    let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
    let theme = Theme::dark();
    let agent = AgentCardModel {
        profile: "hermes".into(),
        display_name: "Hermes".into(),
        active_chat_count: 14,
        selected: true,
        dot_state: SessionDotState::Working,
        ..AgentCardModel::default()
    };
    let empty_agent = AgentCardModel {
        profile: "idle".into(),
        display_name: "Idle".into(),
        active_chat_count: 0,
        ..AgentCardModel::default()
    };
    let orphan_pin = ChatRowModel {
        id: "pin-orphan".into(),
        title: "Orphan branch pin".into(),
        relative_time: "2d".into(),
        pinned: true,
        is_branch_child: true,
        parent_session_id: Some("missing-parent".into()),
        agent_label: Some("Hermes".into()),
        ..ChatRowModel::default()
    };
    let chat = ChatRowModel {
        id: "c-1".into(),
        title: "Weekly review".into(),
        relative_time: "1d".into(),
        ..ChatRowModel::default()
    };

    // Orphan pinned branch rendered as a root sibling stays flush left at pinned height.
    let mut orphan_el =
        render_chat_row_with_handler(&orphan_pin, "pinned", 0, 0, false, &theme, &handler);
    assert_eq!(orphan_el.style().margin.left, None);
    assert_eq!(
        orphan_el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_PIN_ROW).into())
    );
    drop(orphan_el.into_any_element());

    // Nested pinned branch inside branch_list remains indented at branch height.
    let mut nested_el =
        render_chat_row_with_handler(&orphan_pin, "pinned", 1, 0, true, &theme, &handler);
    assert_eq!(
        nested_el.style().min_size.height,
        Some(px(spacing::PORTAL_SIDEBAR_BRANCH_ROW).into())
    );
    drop(nested_el.into_any_element());

    for (style, want_card_h, want_head_h, want_chat_h, want_pad_y, want_gap) in [
        (SidebarStyle::Cards, None, 40.0, 40.0, 11.0, 12.0),
        (SidebarStyle::Slim, Some(36.0), 32.0, 40.0, 5.0, 10.0),
        (SidebarStyle::Rows, Some(28.0), 28.0, 32.0, 3.0, 8.0),
    ] {
        let mut card = render_agent_card_with_opts(
            &agent,
            None,
            AgentCardRenderOpts {
                style,
                ..Default::default()
            },
            0,
            &theme,
            &handler,
        );
        assert_eq!(
            card.style().min_size.height,
            want_card_h.map(|h| px(h).into())
        );
        assert_eq!(card.style().padding.top, Some(px(want_pad_y).into()));
        assert_eq!(card.style().gap.width, Some(px(want_gap).into()));
        drop(card.into_any_element());

        let mut head = render_gateway_header_with_style(
            "local".into(),
            HostConnectionState::Connected,
            true,
            style,
            &theme,
            &handler,
        );
        assert_eq!(head.style().min_size.height, Some(px(want_head_h).into()));
        drop(head.into_any_element());

        let mut row =
            render_chat_row_with_style(&chat, "cluster-parent", 0, style, &theme, &handler);
        assert_eq!(row.style().min_size.height, Some(px(want_chat_h).into()));
        drop(row.into_any_element());

        let state = SidebarState {
            sidebar_style: style,
            host_label: Some("workstation".into()),
            host_status: HostConnectionState::Connected,
            agents: vec![agent.clone(), empty_agent.clone()],
            selected_agent: Some("hermes".into()),
            pinned: vec![orphan_pin.clone()],
            projects: vec![ProjectRowModel {
                id: "p-1".into(),
                name: "Core".into(),
                count: 1,
                expanded: true,
                sessions: vec![chat.clone()],
                ..ProjectRowModel::default()
            }],
            clusters: vec![BranchClusterModel {
                parent: chat.clone(),
                ..BranchClusterModel::default()
            }],
            fleet_groups: vec![FleetMachineGroup {
                connection_id: "remote".into(),
                label: "Remote".into(),
                status: HostConnectionState::Connected,
                agents: vec![FleetAgentRow {
                    connection_id: "remote".into(),
                    profile: "ops".into(),
                    display_name: "Ops".into(),
                    ..FleetAgentRow::default()
                }],
                ..FleetMachineGroup::default()
            }],
            ..SidebarState::default()
        };
        drop(render_sidebar(&state, &theme, |_, _, _| {}).into_any_element());

        let mut searching = state;
        searching.search_open = true;
        drop(render_sidebar(&searching, &theme, |_, _, _| {}).into_any_element());
    }
}
