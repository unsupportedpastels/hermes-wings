//! `Agents`-header `ChatPlus` stand-in button for creating the first group chat.
//!
//! Extracted from `agents.rs` to keep both files under the `800`-LOC cap.

use std::collections::HashSet;
use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    App, ClickEvent, Div, InteractiveElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    Point, Stateful, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use super::agent_order::agent_display_label;
use super::fleet_group::fleet_row_target_key;
use crate::context_menu::gateway_menu;
use crate::group_chat_section::{
    GROUP_ACTION_ICON_PX, GROUP_SECTION_ACTION_MARGIN_Y_PX, new_group_chat_tooltip,
};
use crate::model::{SidebarAction, SidebarActionHandler, SidebarState};

/// Element ID and debug selector for the `Agents`-header `New group chat` button.
pub const NEW_GROUP_CHAT_BUTTON_ID: &str = "sidebar-agents-new-group-chat";

/// Returns `true` when the `Agents`-header `ChatPlus` stand-in should mount.
///
/// Mirrors `portal-sidebar.tsx:715` (`!searching && groups && rooms.length === 0`):
/// strictly gated on `bot_mode_loaded && rooms_empty && !is_searching`.
pub const fn should_show_new_group_chat_action(
    bot_mode_loaded: bool,
    rooms_empty: bool,
    is_searching: bool,
) -> bool {
    bot_mode_loaded && rooms_empty && !is_searching
}

/// Evaluates whether the `Agents` header should show the `ChatPlus` stand-in for `state`.
pub(crate) fn show_agents_chat_plus(state: &SidebarState) -> bool {
    should_show_new_group_chat_action(state.show_new_group_chat, true, state.is_searching())
}

/// Renders the `24x24px` (`my(-4px)`, `14px` `Icon::MessagePlus`) `ChatPlus` button.
pub fn render_new_group_chat_button(
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    render_chat_plus(true, theme, handler)
}

pub(crate) fn render_chat_plus_for(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    render_chat_plus(!state.suppress_new_group_chat_tooltip, theme, handler)
}

fn render_chat_plus(
    show_tooltip: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let rest_ink = theme.sidebar_label();
    let hover_bg = theme.sidebar_hover();
    let hover_ink = theme.text_primary();
    let press_bg = theme.sidebar_press();
    let tip_theme = *theme;
    let click_handler = Rc::clone(handler);

    div()
        .id(NEW_GROUP_CHAT_BUTTON_ID)
        .group("sidebar-agents-new-group-chat")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(spacing::PORTAL_TARGET_MIN))
        .my(px(GROUP_SECTION_ACTION_MARGIN_Y_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.transparent())
        .text_color(rest_ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .active(move |s| s.bg(press_bg).text_color(hover_ink))
        .debug_selector(|| NEW_GROUP_CHAT_BUTTON_ID.to_owned())
        .when(show_tooltip, |el| {
            el.timed_tooltip(TipKind::Instant, move |_, cx| {
                new_group_chat_tooltip(tip_theme, cx)
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            click_handler(SidebarAction::NewGroupChat, window, cx);
        })
        .child(
            icon(Icon::MessagePlus, GROUP_ACTION_ICON_PX, rest_ink)
                .group_hover("sidebar-agents-new-group-chat", move |s| {
                    s.text_color(hover_ink)
                }),
        )
}

/// Opens (or replaces) the deferred agent-card context menu for `key` (`#8a`).
pub fn open_agent_menu(state: &mut SidebarState, key: &str, anchor: Point<Pixels>) -> bool {
    gateway_menu::open_agent(state, key, anchor)
}

/// Attaches left-click select and right-click context-menu handlers to a primary or fleet agent card.
pub(crate) fn with_card_clicks(
    card: Stateful<Div>,
    profile: &str,
    open: SidebarAction,
    disabled: bool,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let click_handler = Rc::clone(handler);
    let key = profile.to_owned();
    card.on_mouse_down(MouseButton::Right, right_click(handler, profile))
        .when(!disabled, |el| {
            el.on_click(move |event: &ClickEvent, window, cx| {
                let modifiers = event.modifiers();
                let action = if (modifiers.platform || modifiers.control)
                    && matches!(open, SidebarAction::SelectAgent(_))
                {
                    SidebarAction::SelectAgentInNewTab(key.clone())
                } else {
                    open.clone()
                };
                click_handler(action, window, cx);
            })
        })
}

/// Builds the right-click handler for an agent card, dispatching [`SidebarAction::OpenAgentMenu`].
pub(crate) fn right_click(
    handler: &SidebarActionHandler,
    profile: &str,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    let key = profile.to_owned();
    move |event, window, cx| {
        cx.stop_propagation();
        handler(
            SidebarAction::OpenAgentMenu(key.clone(), event.position),
            window,
            cx,
        );
    }
}

/// Collects `(key, display_label)` entries for hidden primary and fleet agents in order.
pub(crate) fn hidden_agent_entries(state: &SidebarState) -> Vec<(String, String)> {
    if state.hidden_agents.is_empty() {
        return Vec::new();
    }
    let hidden: HashSet<&str> = state.hidden_agents.iter().map(String::as_str).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for agent in &state.agents {
        if hidden.contains(agent.profile.as_str()) && seen.insert(agent.profile.clone()) {
            out.push((agent.profile.clone(), agent_display_label(agent).to_owned()));
        }
    }
    for group in &state.fleet_groups {
        for row in &group.agents {
            let target = fleet_row_target_key(group, row);
            let matched = if hidden.contains(target.as_str()) {
                Some(target)
            } else if hidden.contains(row.profile.as_str()) {
                Some(row.profile.clone())
            } else {
                None
            };
            if let Some(key) = matched
                && seen.insert(key.clone())
            {
                let label = row.display_name.trim();
                let label = if label.is_empty() {
                    &row.profile
                } else {
                    label
                };
                out.push((key, label.to_owned()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui::{CursorStyle, Length, Refineable, Style, point, px};

    use super::*;
    use crate::model::{SidebarContextMenu, action_handler};

    #[test]
    fn visibility_gate_requires_bot_mode_empty_rooms_and_no_search() {
        for bot_mode in [false, true] {
            for rooms_empty in [false, true] {
                for searching in [false, true] {
                    let expected = bot_mode && rooms_empty && !searching;
                    assert_eq!(
                        should_show_new_group_chat_action(bot_mode, rooms_empty, searching),
                        expected,
                        "bot_mode={bot_mode} rooms_empty={rooms_empty} searching={searching}"
                    );
                }
            }
        }
    }

    #[test]
    fn state_gate_hides_button_while_searching_and_allows_whitespace() {
        let mut state = SidebarState::default();
        assert!(!state.show_new_group_chat);
        assert!(!show_agents_chat_plus(&state));

        state.show_new_group_chat = true;
        assert!(show_agents_chat_plus(&state));

        state.search_query = "   ".to_owned();
        assert!(show_agents_chat_plus(&state));

        state.search_query = "ops".to_owned();
        assert!(!show_agents_chat_plus(&state));
    }

    #[test]
    fn chat_plus_button_geometry_matches_24px_target_and_negative_margin() {
        let theme = Theme::dark();
        let handler = action_handler(|_, _, _| {});
        let mut btn = render_new_group_chat_button(&theme, &handler);
        let mut style = Style::default();
        style.refine(btn.style());
        assert_eq!(style.size.width, Length::Definite(px(24.0).into()));
        assert_eq!(style.size.height, Length::Definite(px(24.0).into()));
        assert_eq!(style.margin.top, Length::Definite(px(-4.0).into()));
        assert_eq!(style.margin.bottom, Length::Definite(px(-4.0).into()));
        assert_eq!(style.mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(GROUP_ACTION_ICON_PX, 14.0);
    }

    #[test]
    fn new_group_chat_action_dismisses_open_menus() {
        let mut state = SidebarState::default();
        assert!(!state.apply(SidebarAction::NewGroupChat));
        state.context_menu = Some(SidebarContextMenu {
            session_id: "s-1".to_owned(),
            pinned: false,
            archived: false,
            anchor: point(px(1.0), px(2.0)),
        });
        state.filter.menu_open = true;
        assert!(state.apply(SidebarAction::NewGroupChat));
        assert!(state.context_menu.is_none());
        assert!(!state.filter.menu_open);
    }

    #[test]
    fn tooltip_suppression_flag_defaults_false_and_preserves_button_render() {
        let mut state = SidebarState::default();
        assert!(!state.suppress_new_group_chat_tooltip);
        let theme = Theme::dark();
        let handler = action_handler(|_, _, _| {});
        let _ = render_chat_plus_for(&state, &theme, &handler);
        state.suppress_new_group_chat_tooltip = true;
        let mut suppressed = render_chat_plus_for(&state, &theme, &handler);
        let mut style = Style::default();
        style.refine(suppressed.style());
        assert_eq!(style.size.width, Length::Definite(px(24.0).into()));
    }

    #[test]
    fn agent_menu_opens_renders_and_toggles_hide_label_and_hidden_list() {
        use crate::context_menu::gateway_menu::render_sidebar_menus;
        use crate::model::{
            AgentCardModel, FleetAgentRow, FleetMachineGroup, encode_fleet_agent_target,
        };

        let mut state = SidebarState {
            agents: vec![
                AgentCardModel {
                    profile: "alpha".into(),
                    display_name: "Alpha".into(),
                    ..Default::default()
                },
                AgentCardModel {
                    profile: "scout".into(),
                    display_name: "Scout".into(),
                    ..Default::default()
                },
            ],
            fleet_groups: vec![FleetMachineGroup {
                connection_id: "lab".into(),
                label: "Lab".into(),
                agents: vec![FleetAgentRow {
                    connection_id: "lab".into(),
                    profile: "ops".into(),
                    target_profile: "ops".into(),
                    display_name: "Ops".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!open_agent_menu(&mut state, "   ", point(px(1.0), px(2.0))));
        assert!(open_agent_menu(
            &mut state,
            " scout ",
            point(px(f32::NAN), px(12.0))
        ));
        assert_eq!(
            state
                .gateway_menu
                .as_ref()
                .and_then(|m| m.agent_key.as_deref()),
            Some("scout")
        );
        assert_eq!(
            state
                .gateway_menu
                .as_ref()
                .and_then(|m| m.connection_id.as_deref()),
            None
        );
        assert!(!open_agent_menu(
            &mut state,
            "scout",
            point(px(0.0), px(12.0))
        ));
        let fleet_key = encode_fleet_agent_target("lab", "ops");
        state.hidden_agents = vec!["scout".into(), fleet_key.clone()];
        assert_eq!(
            hidden_agent_entries(&state),
            vec![
                ("scout".into(), "Scout".into()),
                (fleet_key.clone(), "Ops".into())
            ]
        );

        let handler = action_handler(|_, _, _| {});
        for theme in [Theme::dark(), Theme::light()] {
            assert_eq!(render_sidebar_menus(&state, &theme, &handler).len(), 1);
        }
        let b_fleet = Rc::strong_count(&handler);
        let fleet_card = with_card_clicks(
            div().id("fleet-card-test"),
            &fleet_key,
            SidebarAction::SelectAgent(fleet_key.clone()),
            false,
            &handler,
        );
        assert_eq!(Rc::strong_count(&handler) - b_fleet, 2);
        drop(fleet_card);
        assert!(state.apply(SidebarAction::DismissContextMenu));
        assert!(state.gateway_menu.is_none());
    }
}
