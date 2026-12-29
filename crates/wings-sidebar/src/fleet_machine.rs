//! Interactive parts of another machine's card: its heading, menus and agents' chats.

use std::rc::Rc;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    AnyElement, App, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::{format_plural, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::icon::icon;

use super::device_menu::{self, DevicePanel};
use super::fleet_group::fleet_row_target_key;
use super::{DEVICE_ACTION_HEIGHT_PX, DEVICE_CARET_WIDTH_PX, DEVICE_ROW_GAP_PX};
use crate::context_menu::gateway_menu::SidebarGatewayMenu;
use crate::fleet_state::{ChatOp, FleetAction, RemoteChats};
use crate::model::{
    AGENT_CHAT_CAP, FleetMachineGroup, HostConnectionState, ProjectAction, SidebarAction,
    SidebarActionHandler, SidebarState, item_id, on_click_action,
};
use crate::scroll_focus::observe_row;
use crate::sidebar_states::{render_load_error, render_skeleton_rows};
use crate::tip::{text_with, tip};
use crate::waiting;
use crate::windowed::{Look, chat_rows};

/// Hover group of one machine heading.
const HEADING_GROUP: &str = "sidebar-machine-heading";
/// Chats listed before "Show more", as for this machine's agents.
const CHAT_CAP: usize = AGENT_CHAT_CAP;

fn fleet(action: FleetAction) -> SidebarAction {
    SidebarAction::Fleet(action)
}

/// The status at rest; three dots in its place while the heading is hovered or its menu is open.
/// Clicking opens the machine's menu.
pub(crate) fn status_menu_button(
    id: SharedString,
    slot: Div,
    menu_open: bool,
    theme: &Theme,
    open: impl Fn(gpui::Point<gpui::Pixels>, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let ring = theme.focus_ring();
    let selector = id.clone();
    let dots = div()
        .flex()
        .items_center()
        .justify_center()
        .w(px(spacing::PORTAL_TARGET_MIN))
        .h_full()
        .ml(px(-spacing::PORTAL_TARGET_MIN))
        .child(icon(
            Icon::MoreHorizontal,
            spacing::PORTAL_ICON_SIZE,
            theme.text_secondary(),
        ));
    let (slot, dots) = if menu_open {
        (slot.opacity(0.0), dots)
    } else {
        (
            slot.group_hover(HEADING_GROUP, |s| s.opacity(0.0)),
            dots.opacity(0.0)
                .group_hover(HEADING_GROUP, |s| s.opacity(1.0)),
        )
    };
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .flex_none()
        .flex()
        .items_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .role(Role::Button)
        .aria_label(strings::SHELL_GATEWAY_MENU_GATEWAY)
        .tab_index(0)
        .focus(move |s| s.border_color(ring))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            open(event.position(), window, cx);
        })
        .child(slot)
        .child(dots)
}

/// Marks `heading` as the group [`status_menu_button`] listens to.
pub(crate) fn heading_group(heading: Stateful<Div>) -> Stateful<Div> {
    heading.group(HEADING_GROUP)
}

fn status_label(group: &FleetMachineGroup, theme: &Theme) -> &'static str {
    super::fleet_group::fleet_header_status(group.status, group.deferred, theme).3
}

fn small_button(
    id: SharedString,
    glyph: Icon,
    width: f32,
    enabled: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let (hover, ring, selector) = (theme.sidebar_hover(), theme.focus_ring(), id.clone());
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .role(Role::Button)
        .flex_none()
        .w(px(width))
        .h(px(DEVICE_ACTION_HEIGHT_PX))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .map(|el| {
            if enabled {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .tab_index(0)
                    .focus(move |s| s.border_color(ring))
            } else {
                el.opacity(theme.opacity_disabled())
            }
        })
        .child(icon(glyph, spacing::PORTAL_ICON_SIZE, theme.sidebar_meta()))
}

/// Makes a machine's heading fold its agents, open its menu and start an agent there.
///
/// `name` is the dot and label, `status` the resting status slot.
pub(crate) fn machine_heading(
    group: &FleetMachineGroup,
    name: Div,
    status: Div,
    index: usize,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let id = group.connection_id.clone();
    let open = state.fleet.is_open(&id) || state.is_searching();
    let menu_open = state
        .gateway_menu
        .as_ref()
        .is_some_and(|m| m.connection_id.as_deref() == Some(id.as_str()));
    let toggle = || fleet(FleetAction::ToggleMachine(id.clone()));
    let open_menu = {
        let (handler, id) = (Rc::clone(handler), id.clone());
        move |anchor, window: &mut Window, cx: &mut App| {
            let connection_id = id.clone();
            let action = FleetAction::OpenMenu {
                connection_id,
                anchor,
            };
            handler(fleet(action), window, cx);
        }
    };
    let right_click = open_menu.clone();
    let count = group.agents.len();
    let keys = group.agents.iter().map(|r| fleet_row_target_key(group, r));
    let hidden_wait = (!open).then(|| waiting::among(state, keys)).flatten();
    let ready = group.status == HostConnectionState::Connected && !group.deferred;
    let add_tip = if ready {
        strings::PROFILES_NEW_PROFILE.to_owned()
    } else {
        let waiting = status_label(group, theme);
        format!("{} \u{b7} {waiting}", strings::PROFILES_NEW_PROFILE)
    };
    let toggle_tip = if open {
        "shell.gatewayMenu.collapseAgentsFor"
    } else {
        "shell.gatewayMenu.expandAgentsFor"
    };
    let (hover, ring) = (theme.sidebar_hover(), theme.focus_ring());
    let add = small_button(
        format!("sidebar-fleet-add-{id}").into(),
        Icon::Plus,
        DEVICE_ACTION_HEIGHT_PX,
        ready,
        theme,
    )
    .aria_label(add_tip.clone())
    .timed_tooltip(TipKind::Instant, tip(add_tip, theme))
    .when(ready, |el| {
        let action = fleet(FleetAction::NewAgent(id.clone()));
        el.on_click(on_click_action(handler, action))
    });
    let caret = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    let selector = format!("sidebar-fleet-row-{id}");
    heading_group(div().id(item_id("sidebar-fleet-heading", &id, index)))
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(spacing::PORTAL_DEVICE_HEADING_GAP))
        .rounded(px(radius::PORTAL_SIDEBAR_MACHINE_RADIUS))
        .hover(move |s| s.bg(hover))
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            right_click(event.position, window, cx);
        })
        .child(
            div()
                .id(item_id("sidebar-fleet-row", &id, index))
                .debug_selector(move || selector.clone())
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(DEVICE_ROW_GAP_PX))
                .rounded(px(radius::PORTAL_SIDEBAR_MACHINE_RADIUS))
                .border_1()
                .border_color(theme.transparent())
                .cursor_pointer()
                .role(Role::Button)
                .aria_label(group.label.clone())
                .tab_index(0)
                .focus(move |s| s.border_color(ring))
                .on_click(on_click_action(handler, toggle()))
                .child(name)
                .children(
                    hidden_wait
                        .map(|a| waiting::dot(a, format!("sidebar-fleet-waiting-{id}"), theme)),
                )
                .when(!open && count > 0, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                            .text_color(theme.sidebar_meta())
                            .child(format_plural("agents.agentsCount", count).unwrap_or_default()),
                    )
                }),
        )
        .child(status_menu_button(
            format!("sidebar-fleet-menu-{id}").into(),
            status,
            menu_open,
            theme,
            open_menu,
        ))
        .child(add)
        .child(
            small_button(
                format!("sidebar-fleet-caret-{id}").into(),
                caret,
                DEVICE_CARET_WIDTH_PX,
                true,
                theme,
            )
            .aria_label(text_with(toggle_tip, &[("device", &group.label)]))
            .timed_tooltip(
                TipKind::Instant,
                tip(text_with(toggle_tip, &[("device", &group.label)]), theme),
            )
            .on_click(on_click_action(handler, toggle())),
        )
}

/// Requests about a chat on another machine, addressed to that machine.
pub(crate) fn owned_handler(key: &str, handler: &SidebarActionHandler) -> SidebarActionHandler {
    let (key, handler) = (key.to_owned(), Rc::clone(handler));
    Rc::new(move |action, window, cx| {
        let agent = key.clone();
        let chat = |session, op| FleetAction::Chat {
            agent: key.clone(),
            session,
            op,
        };
        let action = match action {
            SidebarAction::SelectSession(session) => FleetAction::OpenChat { agent, session },
            SidebarAction::OpenSessionInNewTab(id) => chat(id, ChatOp::OpenTab),
            SidebarAction::OpenSessionInNewWindow(id) => chat(id, ChatOp::OpenWindow),
            SidebarAction::RenameSession(id) => chat(id, ChatOp::Rename),
            SidebarAction::DeleteSession(id) => chat(id, ChatOp::Delete),
            SidebarAction::ToggleUnread(id) => chat(id, ChatOp::ToggleUnread),
            SidebarAction::UnarchiveSession(id) => chat(id, ChatOp::Unarchive),
            SidebarAction::BranchSession(id) => chat(id, ChatOp::Branch),
            SidebarAction::ExportSession(id) => chat(id, ChatOp::Export),
            SidebarAction::MoveSessionToProject {
                session_id,
                project_id,
            } => chat(session_id, ChatOp::Move(project_id)),
            SidebarAction::OpenOwnedContextMenu(session, _, anchor, _) => {
                FleetAction::OpenChatMenu {
                    agent,
                    session,
                    anchor,
                }
            }
            SidebarAction::OpenContextMenu {
                session_id, anchor, ..
            } => FleetAction::OpenChatMenu {
                agent,
                session: session_id,
                anchor,
            },
            SidebarAction::SetPinned { session_id, pinned } => FleetAction::PinChat {
                agent,
                session: session_id,
                pinned,
            },
            SidebarAction::TogglePin(session) => FleetAction::TogglePin { agent, session },
            SidebarAction::ArchiveSession(session) => FleetAction::ArchiveChat { agent, session },
            SidebarAction::Project(ProjectAction::OpenCreate {
                mut owner,
                move_session,
            }) => {
                owner.profile = agent;
                let create = ProjectAction::OpenCreate {
                    owner,
                    move_session,
                };
                return handler(SidebarAction::Project(create), window, cx);
            }
            // These change this window only.
            local @ (SidebarAction::SetSessionColor { .. }
            | SidebarAction::CopySessionId(_)
            | SidebarAction::SetContextSubmenu(_)
            | SidebarAction::DismissContextMenu
            | SidebarAction::ToggleTabBar) => return handler(local, window, cx),
            _ => return,
        };
        handler(fleet(action), window, cx);
    })
}

/// The name of agent `key` as its own machine lists it.
pub(crate) fn agent_label(state: &SidebarState, key: &str) -> String {
    let Some((machine, profile)) = crate::model::decode_fleet_agent_target(key) else {
        return key.to_owned();
    };
    let group = state
        .fleet_groups
        .iter()
        .find(|g| g.connection_id == machine);
    group
        .and_then(|g| g.agents.iter().find(|a| a.target_profile == profile))
        .map(|a| a.display_name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or(profile)
        .to_owned()
}

/// The chats of agent `key` on another machine, or `None` while they are folded.
pub(crate) fn agent_chats(
    key: &str,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<AnyElement> {
    if !state.fleet.agent_open(key) {
        return None;
    }
    let body = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .py(px(spacing::PORTAL_SIDEBAR_CHATS_PAD))
        .debug_selector(|| "sidebar-fleet-chats".to_owned());
    let mut body = body;
    // The fleet card has a flat chat list. Show the sharing action only for project rows
    // on a machine that explicitly reports membership and has another agent to choose.
    if let Some(crate::fleet_state::RemoteProjects::Loaded(projects)) =
        state.fleet.projects.get(key)
        && let Some((machine, _)) = crate::model::decode_fleet_agent_target(key)
        && state
            .fleet_groups
            .iter()
            .any(|g| g.connection_id == machine && g.agents.len() > 1)
    {
        for project in projects.iter().filter(|p| !p.agents.is_empty()) {
            let target = crate::model::ProjectTarget {
                id: project.id.clone(),
                owner: Some(crate::model::ProjectOwner {
                    profile: key.to_owned(),
                    connection_id: None,
                }),
            };
            let action = SidebarAction::Project(ProjectAction::Share(target));
            let select = format!("fleet-share-{}", project.id);
            let label = strings::SIDEBAR_PROJECTS_SHARE_AGENTS;
            let hover = theme.sidebar_hover();
            body = body.child(
                div()
                    .id(item_id("fleet-share", &format!("{key}:{}", project.id), 0))
                    .debug_selector(move || select.clone())
                    .role(Role::Button)
                    .aria_label(format!("{label}: {}", project.name))
                    .cursor_pointer()
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(4.))
                    .hover(move |s| s.bg(hover))
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.sidebar_meta())
                    .child(icon(Icon::Folder, 14., theme.sidebar_meta()))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(project.name.clone()),
                    )
                    .child(label)
                    .on_click(on_click_action(handler, action)),
            );
        }
    }
    let rows = match state.fleet.chats.get(key) {
        None | Some(RemoteChats::Loading) => {
            return Some(body.child(render_skeleton_rows(theme)).into_any_element());
        }
        Some(RemoteChats::Failed) => {
            let retry = fleet(FleetAction::RetryChats(key.to_owned()));
            return Some(
                body.child(render_load_error(retry, theme, handler))
                    .into_any_element(),
            );
        }
        Some(RemoteChats::Loaded(rows)) => rows,
    };
    let query = state.normalized_query();
    let shown: Vec<_> = rows
        .iter()
        .filter(|r| !r.archived)
        .filter(|r| query.is_empty() || r.display_title().to_lowercase().contains(&query))
        .collect();
    if shown.is_empty() {
        return Some(
            body.child(
                div()
                    .pl(px(spacing::PORTAL_SIDEBAR_CHAT_TITLE))
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                    .text_color(theme.sidebar_meta())
                    .child(strings::SIDEBAR_NO_SESSIONS),
            )
            .into_any_element(),
        );
    }
    let all = state.fleet.all_chats.contains(key) || !query.is_empty();
    let hidden = shown.len().saturating_sub(CHAT_CAP);
    let limit = if all { shown.len() } else { CHAT_CAP };
    let owned = owned_handler(key, handler);
    let look = Look {
        scope: "fleet",
        style: state.sidebar_style,
        colors: None,
        theme,
    };
    let id = item_id("sidebar-fleet-list", key, 0);
    let mut body = chat_rows(body, id, shown.into_iter().take(limit), look, &owned);
    if hidden > 0 && query.is_empty() {
        let toggle = fleet(FleetAction::ShowAllChats(key.to_owned()));
        let more = crate::sidebar_states::show_more_row(
            item_id("sidebar-fleet-more", key, 0),
            (!all).then_some(hidden),
            state.sidebar_style,
            theme,
            on_click_action(handler, toggle),
        );
        body = body.child(observe_row(item_id("focus-fleet-more", key, 0), more));
    }
    Some(body.into_any_element())
}

/// The menu open on a machine.
pub(crate) fn menu_surface_for(
    state: &SidebarState,
    menu: &SidebarGatewayMenu,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<DevicePanel> {
    let (selector, menu) = match menu.connection_id.as_deref() {
        Some(id) => {
            let group = state.fleet_groups.iter().find(|g| g.connection_id == id)?;
            (
                "sidebar-fleet-menu",
                device_menu::other_machine(group, state),
            )
        }
        None => ("sidebar-gateway-menu", device_menu::own_machine(state)),
    };
    Some(DevicePanel {
        selector,
        menu,
        theme: *theme,
        handler: Rc::clone(handler),
    })
}

/// Why a machine that needs a sign-in is not connected, with the button that starts one.
pub(crate) fn sign_in_row(
    id: &str,
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    if !state.fleet.needs_sign_in.contains(id) {
        return None;
    }
    let busy = state.fleet.signing_in.contains(id);
    let label = if busy {
        strings::COMMON_CANCEL
    } else {
        strings::REDESIGN_CLOUD_MACHINES_SIGN_IN_AGAIN
    };
    let selector = format!("sidebar-fleet-sign-in-{id}");
    let sign_in = button(
        SharedString::from(selector.clone()),
        label,
        ButtonVariant::Secondary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(move || selector.clone())
    .tab_index(0)
    .on_click(on_click_action(
        handler,
        fleet(FleetAction::SignIn(id.to_owned())),
    ));
    let note = state.fleet.notes.get(id).cloned().unwrap_or_default();
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(spacing::PORTAL_SPACE_COMPACT))
            .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
            .pr(px(spacing::PORTAL_SPACE_TIGHT))
            .pb(px(spacing::PORTAL_SPACE_TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                    .text_color(theme.sidebar_meta())
                    .child(wings_ui::one_line(note)),
            )
            .child(sign_in),
    )
}
