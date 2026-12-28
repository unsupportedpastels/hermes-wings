//! Deferred context menu for the sidebar gateway/machine header row.
//!
//! Uses [`wings_ui::menu::deferred_anchored_menu`] (backed by
//! [`wings_ui::z_order::deferred_layer`] at `z_order::POPOVER`) with theme
//! tokens and generated icons only.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Point, Styled, Window, point,
};
use wings_ui::Theme;
use wings_ui::menu::{CONTEXT_MENU_MIN_WIDTH, deferred_anchored_menu, menu_surface};
use wings_ui::z_order;

use crate::context_menu::context_submenu::sanitize_anchor;
use crate::model::{SidebarAction, SidebarActionHandler, SidebarState};

const MENU_OFFSET_Y_PX: f32 = 4.0;

/// User-facing label for the gateway header rename menu entry.
pub(crate) const RENAME_SERVER_LABEL: &str = "Rename server…";

/// Profile/machine actions offered from the gateway and agent context menus (`M-19`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileMenuKind {
    EditSoul,
    RemoteOverride,
    /// Opens the agent's own page.
    ManageAgent,
    /// Opens a new window on the agent.
    NewWindow,
    /// Saves the agent as a `.tar.gz` archive.
    ExportAgent,
    /// Opens the agent's live Screen.
    OpenScreen,
    /// Opens the agent's own chat in a tab.
    OpenChatTab,
    /// Opens the newest chat its list would show, in a tab.
    OpenRecentChat,
    /// Opens this chat of the agent, such as one that waits for an answer.
    OpenChat(String),
    SetPinned(bool),
    /// Opens the agent's name, look and description for editing.
    EditAgent,
    /// Files the agent in a section; `None` takes it out.
    FileInSection(Option<String>),
    /// Makes a section with this name and files the agent in it.
    NewSection(String),
    SetScreenAutoOpen(bool),
    /// Opens the list of group chats the agent can join or leave.
    ManageGroups,
    SetActivityNotes(bool),
    /// Folds or unfolds a section heading.
    FoldSection(String),
}

/// Target and kind for a profile/machine menu action (`M-19`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileMenuAction {
    /// Saved connection ID, or `None` for the primary gateway.
    pub connection_id: Option<String>,
    /// Target profile slug, or `None` for the active profile.
    pub profile: Option<String>,
    /// Action requested by the user.
    pub kind: ProfileMenuKind,
}

/// Active deferred context menu opened for a gateway/machine header row or agent card.
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarGatewayMenu {
    /// Target saved connection ID, or `None` for the primary gateway row.
    pub connection_id: Option<String>,
    /// Viewport anchor point where the menu was triggered.
    pub anchor: Point<Pixels>,
    /// When `Some`, renders the agent-card menu for this profile/fleet key instead of the gateway menu.
    pub(crate) agent_key: Option<String>,
    /// The menu hangs from the card's three-dot button instead of the pointer.
    pub(crate) from_button: bool,
}

fn dismiss_sibling_menus(state: &mut SidebarState) -> bool {
    let closed_filter = state.close_filter_menu();
    let closed_ctx = state.context_menu.take().is_some();
    let closed_sub = state.active_submenu.take().is_some();
    let closed_proj = state.project_menu.take().is_some();
    closed_filter | closed_ctx | closed_sub | closed_proj
}

/// Opens (or replaces) the gateway header context menu and dismisses sibling sidebar menus.
pub(crate) fn open(
    state: &mut SidebarState,
    connection_id: Option<String>,
    anchor: Point<Pixels>,
) -> bool {
    let closed = dismiss_sibling_menus(state);
    let next = Some(SidebarGatewayMenu {
        connection_id: connection_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty()),
        anchor: sanitize_anchor(anchor),
        agent_key: None,
        from_button: false,
    });
    if state.gateway_menu == next {
        closed
    } else {
        state.gateway_menu = next;
        true
    }
}

/// Opens (or replaces) the deferred agent-card context menu for `key` (`#8a`),
/// sharing `gateway_menu` so Escape, shortcut guards, and sibling menu dismissal
/// stay consistent across the sidebar without extra state fields.
pub(crate) fn open_agent(state: &mut SidebarState, key: &str, anchor: Point<Pixels>) -> bool {
    open_agent_at(state, key, anchor, false)
}

/// Opens the agent menu hanging from the card's three-dot button.
pub(crate) fn open_actions(state: &mut SidebarState, key: &str, anchor: Point<Pixels>) -> bool {
    open_agent_at(state, key, anchor, true)
}

fn open_agent_at(
    state: &mut SidebarState,
    key: &str,
    anchor: Point<Pixels>,
    from_button: bool,
) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return false;
    }
    let closed = dismiss_sibling_menus(state);
    let next = Some(SidebarGatewayMenu {
        connection_id: None,
        anchor: sanitize_anchor(anchor),
        agent_key: Some(trimmed.to_owned()),
        from_button,
    });
    if state.gateway_menu == next {
        closed
    } else {
        state.gateway_menu = next;
        true
    }
}

/// Dismisses `gateway_menu` when it targets an agent absent from the current sidebar roster.
pub(crate) fn prune_missing_agent(state: &mut SidebarState, prune_fleet: bool) -> bool {
    let Some(key) = state
        .gateway_menu
        .as_ref()
        .and_then(|m| m.agent_key.as_deref())
    else {
        return false;
    };
    let present = match crate::model::decode_fleet_agent_target(key) {
        Some((machine, profile)) => {
            !prune_fleet
                || state.fleet_groups.iter().any(|g| {
                    g.connection_id == machine
                        && (g.deferred || g.agents.iter().any(|a| a.profile == profile))
                })
        }
        None => state.agents.iter().any(|a| a.profile == key),
    };
    if present {
        false
    } else {
        state.gateway_menu = None;
        true
    }
}

/// Builds the right-click handler for a gateway/machine header row.
pub(crate) fn on_right_click(
    handler: &SidebarActionHandler,
    connection_id: Option<String>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let handler = Rc::clone(handler);
    move |event, window, cx| {
        cx.stop_propagation();
        handler(
            SidebarAction::OpenGatewayMenu {
                connection_id: connection_id.clone(),
                anchor: event.position,
            },
            window,
            cx,
        );
    }
}

fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

pub(crate) fn menu_surface_shell(
    selector: &'static str,
    theme: &Theme,
    handler: &SidebarActionHandler,
    content: Div,
) -> Div {
    let dismiss_handler = Rc::clone(handler);
    menu_surface(theme)
        .min_w(px(CONTEXT_MENU_MIN_WIDTH))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .debug_selector(move || selector.to_owned())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_mouse_down(MouseButton::Right, stop_mouse_down)
        .on_mouse_down_out(move |_, window, cx| {
            dismiss_handler(SidebarAction::DismissContextMenu, window, cx);
        })
        .child(content)
}

/// Renders any active sidebar context menu overlays (session and/or gateway).
pub(crate) fn render_sidebar_menus(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Vec<Deferred> {
    let mut out = Vec::new();
    if let Some(menu) = state.context_menu.as_ref() {
        out.push(crate::context_menu::render_context_menu_with_state(
            state, menu, theme, handler,
        ));
    }
    if let Some(menu) = state.gateway_menu.as_ref() {
        if let Some(agent_key) = menu.agent_key.as_deref() {
            out.push(crate::agents::agent_menu::render_agent_menu(
                state, agent_key, menu, theme, handler,
            ));
        } else if let Some(surface) =
            crate::agents::fleet_machine::menu_surface_for(state, menu, theme, handler)
        {
            out.push(deferred_anchored_menu(
                Anchor::TopLeft,
                menu.anchor,
                Some(point(px(0.0), px(MENU_OFFSET_Y_PX))),
                surface,
                z_order::POPOVER,
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui::IntoElement;

    use super::*;
    use crate::agents::render_gateway_header_with_style;
    use crate::model::{HostConnectionState, SidebarAction, SidebarStyle};
    use crate::view::render_sidebar_with_overlays;

    #[test]
    fn open_gateway_menu_dismisses_siblings_sanitizes_anchor_and_dismisses_cleanly() {
        let mut state = SidebarState::default();
        assert!(state.apply(SidebarAction::OpenContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            anchor: point(px(10.0), px(20.0)),
        }));
        state.project_menu = Some("p_12345678".into());
        state.filter.menu_open = true;

        assert!(state.apply(SidebarAction::OpenGatewayMenu {
            connection_id: Some("   ".into()),
            anchor: point(px(f32::NAN), px(44.0)),
        }));
        assert_eq!(
            state.gateway_menu,
            Some(SidebarGatewayMenu {
                connection_id: None,
                anchor: point(px(0.0), px(44.0)),
                agent_key: None,
                from_button: false,
            })
        );
        assert!(state.context_menu.is_none());
        assert!(state.project_menu.is_none());
        assert!(!state.filter.menu_open);

        // Re-opening at the exact same normalized anchor is a no-op.
        assert!(!state.apply(SidebarAction::OpenGatewayMenu {
            connection_id: None,
            anchor: point(px(0.0), px(44.0)),
        }));

        // Opening session or project menu dismisses gateway menu.
        assert!(state.apply(SidebarAction::OpenContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            anchor: point(px(12.0), px(24.0)),
        }));
        assert!(state.gateway_menu.is_none());

        assert!(state.apply(SidebarAction::OpenGatewayMenu {
            connection_id: Some(" lab-1 ".into()),
            anchor: point(px(30.0), px(60.0)),
        }));
        assert_eq!(
            state
                .gateway_menu
                .as_ref()
                .and_then(|m| m.connection_id.as_deref()),
            Some("lab-1")
        );

        assert!(state.apply(SidebarAction::OpenProjectMenu("p_12345678".into())));
        assert!(state.gateway_menu.is_none());

        // RenameGateway and ToggleGateway and DismissContextMenu all clear gateway_menu.
        for dismiss in [
            SidebarAction::DismissContextMenu,
            SidebarAction::RenameGateway {
                connection_id: None,
            },
            SidebarAction::ToggleGateway,
            SidebarAction::ToggleFilterMenu,
        ] {
            assert!(state.apply(SidebarAction::OpenGatewayMenu {
                connection_id: None,
                anchor: point(px(16.0), px(32.0)),
            }));
            assert!(state.apply(dismiss));
            assert!(state.gateway_menu.is_none());
        }
        assert!(!state.apply(SidebarAction::DismissContextMenu));
    }

    #[test]
    fn gateway_menu_surface_and_sidebar_overlay_render_cleanly() {
        let menu = SidebarGatewayMenu {
            connection_id: None,
            anchor: point(px(20.0), px(40.0)),
            agent_key: None,
            from_button: false,
        };
        let state = SidebarState {
            host_label: Some("homelab.example.test".into()),
            host_status: HostConnectionState::Connected,
            gateway_menu: Some(menu),
            ..SidebarState::default()
        };
        let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
        for theme in [Theme::dark(), Theme::light()] {
            assert_eq!(render_sidebar_menus(&state, &theme, &handler).len(), 1);
            let _ = render_gateway_header_with_style(
                "homelab.example.test".into(),
                HostConnectionState::Connected,
                true,
                SidebarStyle::default(),
                &theme,
                &handler,
            )
            .into_any_element();
            let _ = render_sidebar_with_overlays(&state, None, &theme, &handler, None)
                .into_any_element();
        }
        assert!(
            render_sidebar_menus(&SidebarState::default(), &Theme::dark(), &handler).is_empty()
        );

        let src = include_str!("gateway_menu.rs");
        assert!(!src.contains(concat!(".absol", "ute()")));
        assert!(src.contains("deferred_anchored_menu"));
        assert_eq!(RENAME_SERVER_LABEL, "Rename server…");
    }
}
