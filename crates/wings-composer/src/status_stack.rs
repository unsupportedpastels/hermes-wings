//! Above-composer status stack tray (`StatusTrayCard`, `StatusSection`, `StatusItemRow`)
//! and centered seam grip pill (`StatusDrawerToggle`), matching Desktop `28e866ada7`.
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{
    ActionHandler, COMPOSER_DOCK_GROUP, COMPOSER_SCROLLED_UP_OPACITY, ComposerAction,
    ComposerState, on_click_action,
};
use crate::status_stack_subagents::render_subagent_section;
use gpui::{
    AnyElement, Div, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    relative,
};
use wings_i18n::generated::{function_signature, strings as s};
use wings_icons::generated::Icon;
use wings_protocol::core::status_stack::{
    BackgroundProcess, PreviewArtifact, TodoItem, TodoStatus, todo_tree,
};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;
/// Outer height of the collapsed single-row `StatusTrayCard` (`1 + 24 + 1 = 26px`).
pub(crate) const STATUS_TRAY_HEIGHT_PX: f32 = 26.0;
/// Maximum outer height of the expanded `StatusTrayCard` (`max-h-[40vh]` cap).
pub(crate) const STATUS_TRAY_MAX_HEIGHT_PX: f32 = 240.0;
pub(crate) const ROW_MIN_H: f32 = 24.0;
#[cfg(test)]
pub(crate) const SCROLL_MAX_H: f32 = STATUS_TRAY_MAX_HEIGHT_PX - 2.0;
pub(crate) const SECTION_BODY_PB_PX: f32 = 2.0;
pub(super) const ROW_DOT_PX: f32 = 6.0;
pub(super) const ROW_SPINNER_ALPHA: f32 = 0.80;
pub(super) const ROW_MUTED_ALPHA: f32 = 0.75;
const ROW_CANCEL_ALPHA: f32 = 0.45;
pub(crate) const GRIP_PILL_WIDTH_PX: f32 = 28.0;
pub(crate) const GRIP_PILL_HEIGHT_PX: f32 = 3.0;
pub(crate) const GRIP_HIT_WIDTH_PX: f32 = 48.0;
pub(crate) const GRIP_HIT_HEIGHT_PX: f32 = 16.0;
pub(crate) const GRIP_TOP_OFFSET_PX: f32 = -8.0;
pub(crate) const GRIP_REST_OPACITY: f32 = 0.35;
pub(crate) const SECTION_LABEL_OPACITY: f32 = 0.92;
pub(crate) const SECTION_ICON_OPACITY: f32 = 0.70;
pub(super) const SECTION_HOVER_OPACITY: f32 = 0.90;
const CARET_ICON_SIZE_PX: f32 = 12.0;
const SERVER_ICON_SIZE_PX: f32 = rows::ROW_ICON_PX;
const GRIP_GROUP: &str = "status-drawer-toggle";
/// Applies `0.30` scrolled-up dimming and `group-hover/composer-dock:opacity-100`.
pub(crate) fn apply_scrolled_up_fade(el: Div, state: &ComposerState) -> Div {
    el.when(state.is_scrolled_up_dimmed(), |el| {
        el.opacity(COMPOSER_SCROLLED_UP_OPACITY)
            .group_hover(COMPOSER_DOCK_GROUP, |s| s.opacity(1.0))
    })
}
pub(crate) fn col() -> Div {
    div().flex().flex_col().w_full().min_w_0()
}
pub(crate) use git::{
    CODING_ROW_GAP_PX, CODING_ROW_ICON_SLOT_PX, has_context_header, render_context_header,
};
#[cfg(test)]
pub(crate) use git::{CODING_ROW_IDENTITY_GAP_PX, CODING_ROW_MIN_HEIGHT_PX};
#[cfg(test)]
pub(crate) use layout::tray_budgets_for_state;
pub(crate) use layout::{block_scroll, render_section_body};
pub(crate) use rows::ROW_ICON_PX;
use rows::{Row, RowText};
pub(crate) fn fmt_i18n(key: &str, pairs: &[(&str, &str)]) -> String {
    let body = function_signature(key)
        .and_then(|s| s.split_once("=>").map(|(_, b)| b.trim()))
        .unwrap_or_default();
    pairs
        .iter()
        .fold(body.to_owned(), |acc, (k, v)| acc.replace(k, v))
}
/// Formats `statusStack.background` from `wings_i18n::generated::FUNCTIONS`.
pub(crate) fn background_count_label(count: usize) -> String {
    fmt_i18n("statusStack.background", &[("{count}", &count.to_string())])
}
fn todos_count_label(done: usize, total: usize, prev: bool) -> String {
    let key = if prev {
        "statusStack.previousTodos"
    } else {
        "statusStack.todos"
    };
    let (d, t) = (done.to_string(), total.to_string());
    fmt_i18n(key, &[("{done}", &d), ("{total}", &t)])
}
fn exit_code_label(code: i64) -> String {
    fmt_i18n("statusStack.exit", &[("{code}", &code.to_string())])
}
fn goal_turn_label(turns: u64, max: u64) -> Option<String> {
    if turns == 0 && max == 0 {
        return None;
    }
    let t = turns.to_string();
    if max > 0 {
        let m = max.to_string();
        Some(fmt_i18n(
            "statusStack.control.goalActiveTurns",
            &[("{turn}", &t), ("{maxTurns}", &m)],
        ))
    } else {
        Some(fmt_i18n("statusStack.control.goalTurn", &[("{turn}", &t)]))
    }
}
fn loop_run_label(ticks: u64, times: u64) -> Option<String> {
    (times > 0).then(|| {
        let (c, t) = (ticks.to_string(), times.to_string());
        fmt_i18n(
            "statusStack.control.loopRunCount",
            &[("{current}", &c), ("{total}", &t)],
        )
    })
}
fn active_todos(state: &ComposerState) -> (&[TodoItem], bool) {
    let st = &state.status_stack;
    if !st.todos.is_empty() {
        (&st.todos, false)
    } else if !state.busy && !st.retained_todos.is_empty() {
        (&st.retained_todos, true)
    } else {
        (&[], false)
    }
}
/// The background work the stack shows: none while Simple mode folds it.
fn visible_bg(state: &ComposerState) -> Vec<&BackgroundProcess> {
    if tasks::folded(state) {
        return Vec::new();
    }
    undismissed_bg(state)
}
fn bg_count(state: &ComposerState) -> usize {
    if tasks::folded(state) {
        return 0;
    }
    undismissed_bg(state).len().max(state.background_task_count)
}
fn undismissed_bg(state: &ComposerState) -> Vec<&BackgroundProcess> {
    let st = &state.status_stack;
    st.background
        .iter()
        .filter(|p| !st.dismissed_background.contains(&p.id))
        .collect()
}
fn visible_previews(state: &ComposerState) -> Vec<&PreviewArtifact> {
    let st = &state.status_stack;
    st.previews
        .iter()
        .filter(|p| !st.dismissed_previews.contains(&p.id))
        .collect()
}
fn has_visible_bg(state: &ComposerState) -> bool {
    bg_count(state) > 0
}
fn control_row_count(state: &ComposerState) -> usize {
    state.status_stack.control.snapshot.as_ref().map_or(0, |s| {
        usize::from(s.goal.is_some())
            + usize::from(s.loop_ctl.is_some())
            + usize::from(s.heartbeat.is_some())
    })
}
pub(crate) fn collapsed_tray_row_count(state: &ComposerState) -> usize {
    let has_bg = has_visible_bg(state);
    let has_todos = !active_todos(state).0.is_empty();
    let has_subagents = tasks::has_subagents(state);
    usize::from(has_bg)
        + usize::from(has_todos)
        + usize::from(has_subagents)
        + usize::from(tasks::shown(state))
        + usize::from(!state.queued_messages.is_empty())
        + control_row_count(state)
        + usize::from(controls::visible_error(state).is_some())
        + visible_previews(state).len()
}
pub(crate) fn has_status_stack_content(state: &ComposerState) -> bool {
    collapsed_tray_row_count(state) > 0
}
#[cfg(test)]
pub(crate) fn tray_section_keys(state: &ComposerState) -> Vec<&'static str> {
    let mut keys = Vec::new();
    let has_ctl = state
        .status_stack
        .control
        .snapshot
        .as_ref()
        .is_some_and(|s| s.goal.is_some() || s.loop_ctl.is_some() || s.heartbeat.is_some());
    if has_ctl {
        keys.push("control");
    }
    let (todos, hist) = active_todos(state);
    if !todos.is_empty() && !hist {
        keys.push("todo");
    }
    if tasks::shown(state) {
        keys.push("tasks");
    }
    if tasks::has_subagents(state) {
        keys.push("subagent");
    }
    if has_visible_bg(state) {
        keys.push("background");
    }
    if !todos.is_empty() && hist {
        keys.push("retained-todo");
    }
    if !state.queued_messages.is_empty() {
        keys.push("queue");
    }
    if !visible_previews(state).is_empty() {
        keys.push("preview");
    }
    keys
}
pub(crate) fn row_flex() -> Div {
    div().flex().items_center()
}
pub(crate) fn non_empty_or(raw: &str, fallback: &str) -> String {
    let t = raw.trim();
    if t.is_empty() { fallback } else { t }.to_owned()
}
fn muted_spinner(theme: &Theme) -> AnyElement {
    rows::row_spinner(theme.text_muted().opacity(ROW_SPINNER_ALPHA))
}
fn render_todo_row(item: &TodoItem, depth: usize, hist: bool, theme: &Theme) -> Stateful<Div> {
    let m = theme.text_muted();
    let (lead, active) = match item.status {
        TodoStatus::InProgress if !hist => (muted_spinner(theme), true),
        TodoStatus::Pending | TodoStatus::InProgress => (rows::pending_ring(theme), false),
        TodoStatus::Completed => (
            rows::glyph_el(Icon::CheckboxOn, theme.status_success()),
            false,
        ),
        TodoStatus::Cancelled => (
            rows::glyph_el(Icon::Cancel, m.opacity(ROW_CANCEL_ALPHA)),
            false,
        ),
    };
    let fg = if active {
        theme.text_primary().opacity(SECTION_LABEL_OPACITY)
    } else {
        m.opacity(ROW_MUTED_ALPHA)
    };
    let kind = if hist { "rtodo" } else { "todo" };
    let id = SharedString::from(format!("status-{kind}-{}", item.id));
    let mut row = Row::new(id).leading(lead);
    row.depth = depth;
    let text = RowText::tinted(fg);
    row.build(rows::row_line(item.content.clone(), text, None), theme)
}
pub(crate) struct SectionSpec {
    pub(crate) id: &'static str,
    pub(crate) body_id: &'static str,
    pub(crate) glyph: Icon,
    pub(crate) glyph_color: Option<Hsla>,
    pub(crate) label: String,
    pub(crate) collapsed_indicator: Option<AnyElement>,
    pub(crate) accessory: Option<AnyElement>,
    pub(crate) toggle_action: ComposerAction,
    pub(crate) body_max_h: f32,
    pub(crate) scroll_body: bool,
    pub(crate) rows: Option<Vec<AnyElement>>,
}
pub(crate) fn render_section(spec: SectionSpec, theme: &Theme, handler: &ActionHandler) -> Div {
    let caret = if spec.rows.is_some() {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let lfg = theme.text_muted().opacity(SECTION_LABEL_OPACITY);
    let ifg = spec
        .glyph_color
        .unwrap_or_else(|| theme.text_muted().opacity(SECTION_ICON_OPACITY));
    let hfg = theme.text_primary().opacity(SECTION_HOVER_OPACITY);
    let gbox = row_flex()
        .flex_none()
        .justify_center()
        .w(px(SERVER_ICON_SIZE_PX));
    let gbox = gbox.child(icon(spec.glyph, SERVER_ICON_SIZE_PX, ifg));
    let mut trig = row_flex().id(spec.id).flex_none().w_full().min_w_0();
    trig = trig
        .min_h(px(ROW_MIN_H))
        .gap(px(6.0))
        .px(px(8.0))
        .py(px(4.0));
    trig = trig
        .cursor_pointer()
        .text_color(lfg)
        .font_weight(Theme::weight_regular());
    trig = trig.text_size(px(fs::PORTAL_TYPE_CAPTION_SIZE));
    trig = trig.line_height(px(lh::PORTAL_BREADCRUMB_LINE));
    trig = trig.hover(move |s| s.text_color(hfg));
    trig = trig.on_mouse_down(MouseButton::Left, stop_mouse_down);
    trig = trig.on_click(on_click_action(handler, spec.toggle_action));
    // The focus ring's border must not push the text.
    trig = rows::keyboard_stop(trig, theme).px(px(7.0)).py(px(3.0));
    trig = trig.debug_selector(|| "status-section-trigger".to_owned());
    let name = SharedString::from(spec.label.clone());
    trig = trig.role(gpui::accesskit::Role::Button).aria_label(name);
    trig = trig.aria_expanded(spec.rows.is_some());
    trig = trig.child(icon(caret, CARET_ICON_SIZE_PX, lfg)).child(gbox);
    trig = trig.child(div().min_w_0().truncate().child(spec.label));
    if let Some(indicator) = spec.collapsed_indicator {
        trig = trig.child(row_flex().flex_none().child(indicator));
    }
    if let Some(acc) = spec.accessory {
        // The buttons sit beside the padded label, 4px from the edge, and leave its height alone.
        let acc = div().flex_none().my(px(-4.0)).mr(px(-4.0)).child(acc);
        trig = trig.child(div().flex_1()).child(acc);
    }
    let mut sec = col()
        .when(spec.rows.is_none(), |el| el.flex_none())
        .when(spec.rows.is_some(), |el| el.min_h_0())
        .debug_selector(|| "status-stack-section".to_owned())
        .child(trig);
    if let Some(items) = spec.rows {
        sec = sec.child(render_section_body(
            spec.body_id,
            spec.body_max_h,
            spec.scroll_body,
            items,
        ));
    }
    sec
}
fn render_todos_section(
    todos: &[TodoItem],
    hist: bool,
    expanded: bool,
    body_max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    let rows = expanded.then(|| {
        todo_tree(todos)
            .into_iter()
            .map(|(t, d)| render_todo_row(t, d, hist, theme).into_any_element())
            .collect()
    });
    let (id, body_id, toggle_action) = if hist {
        (
            "composer-status-stack-retained-todos",
            "composer-status-stack-retained-todos-body",
            ComposerAction::ToggleStatusStack,
        )
    } else {
        (
            "composer-status-stack-todos",
            "composer-status-stack-todos-body",
            ComposerAction::ToggleTodos,
        )
    };
    let spec = SectionSpec {
        id,
        body_id,
        glyph: Icon::CheckboxOn,
        glyph_color: None,
        label: todos_count_label(done, todos.len(), hist),
        collapsed_indicator: None,
        accessory: None,
        toggle_action,
        body_max_h,
        scroll_body: true,
        rows,
    };
    render_section(spec, theme, handler)
}
pub(crate) fn render_status_tray_content_with_budgets(
    state: &ComposerState,
    budgets: layout::TrayBudgets,
    scroll_max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let mut inner = col()
        .when(!budgets.overflows_tray, |el| {
            el.min_h_0().max_h(px(scroll_max_h)).overflow_hidden()
        })
        .debug_selector(|| "status-stack-content".to_owned());
    let interactive = state.subagents.has_runtime;
    inner = inner.children(controls::render(state, theme, handler));
    let (todos, hist) = active_todos(state);
    if !todos.is_empty() && !hist {
        inner = inner.child(render_todos_section(
            todos,
            false,
            state.todos_expanded,
            budgets.todos,
            theme,
            handler,
        ));
    }
    inner = inner.children(tasks::render(state, theme, handler));
    if tasks::has_subagents(state) {
        let max_h = budgets.subagents;
        let section = render_subagent_section(&state.subagents, max_h, theme, handler);
        inner = inner.children(section);
    }
    let bg = visible_bg(state);
    let bg_count = bg_count(state);
    if bg_count > 0 {
        let rows = state.status_stack_expanded.then(|| {
            if bg.is_empty() {
                (0..bg_count)
                    .map(|idx| {
                        let label = s::STATUS_STACK_BACKGROUND_TASK.to_owned();
                        let row = Row::new(format!("status-bg-fallback-{idx}"))
                            .leading(muted_spinner(theme));
                        let line = rows::row_line(label, RowText::normal(theme), None);
                        row.build(line, theme).into_any_element()
                    })
                    .collect()
            } else {
                bg.iter()
                    .enumerate()
                    .map(|(idx, p)| {
                        actions::render_bg_row(idx, p, interactive, theme, handler)
                            .into_any_element()
                    })
                    .collect()
            }
        });
        let spec = SectionSpec {
            id: "composer-status-stack-background",
            body_id: "composer-status-stack-body",
            glyph: Icon::Server,
            glyph_color: None,
            label: background_count_label(bg_count),
            collapsed_indicator: None,
            accessory: None,
            toggle_action: ComposerAction::ToggleStatusStack,
            body_max_h: budgets.background,
            scroll_body: true,
            rows,
        };
        inner = inner.child(render_section(spec, theme, handler));
    }
    if !todos.is_empty() && hist {
        inner = inner.child(render_todos_section(
            todos,
            true,
            state.status_stack_expanded,
            budgets.retained_todos,
            theme,
            handler,
        ));
    }
    let queue_budget = budgets.queue + budgets.detached_worker_pause;
    if let Some(q_sec) = queue::render_queue_section(state, queue_budget, theme, handler) {
        inner = inner.child(q_sec);
    }
    let previews = visible_previews(state);
    if !previews.is_empty() {
        let rows: Vec<Stateful<Div>> = previews
            .iter()
            .enumerate()
            .map(|(idx, p)| actions::render_preview_row(idx, p, interactive, theme, handler))
            .collect();
        let s = col()
            .py(px(SECTION_BODY_PB_PX))
            .debug_selector(|| "status-artifacts".to_owned());
        let vp = block_scroll("composer-status-stack-artifacts", budgets.previews);
        inner = inner.child(vp.child(s.children(rows)));
    }
    apply_scrolled_up_fade(inner, state)
}
/// Renders the inner `[data-slot='status-stack-content']` column of `StatusTrayCard`.
/// Only this wrapper fades while scrolled up and unfocused so the outer fill stays intact.
#[cfg(test)]
pub(crate) fn render_status_tray_content(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let budgets = tray_budgets_for_state(state);
    render_status_tray_content_with_budgets(state, budgets, SCROLL_MAX_H, theme, handler)
}
/// Builds the bounded inner wrapper hosting pinned headers and per-section scroll bodies,
/// switching to block-layout `overflow_y_scroll()` only when minimum floors overflow the tray.
#[cfg(test)]
pub(crate) fn render_status_tray_scroll(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    layout::render_tray_scroll(state, SCROLL_MAX_H, theme, handler)
}
/// Renders the bounded `StatusTrayCard` fused directly above `composer-surface`.
pub(crate) fn render_status_tray(
    state: &ComposerState,
    border_color: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let max_h = STATUS_TRAY_MAX_HEIGHT_PX;
    render_status_tray_with_max(state, border_color, max_h, theme, handler)
}
/// Renders `StatusTrayCard` bounded to an explicit outer `max_h` (`max-h-[40vh]` in live dock).
pub(crate) fn render_status_tray_with_max(
    state: &ComposerState,
    border_color: Hsla,
    max_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    layout::render_tray_card(state, border_color, max_h, theme, handler)
}
/// Builds the visible `28×3px` rounded grip pill (`button.tsx:34`, `drawer.css:35-41`).
pub(crate) fn render_status_grip_pill(theme: &Theme) -> Div {
    let rest = theme.text_tertiary().opacity(GRIP_REST_OPACITY);
    let hover = theme.text_secondary();
    div()
        .flex_none()
        .w(px(GRIP_PILL_WIDTH_PX))
        .h(px(GRIP_PILL_HEIGHT_PX))
        .rounded_full()
        .bg(rest)
        .group_hover(GRIP_GROUP, move |s| s.bg(hover))
}
/// Renders the centered `StatusDrawerToggle` hit target straddling `composer-surface`'s seam.
pub(crate) fn render_status_drawer_toggle(theme: &Theme, handler: &ActionHandler) -> Stateful<Div> {
    let mut el = div().id("status-drawer-toggle").group(GRIP_GROUP);
    el = el.debug_selector(|| "status-drawer-toggle".to_owned());
    // wings:allow-absolute: centered 28x3px seam grip pill straddling composer-surface top border (drawer.tsx:62)
    el = el.absolute();
    el = el.top(px(GRIP_TOP_OFFSET_PX)).left(relative(0.5));
    el = el
        .ml(px(-GRIP_HIT_WIDTH_PX * 0.5))
        .w(px(GRIP_HIT_WIDTH_PX))
        .h(px(GRIP_HIT_HEIGHT_PX));
    el = el
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer();
    el = el.on_mouse_down(MouseButton::Left, stop_mouse_down);
    el = el.on_click(on_click_action(handler, ComposerAction::ToggleStatusDrawer));
    el.child(render_status_grip_pill(theme))
}
/// Wraps `surface` in a dock column when the status tray or seam grip pill is visible.
pub(crate) fn wrap_composer_with_status_stack(
    surface: Div,
    max_width_px: f32,
    state: &ComposerState,
    border_color: Hsla,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let show_tray = state.status_drawer_open && has_status_stack_content(state);
    let top_r = if show_tray {
        0.0
    } else {
        radius::PORTAL_RADIUS_COMPOSER
    };
    let surface = surface.rounded_t(px(top_r));
    let mut dock = col().max_w(px(max_width_px));
    dock = dock.debug_selector(|| "portal-composer-dock".to_owned());
    if show_tray {
        dock = dock.child(layout::render_dock_tray(
            state,
            border_color,
            theme,
            handler,
        ));
    }
    let seam = div().relative().w_full().min_w_0().child(surface);
    dock.child(seam.child(render_status_drawer_toggle(theme, handler)))
}
#[path = "status_stack_actions.rs"]
pub(crate) mod actions;
#[path = "status_stack_controls.rs"]
pub(crate) mod controls;
#[path = "status_stack_git.rs"]
pub(crate) mod git;
#[path = "status_stack_layout.rs"]
pub(crate) mod layout;
#[path = "status_stack_queue.rs"]
pub(crate) mod queue;
#[path = "status_stack_rows.rs"]
pub(crate) mod rows;
#[path = "status_menu.rs"]
pub(crate) mod status_menu;
#[path = "status_stack_tasks.rs"]
pub(crate) mod tasks;
#[path = "teammate_waits_strip.rs"]
pub(crate) mod teammate_waits;
#[cfg(test)]
#[path = "status_stack_tests.rs"]
mod tests;
