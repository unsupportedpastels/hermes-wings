//! Right-click customization context menu and visibility command handling for
//! the bottom status bar (`portal-status-bar.tsx`, `store/statusbar-prefs.ts`).

use std::collections::BTreeSet;
use wings_ui::scale::{design, px};

use crate::model::{ShellAction, ShellActionHandler, ShellState, StatusBarModel};
use crate::overlays::{
    STATUS_BAR_MENU_LIST_DEFAULT_MAX_HEIGHT as STATUS_BAR_MENU_LIST_MAX_HEIGHT, lazy_in_viewport,
    status_bar_menu_viewport_heights, stop_mouse_down, transparent_dismiss_backdrop,
};
use crate::status_move::STATUS_BAR_CMD_RESET_ORDER;
use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, ParentElement, Pixels, Point, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div, point,
};
use wings_i18n::generated::strings as s;
use wings_ui::Theme;
use wings_ui::menu::{
    CONTEXT_MENU_MIN_WIDTH, MENU_PADDING, MENU_ROW_MIN_HEIGHT, deferred_anchored_menu,
    menu_heading, menu_row, menu_row_base, menu_separator, menu_surface,
};
use wings_ui::z_order;

use super::{STATUS_BAR_BAND_HEIGHT, StatusItemSlot, all_chat_status_slots, non_empty_version};

/// Prefix for `ShellAction::RunCommand` messages dispatched by the status bar menu.
pub const STATUS_BAR_CMD_PREFIX: &str = "statusbar:";
/// Command dismissing the open status bar context menu.
pub const STATUS_BAR_CMD_CLOSE: &str = "statusbar:close";
/// Command showing every status bar item (clearing `ShellState::hidden_items`).
pub const STATUS_BAR_CMD_SHOW_ALL: &str = "statusbar:show-all";
/// Command restoring `ShellState::hidden_items` to [`STATUSBAR_HIDDEN_BY_DEFAULT`].
pub const STATUS_BAR_CMD_RESET: &str = "statusbar:reset";
/// Command hiding the entire status bar and dismissing the menu.
pub const STATUS_BAR_CMD_HIDE_BAR: &str = "statusbar:hide-bar";

/// Width used when clamping the status bar context menu inside a viewport (`16rem` /
/// `256px`, matching `519585b` `portal-floating.css:548`).
pub const STATUS_BAR_MENU_WIDTH: f32 = CONTEXT_MENU_MIN_WIDTH;
/// Minimum viewport margin around the status bar context menu (8px).
pub const STATUS_BAR_MENU_MARGIN: f32 = 8.0;
/// Vertical gap separating the bottom-anchored menu from its trigger / status bar (6px).
pub const STATUS_BAR_MENU_GAP: f32 = 6.0;

const MENU_HEADING_HEIGHT: f32 = 24.0;
const MENU_SEPARATOR_HEIGHT: f32 = 9.0;
#[cfg(test)]
const CHECKBOX_TILE_SIZE: f32 = 16.0;
const ACTION_ROW_COUNT: usize = 4;
const SHOW_ALL_LABEL: &str = s::ASSISTANT_TOOL_SHOW_ALL_OUTPUT;
const CLIENT_VERSION_ID: &str = "version-client";
const BACKEND_VERSION_ID: &str = "version-backend";

/// Default-hidden status-bar item IDs present in [`STATUS_BAR_ITEMS`]
/// (matching `519585b` `store/statusbar-prefs.ts`, excluding stale IDs).
pub const STATUSBAR_HIDDEN_BY_DEFAULT: &[&str] = &[
    "cache-hit-rate",
    "context-usage",
    "running-timer",
    "session-timer",
    "system-resources",
    "tokens-per-second",
];

/// Metadata for a single Portal status-bar item listed in the right-click menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusItemSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub default_visible: bool,
    pub locked_visible: bool,
}

macro_rules! status_items {
    ($($id:expr => $label:expr, $vis:expr, $lock:expr;)*) => {
        &[$(StatusItemSpec { id: $id, label: $label, default_visible: $vis, locked_visible: $lock }),*]
    };
}

/// Ordered Portal status-bar items (`519585b` `CHAT_STATUS_IDS` + `TRAILING_STATUS_IDS`).
pub const STATUS_BAR_ITEMS: &[StatusItemSpec] = status_items! {
    "workspace-cwd" => s::SHELL_STATUSBAR_TOGGLE_WORKSPACE, true, false;
    "running-timer" => s::SHELL_STATUSBAR_TOGGLE_RUNNING_TIMER, false, false;
    "context-usage" => s::SHELL_STATUSBAR_TOGGLE_CONTEXT_USAGE, false, false;
    "cache-hit-rate" => s::SHELL_STATUSBAR_TOGGLE_CACHE_HIT_RATE, false, false;
    "prompt-cache" => s::SHELL_STATUSBAR_PROMPT_CACHE_TOGGLE, true, false;
    "tokens-per-second" => s::SHELL_STATUSBAR_TOGGLE_TOKENS_PER_SECOND, false, false;
    "session-timer" => s::SHELL_STATUSBAR_TOGGLE_SESSION_TIMER, false, false;
    "plan-usage" => s::SHELL_STATUSBAR_TOGGLE_PLAN_USAGE, true, false;
    "system-resources" => s::SHELL_STATUSBAR_SYSTEM_RESOURCES_TOGGLE, false, false;
    "approval-mode" => s::SHELL_STATUSBAR_TOGGLE_APPROVAL_MODE, true, false;
    CLIENT_VERSION_ID => s::SHELL_STATUSBAR_TOGGLE_VERSION, true, true;
    BACKEND_VERSION_ID => s::SHELL_STATUSBAR_TOGGLE_BACKEND_VERSION, true, true;
};

/// Returns the default set of hidden status-bar item IDs (`STATUSBAR_HIDDEN_BY_DEFAULT`).
pub fn default_hidden_status_items() -> BTreeSet<String> {
    STATUSBAR_HIDDEN_BY_DEFAULT
        .iter()
        .map(|id| (*id).to_owned())
        .collect()
}

/// Returns `true` when unlocked items in [`STATUS_BAR_ITEMS`] match their default visibility
/// and no plugin status-bar chip (`plugin/id`) is hidden.
pub fn is_status_bar_layout_default(hidden: &BTreeSet<String>) -> bool {
    STATUS_BAR_ITEMS
        .iter()
        .all(|spec| spec.locked_visible || hidden.contains(spec.id) == !spec.default_visible)
        && hidden.iter().all(|id| !id.contains('/'))
}

pub(crate) fn can_show_all_status_items(hidden: &BTreeSet<String>) -> bool {
    STATUS_BAR_ITEMS
        .iter()
        .any(|spec| !spec.locked_visible && hidden.contains(spec.id))
}

/// Returns `true` when `id` is locked visible and cannot be hidden (update/version pills).
pub fn is_status_item_locked(id: &str) -> bool {
    STATUS_BAR_ITEMS
        .iter()
        .any(|spec| spec.id == id && spec.locked_visible)
}

/// Formats the `statusbar:open:{x}:{y}` command for a pointer anchor.
pub fn status_bar_open_command(x: f32, y: f32) -> String {
    let cx = if x.is_finite() { x.max(0.0) } else { 0.0 };
    let cy = if y.is_finite() { y.max(0.0) } else { 0.0 };
    format!("{STATUS_BAR_CMD_PREFIX}open:{cx:.0}:{cy:.0}")
}

/// Formats the `statusbar:toggle:{id}` command for an item ID.
pub fn status_bar_toggle_command(id: &str) -> String {
    format!("{STATUS_BAR_CMD_PREFIX}toggle:{id}")
}

#[cfg(test)]
pub(crate) fn is_default_hidden(id: &str) -> bool {
    STATUSBAR_HIDDEN_BY_DEFAULT.contains(&id)
}

pub(crate) fn emit_open_menu(
    handler: &ShellActionHandler,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    cx.stop_propagation();
    let cmd = status_bar_open_command(design(position.x), design(position.y));
    handler(ShellAction::RunCommand(cmd), window, cx);
}

fn parse_open_anchor(raw: &str) -> Option<(f32, f32)> {
    let mut parts = raw.split(':');
    let x: f32 = parts.next()?.parse().ok()?;
    let y: f32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((x.max(0.0), y.max(0.0)))
}

fn is_valid_item_id(id: &str) -> bool {
    STATUS_BAR_ITEMS.iter().any(|spec| spec.id == id)
}

/// Applies a `statusbar:*` command to `state`; `false` when it is none.
/// The rows that show, hide and reset keep the menu open, so several can be used in a row.
pub fn apply_status_bar_command(state: &mut ShellState, cmd: &str) -> bool {
    let Some(rest) = cmd.strip_prefix(STATUS_BAR_CMD_PREFIX) else {
        return false;
    };
    if let Some(done) = crate::status_move::apply(state, cmd) {
        return done;
    }
    if rest == "close" {
        state.status_bar_menu = None;
        return true;
    }
    if rest == "show-all" {
        state.hidden_items.clear();
        return true;
    }
    if rest == "reset" {
        state.hidden_items = default_hidden_status_items();
        return true;
    }
    if rest == "hide-bar" {
        state.status_bar_open = false;
        state.status_bar_menu = None;
        return true;
    }
    if let Some(coords) = rest.strip_prefix("open:") {
        let Some(anchor) = parse_open_anchor(coords) else {
            return false;
        };
        state.status_bar_menu = Some(anchor);
        state.tab_menu_open = false;
        state.notifications_open = false;
        return true;
    }
    if let Some(id) = rest.strip_prefix("toggle:") {
        if !is_valid_item_id(id) && !super::status_bar_items::is_active_plugin_item(state, id) {
            return false;
        }
        if is_status_item_locked(id) {
            state.hidden_items.remove(id);
            return true;
        }
        if !state.hidden_items.remove(id) {
            state.hidden_items.insert(id.to_owned());
        }
        return true;
    }
    false
}

/// Returns the ordered IDs of populated status-bar items visible under `hidden_ids`,
/// including locked trailing version chips.
pub fn visible_status_item_ids(
    model: &StatusBarModel,
    hidden_ids: &BTreeSet<String>,
) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = all_chat_status_slots(model)
        .into_iter()
        .map(StatusItemSlot::id)
        .filter(|id| is_status_item_locked(id) || !hidden_ids.contains(*id))
        .collect();
    if non_empty_version(model.client_version.as_deref()).is_some() {
        ids.push(CLIENT_VERSION_ID);
    }
    if non_empty_version(model.backend_version.as_deref()).is_some() {
        ids.push(BACKEND_VERSION_ID);
    }
    ids
}

/// Estimates the rendered menu height in logical pixels for `item_count` toggle rows.
pub fn estimated_status_bar_menu_height(item_count: usize) -> f32 {
    2.0 * MENU_PADDING
        + MENU_HEADING_HEIGHT
        + 2.0 * MENU_SEPARATOR_HEIGHT
        + item_count.saturating_add(ACTION_ROW_COUNT) as f32 * MENU_ROW_MIN_HEIGHT
}

fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Clamps a `(left_x, bottom_y)` anchor for the upward-opening (`Anchor::BottomLeft`)
/// menu inside `viewport`, keeping `STATUS_BAR_MENU_MARGIN` from all edges and sitting
/// above the bottom status bar band when `status_bar_open` is `true`.
pub fn clamp_status_bar_menu_anchor(
    anchor: (f32, f32),
    menu_size: (f32, f32),
    viewport: (f32, f32),
    status_bar_open: bool,
) -> (f32, f32) {
    let (vw, vh) = (finite_non_neg(viewport.0), finite_non_neg(viewport.1));
    let (mw, mh) = (finite_non_neg(menu_size.0), finite_non_neg(menu_size.1));
    let raw_x = if anchor.0.is_finite() { anchor.0 } else { vw };
    let raw_y = if anchor.1.is_finite() { anchor.1 } else { vh };

    let margin = STATUS_BAR_MENU_MARGIN;
    let max_x = (vw - mw - margin).max(margin);
    let left_x = raw_x.clamp(margin, max_x);

    let floor = if status_bar_open {
        STATUS_BAR_BAND_HEIGHT + STATUS_BAR_MENU_GAP
    } else {
        margin + STATUS_BAR_MENU_GAP
    };
    let max_bottom = (vh - floor).max(margin);
    let hard_bottom = (vh - margin).max(margin);
    let min_bottom = (mh + margin).min(hard_bottom);
    let desired = raw_y - STATUS_BAR_MENU_GAP;
    let bottom_y = if min_bottom <= max_bottom {
        desired.clamp(min_bottom, max_bottom)
    } else {
        min_bottom
    };
    (left_x, bottom_y)
}

/// 16x16px trailing checkbox tile matching `519585b` `portal-floating.css:215-258`.
#[cfg(test)]
fn render_checkbox_tile(checked: bool, theme: &Theme) -> Div {
    super::status_bar_items::render_checkbox_tile(checked, CHECKBOX_TILE_SIZE, theme)
}

fn render_checkbox_row(
    spec: &StatusItemSpec,
    checked: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    super::status_bar_items::render_toggle_row(
        spec.id,
        spec.label,
        spec.locked_visible,
        checked,
        theme,
        on_action,
    )
}

fn render_command_action_row(
    id: &'static str,
    label: &'static str,
    command: &'static str,
    enabled: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let row_id = SharedString::new_static(id);
    if !enabled {
        return menu_row_base(theme)
            .id(row_id)
            .opacity(theme.opacity_disabled())
            .child(div().min_w_0().flex_shrink(1.0).child(label));
    }
    let handler = on_action.clone();
    menu_row(row_id, label, None, false, theme)
        .debug_selector(move || id.to_owned())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(ShellAction::RunCommand(command.to_owned()), window, cx);
        })
}

pub(crate) fn status_bar_menu_list_max_height(viewport_h: f32, status_bar_open: bool) -> f32 {
    crate::overlays::status_bar_menu_list_max_height(viewport_h, status_bar_open)
}

pub(super) fn build_rows(state: &ShellState, theme: &Theme, on_action: &ShellActionHandler) -> Div {
    use super::status_bar_items as sbi;
    let mut inner = div().w_full().flex().flex_col();
    let mut inserted_plugins = false;
    for spec in &sbi::status_bar_menu_items(&state.status_bar) {
        if spec.locked_visible && !inserted_plugins {
            inner = inner.children(sbi::plugin_toggle_rows(state, theme, on_action));
            inserted_plugins = true;
        }
        let checked = spec.locked_visible || !state.hidden_items.contains(spec.id);
        let cmd = (!spec.locked_visible).then(|| status_bar_toggle_command(spec.id));
        let row = render_checkbox_row(spec, checked, theme, on_action);
        inner = inner.child(sbi::nav_menu_row(spec.label, cmd, theme, on_action, row));
    }
    if !inserted_plugins {
        inner = inner.children(sbi::plugin_toggle_rows(state, theme, on_action));
    }
    inner
}

#[cfg(test)]
fn build_status_bar_menu_list(
    state: &ShellState,
    max_list_h: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let inner = build_rows(state, theme, on_action);
    // Keep `overflow_y_scroll()` on a block container wrapping an inner flex column.
    div()
        .id("portal-status-bar-menu-items")
        .w_full()
        .max_h(px(max_list_h))
        .overflow_y_scroll()
        .child(inner)
}

fn build_status_bar_menu_surface_inner(
    state: &ShellState,
    max_list_h: Option<f32>,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    use super::status_bar_items as sbi;
    let act = |id, lbl, cmd: &'static str, on: bool| {
        let r = render_command_action_row(id, lbl, cmd, on, theme, on_action);
        sbi::nav_menu_row(lbl, on.then(|| cmd.to_owned()), theme, on_action, r)
    };
    let (can_all, can_rst) = (
        can_show_all_status_items(&state.hidden_items) || sbi::any_plugin_hidden(state),
        !is_status_bar_layout_default(&state.hidden_items),
    );
    let list_el = match max_list_h {
        Some(h) => sbi::nav_menu_scroll_rows(state, h, theme, on_action),
        None => {
            let rows = build_rows(state, theme, on_action);
            let open = state.status_bar_open;
            lazy_in_viewport(move |vp, _| {
                let h = status_bar_menu_list_max_height(design(vp.height), open);
                sbi::nav_menu_scroll(h, rows)
            })
        }
    };
    let (rl, hl) = (
        s::SHELL_STATUSBAR_RESET_STATUSBAR,
        s::SHELL_STATUSBAR_HIDE_STATUSBAR,
    );
    let mut surf = menu_surface(theme).debug_selector(|| "portal-status-bar-menu".to_owned());
    surf = surf
        .min_w(px(STATUS_BAR_MENU_WIDTH))
        .font_family(wings_ui::faces::body());
    surf = surf
        .font_weight(Theme::weight_regular())
        .on_any_mouse_down(stop_mouse_down);
    surf = surf.child(menu_heading(s::SHELL_STATUSBAR_CUSTOMIZE_TITLE, theme));
    surf = surf
        .child(menu_separator(theme))
        .child(div().w_full().min_h_0().child(list_el));
    surf = surf.child(menu_separator(theme));
    let id_a = "portal-status-bar-menu-show-all";
    let id_r = "portal-status-bar-menu-reset";
    let id_o = "portal-status-bar-menu-reset-order";
    let id_h = "portal-status-bar-menu-hide-bar";
    let r_all = act(id_a, SHOW_ALL_LABEL, STATUS_BAR_CMD_SHOW_ALL, can_all);
    let r_rst = act(id_r, rl, STATUS_BAR_CMD_RESET, can_rst);
    let (ol, can_ord) = (
        s::REDESIGN_PORTAL_STATUS_BAR_RESET_ORDER,
        !state.status_order.is_empty(),
    );
    let r_ord = act(id_o, ol, STATUS_BAR_CMD_RESET_ORDER, can_ord);
    let r_hid = act(id_h, hl, STATUS_BAR_CMD_HIDE_BAR, state.status_bar_open);
    sbi::nav_menu_surface(surf.child(r_all).child(r_rst).child(r_ord).child(r_hid))
}

pub(crate) fn build_status_bar_menu_surface_with_max_h(
    state: &ShellState,
    max_list_h: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    build_status_bar_menu_surface_inner(state, Some(max_list_h), theme, on_action)
}

/// Builds the Portal floating menu surface listing all status-bar toggle items
/// and bar-wide actions (`Show all`, `Reset to defaults`, `Hide status bar`),
/// capping the toggle list against the active viewport height during layout.
pub fn build_status_bar_menu_surface(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    build_status_bar_menu_surface_inner(state, None, theme, on_action)
}

fn render_menu_layers(
    state: &ShellState,
    position: Point<Pixels>,
    offset: Option<Point<Pixels>>,
    max_list_h: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    let backdrop = transparent_dismiss_backdrop(
        z_order::POPOVER_BACKDROP,
        true,
        ShellAction::RunCommand(STATUS_BAR_CMD_CLOSE.to_owned()),
        theme,
        on_action,
    );
    let surface = build_status_bar_menu_surface_with_max_h(state, max_list_h, theme, on_action);
    let menu = deferred_anchored_menu(
        Anchor::BottomLeft,
        position,
        offset,
        surface,
        z_order::POPOVER + 1,
    );
    vec![backdrop, menu]
}

/// Renders the transparent dismiss backdrop and deferred upward-opening status
/// bar context menu when `state.status_bar_menu` is `Some`.
pub fn render_status_bar_menu(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    let Some((x, y)) = state.status_bar_menu else {
        return Vec::new();
    };
    if !x.is_finite() || !y.is_finite() {
        return Vec::new();
    }
    render_menu_layers(
        state,
        point(px(x.max(0.0)), px(y.max(0.0))),
        Some(point(px(0.0), px(-STATUS_BAR_MENU_GAP))),
        STATUS_BAR_MENU_LIST_MAX_HEIGHT,
        theme,
        on_action,
    )
}

/// Renders the status bar context menu clamped explicitly against `viewport`.
pub fn render_status_bar_menu_in_viewport(
    state: &ShellState,
    viewport: (f32, f32),
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Vec<Deferred> {
    let Some(anchor) = state.status_bar_menu else {
        return Vec::new();
    };
    if !anchor.0.is_finite() || !anchor.1.is_finite() {
        return Vec::new();
    }
    let (max_list_h, capped_h) =
        status_bar_menu_viewport_heights(viewport.1, state.status_bar_open);
    let menu_size = (STATUS_BAR_MENU_WIDTH, capped_h);
    let (left_x, bottom_y) =
        clamp_status_bar_menu_anchor(anchor, menu_size, viewport, state.status_bar_open);
    render_menu_layers(
        state,
        point(px(left_x), px(bottom_y)),
        None,
        max_list_h,
        theme,
        on_action,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::noop_action_handler;

    #[test]
    fn status_bar_spec_matches_default_hidden_inventory() {
        assert_eq!(STATUS_BAR_ITEMS.len(), 12);
        let mut seen = BTreeSet::new();
        for spec in STATUS_BAR_ITEMS {
            assert!(!spec.id.is_empty());
            assert!(!spec.label.is_empty());
            assert!(seen.insert(spec.id), "duplicate spec id {}", spec.id);
            assert_eq!(
                spec.default_visible,
                !STATUSBAR_HIDDEN_BY_DEFAULT.contains(&spec.id),
                "default_visible mismatch for {}",
                spec.id
            );
            if spec.locked_visible {
                assert!(spec.default_visible);
            }
        }
        let mut hidden_seen = BTreeSet::new();
        for &id in STATUSBAR_HIDDEN_BY_DEFAULT {
            assert!(seen.contains(id), "stale default-hidden id {id}");
            assert!(hidden_seen.insert(id), "duplicate default-hidden id {id}");
        }
        assert!(is_status_item_locked("version-client"));
        assert!(is_status_item_locked("version-backend"));
        assert!(!is_status_item_locked("workspace-cwd"));
    }

    #[test]
    fn apply_status_bar_command_handles_all_actions_and_rejects_invalid() {
        let mut state = ShellState {
            tab_menu_open: true,
            notifications_open: true,
            ..ShellState::default()
        };
        assert!(state.status_bar_open && state.status_bar_menu.is_none());
        assert!(is_status_bar_layout_default(&state.hidden_items));

        let run = apply_status_bar_command;
        // Open sets anchor and dismisses tab menu and notification tray.
        assert!(run(&mut state, "statusbar:open:1200:880"));
        assert_eq!(state.status_bar_menu, Some((1200.0, 880.0)));
        assert!(!state.tab_menu_open && !state.notifications_open);
        assert!(run(&mut state, "statusbar:open:-12:40.5"));
        assert_eq!(state.status_bar_menu, Some((0.0, 40.5)));

        // All four optional readouts exist in STATUS_BAR_ITEMS with expected defaults and toggle cleanly.
        for (id, def_vis) in [
            ("running-timer", false),
            ("session-timer", false),
            ("plan-usage", true),
            ("system-resources", false),
        ] {
            let item = STATUS_BAR_ITEMS.iter().find(|s| s.id == id).expect(id);
            assert_eq!(
                (item.default_visible, item.locked_visible),
                (def_vis, false)
            );
            assert_eq!(!state.hidden_items.contains(id), def_vis);
            let cmd = status_bar_toggle_command(id);
            assert!(run(&mut state, &cmd));
            assert_eq!(!state.hidden_items.contains(id), !def_vis);
            assert!(run(&mut state, &cmd));
            assert_eq!(!state.hidden_items.contains(id), def_vis);
        }

        // Toggle default-hidden item on, then back off; menu stays open.
        assert!(state.hidden_items.contains("context-usage"));
        assert!(run(&mut state, "statusbar:toggle:context-usage"));
        assert!(!state.hidden_items.contains("context-usage"));
        assert!(!is_status_bar_layout_default(&state.hidden_items));
        assert_eq!(state.status_bar_menu, Some((0.0, 40.5)));

        assert!(run(&mut state, "statusbar:toggle:context-usage"));
        assert!(state.hidden_items.contains("context-usage"));
        assert!(is_status_bar_layout_default(&state.hidden_items));

        // Toggle default-visible item off.
        assert!(run(&mut state, "statusbar:toggle:workspace-cwd"));
        assert!(state.hidden_items.contains("workspace-cwd"));

        // Locked items cannot be hidden (and are removed if previously inserted).
        state.hidden_items.insert("version-client".to_owned());
        assert!(run(&mut state, "statusbar:toggle:version-client"));
        assert!(!state.hidden_items.contains("version-client"));
        assert!(run(&mut state, "statusbar:toggle:version-backend"));
        assert!(!state.hidden_items.contains("version-backend"));

        // Show all clears every hidden entry while keeping the menu open.
        assert!(run(&mut state, "statusbar:show-all"));
        assert!(state.hidden_items.is_empty());
        assert!(!is_status_bar_layout_default(&state.hidden_items));
        assert!(state.status_bar_menu.is_some());

        // Reset restores STATUSBAR_HIDDEN_BY_DEFAULT while keeping the menu open.
        assert!(run(&mut state, "statusbar:reset"));
        assert_eq!(state.hidden_items, default_hidden_status_items());
        assert!(is_status_bar_layout_default(&state.hidden_items));
        assert!(state.status_bar_menu.is_some());

        // Hide bar closes both bar and menu.
        assert!(run(&mut state, "statusbar:hide-bar"));
        assert!(!state.status_bar_open && state.status_bar_menu.is_none());

        // Close dismisses an open menu without reopening or hiding the bar.
        assert!(run(&mut state, "statusbar:open:320:500"));
        assert!(run(&mut state, "statusbar:close"));
        assert!(state.status_bar_menu.is_none() && !state.status_bar_open);

        // Unknown / malformed commands return false and leave state untouched.
        let snapshot = state.clone();
        let bad_words = "cmd:toggle-theme statusbar: statusbar:unknown statusbar:open: \
            statusbar:open:100 statusbar:open:100:200:300 statusbar:open:abc:200 \
            statusbar:open:NaN:200 statusbar:open:100:inf statusbar:toggle: \
            statusbar:toggle:unknown-item statusbar:toggle:agents statusbar:toggle:cron \
            statusbar:toggle:terminal statusbar:toggle:webhooks";
        for bad in ["", "statusbar:toggle:bad id", "statusbar:toggle:bad\0id"]
            .into_iter()
            .chain(bad_words.split_whitespace())
        {
            assert!(!run(&mut state, bad), "accepted {bad:?}");
            assert_eq!(state, snapshot, "mutated state on {bad:?}");
        }
    }

    #[test]
    fn visible_status_item_ids_filters_hidden_and_keeps_locked_versions() {
        let model = StatusBarModel {
            context_used: Some(10_000),
            context_max: Some(100_000),
            cache_live: true,
            tokens_per_sec: Some(42.0),
            cwd: Some("/srv/demo".to_owned()),
            mode_label: Some("Manual".to_owned()),
            client_version: Some("0.1.0".to_owned()),
            backend_version: Some("0.2.0".to_owned()),
            ..StatusBarModel::default()
        };
        let mut hidden = default_hidden_status_items();
        let vis = |h: &BTreeSet<String>| visible_status_item_ids(&model, h).join(" ");
        let tail = "prompt-cache approval-mode version-client version-backend";
        assert_eq!(vis(&hidden), format!("workspace-cwd {tail}"));
        hidden.remove("context-usage");
        hidden.extend(["workspace-cwd".to_owned(), "version-client".to_owned()]);
        assert_eq!(vis(&hidden), format!("context-usage {tail}"));
        let all = "workspace-cwd context-usage prompt-cache tokens-per-second";
        assert_eq!(
            vis(&BTreeSet::new()),
            format!("{all} approval-mode version-client version-backend")
        );
        let blank_versions = StatusBarModel {
            client_version: Some(String::new()),
            backend_version: Some(" v ".to_owned()),
            ..StatusBarModel::default()
        };
        assert!(visible_status_item_ids(&blank_versions, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn clamp_status_bar_menu_anchor_stays_above_bar_and_inside_viewport() {
        let (c, menu, vp) = (
            clamp_status_bar_menu_anchor,
            (224.0, 500.0),
            (1440.0, 900.0),
        );
        let (m, b, g) = (
            STATUS_BAR_MENU_MARGIN,
            STATUS_BAR_BAND_HEIGHT,
            STATUS_BAR_MENU_GAP,
        );
        let (x, y) = c((1420.0, 888.0), menu, vp, true);
        assert_eq!((x, y), (1440.0 - 224.0 - m, 900.0 - b - g));
        assert!(y - menu.1 >= m);
        assert_eq!(c((2.0, 700.0), menu, vp, true), (m, 700.0 - g));
        assert_eq!(c((500.0, 120.0), menu, vp, true).1, menu.1 + m);
        assert_eq!(c((1400.0, 895.0), menu, vp, false).1, 900.0 - m - g);
        let (_, sy) = c((500.0, 520.0), menu, (800.0, 530.0), true);
        assert!(sy == 508.0 && sy - menu.1 >= m && sy <= 530.0 - m);
        assert_eq!(
            c((f32::NAN, f32::INFINITY), menu, vp, true),
            (1440.0 - 224.0 - m, 900.0 - b - g)
        );
    }

    #[test]
    fn render_status_bar_menu_builds_only_when_open_and_finite() {
        let (b, e, r) = (
            build_status_bar_menu_surface,
            render_status_bar_menu,
            STATUS_BAR_MENU_WIDTH,
        );
        let (h, mut state) = (noop_action_handler(), ShellState::default());
        assert_eq!(
            status_bar_open_command(120.4, 880.6),
            "statusbar:open:120:881"
        );
        assert_eq!(
            status_bar_open_command(-5.0, f32::NAN),
            "statusbar:open:0:0"
        );
        assert_eq!(
            estimated_status_bar_menu_height(STATUS_BAR_ITEMS.len()),
            562.0
        );
        let max_h = estimated_status_bar_menu_height(usize::MAX);
        assert!(max_h.is_finite() && max_h >= estimated_status_bar_menu_height(usize::MAX - 3));
        assert_eq!(r, 256.0);
        for theme in [Theme::dark(), Theme::light()] {
            let mut surf = b(&state, &theme, &h);
            let ss = surf.style();
            assert_eq!(ss.min_size.width, Some(px(256.0).into()));
            assert_eq!(
                ss.text.font_family.as_deref(),
                Some(wings_ui::theme::FONT_BODY)
            );
            assert_eq!(ss.text.font_weight, Some(Theme::weight_regular()));
            let (mut on, mut off) = (
                render_checkbox_tile(true, &theme),
                render_checkbox_tile(false, &theme),
            );
            assert!(on.style().background == Some(theme.brand().into()));
            assert!(on.style().border_widths.top.is_none());
            assert!(off.style().background.is_none());
            assert_eq!(off.style().border_color, Some(theme.border_strong()));
            assert!(e(&state, &theme, &h).is_empty());
            state.status_bar_menu = Some((f32::NAN, 100.0));
            assert!(e(&state, &theme, &h).is_empty());
            state.status_bar_menu = Some((1320.0, 880.0));
            assert_eq!(e(&state, &theme, &h).len(), 2);
            let rv = render_status_bar_menu_in_viewport;
            assert_eq!(rv(&state, (1440.0, 900.0), &theme, &h).len(), 2);
            let mut list = build_status_bar_menu_list(&state, 288.0, &theme, &h);
            assert_eq!(list.style().overflow.y, Some(gpui::Overflow::Scroll));
            assert_eq!(list.style().max_size.height, Some(px(288.0).into()));
            state.status_bar_menu = None;
        }
        let set = |ids: &[&str]| ids.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>();
        let ph = set(&["agents", "cron", "terminal", "webhooks"]);
        let lk = set(&["version-client", "version-backend"]);
        assert!(!can_show_all_status_items(&ph) && !is_status_bar_layout_default(&ph));
        assert!(!can_show_all_status_items(&lk));
        let vd = STATUS_BAR_ITEMS.iter().filter(|s| !s.default_visible);
        let vd: BTreeSet<_> = vd.map(|s| s.id.to_owned()).collect();
        assert!(vd.len() == 6 && is_status_bar_layout_default(&vd));
        assert!(can_show_all_status_items(&vd));
        let mh = status_bar_menu_list_max_height;
        let chrome = crate::overlays::STATUS_BAR_MENU_CHROME_HEIGHT;
        let pad = chrome + STATUS_BAR_BAND_HEIGHT + STATUS_BAR_MENU_GAP;
        assert!(mh(520.0, true) + pad + STATUS_BAR_MENU_MARGIN <= 520.0);
        assert!(mh(900.0, true) > 12.0 * MENU_ROW_MIN_HEIGHT);
        assert_eq!(mh(f32::NAN, true), STATUS_BAR_MENU_LIST_MAX_HEIGHT);
    }
}
