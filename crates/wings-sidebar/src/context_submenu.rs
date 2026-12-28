//! `Move to project` submenu resolution, state helpers, and deferred rendering
//! matching Desktop `session-actions-menu.tsx:312-462` (`413abfc6c77`).

use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Div, InteractiveElement, ParentElement, Pixels, Point, SharedString,
    StatefulInteractiveElement, Styled, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_CHECK_SIZE_PX, MENU_MIN_WIDTH, MENU_PADDING, MENU_ROW_MIN_HEIGHT, MENU_ROW_PX, menu_row,
    menu_row_base, menu_surface,
};

use crate::fleet_state::RemoteProjects;
use crate::model::{
    BranchClusterModel, ChatRowModel, ContextSubmenu, ProjectAction, ProjectOwner, ProjectRowModel,
    SidebarAction, SidebarActionHandler, SidebarContextMenu, SidebarState, item_id,
    on_click_action, parse_project_color,
};
use crate::rows::project_row_icon;

const SUBMENU_DARK_BORDER_Y_PX: f32 = 2.0;
const SUBMENU_HEADING_PT_PX: f32 = 6.0;
const SUBMENU_HEADING_PB_PX: f32 = 4.0;
const DEFAULT_PROFILE: &str = "default";

/// Single project entry displayed inside the `Move to project` submenu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MoveToProjectItem {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) icon: Option<String>,
    pub(crate) color: Option<String>,
    pub(crate) active: bool,
}

/// Snapshot of projects and current assignment for the open `Move to project` submenu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MoveToProjectMenuData {
    pub(crate) agent_label: String,
    pub(crate) items: Vec<MoveToProjectItem>,
    pub(crate) current_project_id: Option<String>,
    /// Shown instead of the projects while they cannot be.
    pub(crate) note: Option<&'static str>,
}

pub(crate) fn sanitize_anchor(anchor: Point<Pixels>) -> Point<Pixels> {
    let finite = |value: Pixels| {
        if design(value).is_finite() {
            value
        } else {
            px(0.0)
        }
    };
    point(finite(anchor.x), finite(anchor.y))
}

/// Opens (or replaces) the session context menu and resets sibling sidebar menus.
pub(crate) fn open_context_menu(
    state: &mut SidebarState,
    session_id: String,
    pinned: bool,
    anchor: Point<Pixels>,
) -> bool {
    let closed_filter = state.close_filter_menu();
    let closed_proj = state.project_menu.take().is_some();
    let closed_gw = state.gateway_menu.take().is_some();
    (state.fleet.menu_chat, state.menu_chat_open) = (None, false);
    let archived = state.is_session_archived(&session_id);
    let next = Some(SidebarContextMenu {
        session_id,
        pinned,
        archived,
        anchor: sanitize_anchor(anchor),
    });
    let closed_sub = state.active_submenu.take().is_some();
    if state.context_menu == next {
        closed_filter | closed_sub | closed_proj | closed_gw
    } else {
        state.context_menu = next;
        true
    }
}

/// Sets the active context submenu (always `None` when no context menu is open).
pub(crate) fn set_context_submenu(
    state: &mut SidebarState,
    submenu: Option<ContextSubmenu>,
) -> bool {
    let next = state.context_menu.is_some().then_some(submenu).flatten();
    std::mem::replace(&mut state.active_submenu, next) != next
}

/// Sets whether the `Move to project` submenu is open (leaves `Appearance` open on `false`).
pub(crate) fn set_move_submenu_open(state: &mut SidebarState, open: bool) -> bool {
    if open {
        set_context_submenu(state, Some(ContextSubmenu::MoveToProject))
    } else if state.active_submenu == Some(ContextSubmenu::MoveToProject) {
        set_context_submenu(state, None)
    } else {
        false
    }
}

/// Opens a submenu from its row. A click leaves one open that the pointer opened, as on main.
pub(crate) const fn open_submenu(submenu: ContextSubmenu) -> SidebarAction {
    SidebarAction::SetContextSubmenu(Some(submenu))
}

/// Returns the action for a project row, or `None` when the session is already in that project.
pub(crate) fn move_project_item_action(
    session_id: &str,
    item: &MoveToProjectItem,
) -> Option<SidebarAction> {
    (!item.active).then(|| SidebarAction::MoveSessionToProject {
        session_id: session_id.to_owned(),
        project_id: Some(item.id.clone()),
    })
}

/// Returns the action emitted by the `Remove from project` row.
pub(crate) fn remove_from_project_action(session_id: &str) -> SidebarAction {
    SidebarAction::MoveSessionToProject {
        session_id: session_id.to_owned(),
        project_id: None,
    }
}

fn trimmed_profile(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn row_matches(row: &ChatRowModel, session_id: &str) -> bool {
    row.id == session_id || row.matches_stored_id(session_id)
}

fn cluster_matching_row<'a>(
    clusters: &'a [BranchClusterModel],
    session_id: &str,
) -> Option<&'a ChatRowModel> {
    clusters
        .iter()
        .flat_map(|c| std::iter::once(&c.parent).chain(c.children.iter()))
        .find(|r| row_matches(r, session_id))
}

fn project_matching_row<'a>(
    project: &'a ProjectRowModel,
    session_id: &str,
) -> Option<&'a ChatRowModel> {
    cluster_matching_row(&project.clusters, session_id)
        .or_else(|| project.sessions.iter().find(|r| row_matches(r, session_id)))
}

fn owner_in_map<'a, T>(
    map: &'a HashMap<String, Vec<T>>,
    find_row: impl Fn(&'a [T]) -> Option<&'a ChatRowModel>,
) -> Option<&'a str> {
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    for key in keys {
        if let Some(items) = map.get(key)
            && let Some(row) = find_row(items)
        {
            return trimmed_profile(row.profile.as_deref()).or_else(|| trimmed_profile(Some(key)));
        }
    }
    None
}

fn resolve_owner_profile<'a>(state: &'a SidebarState, session_id: &str) -> &'a str {
    let direct = state
        .pinned
        .iter()
        .find(|r| row_matches(r, session_id))
        .or_else(|| cluster_matching_row(&state.clusters, session_id))
        .or_else(|| {
            state
                .projects
                .iter()
                .find_map(|p| project_matching_row(p, session_id))
        })
        .and_then(|r| trimmed_profile(r.profile.as_deref()));
    direct
        .or_else(|| {
            owner_in_map(&state.agent_projects, |ps| {
                ps.iter().find_map(|p| project_matching_row(p, session_id))
            })
        })
        .or_else(|| {
            owner_in_map(&state.agent_clusters, |cs| {
                cluster_matching_row(cs, session_id)
            })
        })
        .or_else(|| trimmed_profile(state.selected_agent.as_deref()))
        .unwrap_or(DEFAULT_PROFILE)
}

/// Resolves the `Move to project` submenu items for `session_id` from `state` without RPCs.
pub(crate) fn resolve_move_to_project_menu(
    state: &SidebarState,
    session_id: &str,
) -> MoveToProjectMenuData {
    if let Some((agent, _)) = &state.fleet.menu_chat {
        return remote_projects(state, agent, session_id);
    }
    let owner = resolve_owner_profile(state, session_id);
    let selected = state
        .agents
        .iter()
        .any(|a| a.profile == owner && a.selected)
        || state.selected_agent.as_deref() == Some(owner);
    let fallback_root = state.selected_agent.is_none() && state.agent_projects.is_empty();
    let projects = if fallback_root {
        state.projects.as_slice()
    } else {
        state.projects_slice_for(owner, selected)
    };
    menu_of(owner.to_owned(), projects, session_id)
}

fn remote_projects(state: &SidebarState, agent: &str, session_id: &str) -> MoveToProjectMenuData {
    let label = crate::agents::fleet_machine::agent_label(state, agent);
    let note = match state.fleet.projects.get(agent) {
        Some(RemoteProjects::Loaded(projects)) => return menu_of(label, projects, session_id),
        Some(RemoteProjects::Failed) => strings::ERRORS_GENERIC_FAILURE,
        Some(RemoteProjects::Loading) | None => strings::COMMON_LOADING,
    };
    MoveToProjectMenuData {
        agent_label: label,
        note: Some(note),
        ..MoveToProjectMenuData::default()
    }
}

fn menu_of(
    agent_label: String,
    projects: &[ProjectRowModel],
    session_id: &str,
) -> MoveToProjectMenuData {
    let current_project_id = projects
        .iter()
        .find(|p| project_matching_row(p, session_id).is_some())
        .map(|p| p.id.clone());
    let items = projects
        .iter()
        .map(|p| MoveToProjectItem {
            active: current_project_id.as_deref() == Some(p.id.as_str()),
            id: p.id.clone(),
            name: p.name.clone(),
            icon: p.icon.clone(),
            color: p.color.clone(),
        })
        .collect();
    MoveToProjectMenuData {
        agent_label,
        items,
        current_project_id,
        note: None,
    }
}

/// The projects a chat can move to: id, name, and whether it is in that one now.
pub fn project_choices(state: &SidebarState, session_id: &str) -> Vec<(String, String, bool)> {
    let items = resolve_move_to_project_menu(state, session_id).items;
    items
        .into_iter()
        .map(|p| (p.id, p.name, p.active))
        .collect()
}

fn submenu_project_icon_color(color: Option<&str>, theme: &Theme) -> gpui::Hsla {
    color
        .and_then(parse_project_color)
        .unwrap_or_else(|| theme.text_tertiary())
}

/// Renders the `Move to project` submenu surface as a flex sibling inside the deferred popover.
pub(crate) fn render_move_to_project_submenu(
    session_id: &str,
    data: &MoveToProjectMenuData,
    max_height_px: f32,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let sub_id = "sidebar-ctx-move-project-submenu";
    let hover_bg = theme.floating_hover();
    let mut list = div()
        .w_full()
        .min_w_0()
        .px(px(MENU_PADDING))
        .flex()
        .flex_col();

    if !data.agent_label.is_empty() {
        list = list.child(
            div()
                .flex_none()
                .px(px(MENU_ROW_PX))
                .pt(px(SUBMENU_HEADING_PT_PX))
                .pb(px(SUBMENU_HEADING_PB_PX))
                .font_family(wings_ui::faces::body())
                .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                .text_color(theme.text_tertiary())
                .debug_selector(|| "sidebar-ctx-move-project-heading".to_owned())
                .child(SharedString::from(format!(
                    "{} {}",
                    data.agent_label,
                    strings::SIDEBAR_PROJECTS_SECTION_LABEL
                ))),
        );
    }

    if data.items.is_empty() && data.current_project_id.is_none() {
        list = list.child(
            menu_row_base(theme)
                .text_color(theme.text_tertiary())
                .debug_selector(|| "sidebar-ctx-move-project-empty".to_owned())
                .child(
                    div().min_w_0().flex_shrink(1.0).truncate().child(
                        data.note
                            .unwrap_or(strings::SIDEBAR_PROJECTS_MOVE_NO_PROJECTS),
                    ),
                ),
        );
    } else {
        for (idx, item) in data.items.iter().enumerate() {
            let selector = format!("sidebar-ctx-move-project-item-{}", item.id);
            let glyph = project_row_icon(item.icon.as_deref());
            let tint = submenu_project_icon_color(item.color.as_deref(), theme);
            let label = item.name.clone();
            let action = move_project_item_action(session_id, item);
            let nav_act = action.clone();
            let nav_label = label.clone();
            let row = menu_row_base(theme)
                .id(item_id("sidebar-ctx-move-project-item", &item.id, idx))
                .when_some(action, |el, act| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(on_click_action(handler, act))
                })
                .debug_selector(move || selector.clone())
                .child(icon(glyph, spacing::PORTAL_ICON_SIZE, tint))
                .child(div().min_w_0().flex_shrink(1.0).truncate().child(label))
                .when(item.active, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .ml_auto()
                            .pl(px(8.0))
                            .flex()
                            .items_center()
                            .child(icon(Icon::Check, MENU_CHECK_SIZE_PX, theme.text_primary())),
                    )
                });
            let wrapped = match nav_act {
                Some(act) => {
                    let h = Rc::clone(handler);
                    wings_ui::menu_nav::item(
                        sub_id,
                        nav_label,
                        hover_bg,
                        move |w, cx| h(act.clone(), w, cx),
                        row,
                    )
                }
                None => wings_ui::menu_nav::disabled_item(sub_id, nav_label, row),
            };
            list = list.child(wrapped);
        }
        if data.current_project_id.is_some() {
            let rem_act = remove_from_project_action(session_id);
            let h_rem = Rc::clone(handler);
            let rem_row = menu_row_base(theme)
                .id("sidebar-ctx-move-project-remove")
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .debug_selector(|| "sidebar-ctx-move-project-remove".to_owned())
                .on_click(on_click_action(handler, rem_act.clone()))
                .child(icon(
                    Icon::Close,
                    spacing::PORTAL_ICON_SIZE,
                    theme.text_tertiary(),
                ))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.0)
                        .truncate()
                        .child(strings::COMMON_REMOVE),
                );
            list = list.child(wings_ui::menu_nav::item(
                sub_id,
                strings::COMMON_REMOVE,
                hover_bg,
                move |w, cx| h_rem(rem_act.clone(), w, cx),
                rem_row,
            ));
        }
    }

    let owner = ProjectOwner {
        connection_id: None,
        profile: data.agent_label.clone(),
    };
    let new_act = SidebarAction::Project(ProjectAction::OpenCreate {
        owner,
        move_session: Some(session_id.to_owned()),
    });
    let h_new = Rc::clone(handler);
    let new_row = menu_row(
        "sidebar-ctx-move-project-new",
        strings::SIDEBAR_PROJECTS_NEW_BUTTON,
        Some(Icon::Plus),
        false,
        theme,
    )
    .debug_selector(|| "sidebar-ctx-move-project-new".to_owned())
    .on_click(on_click_action(handler, new_act.clone()));
    list = list
        .child(super::build_context_menu_separator(theme))
        .child(wings_ui::menu_nav::item(
            sub_id,
            strings::SIDEBAR_PROJECTS_NEW_BUTTON,
            hover_bg,
            move |w, cx| h_new(new_act.clone(), w, cx),
            new_row,
        ));

    let border_y = if theme.is_dark() {
        SUBMENU_DARK_BORDER_Y_PX
    } else {
        0.0
    };
    let outer_max_h = max_height_px.max(MENU_ROW_MIN_HEIGHT);
    let scroll_max_h = (outer_max_h - border_y).max(MENU_ROW_MIN_HEIGHT);
    let scroll = div()
        .mx(px(-MENU_PADDING))
        .my(px(-MENU_PADDING))
        .min_w_0()
        .min_h_0()
        .child(wings_ui::menu_nav::scroll_box(
            sub_id,
            "sidebar-ctx-move-project-scroll",
            scroll_max_h,
            div().py(px(MENU_PADDING)).child(list),
        ));

    let surface = menu_surface(theme)
        .min_w(px(MENU_MIN_WIDTH))
        .max_h(px(outer_max_h))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .debug_selector(|| "sidebar-ctx-move-project-submenu".to_owned())
        .child(scroll);
    surface.child(wings_ui::menu_nav::submenu_marker(
        sub_id,
        wings_ui::menu_nav::weak_action(handler, SidebarAction::SetContextSubmenu(None)),
    ))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{IntoElement, point};

    use super::*;

    fn row(id: &str, profile: Option<&str>) -> ChatRowModel {
        ChatRowModel {
            id: id.into(),
            profile: profile.map(str::to_owned),
            ..Default::default()
        }
    }

    fn proj(id: &str, name: &str, sessions: Vec<ChatRowModel>) -> ProjectRowModel {
        ProjectRowModel {
            id: id.into(),
            name: name.into(),
            sessions,
            ..Default::default()
        }
    }

    #[test]
    fn submenu_toggle_switch_and_dismiss_reset_state() {
        let mut state = SidebarState::default();
        assert!(!state.apply(SidebarAction::SetMoveToProjectSubmenu(true)));
        assert!(!state.apply(SidebarAction::SetContextSubmenu(Some(
            ContextSubmenu::Appearance
        ))));
        assert_eq!(state.active_submenu, None);

        let open_menu = || SidebarAction::OpenContextMenu {
            session_id: "s-1".into(),
            pinned: false,
            anchor: point(px(10.0), px(20.0)),
        };
        assert!(state.apply(open_menu()));
        assert_eq!(state.active_submenu, None);
        assert!(state.apply(open_submenu(ContextSubmenu::MoveToProject)));
        assert_eq!(state.active_submenu, Some(ContextSubmenu::MoveToProject));
        assert!(!state.apply(SidebarAction::SetMoveToProjectSubmenu(true)));

        // Switching directly between MoveToProject and Appearance preserves the open menu.
        assert!(state.apply(open_submenu(ContextSubmenu::Appearance)));
        assert_eq!(state.active_submenu, Some(ContextSubmenu::Appearance));
        assert!(state.context_menu.is_some());
        // Closing MoveToProject does not close Appearance.
        assert!(!state.apply(SidebarAction::SetMoveToProjectSubmenu(false)));
        assert_eq!(state.active_submenu, Some(ContextSubmenu::Appearance));
        assert!(state.apply(SidebarAction::SetContextSubmenu(None)));
        assert_eq!(state.active_submenu, None);

        assert!(state.apply(open_submenu(ContextSubmenu::MoveToProject)));
        assert!(state.apply(SidebarAction::SetMoveToProjectSubmenu(false)));
        assert_eq!(state.active_submenu, None);

        assert!(state.apply(SidebarAction::SetContextSubmenu(Some(
            ContextSubmenu::Appearance
        ))));
        assert!(state.apply(SidebarAction::DismissContextMenu));
        assert!(state.context_menu.is_none() && state.active_submenu.is_none());

        for action in [
            SidebarAction::MoveSessionToProject {
                session_id: "s-1".into(),
                project_id: Some("p-1".into()),
            },
            SidebarAction::SetSessionColor {
                session_id: "s-1".into(),
                color: None,
            },
            open_menu(),
        ] {
            state.apply(open_menu());
            state.apply(SidebarAction::SetMoveToProjectSubmenu(true));
            assert!(state.apply(action));
            assert_eq!(state.active_submenu, None);
        }
    }

    #[test]
    fn resolve_projects_and_emit_move_or_remove_actions() {
        let mut state = SidebarState {
            selected_agent: Some("default".into()),
            projects: vec![
                proj("p-1", "Alpha", vec![row("s-1", Some("default"))]),
                proj("p-2", "Beta", vec![]),
            ],
            ..Default::default()
        };
        state.agent_projects.insert(
            "ops".into(),
            vec![proj("p-ops", "Ops", vec![row("s-ops", Some("ops"))])],
        );
        state
            .clusters
            .push(BranchClusterModel::leaf(row("s-loose", Some("default"))));

        let assigned = resolve_move_to_project_menu(&state, "s-1");
        assert_eq!(assigned.agent_label, "default");
        assert_eq!(assigned.current_project_id.as_deref(), Some("p-1"));
        assert_eq!(move_project_item_action("s-1", &assigned.items[0]), None);
        assert_eq!(
            move_project_item_action("s-1", &assigned.items[1]),
            Some(SidebarAction::MoveSessionToProject {
                session_id: "s-1".into(),
                project_id: Some("p-2".into()),
            })
        );
        assert_eq!(
            remove_from_project_action("s-1"),
            SidebarAction::MoveSessionToProject {
                session_id: "s-1".into(),
                project_id: None,
            }
        );

        let ops = resolve_move_to_project_menu(&state, "s-ops");
        assert_eq!(ops.agent_label, "ops");
        assert_eq!(ops.current_project_id.as_deref(), Some("p-ops"));
        assert_eq!(ops.items.len(), 1);

        let loose = resolve_move_to_project_menu(&state, "s-loose");
        assert_eq!(loose.current_project_id, None);

        let empty = resolve_move_to_project_menu(&SidebarState::default(), "s-none");
        assert!(empty.items.is_empty() && empty.current_project_id.is_none());

        let handler: SidebarActionHandler = Rc::new(|_, _, _| {});
        for theme in [Theme::dark(), Theme::light()] {
            for data in [&assigned, &loose, &empty] {
                let _ = render_move_to_project_submenu("s-1", data, 400.0, &theme, &handler)
                    .into_any_element();
            }
        }
    }
}
