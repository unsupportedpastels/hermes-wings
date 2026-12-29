//! Deferred hover/focus subagent details popover for active Portal sidebar rows.
//!
//! Mirrors `6ecdb1f5` `portal-subagent-popover.tsx` and `portal-sidebar-indicators.css:218-315`:
//! an `18rem` (`288px`) elevated surface anchored beside the hovered `Working`/`Delegating` row on
//! [`z_order::POPOVER`], pairing a localized plural status header with a block-layout scrollable
//! task list. Rows carrying a child `session_id` emit [`SidebarAction::OpenSessionInNewTab`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, AnyElement, Bounds, Deferred, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, SharedString, Stateful, StatefulInteractiveElement, Styled,
    anchored, div, point, prelude::FluentBuilder, size,
};
use wings_i18n::generated::{format_plural, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{dot, icon, spinner};
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order;

use crate::model::{
    BranchClusterModel, ChatRowModel, IdCounter, ProjectRowModel, SessionDotState, SidebarAction,
    SidebarActionHandler, SidebarSection, SidebarState, classify_status_indicator, scoped_id,
};
use crate::rows::{STATUS_SPINNER_PX, render_status_indicator};
use crate::state::render_flags::SidebarRenderFlags;

/// Pointer hover delay before opening a sidebar subagent popover (`280 ms`).
pub const SUBAGENT_POPOVER_OPEN_DELAY_MS: u64 = 280;
/// Fixed popover width (`18rem` / `288px`, `portal-sidebar-indicators.css:222`).
pub const SUBAGENT_POPOVER_WIDTH_PX: f32 = 288.0;
/// Maximum height of the scrollable task list inside the popover (six `44px` rows).
pub const SUBAGENT_POPOVER_MAX_LIST_HEIGHT_PX: f32 = 264.0;
/// Horizontal gap between the sidebar edge and the popover (`portal-subagent-popover.tsx:21`).
pub const SUBAGENT_POPOVER_GAP_PX: f32 = 8.0;
/// Viewport edge clamping margin (`portal-subagent-popover.tsx:22`).
pub const SUBAGENT_POPOVER_VIEWPORT_MARGIN_PX: f32 = 8.0;
/// Vertical offset aligning the popover header center with the hovered row (`:23`).
pub const SUBAGENT_POPOVER_HEADER_OFFSET_PX: f32 = 22.0;
/// Minimum height of the popover header and each task row (`2.75rem` / `44px`).
pub const SUBAGENT_POPOVER_ROW_MIN_HEIGHT_PX: f32 = 44.0;
/// Static GPUI hover group name shared by popover task rows (never dynamically formatted).
pub const SUBAGENT_POPOVER_ROW_GROUP: &str = "sidebar-subagent-popover-row";

/// Plural i18n key for `Working` popover headings in simple mode.
pub const POPOVER_WORKING_SIMPLE_KEY: &str = "sidebar.row.popoverWorkingSimple";
/// Plural i18n key for `Working` popover headings in advanced mode.
pub const POPOVER_WORKING_ADVANCED_KEY: &str = "sidebar.row.popoverWorkingAdvanced";
/// Plural i18n key for `Delegating` popover headings in simple mode.
pub const POPOVER_DELEGATING_SIMPLE_KEY: &str = "sidebar.row.popoverDelegatingSimple";
/// Plural i18n key for `Delegating` popover headings in advanced mode.
pub const POPOVER_DELEGATING_ADVANCED_KEY: &str = "sidebar.row.popoverDelegatingAdvanced";
/// Plural i18n key for collapsed branch overflow toggles (`portal-branch-copy.ts:21`).
pub const MORE_BRANCHES_KEY: &str = "redesign.portalBranch.moreBranches";

const POPOVER_PAD_X_PX: f32 = 14.0;
const POPOVER_HEADER_PAD_Y_PX: f32 = 10.0;
const POPOVER_LIST_PAD_Y_PX: f32 = 4.0;
const POPOVER_TASK_GLYPH_PX: f32 = 12.0;
const QUEUED_DOT_PX: f32 = 8.0;
const POPOVER_ID_SEP: &str = " · ";

/// Single subagent task row displayed inside the hover/focus subagent popover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentPopoverTask {
    /// Stable task identifier within the parent session's active delegation batch.
    pub id: String,
    /// Optional child session identifier opened in a new tab when clicked.
    pub session_id: Option<String>,
    /// Concise task goal text rendered in the row body.
    pub goal: String,
    /// Whether the task is currently running or queued.
    pub running: bool,
    /// Whether the task still waits to start.
    pub queued: bool,
    /// Whether the task completed successfully (`false` with `!running` denotes failure).
    pub done: bool,
}

/// Pure-data state describing an open sidebar subagent details popover.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubagentPopoverState {
    /// Stored or live identifier of the anchored parent sidebar session row.
    pub session_id: String,
    /// Vertical window coordinate used to align the popover beside the hovered row.
    pub anchor_y: Pixels,
    /// Active status state of the anchored session (`Working` or `Delegating`).
    pub dot_state: SessionDotState,
    /// Number of currently active (running or queued) subagents for `session_id`.
    pub active_count: usize,
    /// Ordered subagent tasks in the active delegation batch.
    pub tasks: Vec<SubagentPopoverTask>,
}

/// Returns `true` when `dot_state` can host a subagent popover (`Working` or `Delegating`).
///
/// Mirrors `6ecdb1f5` `portal-subagent-popover.tsx:60-62`.
pub const fn is_popover_dot_state(dot_state: SessionDotState) -> bool {
    matches!(
        dot_state,
        SessionDotState::Working | SessionDotState::Delegating
    )
}

/// Returns `true` when `popover` qualifies to render (`Working`/`Delegating`, `active_count > 0`,
/// non-empty `tasks`, non-blank `session_id`, and `anchor_visible`).
pub fn should_show_subagent_popover(popover: &SubagentPopoverState, anchor_visible: bool) -> bool {
    anchor_visible
        && !popover.session_id.trim().is_empty()
        && is_popover_dot_state(popover.dot_state)
        && popover.active_count > 0
        && !popover.tasks.is_empty()
}

/// Sanitizes a [`Pixels`] coordinate, clamping `NaN` and infinities to `0px`.
pub fn sanitize_popover_px(value: Pixels) -> Pixels {
    if design(value).is_finite() {
        value
    } else {
        px(0.0)
    }
}

/// Surface emitting a [`SubagentHoverEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubagentHoverSource {
    /// An active `Working`/`Delegating` sidebar chat row.
    Row,
    /// The floating subagent details popover surface anchored to that row.
    Popover,
}

/// Scoped pointer hover transition for a sidebar row or its subagent popover.
///
/// Carrying both `session_id` and [`SubagentHoverSource`] guarantees that a stale `Leave`
/// from row A cannot clear row B's active popover, and a `Leave` from row A arriving after
/// `Enter` on row A's deferred popover (during reverse-order bubble dispatch) stays harmless.
#[derive(Clone, Debug, PartialEq)]
pub enum SubagentHoverEvent {
    /// Pointer entered `source` for `session_id`, anchored at the sanitized row center `anchor_y`.
    Enter {
        /// Stored session identifier of the hovered row or popover owner.
        session_id: String,
        /// Sanitized vertical center coordinate of the anchored row in window space.
        anchor_y: Pixels,
        /// Surface that became hovered (`Row` or `Popover`).
        source: SubagentHoverSource,
    },
    /// Pointer exited `source` for `session_id` (never an unscoped `None`).
    Leave {
        /// Stored session identifier whose surface was exited.
        session_id: String,
        /// Surface that was exited (`Row` or `Popover`).
        source: SubagentHoverSource,
    },
    /// Frame check found the pointer outside both the hovered row and its popover.
    Drift {
        /// Stored session identifier whose surfaces no longer contain the pointer.
        session_id: String,
    },
}

/// Currently active subagent popover hover target, scoped to session and surface.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveSubagentHover {
    /// Stored session identifier of the hovered row or popover owner.
    pub session_id: String,
    /// Sanitized vertical center coordinate of the anchored row in window space.
    pub anchor_y: Pixels,
    /// Most recently entered surface (`Row` or `Popover`).
    pub source: SubagentHoverSource,
}

/// Builds the scoped payload emitted by [`SidebarAction::HoverSubagentRow`] on hover enter/leave.
pub fn hover_action_payload(
    hovered: bool,
    session_id: &str,
    anchor_y: Pixels,
    source: SubagentHoverSource,
) -> SubagentHoverEvent {
    if hovered {
        SubagentHoverEvent::Enter {
            session_id: session_id.to_owned(),
            anchor_y: sanitize_popover_px(anchor_y),
            source,
        }
    } else {
        SubagentHoverEvent::Leave {
            session_id: session_id.to_owned(),
            source,
        }
    }
}

/// Applies a scoped [`SubagentHoverEvent`] to `active`, returning `true` when it changes.
///
/// `Leave` clears `active` only when both `session_id` and `source` match the current target.
pub fn apply_subagent_hover(
    active: &mut Option<ActiveSubagentHover>,
    event: &SubagentHoverEvent,
) -> bool {
    match event {
        SubagentHoverEvent::Enter {
            session_id,
            anchor_y,
            source,
        } => {
            let next = Some(ActiveSubagentHover {
                session_id: session_id.clone(),
                anchor_y: sanitize_popover_px(*anchor_y),
                source: *source,
            });
            if *active == next {
                false
            } else {
                *active = next;
                true
            }
        }
        SubagentHoverEvent::Leave { session_id, source } => {
            let matches = active
                .as_ref()
                .is_some_and(|cur| cur.session_id == *session_id && cur.source == *source);
            if matches {
                *active = None;
                true
            } else {
                false
            }
        }
        SubagentHoverEvent::Drift { session_id } => {
            if active
                .as_ref()
                .is_some_and(|cur| cur.session_id == *session_id)
            {
                *active = None;
                true
            } else {
                false
            }
        }
    }
}

pub(crate) type RowBoundsSink = Rc<RefCell<Vec<Bounds<Pixels>>>>;
thread_local! {
    static HOVER_WATCH: RefCell<Option<(String, RowBoundsSink)>> = const { RefCell::new(None) };
}
pub(crate) struct HoverWatchGuard(Option<(String, RowBoundsSink)>, Option<RowBoundsSink>);
impl HoverWatchGuard {
    pub(crate) fn sink(&self) -> Option<RowBoundsSink> {
        self.1.clone()
    }
}
impl Drop for HoverWatchGuard {
    fn drop(&mut self) {
        HOVER_WATCH.with(|w| *w.borrow_mut() = self.0.take());
    }
}
pub(crate) fn begin_hover_watch(target: Option<&str>) -> HoverWatchGuard {
    let next = target.map(|sid| (sid.to_owned(), Rc::new(RefCell::new(Vec::new()))));
    let sink = next.as_ref().map(|(_, s)| Rc::clone(s));
    HoverWatchGuard(HOVER_WATCH.with(|w| w.replace(next)), sink)
}
pub(crate) fn hover_watch_for(session_id: &str) -> Option<RowBoundsSink> {
    HOVER_WATCH.with(|w| {
        w.borrow()
            .as_ref()
            .filter(|(sid, _)| sid == session_id)
            .map(|(_, s)| Rc::clone(s))
    })
}
pub(crate) fn dismiss_hover_on_scroll(
    el: Stateful<Div>,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    if !HOVER_WATCH.with(|w| w.borrow().is_some()) {
        return el;
    }
    let h = Rc::clone(handler);
    el.on_scroll(move |_, w, cx| h(SidebarAction::DismissSubagentHover, w, cx))
}
pub(crate) fn union_bounds(children: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
    let (mut l, mut t, mut r, mut b) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for bounds in children {
        let (x, y) = (design(bounds.origin.x), design(bounds.origin.y));
        let (w, h) = (design(bounds.size.width), design(bounds.size.height));
        if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w >= 0.0 && h > 0.0 {
            (l, t, r, b) = (l.min(x), t.min(y), r.max(x + w), b.max(y + h));
        }
    }
    (r >= l && b > t && r.is_finite() && b.is_finite())
        .then(|| Bounds::new(point(px(l), px(t)), size(px(r - l), px(b - t))))
}

/// Computes the vertical center [`Pixels`] from a row's prepainted child [`Bounds`].
///
/// Takes the union of finite, positive-height children (including the row's full-height
/// trailing overlay) so `anchor_y` stays pinned to the painted row center regardless of where
/// inside the row the pointer crosses.
pub fn row_anchor_y_from_children(children: &[Bounds<Pixels>]) -> Option<Pixels> {
    let b = union_bounds(children)?;
    let center = design(b.origin.y) + design(b.size.height) * 0.5;
    center.is_finite().then_some(px(center))
}

/// Resolves the popover `anchor_y`, preferring the row's painted `bounds_center_y` over `cursor_y`.
///
/// Falls back to sanitized `cursor_y` only before the row is prepainted (or if non-finite).
pub fn resolve_hover_anchor_y(bounds_center_y: Option<Pixels>, cursor_y: Pixels) -> Pixels {
    bounds_center_y
        .filter(|y| design(*y).is_finite())
        .unwrap_or_else(|| sanitize_popover_px(cursor_y))
}

/// Computes the sanitized top-left anchor [`Point`] for `anchor_y` beside `sidebar_right_px`.
pub fn popover_anchor_point(anchor_y: Pixels, sidebar_right_px: f32) -> Point<Pixels> {
    let base_x = if sidebar_right_px.is_finite() {
        sidebar_right_px
    } else {
        spacing::SESSIONS_PANE_WIDTH
    };
    let x = (base_x + SUBAGENT_POPOVER_GAP_PX).max(SUBAGENT_POPOVER_VIEWPORT_MARGIN_PX);
    let y = (design(sanitize_popover_px(anchor_y)) - SUBAGENT_POPOVER_HEADER_OFFSET_PX)
        .max(SUBAGENT_POPOVER_VIEWPORT_MARGIN_PX);
    point(px(x), px(y))
}

/// Formats the localized popover header for `dot_state`, `active_count`, and `advanced` mode.
///
/// Mirrors `6ecdb1f5` `portal-subagent-popover.tsx:333-340`.
pub fn format_popover_header(
    dot_state: SessionDotState,
    active_count: usize,
    advanced: bool,
) -> String {
    let key = match (dot_state, advanced) {
        (SessionDotState::Working, false) => POPOVER_WORKING_SIMPLE_KEY,
        (SessionDotState::Working, true) => POPOVER_WORKING_ADVANCED_KEY,
        (_, false) => POPOVER_DELEGATING_SIMPLE_KEY,
        (_, true) => POPOVER_DELEGATING_ADVANCED_KEY,
    };
    format_plural(key, active_count)
        .unwrap_or_else(|| strings::SIDEBAR_ROW_STATUS_WORKING.to_owned())
}

/// Resolves the localized trailing status label for a popover task row.
pub const fn task_status_label(task: &SubagentPopoverTask) -> &'static str {
    if task.queued {
        strings::AGENTS_QUEUED
    } else if task.running {
        strings::SIDEBAR_ROW_TASK_STATUS_RUNNING
    } else if task.done {
        strings::SIDEBAR_ROW_TASK_STATUS_DONE
    } else {
        strings::COMMON_FAILED
    }
}

/// Resolves the click action for a popover task row (`OpenSessionInNewTab` when `session_id` is set).
pub fn task_click_action(task: &SubagentPopoverTask) -> Option<SidebarAction> {
    let sid = task.session_id.as_deref()?.trim();
    (!sid.is_empty()).then(|| SidebarAction::OpenSessionInNewTab(sid.to_owned()))
}

/// Formats the collapsed branch overflow toggle label using `redesign.portalBranch.moreBranches`.
///
/// Mirrors `6ecdb1f5` `portal-branch-copy.ts:21` (`"1 more branch"` / `"N more branches"`, no `+`).
pub fn format_more_branches(hidden: usize) -> String {
    format_plural(MORE_BRANCHES_KEY, hidden)
        .unwrap_or_else(|| strings::SIMPLIFIED_AGENTS_SHOW_MORE_CHATS.to_owned())
}

pub(crate) fn scoped_row_id(
    prefix: &'static str,
    scope: &'static str,
    project_scope: Option<(&str, usize)>,
    id: &str,
    occ: usize,
) -> gpui::ElementId {
    match project_scope {
        Some((pid, pidx)) => gpui::ElementId::named_usize(
            SharedString::from(format!("{prefix}:{scope}:{}:{pid}:{pidx}:{id}", pid.len())),
            occ,
        ),
        None => scoped_id(prefix, scope, id, occ),
    }
}

pub(crate) fn cluster_item_id(
    prefix: &'static str,
    project_scope: Option<(&str, usize)>,
    id: &str,
    occ: usize,
) -> gpui::ElementId {
    if project_scope.is_some() {
        scoped_row_id(prefix, "project", project_scope, id, occ)
    } else {
        crate::model::item_id(prefix, id, occ)
    }
}

/// Every chat row of the sidebar, pinned ones first.
pub fn visit_sidebar_rows<'a>(s: &'a SidebarState, mut f: impl FnMut(&'a ChatRowModel)) {
    let visit_clusters = |cs: &'a [BranchClusterModel], f: &mut dyn FnMut(&'a ChatRowModel)| {
        for c in cs {
            f(&c.parent);
            c.children.iter().for_each(&mut *f);
        }
    };
    s.pinned.iter().for_each(&mut f);
    let pk: std::collections::BTreeSet<_> = s.agent_projects.keys().collect();
    for p in s
        .projects
        .iter()
        .chain(pk.into_iter().flat_map(|k| &s.agent_projects[k]))
    {
        if p.clusters.is_empty() {
            p.sessions.iter().for_each(&mut f);
        } else {
            visit_clusters(&p.clusters, &mut f);
        }
    }
    visit_clusters(&s.clusters, &mut f);
    let ck: std::collections::BTreeSet<_> = s.agent_clusters.keys().collect();
    for k in ck {
        visit_clusters(&s.agent_clusters[k], &mut f);
    }
    s.chat_list.search.rows.iter().for_each(f);
}

pub(crate) fn rows_contain_session(rows: &[ChatRowModel], target: &str) -> bool {
    rows.iter().any(|row| row.matches_stored_id(target))
}

pub(crate) fn clusters_contain_visible_session(
    clusters: &[BranchClusterModel],
    target: &str,
    selected_id: Option<&str>,
) -> bool {
    clusters.iter().any(|cluster| {
        if cluster.parent.matches_stored_id(target) {
            return true;
        }
        if cluster.children.is_empty() {
            return false;
        }
        let (visible, _) = cluster.visible_children(selected_id);
        visible
            .into_iter()
            .any(|(child, _)| child.matches_stored_id(target))
    })
}

pub(crate) fn projects_contain_visible_session(
    projects: &[ProjectRowModel],
    target: &str,
    selected_id: Option<&str>,
) -> bool {
    projects.iter().any(|project| {
        if !project.expanded {
            return false;
        }
        if !project.clusters.is_empty() {
            clusters_contain_visible_session(&project.clusters, target, selected_id)
        } else {
            rows_contain_session(&project.sessions, target)
        }
    })
}

/// Returns `true` when a row matching `session_id` is currently visible (not collapsed, filtered,
/// or folded behind a `moreBranches` / `Show more` cap) in `state`.
pub fn is_popover_anchor_visible(state: &SidebarState, session_id: &str) -> bool {
    let target = session_id.trim();
    if target.is_empty() {
        return false;
    }
    let flags = SidebarRenderFlags::for_render(state);
    if !state.pinned.is_empty() && !state.is_section_collapsed(SidebarSection::Pinned) {
        let pinned: Cow<'_, [ChatRowModel]> = if state.needs_row_transform_with(flags) {
            Cow::Owned(state.visible_pinned_with(flags))
        } else {
            Cow::Borrowed(&state.pinned)
        };
        if rows_contain_session(&pinned, target) {
            return true;
        }
    }
    let has_host = state
        .host_label
        .as_deref()
        .is_some_and(|label| !label.trim().is_empty());
    if state.is_section_collapsed(SidebarSection::Agents)
        || (has_host && state.is_gateway_collapsed())
    {
        return false;
    }
    state.visible_agents().into_iter().any(|agent| {
        if state.is_agent_collapsed(&agent.profile) {
            return false;
        }
        let projects =
            state.visible_projects_for_render_with(&agent.profile, agent.selected, flags);
        if projects_contain_visible_session(&projects, target, flags.selected_id) {
            return true;
        }
        let (clusters, _) =
            state.visible_clusters_for_render_with(&agent.profile, agent.selected, flags);
        clusters_contain_visible_session(&clusters, target, flags.selected_id)
    })
}

/// Builds the block-layout vertical scroll container for popover task rows.
///
/// Omits `.flex().flex_col()` so GPUI `0.3.0` preserves vertical scroll overflow.
pub fn subagent_popover_scroll_container(theme: &Theme) -> Stateful<Div> {
    div()
        .id("portal-subagent-popover-list")
        .flex_shrink(1.0)
        .w_full()
        .min_w_0()
        .min_h_0()
        .max_h(px(SUBAGENT_POPOVER_MAX_LIST_HEIGHT_PX))
        .overflow_y_scroll()
        .py(px(POPOVER_LIST_PAD_Y_PX))
        .border_t_1()
        .border_color(theme.border_divider())
}

fn render_task_glyph(task: &SubagentPopoverTask, theme: &Theme) -> AnyElement {
    let glyph = if task.queued {
        dot(QUEUED_DOT_PX, theme.text_tertiary()).into_any_element()
    } else if task.running {
        spinner(STATUS_SPINNER_PX, theme.text_brand()).into_any_element()
    } else if task.done {
        icon(Icon::Check, POPOVER_TASK_GLYPH_PX, theme.status_success()).into_any_element()
    } else {
        icon(Icon::Close, POPOVER_TASK_GLYPH_PX, theme.status_danger()).into_any_element()
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(POPOVER_TASK_GLYPH_PX))
        .child(glyph)
        .into_any_element()
}

pub(crate) fn render_popover_task_row(
    parent_session_id: &str,
    task: &SubagentPopoverTask,
    occ: usize,
    row_group: SharedString,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let done_style = !task.running;
    let goal_color = if done_style {
        theme.text_tertiary()
    } else {
        theme.text_secondary()
    };
    let id_color = if done_style {
        theme.text_tertiary()
    } else {
        theme.text_primary()
    };
    let trimmed_id = task.id.trim();
    let trimmed_goal = task.goal.trim();
    let click_action = task_click_action(task);
    let hover_bg = theme.sidebar_hover();
    let press_bg = theme.sidebar_press();
    let click_handler = Rc::clone(handler);

    div()
        .id(scoped_id(
            "subagent-popover-task",
            parent_session_id,
            &task.id,
            occ,
        ))
        .group(row_group)
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .min_h(px(SUBAGENT_POPOVER_ROW_MIN_HEIGHT_PX))
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .px(px(POPOVER_PAD_X_PX))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .text_color(goal_color)
        .when_some(click_action, |el, action| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(press_bg))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    click_handler(action.clone(), window, cx);
                })
        })
        .child(render_task_glyph(task, theme))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .overflow_hidden()
                .when(!trimmed_id.is_empty(), |el| {
                    el.child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_family(FONT_MONO)
                            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                            .font_weight(Theme::weight_display())
                            .text_color(id_color)
                            .child(SharedString::from(trimmed_id.to_owned())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(theme.text_tertiary())
                            .child(SharedString::new_static(POPOVER_ID_SEP)),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(wings_ui::one_line(trimmed_goal.to_owned())),
                ),
        )
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                .font_weight(Theme::weight_display())
                .text_color(theme.text_tertiary())
                .child(SharedString::new_static(task_status_label(task))),
        )
}

/// Builds the elevated floating card surface for an eligible [`SubagentPopoverState`].
pub fn build_subagent_popover_surface(
    popover: &SubagentPopoverState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let waiting = popover.tasks.iter().any(|t| t.queued);
    let count = popover.active_count;
    let working = || format_popover_header(popover.dot_state, count, true);
    let heading = waiting.then(|| format_plural("statusStack.subagents", count));
    let heading = heading.flatten().unwrap_or_else(working);
    let header_glyph =
        render_status_indicator(classify_status_indicator(popover.dot_state, false), theme);
    let row_group = SharedString::new_static(SUBAGENT_POPOVER_ROW_GROUP);

    let mut list = div().flex().flex_col().w_full().min_w_0();
    let mut ids = IdCounter::default();
    for task in &popover.tasks {
        let occ = ids.next(&task.id);
        list = list.child(render_popover_task_row(
            &popover.session_id,
            task,
            occ,
            row_group.clone(),
            theme,
            handler,
        ));
    }

    let hover_sid = popover.session_id.clone();
    let hover_y = sanitize_popover_px(popover.anchor_y);
    let (hover_handler, out_handler) = (Rc::clone(handler), Rc::clone(handler));

    div()
        .id("portal-subagent-popover")
        .flex()
        .flex_col()
        .w(px(SUBAGENT_POPOVER_WIDTH_PX))
        .overflow_hidden()
        .rounded(px(radius::PORTAL_SIDEBAR_POPOVER_RADIUS))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .text_color(theme.text_primary())
        .debug_selector(|| "portal-subagent-popover".to_owned())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(move |_, window, cx| {
            out_handler(SidebarAction::DismissSubagentHover, window, cx);
        })
        .on_hover(move |hovered, window, cx| {
            let payload =
                hover_action_payload(*hovered, &hover_sid, hover_y, SubagentHoverSource::Popover);
            hover_handler(SidebarAction::HoverSubagentRow(payload), window, cx);
        })
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .min_w_0()
                .min_h(px(SUBAGENT_POPOVER_ROW_MIN_HEIGHT_PX))
                .gap(px(spacing::PORTAL_SPACE_TIGHT))
                .px(px(POPOVER_PAD_X_PX))
                .py(px(POPOVER_HEADER_PAD_Y_PX))
                .text_color(theme.text_brand())
                .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                .font_weight(Theme::weight_medium())
                .when_some(header_glyph, |el, glyph| el.child(glyph))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(SharedString::from(heading)),
                ),
        )
        .child(subagent_popover_scroll_container(theme).child(list))
}

/// Renders the deferred sidebar subagent popover on [`z_order::POPOVER`] when eligible.
///
/// Returns `None` when `dot_state` is neither `Working` nor `Delegating`, `active_count == 0`,
/// `tasks` is empty, or `session_id` is blank. Callers mounting the popover beside a sidebar
/// (such as [`crate::view::render_sidebar_with_overlays`]) must also gate on the anchored row
/// being visible.
pub fn render_subagent_popover(
    popover: &SubagentPopoverState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Option<Deferred> {
    render_subagent_popover_watched(popover, theme, handler, None)
}
pub(crate) fn render_subagent_popover_watched(
    popover: &SubagentPopoverState,
    theme: &Theme,
    handler: &SidebarActionHandler,
    row_bounds: Option<RowBoundsSink>,
) -> Option<Deferred> {
    if !should_show_subagent_popover(popover, true) {
        return None;
    }
    let surface = build_subagent_popover_surface(popover, theme, handler);
    let surface = if let Some(rows) = row_bounds {
        let (sid, drift_handler) = (popover.session_id.clone(), Rc::clone(handler));
        div()
            .on_children_prepainted(move |children, window, cx| {
                let Some(pop) = union_bounds(&children) else {
                    return;
                };
                let (rows, sid, h) = (Rc::clone(&rows), sid.clone(), Rc::clone(&drift_handler));
                window.defer(cx, move |window, cx| {
                    let pos = window.mouse_position();
                    if !pop.contains(&pos) && !rows.borrow().iter().any(|b| b.contains(&pos)) {
                        let ev = SubagentHoverEvent::Drift { session_id: sid };
                        h(SidebarAction::HoverSubagentRow(ev), window, cx);
                    }
                });
            })
            .occlude()
            .child(surface)
    } else {
        div().occlude().child(surface)
    };
    let anchor = popover_anchor_point(popover.anchor_y, spacing::SESSIONS_PANE_WIDTH);
    Some(z_order::deferred_layer(
        anchored()
            .anchor(Anchor::TopLeft)
            .position(anchor)
            .snap_to_window_with_margin(px(SUBAGENT_POPOVER_VIEWPORT_MARGIN_PX))
            .child(surface),
        z_order::POPOVER,
    ))
}

#[cfg(test)]
#[path = "subagent_popover_tests.rs"]
mod tests;
