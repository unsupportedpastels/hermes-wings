//! What a sidebar list shows while loading, after a failure and when it is empty.

use gpui::{
    App, ClickEvent, Div, ElementId, InteractiveElement, ParentElement, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::theme::FONT_MONO;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use crate::model::{
    AgentCardModel, BranchClusterModel, ChatRowModel, SessionDotState, SidebarAction,
    SidebarActionHandler, SidebarState, SidebarStyle, on_click_action,
};
use crate::sidebar_layout::LayoutAction;
use crate::state::render_flags::SidebarRenderFlags;
use crate::tip::{text_with, tip};

/// Widths of the five placeholder rows (`section-states.tsx`).
const SKELETON_WIDTHS: [f32; 5] = [128.0, 160.0, 112.0, 144.0, 96.0];
const SKELETON_BAR_H: f32 = 12.0;
const SKELETON_RADIUS: f32 = 4.0;
const STATE_MIN_H: f32 = 64.0;
const NOTICE_PAD_X: f32 = 12.0;
const NOTICE_TINT: f32 = 0.08;
const NOTICE_BORDER: f32 = 0.3;
const RECOVER_COMMAND: &str = "hermes sessions recover --source <state.db> --inspect-only";

/// How the chats of the sidebar are doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ListState {
    #[default]
    Ready,
    Loading,
    Failed,
}

/// Placeholder rows in the shape of the chats they stand for.
pub(crate) fn render_skeleton_rows(theme: &Theme) -> Div {
    let row_h =
        crate::density::row_height(false, SidebarStyle::default().metrics().chat_row_h, theme);
    let bar = theme.skeleton();
    div()
        .flex()
        .flex_col()
        .w_full()
        .debug_selector(|| "sidebar-skeleton".to_owned())
        .children(SKELETON_WIDTHS.map(|width| {
            div()
                .flex()
                .items_center()
                .h(px(row_h))
                .pl(px(spacing::PORTAL_SIDEBAR_CHAT_TITLE))
                .child(
                    div()
                        .w(px(width))
                        .h(px(SKELETON_BAR_H))
                        .rounded(px(SKELETON_RADIUS))
                        .bg(bar),
                )
        }))
}

/// Marks every listed chat read.
pub fn clear_unread(state: &mut SidebarState) {
    each_chat(state, |row| {
        row.unread = false;
        if row.dot_state == SessionDotState::Unread {
            row.dot_state = SessionDotState::Idle;
        }
    });
}

/// Visits every listed chat of this machine.
pub fn each_chat(state: &mut SidebarState, visit: impl Fn(&mut ChatRowModel)) {
    state.pinned.iter_mut().for_each(&visit);
    let owned = state.agent_projects.values_mut().flatten();
    let projects = state.projects.iter_mut().chain(owned);
    let mut clusters: Vec<&mut BranchClusterModel> = Vec::new();
    for project in projects {
        project.each_chat(&visit);
    }
    clusters.extend(&mut state.clusters);
    clusters.extend(state.agent_clusters.values_mut().flatten());
    for cluster in clusters {
        visit(&mut cluster.parent);
        cluster.children.iter_mut().for_each(&visit);
    }
}

fn message(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_center()
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .text_color(theme.text_tertiary())
        .child(text.into())
}

fn centered() -> Div {
    div()
        .w_full()
        .min_h(px(STATE_MIN_H))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(spacing::PORTAL_SPACE_COMPACT))
        .px(px(spacing::PORTAL_SPACE_COMPACT))
}

fn quiet_button(
    id: &'static str,
    label: &'static str,
    glyph: Icon,
    action: SidebarAction,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (hover, ring) = (theme.sidebar_hover(), theme.focus_ring());
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .items_center()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(theme.transparent())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_secondary())
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .focus(move |s| s.border_color(ring))
        .on_click(on_click_action(handler, action))
        .child(icon(glyph, 12.0, theme.text_secondary()))
        .child(label)
}

/// The chat database of `agent` is damaged: why chats are missing, and what to do. It stays
/// until the server can read the list again (`SidebarStorageCorruptNotice`).
pub(crate) fn render_damaged(agent: &str, theme: &Theme, handler: &SidebarActionHandler) -> Div {
    let ink = theme.status_danger();
    let part = |text: String| {
        div()
            .w_full()
            .text_color(theme.text_secondary())
            .child(text)
    };
    let body = text_with("sidebar.storageCorrupt.body", &[("profiles", agent)]);
    div()
        .debug_selector(|| "sidebar-damaged".to_owned())
        .w_full()
        .flex()
        .gap(px(spacing::PORTAL_SPACE_COMPACT))
        .px(px(NOTICE_PAD_X))
        .py(px(spacing::PORTAL_SPACE_COMPACT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(ink.opacity(NOTICE_BORDER))
        .bg(ink.opacity(NOTICE_TINT))
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .child(icon(Icon::Warning, 16.0, ink).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(spacing::PORTAL_SPACE_TIGHT))
                .child(
                    div()
                        .font_weight(Theme::weight_semibold())
                        .text_color(ink)
                        .child(strings::SIDEBAR_STORAGE_CORRUPT_TITLE),
                )
                .child(part(body.to_string()))
                .child(part(strings::SIDEBAR_STORAGE_CORRUPT_ACTION.to_owned()))
                .child(part(RECOVER_COMMAND.to_owned()).font_family(FONT_MONO))
                .child(
                    quiet_button(
                        "sidebar-damaged-guide",
                        strings::SIDEBAR_STORAGE_CORRUPT_GUIDE,
                        Icon::ExternalLink,
                        SidebarAction::Layout(LayoutAction::OpenRecoveryGuide),
                        theme,
                        handler,
                    )
                    .ml(px(-spacing::PORTAL_SPACE_COMPACT)),
                ),
        )
}

/// "Could not load chats", with Retry.
pub(crate) fn render_load_error(
    retry: SidebarAction,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    centered()
        .debug_selector(|| "sidebar-load-error".to_owned())
        .child(icon(Icon::Error, 16.0, theme.text_tertiary()))
        .child(message(strings::SIDEBAR_PROJECT_LOAD_FAILED, theme))
        .child(quiet_button(
            "sidebar-load-retry",
            strings::COMMON_RETRY,
            Icon::UpdatesSync,
            retry,
            theme,
            handler,
        ))
}

/// "No chats yet", with New project.
pub(crate) fn render_blank(theme: &Theme, handler: &SidebarActionHandler, profile: &str) -> Div {
    let owner = crate::model::ProjectOwner {
        connection_id: None,
        profile: profile.to_owned(),
    };
    let action = SidebarAction::Project(crate::model::ProjectAction::OpenCreate {
        owner,
        move_session: None,
    });
    centered()
        .debug_selector(|| "sidebar-blank".to_owned())
        .child(icon(Icon::Folder, 20.0, theme.text_tertiary()))
        .child(message(strings::SIDEBAR_NO_SESSIONS, theme))
        .child(quiet_button(
            "sidebar-blank-new-project",
            strings::SIDEBAR_PROJECTS_NEW_BUTTON,
            Icon::Plus,
            action,
            theme,
            handler,
        ))
}

/// Nothing matches the search, or the filters when there is none.
pub(crate) fn render_no_match(query: &str, theme: &Theme) -> Div {
    let query = query.trim();
    let text = if query.is_empty() {
        strings::SIDEBAR_NO_FILTER_MATCHES.into()
    } else {
        text_with("sidebar.noMatch", &[("query", query)])
    };
    centered()
        .debug_selector(|| "sidebar-no-match".to_owned())
        .child(message(text, theme))
}

/// What stands in for an agent's chats when none are listed.
pub(crate) fn agent_list_state(
    state: &SidebarState,
    agent: &AgentCardModel,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    if !agent.selected || state.is_searching() || state.is_agent_collapsed(&agent.profile) {
        return None;
    }
    match state.layout.list {
        ListState::Ready => None,
        ListState::Loading => Some(render_skeleton_rows(theme)),
        ListState::Failed => {
            let retry = SidebarAction::Layout(LayoutAction::RetryList);
            Some(render_load_error(retry, theme, handler))
        }
    }
}

/// The note shown when no section has a chat to list: nothing matches, or there are none yet.
pub(crate) fn empty_note(
    state: &SidebarState,
    flags: SidebarRenderFlags<'_>,
    no_pins: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Div> {
    if !no_pins || state.layout.list != ListState::Ready {
        return None;
    }
    let searching = state.is_searching();
    let query = state.normalized_query();
    let named = |label: &str| searching && label.to_lowercase().contains(&query);
    let mut agents = state.visible_agents().into_iter();
    let listed = agents.any(|a| {
        let projects = state.visible_projects_for_render_with(&a.profile, a.selected, flags);
        let (chats, hidden) = state.visible_clusters_for_render_with(&a.profile, a.selected, flags);
        !projects.is_empty() || !chats.is_empty() || hidden > 0 || named(&a.display_name)
    });
    let remote =
        !state.fleet_groups.is_empty() && (!searching || !state.visible_fleet_groups().is_empty());
    if listed || remote || state.agents.is_empty() {
        return None;
    }
    let narrowed = searching || state.needs_row_transform_with(flags);
    if narrowed {
        return Some(render_no_match(&state.search_query, theme));
    }
    let agent = state.agents.iter().find(|a| a.selected)?;
    (state.agents.len() == 1).then(|| render_blank(theme, handler, &agent.profile))
}

/// "Mark all as read", while anything is unread.
pub(crate) fn mark_all_read_button(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Stateful<Div>> {
    let mut unread = false;
    crate::subagent_popover::visit_sidebar_rows(state, |row| unread |= row.unread);
    unread.then(|| {
        icon_button(
            "sidebar-mark-all-read",
            Icon::CheckDouble,
            spacing::PORTAL_ICON_SIZE,
            spacing::PORTAL_SIDEBAR_SEARCH_BUTTON,
            theme,
        )
        .bg(theme.sidebar_action())
        .debug_selector(|| "sidebar-mark-all-read".to_owned())
        .timed_tooltip(TipKind::Instant, tip(strings::SIDEBAR_MARK_ALL_READ, theme))
        .on_click(on_click_action(
            handler,
            SidebarAction::Layout(LayoutAction::MarkAllRead),
        ))
    })
}

/// "Show more chats (N)", or "Show less" when `hidden` is `None`.
pub(crate) fn show_more_row(
    id: ElementId,
    hidden: Option<usize>,
    style: SidebarStyle,
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (hover, ring) = (theme.sidebar_hover(), theme.focus_ring());
    let text = match hidden {
        Some(n) => format!("{} ({n})", strings::SIMPLIFIED_AGENTS_SHOW_MORE_CHATS),
        None => strings::SIMPLIFIED_AGENTS_SHOW_FEWER_CHATS.to_owned(),
    };
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(crate::density::row_height(
            false,
            style.metrics().chat_row_h,
            theme,
        )))
        .pl(px(spacing::PORTAL_SIDEBAR_CHAT_TITLE))
        .pr(px(spacing::PORTAL_SIDEBAR_CHAT_END))
        .rounded(px(radius::PORTAL_SIDEBAR_ROW_RADIUS))
        .border_1()
        .border_color(theme.transparent())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.sidebar_meta())
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .role(Role::Button)
        .aria_label(text.clone())
        .tab_index(0)
        .focus(move |s| s.border_color(ring))
        .debug_selector(|| "sidebar-show-more".to_owned())
        .on_click(on_click)
        .child(div().min_w_0().truncate().child(SharedString::from(text)))
}
