//! Root Portal sidebar column composing agents, actions, projects, pinned rows,
//! recent branch clusters, and the optional deferred context menu.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Div, Hsla, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{
    colors, font_size, letter_spacing_px, line_height_px, radius, spacing,
};
use wings_ui::icon::{icon, spinner};

use wings_ui::window::{drag_region, drag_spacer};
use wings_ui::{Theme, TrackedDisplayText};

use crate::agents::{render_agents_section_with_bodies, render_section_count_pill};
use crate::chat_list_view::{render_fold_row, render_search_note};
use crate::context_menu::{gateway_menu::render_sidebar_menus, project_menu::ProjectMenuReset};
use crate::damaged_notice::render_damaged_notice;
use crate::filter_menu::{HEAD_ACTIONS_GAP_PX, render_active_filter_bar_with_flags};
use crate::group_chat_section::{
    GroupChatActionHandler, GroupChatSidebarState, render_group_chats_section,
};
use crate::model::{
    AgentCardModel, ChatRowModel, MAX_BRANCH_INDENT_DEPTH, SidebarAction, SidebarActionHandler,
    SidebarSection, SidebarState, item_id, on_click_action, session_drag as sd,
};
use crate::project_rows::render_projects_list;

#[path = "search_row.rs"]
mod search_row;
#[cfg(test)]
use crate::rows::render_chat_row_with_handler;
use crate::rows::{ClusterScope, STATUS_SPINNER_PX};
use crate::scroll_focus::{observe_container, viewport};
use crate::sidebar_states::{agent_list_state, empty_note, mark_all_read_button};
use crate::state::render_flags::SidebarRenderFlags;
use crate::state::session_colors::SessionColor;
#[cfg(test)]
use crate::style::render_search_toggle;
use crate::style::{render_tracked_search_toggle, split_filter_menu};
use crate::subagent_popover::{
    SubagentPopoverState, begin_hover_watch, clusters_contain_visible_session,
    dismiss_hover_on_scroll, projects_contain_visible_session, render_subagent_popover_watched,
    rows_contain_session, should_show_subagent_popover,
};
#[cfg(test)]
pub(crate) use search_row::{render_search_row_label, search_clear_action};

/// Optional window-owned context menu for New chat. Kept out of the agent picker.
pub struct NewChatContext(pub fn(&gpui::MouseDownEvent, &mut Window, &mut App));
impl gpui::Global for NewChatContext {}

fn new_chat_context(e: &gpui::MouseDownEvent, w: &mut Window, cx: &mut App) {
    if let Some(open) = cx.try_global::<NewChatContext>().map(|menu| menu.0) {
        open(e, w, cx);
    }
}

#[path = "new_session.rs"]
mod new_session;
pub(crate) use new_session::new_session_keys;

/// Mean alpha of `portal-noise-dark.png` (`portal-artwork.css:40`, measured `12.7521 / 255`).
pub(crate) const PORTAL_DARK_PANEL_GRAIN_ALPHA: f32 = 12.7521 / 255.0;
/// Shade alpha (`PORTAL_RAW_BLACK`) aligning dark panel ground to `519585b` `(3.81, 3.81, 16.05)`.
pub(crate) const PORTAL_DARK_PANEL_BASE_SHADE_ALPHA: f32 = 0.35;
/// Blue-tint alpha (`PORTAL_RAW_BLUE`, `color.css:352`) restoring the `519585b` blue channel.
pub(crate) const PORTAL_DARK_PANEL_BASE_TINT_ALPHA: f32 = 5.4 / 255.0;
/// Mean alpha of `portal-noise-light.png` (`portal-artwork.css:45`, measured `3.1048 / 255`).
pub(crate) const PORTAL_LIGHT_PANEL_GRAIN_ALPHA: f32 = 3.1048 / 255.0;

/// Resolves the sidebar column fill from generated tokens (`portal-sidebar.css:19`).
///
/// Portal dark composites `PORTAL_SIDEBAR_PANEL_BACKGROUND` over `canvas()` plus measured `519585b`
/// shade/tint (`PORTAL_RAW_BLACK`/`PORTAL_RAW_BLUE`) and mean `portal-noise-dark.png` grain.
/// Portal light blends `PORTAL_RAW_FLOATING_DARK` at `PORTAL_LIGHT_PANEL_GRAIN_ALPHA`.
/// Custom skins (`Noir`, `Mono`) return `sidebar_panel_background()` directly.
pub(crate) fn sidebar_background(theme: &Theme) -> Hsla {
    let (color, alpha) = if theme.skin().is_custom_skin() {
        return theme.sidebar_panel_background();
    } else if theme.is_dark() {
        (colors::PORTAL_RAW_PURE_WHITE, PORTAL_DARK_PANEL_GRAIN_ALPHA)
    } else {
        (
            colors::PORTAL_RAW_FLOATING_DARK,
            PORTAL_LIGHT_PANEL_GRAIN_ALPHA,
        )
    };
    sidebar_ground(theme).blend(theme.color(color).opacity(alpha))
}

/// The panel's color before its grain.
pub(crate) fn sidebar_ground(theme: &Theme) -> Hsla {
    let base = theme.canvas().blend(theme.sidebar_panel_background());
    if !theme.is_dark() {
        return base;
    }
    let tint = |c, a| theme.color(c).opacity(a);
    base.blend(tint(
        colors::PORTAL_RAW_BLACK,
        PORTAL_DARK_PANEL_BASE_SHADE_ALPHA,
    ))
    .blend(tint(
        colors::PORTAL_RAW_BLUE,
        PORTAL_DARK_PANEL_BASE_TINT_ALPHA,
    ))
}

pub(crate) fn sidebar_sections_container() -> Stateful<Div> {
    // portal-sidebar.css:33,151-157: `.portal-sidebar-sections` has zero bottom padding so
    // `[data-slot='pinned-section']`'s `max-height: 45%` resolves against the full remaining
    // height (e.g. 710 * 0.45 = 319.5px at 1440x900). Keep `overflow_y_scroll()` on a block
    // container with direct section children so GPUI 0.3.0 preserves vertical scroll overflow and
    // the 45% height basis; siblings are spaced via `mt` in `render_sidebar_with_handler` while
    // retaining `.gap(...)` (ignored by Taffy block layout) for `view_tests.rs`. Bottom scroll
    // clearance sits on the last section (`chats_section`), matching `.portal-section-scroll`.
    div()
        .id("portal-sidebar-scroll")
        .debug_selector(|| "sidebar-sections-scroll".to_owned())
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .overflow_y_scroll()
        .gap(px(spacing::PORTAL_SIDEBAR_SECTION_GAP))
        .px(px(spacing::PORTAL_SIDEBAR_GUTTER))
}

/// Renders the full Portal sidebar column.
pub fn render_sidebar(
    state: &SidebarState,
    theme: &Theme,
    on_action: impl Fn(SidebarAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: SidebarActionHandler = Rc::new(on_action);
    render_sidebar_with_handler(state, theme, &handler)
}

/// Renders the full Portal sidebar column using a shared [`SidebarActionHandler`].
pub fn render_sidebar_with_handler(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    render_sidebar_with_groups(state, None, theme, handler)
}

/// Renders the Portal sidebar column, optionally mounting `Group chats` between Pinned and Agents.
pub fn render_sidebar_with_groups(
    state: &SidebarState,
    groups: Option<(&GroupChatSidebarState, &GroupChatActionHandler)>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    render_sidebar_with_overlays(state, groups, theme, handler, None)
}

fn vstack() -> Div {
    div().flex_none().flex().flex_col().w_full().min_w_0()
}

fn drag_strip(height: f32) -> Div {
    drag_region().flex_none().w_full().h(px(height))
}

/// Renders the Portal sidebar column with optional `Group chats` and deferred subagent popover.
pub fn render_sidebar_with_overlays(
    state: &SidebarState,
    groups: Option<(&GroupChatSidebarState, &GroupChatActionHandler)>,
    theme: &Theme,
    handler: &SidebarActionHandler,
    popover: Option<&SubagentPopoverState>,
) -> Div {
    render_sidebar_with_search(state, groups, theme, handler, popover, None)
}

/// Renders the Portal sidebar column with optional `Group chats`, deferred subagent popover, and
/// an injected search input element (provided by `wings-app` so `wings-sidebar` stays leaf-only).
pub fn render_sidebar_with_search(
    state: &SidebarState,
    groups: Option<(&GroupChatSidebarState, &GroupChatActionHandler)>,
    theme: &Theme,
    handler: &SidebarActionHandler,
    popover: Option<&SubagentPopoverState>,
    search_input: Option<AnyElement>,
) -> Div {
    let flags = SidebarRenderFlags::for_render(state);
    crate::tip::set_quiet(state.has_open_menu());
    let popover_target = popover
        .filter(|p| should_show_subagent_popover(p, true))
        .map(|p| p.session_id.as_str());
    let hover_watch = begin_hover_watch(popover_target);
    let (mut anchor_visible, mut proj_menu_shown) = (false, false);

    let busy_text = state
        .busy_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let search_visible = state.is_search_visible();
    let (head_filter, search_filter) =
        split_filter_menu(state, flags, search_visible, theme, handler);
    let head = render_sidebar_head_with(state, head_filter, theme, handler);
    let actions = vstack()
        .px(px(spacing::PORTAL_SIDEBAR_GUTTER))
        .child(drag_strip(spacing::PORTAL_SIDEBAR_ACTIONS_GAP))
        .when_some(busy_text, |el, label| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(px(6.0))
                    .mb(px(spacing::PORTAL_SIDEBAR_SECTION_GAP))
                    .px(px(spacing::PORTAL_SIDEBAR_ACTION_PAD))
                    .py(px(4.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .bg(theme.sidebar_card())
                    .text_size(px(font_size::PORTAL_SIDEBAR_CAPTION))
                    .font_weight(Theme::weight_regular())
                    .text_color(theme.sidebar_meta())
                    .child(spinner(STATUS_SPINNER_PX, theme.text_brand()))
                    .child(div().min_w_0().truncate().child(SharedString::from(label))),
            )
        })
        .child(render_action_slot_with_filter(
            state,
            search_filter,
            search_input,
            theme,
            handler,
        ))
        .child(drag_strip(spacing::PORTAL_SIDEBAR_ACTIONS_GAP));

    let top = vstack()
        .child(drag_strip(spacing::PORTAL_SIDEBAR_HEAD_TOP))
        .child(head)
        .child(actions)
        .children(render_damaged_notice(&state.damaged, theme, handler));

    let pinned_collapsed = state.is_section_collapsed(SidebarSection::Pinned);

    let section_gap = px(state.sidebar_style.metrics().section_gap);
    let body = crate::row_gestures::watch_pin_press(sidebar_sections_container(), state);
    let mut scroll_body = dismiss_hover_on_scroll(body, handler);
    let mut has_section = false;
    let mut push_section = |body: Stateful<Div>, section: Div| {
        let gap = std::mem::replace(&mut has_section, true);
        body.child(section.when(gap, |s| s.mt(section_gap)))
    };

    if let Some(agent) = &state.layout.damaged {
        let notice = crate::sidebar_states::render_damaged(agent, theme, handler);
        scroll_body = push_section(scroll_body, notice);
    }
    if let Some(filter_bar) =
        render_active_filter_bar_with_flags(&state.filter, flags, theme, handler)
    {
        scroll_body = push_section(scroll_body, filter_bar);
    }

    let visible_pinned = sd::visible_pinned(state, flags);
    let cid = state.connection_id.as_deref();
    if !visible_pinned.is_empty() {
        anchor_visible |= !pinned_collapsed
            && popover_target.is_some_and(|t| rows_contain_session(&visible_pinned, t));
        let p = render_pinned_section_with_colors(
            &visible_pinned,
            pinned_collapsed,
            &state.session_colors,
            Some(state),
            theme,
            handler,
        );
        let p = if pinned_collapsed {
            p
        } else {
            crate::pinned_extras::resizable(p, state, theme, handler)
        };
        scroll_body = push_section(
            scroll_body,
            sd::attach_pin_drop_zone(p, cid, theme, handler),
        );
    } else if sd::should_mount_empty_pin_shelf(state) {
        let shelf = sd::empty_pin_drop_shelf(state, sidebar_background(theme), theme, handler);
        scroll_body = scroll_body.child(shelf);
    }

    let mut found = !visible_pinned.is_empty();
    if let Some((g_state, g_handler)) = groups
        && g_state.bot_mode_loaded
        && !g_state.rooms.is_empty()
        && let Some(sec) =
            render_group_chats_section(g_state, &state.search_query, theme, g_handler)
    {
        found = true;
        scroll_body = push_section(scroll_body, sec);
    }

    let agents_section = render_agents_section_with_bodies(state, theme, handler, |agent, idx| {
        let expanded = !state.is_agent_collapsed(&agent.profile);
        let t = (!anchor_visible && expanded)
            .then_some(popover_target)
            .flatten();
        let m = (!proj_menu_shown && expanded)
            .then_some(state.project_menu.as_deref())
            .flatten();
        let (body, matched, shown) =
            render_agent_sessions_body(state, agent, idx, flags, (t, m), theme, handler);
        anchor_visible |= matched;
        proj_menu_shown |= shown;
        found |= body.is_some();
        body
    })
    .pb(px(spacing::PORTAL_SIDEBAR_GUTTER));
    let found = found || state.search_names_agent();
    let note = if state.is_searching() {
        render_search_note(state, found, theme)
    } else {
        empty_note(state, flags, visible_pinned.is_empty(), theme, handler)
    };
    // A search without results shows only that, as on main.
    let nothing_found = note.is_some() && !found && state.is_searching();
    if let Some(note) = note {
        scroll_body = push_section(scroll_body, note);
    }
    if !nothing_found {
        scroll_body = push_section(scroll_body, agents_section);
    }

    div()
        .flex()
        .flex_col()
        .w_full()
        .h_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .bg(crate::panel_ground::panel_background(theme))
        .font_family(wings_ui::faces::body())
        .text_color(theme.sidebar_row_ink())
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        // portal-typography.css:17: Portal shell defaults body text to `--portal-weight-regular` (500).
        .font_weight(Theme::weight_regular())
        .debug_selector(|| "portal-sidebar".to_owned())
        .children(crate::panel_grain::layer(theme))
        .child(ProjectMenuReset::new(proj_menu_shown))
        .child(top)
        .child(viewport("sidebar-sections-viewport".into(), scroll_body))
        .children(crate::hidden_tray::render_hidden_tray(
            state, theme, handler,
        ))
        .when_some(
            anchor_visible.then_some(popover).flatten().and_then(|p| {
                render_subagent_popover_watched(p, theme, handler, hover_watch.sink())
            }),
            |el, overlay| el.child(overlay),
        )
        .children(render_sidebar_menus(state, theme, handler))
}

/// Renders an expanded agent's `.portal-agent-sessions` body directly beneath its card:
/// `PortalAgentProjects` (`gap: 2px`, `mb: 4px`) followed by unpinned branch clusters with no
/// intermediate section headers (`portal-sidebar.tsx:644-725`, `portal-sidebar.css:1959-1966`).
fn render_agent_sessions_body(
    state: &SidebarState,
    agent: &AgentCardModel,
    agent_occ: usize,
    flags: SidebarRenderFlags<'_>,
    (popover_target, menu_target): (Option<&str>, Option<&str>),
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> (Option<Div>, bool, bool) {
    let projects = state.visible_projects_for_render_with(&agent.profile, agent.selected, flags);
    let (clusters, hidden_chats) =
        state.visible_clusters_for_render_with(&agent.profile, agent.selected, flags);
    let fold_key = (agent.profile.as_str(), agent.selected, agent_occ);
    let fold = render_fold_row(state, fold_key, hidden_chats, theme, handler);
    if projects.is_empty() && clusters.is_empty() && fold.is_none() {
        return (agent_list_state(state, agent, theme, handler), false, false);
    }
    let matched = popover_target.is_some_and(|t| {
        projects_contain_visible_session(&projects, t, flags.selected_id)
            || clusters_contain_visible_session(&clusters, t, flags.selected_id)
    });
    let mut body = vstack().py(px(spacing::PORTAL_SIDEBAR_CHATS_PAD));
    let colors = Some(&state.session_colors);
    let mut menu_shown = false;
    if !projects.is_empty() {
        let (list, shown) = render_projects_list(
            &projects,
            flags.selected_id,
            state.sidebar_style,
            colors,
            (menu_target, state, &agent.profile),
            theme,
            handler,
        );
        menu_shown = shown;
        body = body.child(list);
    }
    let scope = ClusterScope {
        project: None,
        index: 0,
        selected_id: flags.selected_id,
        style: state.sidebar_style,
        colors,
    };
    let id = item_id("sidebar-agent-chats", &agent.profile, agent_occ);
    body = crate::windowed::branch_clusters(body, id, &clusters, scope, theme, handler);
    let fold_id = item_id("focus-agent-fold", &agent.profile, agent_occ);
    body = body.children(fold.map(|f| observe_container(fold_id, f)));
    let body = sd::attach_unpin_drop_zone(body, state.connection_id.as_deref(), theme, handler);
    (Some(body), matched, menu_shown)
}

type PinnedRowKey<'a> = (Option<&'a str>, Option<&'a str>, &'a str);

fn pinned_row_key<'a>(row: &'a ChatRowModel, id: &'a str) -> PinnedRowKey<'a> {
    (row.connection_id.as_deref(), row.profile.as_deref(), id)
}

pub(crate) fn group_pinned_rows(
    rows: &[ChatRowModel],
) -> Vec<(&ChatRowModel, Vec<(&ChatRowModel, usize)>)> {
    let present: HashSet<PinnedRowKey<'_>> = rows
        .iter()
        .map(|r| pinned_row_key(r, r.id.as_str()))
        .collect();
    let mut by_parent: HashMap<PinnedRowKey<'_>, Vec<usize>> = HashMap::new();
    let mut roots = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        if row.is_branch_child
            && let Some(pid) = row.parent_session_id.as_deref()
            && pid != row.id
            && present.contains(&pinned_row_key(row, pid))
        {
            by_parent
                .entry(pinned_row_key(row, pid))
                .or_default()
                .push(idx);
        } else {
            roots.push(idx);
        }
    }
    let mut seen = vec![false; rows.len()];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut grouped = Vec::with_capacity(roots.len());
    for root_idx in roots.into_iter().chain(0..rows.len()) {
        if std::mem::replace(&mut seen[root_idx], true) {
            continue;
        }
        let mut children = Vec::new();
        let root_key = pinned_row_key(&rows[root_idx], rows[root_idx].id.as_str());
        if let Some(direct) = by_parent.remove(&root_key) {
            for idx in direct.into_iter().rev() {
                stack.push((idx, 1));
            }
        }
        while let Some((idx, depth)) = stack.pop() {
            if std::mem::replace(&mut seen[idx], true) {
                continue;
            }
            let extra = depth.min(MAX_BRANCH_INDENT_DEPTH).saturating_sub(1);
            children.push((&rows[idx], extra));
            let key = pinned_row_key(&rows[idx], rows[idx].id.as_str());
            if let Some(nested) = by_parent.remove(&key) {
                let next_depth = depth.saturating_add(1);
                for child_idx in nested.into_iter().rev() {
                    stack.push((child_idx, next_depth));
                }
            }
        }
        grouped.push((&rows[root_idx], children));
    }
    grouped
}

pub(crate) fn pinned_scroll_container() -> Stateful<Div> {
    // Keep `overflow_y_scroll()` on a block container wrapping the inner flex column
    // so GPUI 0.3.0 preserves vertical scroll overflow without collapsing branch margins.
    div()
        .id("portal-sidebar-pinned-scroll")
        .debug_selector(|| "sidebar-pinned-scroll".to_owned())
        .flex_shrink(1.0)
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
}

#[cfg(test)]
fn render_pinned_section(r: &[ChatRowModel], c: bool, t: &Theme, h: &SidebarActionHandler) -> Div {
    render_pinned_section_with_colors(r, c, &HashMap::new(), None, t, h)
}

fn render_pinned_section_with_colors(
    rows: &[ChatRowModel],
    collapsed: bool,
    session_colors: &HashMap<String, SessionColor>,
    state: Option<&SidebarState>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let mut section = vstack()
        .min_h_0()
        .overflow_hidden()
        .when(!collapsed, |el| {
            el.max_h(relative(crate::pinned_extras::PINNED_MAX_HEIGHT_FRACTION))
        })
        .debug_selector(|| "sidebar-pinned".to_owned())
        // simplified-pinned-sessions.tsx:346-357: Pinned omits the count pill.
        .child(observe_container(
            "focus-pinned-heading".into(),
            crate::pinned_extras::heading(
                render_section_toggle(
                    SidebarSection::Pinned,
                    strings::SIDEBAR_PINNED,
                    0,
                    !collapsed,
                    theme,
                    handler,
                ),
                state.filter(|_| !collapsed),
                theme,
                handler,
            ),
        ));
    if !collapsed {
        // simplified-pinned-sessions.tsx:359 -> FocusedSessionList: group pinned branch
        // descendants beneath their pinned ancestor inside a padded branch-list container.
        let list = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(spacing::PORTAL_SIDEBAR_ROW_GAP));
        let list = crate::windowed::pinned_rows(
            list,
            "sidebar-pinned-rows".into(),
            group_pinned_rows(rows),
            session_colors,
            theme,
            handler,
        );
        let sc = dismiss_hover_on_scroll(pinned_scroll_container(), handler).child(list);
        let fade = sidebar_background(theme);
        section =
            section.child(viewport("sidebar-pinned-viewport".into(), sc).with_bottom_fade(fade));
    }
    section
}

/// Builds `.portal-sidebar-head` with top-aligned trailing controls
/// (`28e866ada7:portal-sidebar.css:45-50`: `align-items: flex-start`).
#[cfg(test)]
pub(crate) fn render_sidebar_head(s: &SidebarState, t: &Theme, h: &SidebarActionHandler) -> Div {
    let flags = SidebarRenderFlags::default();
    let (menu, _) = split_filter_menu(s, flags, s.is_search_visible(), t, h);
    render_sidebar_head_with(s, menu, t, h)
}

fn render_sidebar_head_with(
    state: &SidebarState,
    filter_menu: Option<AnyElement>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Div {
    let search_visible = state.is_search_visible();
    div()
        .flex_none()
        .flex()
        .items_start()
        .gap(px(spacing::PORTAL_SIDEBAR_ACTION_GAP))
        .w_full()
        .pl(px(spacing::PORTAL_SIDEBAR_HEAD_START))
        .pr(px(spacing::PORTAL_SIDEBAR_HEAD_END))
        .pb(px(
            spacing::PORTAL_SIDEBAR_HEAD_BOTTOM - spacing::PORTAL_SIDEBAR_ACTIONS_GAP
        ))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_family(wings_ui::faces::display())
                .text_size(px(font_size::PORTAL_SIDEBAR_WORDMARK_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_WORDMARK_LINE))
                .font_weight(Theme::weight_display())
                .text_color(theme.text_primary())
                .child(TrackedDisplayText::new(
                    strings::SIMPLIFIED_AGENTS_CHATS,
                    letter_spacing_px::PORTAL_SIDEBAR_WORDMARK_TRACKING,
                )),
        )
        .child(drag_spacer().min_h(px(line_height_px::PORTAL_SIDEBAR_WORDMARK_LINE)))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(HEAD_ACTIONS_GAP_PX))
                .debug_selector(|| "portal-sidebar-head-actions".to_owned())
                .children(mark_all_read_button(state, theme, handler))
                .when_some(filter_menu, ParentElement::child)
                .child(render_tracked_search_toggle(search_visible, theme, handler)),
        )
}

#[cfg(test)]
fn render_action_slot(s: &SidebarState, t: &Theme, h: &SidebarActionHandler) -> Stateful<Div> {
    render_action_slot_with_filter(s, None, None, t, h)
}

fn render_action_slot_with_filter(
    state: &SidebarState,
    filter_menu: Option<AnyElement>,
    search_input: Option<AnyElement>,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    if state.is_search_visible() {
        search_row::render_search_row(state, filter_menu, search_input, theme, handler)
    } else {
        new_session::render_new_session_slot(state, theme, handler)
            .child(wings_ui::tour_marks::mark("sidebar-nav-new-session"))
    }
}

fn render_section_toggle(
    section: SidebarSection,
    title: &'static str,
    count: usize,
    expanded: bool,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> impl gpui::IntoElement {
    let (hover_bg, hover_ink, key) = (theme.sidebar_hover(), theme.text_secondary(), section.key());
    let chevron = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    div()
        .id(SharedString::from(format!("sidebar-section-{key}")))
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(4.0))
        .pt(px(spacing::PORTAL_SIDEBAR_LABEL_TOP))
        .pb(px(spacing::PORTAL_SIDEBAR_LABEL_BOTTOM))
        .pl(px(spacing::PORTAL_SIDEBAR_BLEED))
        .pr(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_color(theme.sidebar_label())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .on_click(on_click_action(
            handler,
            SidebarAction::ToggleSection(section),
        ))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(font_size::PORTAL_SIDEBAR_LABEL_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
                .font_weight(Theme::weight_regular())
                .child(title),
        )
        .child(icon(
            chevron,
            spacing::PORTAL_SIDEBAR_LABEL_GLYPH,
            theme.sidebar_label(),
        ))
        .when(count > 0, |el| {
            el.child(render_section_count_pill(count, theme).ml_auto())
        })
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
