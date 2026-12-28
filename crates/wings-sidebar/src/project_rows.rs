//! Project folders of one agent: their order, headers and expanded chats.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    App, Div, InteractiveElement, ParentElement, Role, Stateful, StatefulInteractiveElement,
    Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;

use crate::model::{
    HostConnectionState, IdCounter, ProjectAction, ProjectRowModel, SidebarAction,
    SidebarActionHandler, SidebarState, SidebarStyle, item_id, on_click_action,
};
use crate::project_model::ProjectPlace;
use crate::rows::{ClusterScope, SessionColorMap};
use crate::scroll_focus::{observe_container, observe_row_ring};
use crate::sidebar_order::ordered_positions;
use crate::windowed::{Look, branch_clusters, chat_rows};

const EMPTY_NEW_GAP: f32 = 8.0;
const EMPTY_NEW_ICON: f32 = 14.0;

/// Renders a collapsible project folder row with chevron, folder icon, name, count badge,
/// and expanded child chat rows.
pub fn render_project_row(
    project: &ProjectRowModel,
    index: usize,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_project_row_with_handler(project, index, theme, &handler)
}

pub(crate) struct ProjectRowOptions<'a> {
    pub(crate) index: usize,
    pub(crate) selected_id: Option<&'a str>,
    pub(crate) style: SidebarStyle,
    pub(crate) colors: Option<&'a SessionColorMap>,
    pub(crate) menu_open: bool,
    pub(crate) place: ProjectPlace,
    /// The machine answers, so chats not read yet are on their way.
    pub(crate) loading: bool,
    /// Older chats of the project, with the agent that owns it.
    pub(crate) older: Option<(crate::chat_list::LoadOlder, &'a str)>,
}

pub(crate) fn render_project_row_with_handler(
    project: &ProjectRowModel,
    index: usize,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let opts = ProjectRowOptions {
        index,
        selected_id: None,
        style: SidebarStyle::Cards,
        colors: None,
        menu_open: false,
        place: ProjectPlace::default(),
        loading: true,
        older: None,
    };
    render_project_row_with_selection(project, opts, theme, handler)
}

pub(crate) fn render_projects_list(
    projects: &[ProjectRowModel],
    selected_id: Option<&str>,
    style: SidebarStyle,
    colors: Option<&SessionColorMap>,
    (menu_target, state, profile): (Option<&str>, &SidebarState, &str),
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> (Div, bool) {
    let mut proj_list = div()
        .flex_none()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(2.0))
        .mb(px(4.0))
        .debug_selector(|| "sidebar-projects".to_owned());
    let mut ids = IdCounter::default();
    let mut shown = false;
    let order = state.project_order(profile);
    let active = state.active_projects.get(profile);
    // Only the agent in front has its projects read.
    let arriving = state.host_status == HostConnectionState::Connected
        && state
            .agents
            .iter()
            .any(|a| a.selected && a.profile == profile);
    let places = ordered_positions(projects.iter().map(|p| p.id.as_str()), order);
    for (at, project) in places.into_iter().map(|i| &projects[i]).enumerate() {
        let menu_open = !shown && menu_target == Some(project.menu_key().as_str());
        shown |= menu_open;
        let opts = ProjectRowOptions {
            index: ids.next(&project.id),
            selected_id,
            style,
            colors,
            menu_open,
            place: ProjectPlace {
                moves: (at > 0, at + 1 < projects.len()),
                active: active == Some(&project.id),
                ..ProjectPlace::default()
            }
            .among(project, &state.agents),
            loading: arriving,
            older: Some((state.chat_list.project_older(profile, &project.id), profile)),
        };
        proj_list = proj_list.child(render_project_row_with_selection(
            project, opts, theme, handler,
        ));
    }
    (proj_list, shown)
}

/// Stands in for chats that are still being read (`.portal-project-loading`).
fn loading_row(project: &ProjectRowModel, style: SidebarStyle, theme: &Theme) -> Div {
    let selector = format!("sidebar-project-loading-{}", project.id);
    div()
        .debug_selector(move || selector.clone())
        .flex()
        .items_center()
        .min_h(px(crate::density::row_height(
            false,
            style.metrics().chat_row_h,
            theme,
        )))
        .pl(px(spacing::PORTAL_SIDEBAR_CHAT_START))
        .pr(px(spacing::PORTAL_SIDEBAR_CHAT_END))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.sidebar_meta())
        .child(strings::COMMON_LOADING)
}

/// Starts the first chat of an empty project (`.portal-project-empty-new`).
fn empty_new_chat(
    project: &ProjectRowModel,
    index: usize,
    style: SidebarStyle,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let selector = format!("sidebar-project-empty-new-{}", project.id);
    let (hover, ink, ring) = (
        theme.sidebar_hover(),
        theme.text_primary(),
        theme.focus_ring(),
    );
    let action = SidebarAction::Project(ProjectAction::NewChat(project.target()));
    div()
        .id(item_id("sidebar-project-empty-new", &project.id, index))
        .debug_selector(move || selector.clone())
        .flex()
        .items_center()
        .gap(px(EMPTY_NEW_GAP))
        .w_full()
        .min_h(px(crate::density::row_height(
            false,
            style.metrics().chat_row_h,
            theme,
        )))
        .pl(px(spacing::PORTAL_SIDEBAR_CHAT_START))
        .pr(px(spacing::PORTAL_SIDEBAR_CHAT_END))
        .rounded(px(radius::PORTAL_SIDEBAR_ROW_RADIUS))
        .border_1()
        .border_color(theme.transparent())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.sidebar_meta())
        .cursor_pointer()
        .hover(move |s| s.bg(hover).text_color(ink))
        .role(Role::Button)
        .aria_label(strings::REDESIGN_PORTAL_PROJECTS_NEW_CHAT)
        .tab_index(0)
        .focus_visible(move |s| s.border_color(ring))
        .on_click(on_click_action(handler, action))
        .child(icon(Icon::Plus, EMPTY_NEW_ICON, theme.sidebar_meta()))
        .child(strings::REDESIGN_PORTAL_PROJECTS_NEW_CHAT)
}

pub(crate) fn render_project_row_with_selection(
    project: &ProjectRowModel,
    opts: ProjectRowOptions<'_>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let ProjectRowOptions {
        index,
        selected_id,
        style,
        colors,
        menu_open,
        place,
        loading,
        older,
    } = opts;
    let header = crate::context_menu::project_menu::render_project_header(
        project, index, style, menu_open, place, theme, handler,
    );

    let header = observe_container(item_id("focus-project", &project.id, index), header);
    let mut wrapper = div().flex().flex_col().w_full().min_w_0().child(header);
    if project.expanded {
        let mut children = div()
            .id(item_id("sidebar-project-sessions", &project.id, index))
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pl(px(spacing::PORTAL_SPACE_COMPACT))
            .gap(px(spacing::PORTAL_SIDEBAR_ROW_GAP));
        if !project.clusters.is_empty() {
            let scope = ClusterScope {
                project: Some((project.id.as_str(), index)),
                index: 0,
                selected_id,
                style,
                colors,
            };
            let id = item_id("sidebar-project-chats", &project.id, index);
            children = branch_clusters(children, id, &project.clusters, scope, theme, handler);
        } else if project.sessions.is_empty() {
            if !project.unread {
                let fid = item_id("focus-project-empty", &project.id, index);
                let el = empty_new_chat(project, index, style, theme, handler);
                children = children.child(observe_row_ring(
                    fid,
                    el,
                    theme.focus_ring(),
                    radius::PORTAL_SIDEBAR_ROW_RADIUS,
                ));
            }
        } else {
            let look = Look {
                scope: "project-session",
                style,
                colors,
                theme,
            };
            let id = item_id("sidebar-project-chats", &project.id, index);
            children = chat_rows(children, id, project.sessions.iter(), look, handler);
        }
        if loading && project.is_incomplete() {
            children = children.child(loading_row(project, style, theme));
        }
        let row = older.and_then(|(state, profile)| {
            let key = (profile, project.id.as_str());
            crate::chat_list_view::render_project_older(state, key, index, style, theme, handler)
        });
        let older_fid = item_id("focus-project-older", &project.id, index);
        wrapper = wrapper.child(children.children(row.map(|r| observe_container(older_fid, r))));
    }
    wrapper
}
