//! Chat rows, nested branch clusters, collapsible project folders, and deferred context menu.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    App, Div, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
#[cfg(test)]
use gpui::{point, relative};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
#[cfg(test)]
use wings_tokens::generated::colors;
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::TrackedDisplayText;
use wings_ui::icon::icon;
use wings_ui::plugin_marks::row_marks;
use wings_ui::reveal::{RevealBar, RevealButton};

#[path = "row_meta.rs"]
pub(crate) mod row_meta;

pub use crate::context_menu::render_context_menu;
use crate::model::{
    BranchClusterModel, ChatRowModel, IdCounter, RowActionPolicy, SidebarAction,
    SidebarActionHandler, SidebarStyle, StatusIndicatorKind, VISIBLE_BRANCHES_COLLAPSED,
    on_click_action,
};
#[cfg(test)]
use crate::model::{ProjectRowModel, SessionDotState};
pub use crate::project_rows::render_project_row;
use crate::state::session_colors::{
    SessionColor, durable_session_id, effective_row_mark_color, render_session_color_dot,
    session_color_for_row,
};
use crate::style::selected_row_dark_shadows;
use crate::{row_gestures, row_tags};
#[cfg(test)]
pub(crate) use row_meta::{
    BACKGROUND_GLYPH_PX, ROW_META_GAP_PX, ROW_META_TIME_MIN_W_PX, ROW_META_TRACKING_PX,
    render_row_meta, render_row_meta_agent, render_row_meta_pair, render_row_meta_time,
    status_caption_color,
};
pub(crate) use row_meta::{
    STATUS_SPINNER_PX, apply_row_meta_margin, parse_project_color, project_row_icon,
    project_row_icon_color, project_row_name_color, render_status_indicator,
    status_indicator_color, tabular_nums,
};
use row_meta::{render_row_meta_with_status, resolve_row_meta_status};

use crate::scroll_focus::{
    hide_meta_on_focus, observe_container, observe_row_ring, reveal_on_row_focus,
};
pub use crate::subagent_popover::format_more_branches;
use crate::subagent_popover::{
    SubagentHoverSource, cluster_item_id, hover_action_payload, hover_watch_for,
    is_popover_dot_state, resolve_hover_anchor_y, row_anchor_y_from_children, scoped_row_id,
    union_bounds,
};

pub(crate) const ROW_BORDER_PX: f32 = 1.0;
const ROW_MORE_BUTTON_PX: f32 = 22.0;
const BRANCH_ARROW_PX: f32 = 12.0;
pub(crate) const FOLDER_ICON_PX: f32 = 14.0;
pub(crate) const PROJECT_NAME_OPACITY: f32 = 0.9;
pub(crate) const AGENT_ROW_META_MARGIN_START_PX: f32 = 16.0;
pub(crate) const CHEVRON_ICON_PX: f32 = 12.0;

/// Returns `(pad_left, pad_right)` compensated for [`ROW_BORDER_PX`].
///
/// Desktop `519585b` paints the selected row's 1px rim via zero-layout `inset` box-shadow
/// (`portal-sidebar.css:945`), whereas GPUI's `.border_1()` consumes 1px on each side.
/// Subtracting `ROW_BORDER_PX` preserves exact inline insets: `12px` for pinned rows
/// (`portal-sidebar.css:841`), `10px` for branch rows (`:741`), and `12px / 10px` for agent
/// chat rows (`:2005`).
pub(crate) fn chat_row_inline_padding(
    scope: &str,
    is_branch_child: bool,
    extra_depth: usize,
) -> (f32, f32) {
    use spacing as s;
    let (bp, bl) = (s::PORTAL_SIDEBAR_BRANCH_PAD, s::PORTAL_SIDEBAR_BLEED);
    let extra = (extra_depth as f32) * (s::PORTAL_SIDEBAR_BRANCH_INDENT / 2.0);
    let (l, r) = match (is_branch_child, scope == "pinned") {
        (true, _) => (bp + extra, bp),
        (false, true) => (bl, bl),
        (false, false) => (s::PORTAL_SIDEBAR_CHAT_START, s::PORTAL_SIDEBAR_CHAT_END),
    };
    ((l - ROW_BORDER_PX).max(0.0), (r - ROW_BORDER_PX).max(0.0))
}

/// Returns `true` when an idle chat row keeps the empty `5px` `.portal-row-mark` slot.
///
/// `28e866ada7:simplified-session-list.tsx:385-400,857` and `portal-live-mark.tsx:54-68`
/// render `.portal-row-mark` on every idle row; only `.portal-branch-list .portal-row-mark:empty`
/// sets `display: none` (`portal-sidebar.css:746-748`).
pub(crate) const fn reserves_empty_row_mark(
    is_branch_child: bool,
    indicator_kind: StatusIndicatorKind,
) -> bool {
    !is_branch_child && matches!(indicator_kind, StatusIndicatorKind::None)
}

/// Resolves `(background, border, title_color, title_weight)` for a chat row.
///
/// `portal-sidebar.css:972,1012,2017-2032`: only the selected chat uses SemiBold (600);
/// unread and live-turn rows rest at `--portal-sidebar-row-weight` (500) in full row ink.
pub(crate) fn chat_row_visual_style(
    row: &ChatRowModel,
    scope: &str,
    theme: &Theme,
) -> (Hsla, Hsla, Hsla, gpui::FontWeight) {
    let effective_dot = row.effective_dot_state();
    let is_unread_or_live = row.unread || effective_dot.has_live_turn() || row.is_background_job;
    let (t, reg) = (theme.transparent(), Theme::weight_regular());
    if row.selected {
        (
            theme.sidebar_row_selected(),
            theme.sidebar_row_selected_rule(),
            theme.sidebar_row_selected_ink(),
            Theme::weight_semibold(),
        )
    } else if is_unread_or_live || scope == "pinned" {
        (t, t, theme.sidebar_row_ink(), reg)
    } else {
        (t, t, theme.sidebar_chat_ink(), reg)
    }
}

/// Renders a standalone chat row with truncated title, status indicator, timestamp, and `...` menu.
pub fn render_chat_row(
    row: &ChatRowModel,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_chat_row_with_handler(row, "chat", 0, 0, false, theme, &handler)
}

pub(crate) type SessionColorMap = HashMap<String, SessionColor>;

#[derive(Clone, Copy)]
pub(crate) struct ChatRowLayout<'a> {
    pub(crate) scope: &'static str,
    pub(crate) project_scope: Option<(&'a str, usize)>,
    pub(crate) index: usize,
    pub(crate) extra_depth: usize,
    pub(crate) in_branch_list: bool,
    pub(crate) is_branch_child: bool,
    pub(crate) style: SidebarStyle,
    pub(crate) color: Option<SessionColor>,
}

#[cfg(test)]
pub(crate) fn render_chat_row_with_style(
    row: &ChatRowModel,
    scope: &'static str,
    index: usize,
    style: SidebarStyle,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let is_branch_child = row.is_branch_child && scope != "pinned";
    let layout = ChatRowLayout {
        scope,
        project_scope: None,
        index,
        extra_depth: 0,
        in_branch_list: false,
        is_branch_child,
        style,
        color: None,
    };
    render_chat_row_inner(row, layout, theme, handler)
}

pub(crate) fn render_chat_row_with_handler(
    row: &ChatRowModel,
    scope: &'static str,
    index: usize,
    extra_depth: usize,
    in_branch_list: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let is_branch_child = row.is_branch_child && (scope != "pinned" || in_branch_list);
    let layout = ChatRowLayout {
        scope,
        project_scope: None,
        index,
        extra_depth,
        in_branch_list,
        is_branch_child,
        style: SidebarStyle::Cards,
        color: None,
    };
    render_chat_row_inner(row, layout, theme, handler)
}

pub(crate) fn render_pinned_row(
    row: &ChatRowModel,
    index: usize,
    extra_depth: usize,
    in_branch_list: bool,
    color: Option<SessionColor>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let layout = ChatRowLayout {
        scope: "pinned",
        project_scope: None,
        index,
        extra_depth,
        in_branch_list,
        is_branch_child: row.is_branch_child && in_branch_list,
        style: SidebarStyle::Cards,
        color,
    };
    render_chat_row_inner(row, layout, theme, handler)
}

pub(crate) fn render_chat_row_inner(
    row: &ChatRowModel,
    layout: ChatRowLayout<'_>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let ChatRowLayout {
        scope,
        project_scope,
        index,
        extra_depth,
        in_branch_list,
        is_branch_child,
        style,
        color,
    } = layout;
    let metrics = style.metrics();
    let indicator_kind = row.status_indicator();
    let indicator = render_status_indicator(indicator_kind, theme).or_else(|| {
        effective_row_mark_color(indicator_kind, color).map(|c| render_session_color_dot(c, theme))
    });
    let has_indicator = indicator.is_some();
    let meta_status = resolve_row_meta_status(row);
    let min_height = if is_branch_child {
        spacing::PORTAL_SIDEBAR_BRANCH_ROW
    } else {
        crate::density::row_height(scope == "pinned", metrics.chat_row_h, theme)
    };
    let (row_bg, row_border, title_color, title_weight) = chat_row_visual_style(row, scope, theme);
    let hover_bg = if row.selected {
        theme.sidebar_row_selected()
    } else {
        theme.sidebar_hover()
    };
    let title_color = if row.archived_tag && !row.selected {
        row_tags::quiet_ink(theme)
    } else {
        title_color
    };
    let title_hover = theme.text_primary();
    let (press_bg, more_hover) = (theme.sidebar_press(), theme.control_hover());
    let (more_icon_color, arrow_color) = (theme.sidebar_meta(), theme.sidebar_branch_arrow());
    let row_id = SharedString::from(Arc::<str>::from(row.id.as_str()));
    let (id_for_selector, id_for_right) = (row_id.clone(), row_id.clone());
    let policy = (scope != "fleet")
        .then_some(row.row_actions.as_deref())
        .flatten();
    let ambiguous = policy.is_some();
    let has_menu = policy.is_none_or(|p| p.unpin_eligible);
    let unpin_r = policy.filter(|p| p.unpin_eligible).cloned();
    let unpin_m = unpin_r.clone();
    let ow_r = crate::model::SessionMenuOwner::from_row(row);
    let ow_m = ow_r.clone();
    let (pinned, right_handler, more_handler) =
        (row.pinned, Rc::clone(handler), Rc::clone(handler));
    let has_time = !row.relative_time.trim().is_empty();
    let self_branch_indent = is_branch_child && !in_branch_list;
    let (pad_left, pad_right) = chat_row_inline_padding(scope, is_branch_child, extra_depth);
    // 28e866ada7:portal-sidebar.css:739-744,841,2005: branch rows keep the row's flex gap.
    let row_gap = if scope == "pinned" {
        spacing::PORTAL_SIDEBAR_DOT_GAP
    } else {
        spacing::PORTAL_SIDEBAR_CHAT_DOT_GAP
    };
    let title_el = TrackedDisplayText::new(row.display_title().to_owned(), 0.0);
    let row_group = SharedString::new_static("sidebar-row");
    let meta_group = if has_menu {
        row_group.clone()
    } else {
        SharedString::new_static("sidebar-row-static-meta")
    };
    let raw_more = scoped_row_id("sidebar-more", scope, project_scope, &row.id, index);
    let raw_row = scoped_row_id("sidebar-row", scope, project_scope, &row.id, index);
    let key = RowActionPolicy::element_key(policy, &ow_r);
    let more_id = RowActionPolicy::scope_id(raw_more, Some(&key));
    let row_key = row.search_scope.is_none().then_some(&key);
    let el_id = RowActionPolicy::scope_id(raw_row, row_key);
    // simplified-session-list.tsx:939: one name per row, or a screen reader hears only "actions".
    let more_label = format!(
        "{}: {}",
        strings::SIDEBAR_ROW_SESSION_ACTIONS,
        row.display_title()
    );
    let pinned_meta = (scope == "pinned")
        .then_some(row.agent_label.as_deref())
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let more_selector = format!("sidebar-chat-more-{}", row.id);
    let mut badge = row_tags::source_badge(row, theme);
    let split_meta = badge.is_some() && pinned_meta.is_some() && meta_status.is_none();
    let hover_anchor_y =
        is_popover_dot_state(row.effective_dot_state()).then(|| Rc::new(Cell::new(None::<Pixels>)));
    let hover_watch = hover_anchor_y
        .is_some()
        .then(|| hover_watch_for(&row.id))
        .flatten();

    div()
        .when_some(hover_anchor_y.clone(), |el, cell| {
            let watch = hover_watch.clone();
            el.on_children_prepainted(move |children, _, _| {
                cell.set(row_anchor_y_from_children(&children));
                if let (Some(sink), Some(bounds)) = (&watch, union_bounds(&children)) {
                    sink.borrow_mut().push(bounds);
                }
            })
        })
        .id(el_id)
        .relative()
        .group(row_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .gap(px(row_gap))
        .when(!self_branch_indent, |el| el.w_full())
        .min_w_0()
        .min_h(px(min_height))
        .pl(px(pad_left))
        .pr(px(pad_right))
        .py(px(metrics.row_pad_y))
        .rounded(px(radius::PORTAL_SIDEBAR_CHAT_RADIUS))
        .bg(row_bg)
        .when(self_branch_indent, |el| {
            el.ml(px(spacing::PORTAL_SIDEBAR_BRANCH_INDENT))
        })
        .border_1()
        .border_color(row_border)
        .when(
            row.selected && theme.is_dark() && !theme.skin().is_custom_skin(),
            |el| el.shadow(selected_row_dark_shadows(theme)),
        )
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg))
        .debug_selector(move || format!("sidebar-chat-row-{id_for_selector}"))
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            cx.stop_propagation();
            if has_menu {
                right_handler(
                    RowActionPolicy::menu_action(
                        unpin_r.as_ref(),
                        &ow_r,
                        &id_for_right,
                        pinned,
                        event.position,
                    ),
                    window,
                    cx,
                );
            }
        })
        .map(|el| {
            let loose = project_scope.is_none() && scope != "fleet" && !in_branch_list;
            let movable = loose && !row.is_branch_child;
            row_gestures::attach(
                el,
                row,
                scope == "pinned",
                movable,
                ambiguous,
                theme,
                handler,
            )
        })
        .when(hover_anchor_y.is_none() && scope != "fleet", |el| {
            let (id, over) = (row_id.clone(), Rc::clone(handler));
            el.on_hover(move |hovered, window, cx| {
                let id = hovered.then(|| id.to_string());
                over(SidebarAction::PointAtChat(id), window, cx);
            })
        })
        .when_some(hover_anchor_y, |el, cell| {
            let hover_id = row_id.clone();
            let hover_handler = Rc::clone(handler);
            el.on_hover(move |hovered, window, cx| {
                let anchor_y = resolve_hover_anchor_y(cell.get(), window.mouse_position().y);
                let payload =
                    hover_action_payload(*hovered, &hover_id, anchor_y, SubagentHoverSource::Row);
                hover_handler(SidebarAction::HoverSubagentRow(payload), window, cx);
            })
        })
        .map(|el| {
            // Another machine's chats and ambiguous twins cannot be dragged here.
            if scope == "fleet" || ambiguous {
                return el;
            }
            crate::model::session_drag::attach_session_row_drag(el, row, scope == "pinned", theme)
        })
        // portal-sidebar.css:1142-1149: `.portal-row-mark` stays 5px wide so 11px spinners
        // center over the dot column without shifting the title right.
        .when_some(indicator, |el, glyph| {
            el.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(spacing::PORTAL_SIDEBAR_DOT))
                    .child(glyph),
            )
        })
        .when(
            !has_indicator && reserves_empty_row_mark(is_branch_child, indicator_kind),
            // 28e866ada7:portal-sidebar.css:1142-1149,746-748: 5px `.portal-row-mark` slot.
            |el| el.child(div().flex_none().size(px(spacing::PORTAL_SIDEBAR_DOT))),
        )
        .children(row_marks(durable_session_id(row), true, theme))
        // 28e866ada7:simplified-session-list.tsx:862-888, portal-sidebar.css:989-997:
        // `.portal-session-open` pairs branch arrow and title with 0px gap inside the flex row.
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .when(is_branch_child, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(spacing::PORTAL_SIDEBAR_BRANCH_ARROW_SLOT))
                            .child(icon(Icon::CornerDownRight, BRANCH_ARROW_PX, arrow_color)),
                    )
                })
                .child(
                    div()
                        .id("title")
                        .when(!crate::tip::is_quiet(), |el| {
                            el.tooltip(row_gestures::title_tooltip(row, theme))
                        })
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
                        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                        .font_weight(title_weight)
                        .text_color(title_color)
                        .group_hover("sidebar-row", move |s| s.text_color(title_hover))
                        // portal-sidebar.css:1012-1015: exact shaped truncation (no floor).
                        .child(title_el),
                ),
        )
        .children(row_tags::chips(row, theme))
        .children(row_marks(durable_session_id(row), false, theme))
        // The platform's badge sits between agent and time, and stays when they make room.
        .when(split_meta, |el| {
            let part = |agent, time: &str| {
                let group = meta_group.clone();
                render_row_meta_with_status(agent, time, None, group, theme).max_w_full()
            };
            let agent = part(pinned_meta, "").min_w_0().flex_shrink(1.0);
            let agent = agent.when(has_time, |el| el.child("·"));
            let time =
                has_time.then(|| row_meta::tip_meta(part(None, &row.relative_time), row, theme));
            let hide = |node: Div| {
                if has_menu {
                    hide_meta_on_focus(more_id.clone(), node)
                } else {
                    node.into_any_element()
                }
            };
            let meta = row_tags::meta_group()
                .child(hide(agent))
                .children(badge.take())
                .children(time.map(hide));
            el.child(apply_row_meta_margin(meta, scope, is_branch_child))
        })
        .children(badge)
        .when(
            !split_meta && (meta_status.is_some() || has_time || pinned_meta.is_some()),
            |el| {
                let meta = render_row_meta_with_status(
                    pinned_meta,
                    &row.relative_time,
                    meta_status,
                    meta_group.clone(),
                    theme,
                );
                let meta = row_meta::with_row_time_tooltip(meta, row, meta_status.is_some(), theme);
                let meta = apply_row_meta_margin(meta, scope, is_branch_child);
                if has_menu {
                    el.child(hide_meta_on_focus(more_id.clone(), meta))
                } else {
                    el.child(meta)
                }
            },
        )
        // portal-sidebar.css:1184-1232: the trailing `...` is hidden at rest so timestamps align
        // flush right, and takes their place on hover or keyboard focus without shifting text.
        .when(has_menu, |el| {
            el.child(reveal_on_row_focus(
                RevealBar::new(
                    (more_id.clone(), "bar"),
                    row_group,
                    div()
                        // wings:allow-absolute: hover-only trailing row action overlay (portal-sidebar.css:1184-1194)
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(6.0))
                        .flex()
                        .items_center(),
                    theme,
                )
                .inset_ring()
                .button(
                    RevealButton::new(
                        more_id,
                        more_label,
                        div()
                            .debug_selector(move || more_selector.clone())
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(ROW_MORE_BUTTON_PX))
                            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                            .cursor_pointer()
                            .hover(move |s| s.bg(more_hover))
                            .child(icon(Icon::MoreHorizontal, 14.0, more_icon_color)),
                        move |event, window, cx| {
                            let act = RowActionPolicy::menu_action(
                                unpin_m.as_ref(),
                                &ow_m,
                                &row_id,
                                pinned,
                                event.position(),
                            );
                            more_handler(act, window, cx);
                        },
                    )
                    .tooltip(strings::SIDEBAR_ROW_SESSION_ACTIONS),
                ),
            ))
        })
}

#[derive(Clone, Copy)]
pub(crate) struct ClusterScope<'a> {
    pub(crate) project: Option<(&'a str, usize)>,
    pub(crate) index: usize,
    pub(crate) selected_id: Option<&'a str>,
    pub(crate) style: SidebarStyle,
    pub(crate) colors: Option<&'a SessionColorMap>,
}

/// Renders a parent chat row with its visible indented nested branch children.
pub fn render_branch_cluster(
    cluster: &BranchClusterModel,
    selected_id: Option<&str>,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_branch_cluster_with_handler(
        cluster,
        0,
        selected_id,
        SidebarStyle::Cards,
        None,
        theme,
        &handler,
    )
}

pub(crate) fn render_branch_cluster_with_handler(
    cluster: &BranchClusterModel,
    cluster_index: usize,
    selected_id: Option<&str>,
    style: SidebarStyle,
    colors: Option<&SessionColorMap>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let scope = ClusterScope {
        project: None,
        index: cluster_index,
        selected_id,
        style,
        colors,
    };
    render_branch_cluster_in_scope(cluster, scope, theme, handler)
}

pub(crate) fn render_branch_cluster_in_scope(
    cluster: &BranchClusterModel,
    cs: ClusterScope<'_>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let (project_scope, cluster_index, selected_id, style, colors) =
        (cs.project, cs.index, cs.selected_id, cs.style, cs.colors);
    let parent_id_for_sel = cluster.parent.id.clone();
    let (parent_scope, child_scope) = if project_scope.is_some() {
        ("project-cluster-parent", "project-cluster-child")
    } else {
        ("cluster-parent", "cluster-child")
    };
    let parent_el = render_chat_row_inner(
        &cluster.parent,
        ChatRowLayout {
            scope: parent_scope,
            project_scope,
            index: cluster_index,
            extra_depth: 0,
            in_branch_list: false,
            is_branch_child: cluster.parent.is_branch_child,
            style,
            color: colors.and_then(|m| session_color_for_row(m, &cluster.parent)),
        },
        theme,
        handler,
    );
    let parent_fid = scoped_row_id(
        "focus-row",
        parent_scope,
        project_scope,
        &cluster.parent.id,
        cluster_index,
    );
    let mut container = div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(spacing::PORTAL_SIDEBAR_BRANCH_GAP))
        .debug_selector(move || format!("sidebar-cluster-{parent_id_for_sel}"))
        .child(observe_row_ring(
            parent_fid,
            parent_el,
            theme.focus_ring(),
            radius::PORTAL_SIDEBAR_CHAT_RADIUS,
        ));

    if !cluster.children.is_empty() {
        let (visible, hidden) = cluster.visible_children(selected_id);
        let branches_id = cluster_item_id(
            "sidebar-cluster-branches",
            project_scope,
            &cluster.parent.id,
            cluster_index,
        );
        let mut branch_list = div()
            .id(branches_id)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .pl(px(spacing::PORTAL_SIDEBAR_BRANCH_INDENT))
            .my(px(spacing::PORTAL_SIDEBAR_BRANCH_GAP))
            .gap(px(spacing::PORTAL_SIDEBAR_BRANCH_GAP));

        let mut child_ids = IdCounter::default();
        for (child, depth) in visible {
            let child_idx = child_ids.next(&child.id);
            let child_el = render_chat_row_inner(
                child,
                ChatRowLayout {
                    scope: child_scope,
                    project_scope,
                    index: child_idx,
                    extra_depth: depth.saturating_sub(1),
                    in_branch_list: true,
                    is_branch_child: true,
                    style,
                    color: colors.and_then(|m| session_color_for_row(m, child)),
                },
                theme,
                handler,
            );
            let child_fid = scoped_row_id(
                "focus-row",
                child_scope,
                project_scope,
                &child.id,
                child_idx,
            );
            branch_list = branch_list.child(observe_row_ring(
                child_fid,
                child_el,
                theme.focus_ring(),
                radius::PORTAL_SIDEBAR_CHAT_RADIUS,
            ));
        }

        let show_toggle =
            hidden > 0 || (cluster.expanded && cluster.children.len() > VISIBLE_BRANCHES_COLLAPSED);
        if show_toggle {
            let label = if hidden > 0 {
                format_more_branches(hidden)
            } else {
                strings::SIMPLIFIED_AGENTS_SHOW_FEWER_CHATS.to_owned()
            };
            let toggle_fid = cluster_item_id(
                "focus-branch-toggle",
                project_scope,
                &cluster.parent.id,
                cluster_index,
            );
            branch_list = branch_list.child(observe_container(
                toggle_fid,
                render_branch_toggle_in_scope(
                    project_scope,
                    cluster_index,
                    &cluster.parent.id,
                    label,
                    theme,
                    handler,
                ),
            ));
        }

        container = container.child(branch_list);
    }

    container
}

#[cfg(test)]
pub(crate) fn render_branch_toggle(
    cluster_index: usize,
    parent_id: &str,
    label: String,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    render_branch_toggle_in_scope(None, cluster_index, parent_id, label, theme, handler)
}

fn render_branch_toggle_in_scope(
    project_scope: Option<(&str, usize)>,
    cluster_index: usize,
    parent_id: &str,
    label: String,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.sidebar_hover();
    let toggle_id = cluster_item_id(
        "sidebar-cluster-toggle",
        project_scope,
        parent_id,
        cluster_index,
    );
    div()
        .id(toggle_id)
        .flex_none()
        .flex()
        .items_center()
        .min_w_0()
        .min_h(px(spacing::PORTAL_TARGET_MIN))
        .px(px(spacing::PORTAL_SIDEBAR_BRANCH_PAD))
        .rounded(px(radius::PORTAL_SIDEBAR_CHAT_RADIUS))
        // portal-sidebar.css:809-816: 14px / 20px / 500 (`--portal-sidebar-row-weight`), truncated.
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.sidebar_meta())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click_action(
            handler,
            SidebarAction::ToggleBranchCluster(parent_id.to_owned()),
        ))
        .child(div().min_w_0().truncate().child(SharedString::from(label)))
}

#[cfg(test)]
#[path = "rows_tests.rs"]
mod tests;
