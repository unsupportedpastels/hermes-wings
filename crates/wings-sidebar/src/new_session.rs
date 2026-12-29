//! Sidebar `"New chat"` split button, platform-aware `KbdCombo` keycaps, and
//! deferred agent-picker popover.
//!
//! Mirrors `28e866ada7` `apps/desktop/src/app/chat/sidebar/simplified-new-session.tsx`,
//! `portal-sidebar.css:180-341`, `components/ui/kbd.tsx`, and `lib/keybinds/{actions,combo}.ts`.
//!
//! Native Desktop uses `mod+n` (`actions.ts:66-68, 223`; `alt+n` is restricted to browser tabs
//! via `browserShortcutDefaults` in `host-capabilities.ts:27`), matching Wings' `secondary-n`
//! binding (`wings-app/src/bootstrap.rs:151`, `workspace_keys.rs:140-142`).

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, App, Bounds, Deferred, Div, ElementId, Entity, FocusHandle, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Point,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, point,
    prelude::FluentBuilder, relative,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{
    font_size, letter_spacing_em, line_height_px, line_height_ratio, radius, spacing,
};
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_VIEWPORT_MARGIN, deferred_attached_menu, deferred_menu, menu_row_base, menu_surface,
};

use wings_ui::{Theme, TrackedDisplayText, z_order};

use crate::avatar::render_agent_avatar_tile;
use crate::context_menu::build_context_menu_separator;
#[path = "new_session_keys.rs"]
pub(crate) mod new_session_keys;
use new_session_keys::current_new_chat_keys;
#[cfg(test)]
use new_session_keys::new_chat_shortcut_keys;

use crate::model::{
    AgentAvatarSpec, AgentCardModel, IdCounter, SidebarAction, SidebarActionHandler, SidebarState,
    decode_fleet_agent_target, encode_fleet_agent_target,
};

const KBD_GROUP_GAP_PX: f32 = 4.0;
const KBD_CAP_SIZE_PX: f32 = 20.0;
const KBD_COMPACT_WIDTH_PX: f32 = 22.0;
const KBD_CAP_PAD_X_PX: f32 = 4.0;
const KBD_HIDE_MAX_WIDTH_PX: f32 = 240.0;

const PICKER_TRIGGER_GAP_PX: f32 = 4.0;
const PICKER_TRIGGER_PAD_START_PX: f32 = 10.0;
const PICKER_TRIGGER_ORB_PX: f32 = 20.0;
const PICKER_OPTION_ORB_PX: f32 = 22.0;
const PICKER_CHEVRON_PX: f32 = 12.0;

const PICKER_MENU_MIN_WIDTH_PX: f32 = 240.0;
const PICKER_MENU_OFFSET_Y_PX: f32 = 4.0;
pub(crate) const PICKER_MENU_MAX_LIST_HEIGHT_PX: f32 = 320.0;
const PICKER_MENU_CHROME_RESERVE_PX: f32 = 120.0;
const PICKER_HEADING_PAD_X_PX: f32 = 8.0;
const PICKER_OPTION_MIN_HEIGHT_PX: f32 = 42.0;
const PICKER_OPTION_PAD_END_PX: f32 = 28.0;
const PICKER_OPTION_META_MAX_FRACTION: f32 = 0.4;
const PICKER_BLANK_ICON_PX: f32 = 14.0;

const DEFAULT_LOCAL_PROFILE: &str = "default";
const PICKER_STATE_KEY: &str = "sidebar-new-session-picker-state";

/// Target agent entry listed in the `"New chat in"` split picker popover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewSessionOption {
    pub(crate) card: AgentCardModel,
    pub(crate) avatar: Option<AgentAvatarSpec>,
    pub(crate) display_name: String,
    pub(crate) gateway_label: String,
    pub(crate) action_key: String,
    pub(crate) is_local: bool,
    pub(crate) is_selected: bool,
}

#[derive(Clone, Default)]
struct PickerBounds {
    split: Rc<Cell<Option<Bounds<Pixels>>>>,
    trigger: Rc<Cell<Option<Bounds<Pixels>>>>,
}

struct PickerUiState {
    open: bool,
    bounds: PickerBounds,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
}

/// Mirrors `COMPACT_KEY` (`kbd.tsx:7`): single-scalar key labels take the square `1.375rem` width.
pub(crate) fn is_compact_key(label: &str) -> bool {
    let mut chars = label.chars();
    matches!((chars.next(), chars.next()), (Some(_), None))
}

/// Returns `true` when the `.portal-new-session` container is at or below `15rem` (`240px`),
/// matching `@container (max-width: 15rem)` (`portal-sidebar.css:249-253`).
pub(crate) fn should_hide_keycaps(bounds: Option<Bounds<Pixels>>) -> bool {
    bounds.is_some_and(|rect| {
        let w = design(rect.size.width);
        w.is_finite() && w > 0.0 && w <= KBD_HIDE_MAX_WIDTH_PX
    })
}

/// Returns `true` when `rect` has finite coordinates, non-negative size, and finite far edges.
pub(crate) fn is_valid_bounds(r: &Bounds<Pixels>) -> bool {
    let [x, y, w, h] = [r.origin.x, r.origin.y, r.size.width, r.size.height].map(design);
    [x, y, w, h, x + w, y + h].into_iter().all(f32::is_finite) && w >= 0.0 && h >= 0.0
}

/// Finite-safe hit test avoiding GPUI `Pixels::cmp`'s `total_cmp` `NaN` bypass in `Bounds::contains`.
pub(crate) fn bounds_contains_point(r: Bounds<Pixels>, p: Point<Pixels>) -> bool {
    let [x, y] = [p.x, p.y].map(design);
    let [ox, oy, w, h] = [r.origin.x, r.origin.y, r.size.width, r.size.height].map(design);
    is_valid_bounds(&r)
        && x.is_finite()
        && y.is_finite()
        && x >= ox
        && x < ox + w
        && y >= oy
        && y < oy + h
}

/// Returns `true` when an outside mouse-down should dismiss the picker.
///
/// Only a left-button press on the valid trigger bounds is skipped so the trigger's `on_click`
/// can toggle the popover closed on mouse-up without immediately reopening it.
pub(crate) fn should_dismiss_on_outside_mouse_down(
    button: MouseButton,
    pos: Point<Pixels>,
    trigger: Option<Bounds<Pixels>>,
) -> bool {
    !(button == MouseButton::Left && trigger.is_some_and(|r| bounds_contains_point(r, pos)))
}

fn clamp_menu_width(raw: f32) -> f32 {
    if raw.is_finite() {
        raw.max(PICKER_MENU_MIN_WIDTH_PX)
    } else {
        PICKER_MENU_MIN_WIDTH_PX
    }
}

fn clamp_list_height(raw: f32) -> f32 {
    if raw.is_finite() {
        raw.clamp(PICKER_OPTION_MIN_HEIGHT_PX, PICKER_MENU_MAX_LIST_HEIGHT_PX)
    } else {
        PICKER_MENU_MAX_LIST_HEIGHT_PX
    }
}

/// Clamps the measured split-button width to at least `15rem` (`240px`).
pub(crate) fn resolved_menu_width(bounds: Option<Bounds<Pixels>>) -> f32 {
    clamp_menu_width(bounds.map_or(PICKER_MENU_MIN_WIDTH_PX, |r| design(r.size.width)))
}

/// Caps `width` against the finite viewport width (minus popover margins) while keeping `240px` min.
pub(crate) fn clamp_menu_width_in_viewport(width: f32, viewport_width: f32) -> f32 {
    let base = clamp_menu_width(width);
    if viewport_width.is_finite() {
        base.min((viewport_width - 2.0 * MENU_VIEWPORT_MARGIN).max(PICKER_MENU_MIN_WIDTH_PX))
    } else {
        PICKER_MENU_MIN_WIDTH_PX
    }
}

/// Resolves the scrollable agent-list max height for `viewport_height`, keeping header/footer visible.
pub(crate) fn resolved_list_max_height(viewport_height: f32) -> f32 {
    if viewport_height.is_finite() {
        clamp_list_height(viewport_height - PICKER_MENU_CHROME_RESERVE_PX)
    } else {
        PICKER_MENU_MAX_LIST_HEIGHT_PX
    }
}

/// Combines valid child bounds for the main `"New chat"` button and optional split picker trigger.
pub(crate) fn union_split_bounds(children: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
    let a = children.first().copied().filter(is_valid_bounds);
    let b = children.get(1).copied().filter(is_valid_bounds);
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)).filter(is_valid_bounds),
        (a, b) => a.or(b),
    }
}

/// Returns `true` when measured bounds changed in a way that requires a deferred window refresh.
pub(crate) fn should_refresh_bounds(
    prev: Option<Bounds<Pixels>>,
    next: Option<Bounds<Pixels>>,
    is_open: bool,
) -> bool {
    let (prev, next) = (prev.filter(is_valid_bounds), next.filter(is_valid_bounds));
    should_hide_keycaps(prev) != should_hide_keycaps(next) || (is_open && prev != next)
}

/// Returns `true` for an unmodified Escape keystroke.
pub(crate) fn is_escape_keystroke(event: &KeyDownEvent) -> bool {
    let m = event.keystroke.modifiers;
    event.keystroke.key == "escape" && !(m.platform || m.control || m.alt || m.shift || m.function)
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

/// Collects, deduplicates, and ranks visible local and fleet agents for the `"New chat in"` picker.
///
/// Places the active agent first (at most one), then sorts remaining agents alphabetically by
/// display name (matching `rankNewSessionAgents` when recency scores tie). Skips empty/whitespace
/// local profiles, malformed fleet targets (missing or containing `\x1f`), and duplicate targets.
pub(crate) fn collect_new_session_options(state: &SidebarState) -> Vec<NewSessionOption> {
    let host_label = first_non_empty(&[
        state.host_label.as_deref().unwrap_or(""),
        strings::SETTINGS_GATEWAY_WEBAPP_HOST_TITLE,
    ])
    .to_owned();
    let mut seen = HashSet::new();
    let mut has_selected = false;
    let mut options = Vec::new();

    for agent in state.visible_agents() {
        if agent.profile.trim().is_empty()
            || decode_fleet_agent_target(&agent.profile).is_some()
            || !seen.insert(agent.profile.clone())
        {
            continue;
        }
        let want = state
            .selected_agent
            .as_deref()
            .map_or(agent.selected, |s| s == agent.profile);
        let is_selected = want && !has_selected;
        has_selected |= is_selected;
        options.push(NewSessionOption {
            display_name: first_non_empty(&[&agent.display_name, &agent.profile]).to_owned(),
            gateway_label: host_label.clone(),
            avatar: state.agent_avatars.get(&agent.profile).cloned(),
            action_key: agent.profile.clone(),
            card: agent.clone(),
            is_local: true,
            is_selected,
        });
    }

    for group in &state.fleet_groups {
        for row in &group.agents {
            let conn = first_non_empty(&[&row.connection_id, &group.connection_id]);
            let target = first_non_empty(&[&row.target_profile, &row.profile]);
            if conn.is_empty()
                || target.is_empty()
                || conn.contains('\x1f')
                || target.contains('\x1f')
            {
                continue;
            }
            let action_key = encode_fleet_agent_target(conn, target);
            if !seen.insert(action_key.clone()) {
                continue;
            }
            let display_name =
                first_non_empty(&[&row.display_name, &row.handle, &row.profile, target]).to_owned();
            let card = AgentCardModel {
                profile: target.to_owned(),
                display_name: display_name.clone(),
                ..AgentCardModel::default()
            };
            options.push(NewSessionOption {
                display_name,
                gateway_label: first_non_empty(&[&group.label, conn]).to_owned(),
                avatar: row.avatar.clone(),
                action_key,
                card,
                is_local: false,
                is_selected: false,
            });
        }
    }

    if !has_selected && let Some(m) = options.iter_mut().find(|o| o.is_local && o.card.selected) {
        m.is_selected = true;
        has_selected = true;
    }

    options.sort_by(|a, b| {
        b.is_selected
            .cmp(&a.is_selected)
            .then_with(|| cmp_ascii_ci(&a.display_name, &b.display_name))
            .then_with(|| a.action_key.cmp(&b.action_key))
    });

    if !has_selected && let Some(first) = options.first_mut() {
        first.is_selected = true;
    }
    options
}

/// Resolves the [`SidebarAction`] dispatched when picking `option` from the dropdown.
pub(crate) fn pick_option_action(option: &NewSessionOption) -> SidebarAction {
    if option.is_local && option.is_selected {
        SidebarAction::NewChat
    } else {
        SidebarAction::NewChatForAgent(option.action_key.clone())
    }
}

/// Resolves the [`SidebarAction`] dispatched for `"Start blank chat"` (`simplified-new-session.tsx:239`).
pub(crate) fn blank_chat_action(options: &[NewSessionOption]) -> SidebarAction {
    let has_inactive_default = options
        .iter()
        .any(|o| o.is_local && o.card.profile == DEFAULT_LOCAL_PROFILE && !o.is_selected);
    if has_inactive_default {
        SidebarAction::NewChatForAgent(DEFAULT_LOCAL_PROFILE.to_owned())
    } else {
        SidebarAction::NewChat
    }
}

fn flex_fill_row() -> Div {
    let mut el = div().flex().items_stretch().flex_1();
    el = el.w_full().h_full().min_w_0();
    el
}

/// Builds the 40px `.portal-new-session` slot replacing the search field when search is closed.
pub(crate) fn render_new_session_slot(
    state: &SidebarState,
    theme: &Theme,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let options = if state.is_search_visible() {
        Vec::new()
    } else {
        collect_new_session_options(state)
    };
    let mut el = div().id("sidebar-new-chat-slot").flex_none().flex();
    let h = crate::density::panel_height(theme);
    el = el.items_stretch().w_full().min_w_0();
    el = el.h(px(h)).overflow_hidden().bg(theme.sidebar_action());
    el = el.rounded(px(radius::PORTAL_RADIUS_CONTROL));
    el = el.debug_selector(|| "portal-new-session".to_owned());
    el.child(NewSessionSplit {
        options,
        theme: *theme,
        handler: Rc::clone(handler),
    })
}

/// Renders one rimless sidebar shortcut keycap (`.portal-sidebar .portal-kbd [data-slot='kbd']`).
pub(crate) fn render_sidebar_keycap(label: impl Into<SharedString>, theme: &Theme) -> Div {
    let label = label.into();
    let mut el = div().flex_none().flex().items_center().justify_center();
    el = el.min_w(px(KBD_CAP_SIZE_PX)).h(px(KBD_CAP_SIZE_PX));
    el = el.when(is_compact_key(&label), |e| e.w(px(KBD_COMPACT_WIDTH_PX)));
    el = el.px(px(KBD_CAP_PAD_X_PX));
    el = el.rounded(px(radius::PORTAL_RADIUS_CONTROL));
    el = el
        .bg(theme.sidebar_action_key())
        .text_color(theme.keycap_ink());
    el = el.font_family(wings_ui::faces::signal());
    el = el.text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE));
    el = el
        .line_height(relative(1.0))
        .font_weight(Theme::weight_display());
    el.whitespace_nowrap()
        .debug_selector(|| "portal-kbd-cap".to_owned())
        .child(label)
}

/// Renders the horizontal `.portal-kbd` keycap pair for `keys`.
pub(crate) fn render_new_session_kbd_group(keys: Vec<String>, theme: &Theme) -> Div {
    let mut el = div().flex_none().flex().items_center();
    el = el.gap(px(KBD_GROUP_GAP_PX));
    el = el.debug_selector(|| "new-session-shortcut".to_owned());
    let caps: Vec<Div> = keys
        .into_iter()
        .map(|k| render_sidebar_keycap(k, theme))
        .collect();
    el.children(caps)
}

/// Renders a circular `AgentOrb` scaled to `size_px` (reusing [`render_agent_avatar_tile`]).
pub(crate) fn render_picker_orb(
    card: &AgentCardModel,
    spec: Option<&AgentAvatarSpec>,
    size_px: f32,
    theme: &Theme,
) -> Div {
    render_agent_avatar_tile(card, spec, theme)
        .size(px(size_px))
        .rounded_full()
}

/// Renders the `.portal-new-session-main` button (icon, `"New chat"` label, optional keycaps).
fn render_new_chat_main_button(
    hide_keycaps: bool,
    theme: &Theme,
    picker_state: Option<Entity<PickerUiState>>,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (hover_bg, press_bg) = (theme.sidebar_hover(), theme.sidebar_press());
    let click_handler = Rc::clone(handler);
    let keys = current_new_chat_keys();
    let mut label = div().flex_1().min_w_0().truncate();
    label = label.text_size(px(font_size::PORTAL_TYPE_UI_SIZE));
    label = label.line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE));
    label = label
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary());
    let mut el = div().id("sidebar-new-chat").flex_1().min_w_0().h_full();
    el = el.flex().items_center();
    el = el.gap(px(spacing::PORTAL_SIDEBAR_ACTION_GAP));
    el = el
        .px(px(spacing::PORTAL_SIDEBAR_ACTION_PAD))
        .rounded(px(0.0));
    el = el.bg(theme.transparent()).cursor_pointer();
    el = el
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg));
    el = el.debug_selector(|| "sidebar-new-chat".to_owned());
    el = el.on_mouse_down(MouseButton::Right, super::new_chat_context);
    el = el.on_click(move |_, window, cx| {
        if let Some(ref state) = picker_state {
            close_picker(state, window, cx);
        }
        click_handler(SidebarAction::NewChat, window, cx);
    });
    el = el.child(icon(
        Icon::Chats,
        spacing::PORTAL_ICON_SIZE,
        theme.text_primary(),
    ));
    el = el.child(label.child(strings::SIDEBAR_NAV_NEW_SESSION));
    el.when(!hide_keycaps && !keys.is_empty(), |e| {
        e.child(render_new_session_kbd_group(keys, theme))
    })
}

/// Renders the trailing `.portal-new-session-picker` trigger (`20px` orb + `12px` chevron).
pub(crate) fn render_picker_trigger(
    selected: &NewSessionOption,
    open: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let press_bg = theme.sidebar_press();
    let (rest_bg, hover_bg, chevron) = if open {
        (press_bg, press_bg, Icon::ChevronUp)
    } else {
        (
            theme.transparent(),
            theme.sidebar_hover(),
            Icon::ChevronDown,
        )
    };
    let mut el = div().id("sidebar-new-session-picker").flex_none().h_full();
    el = el.flex().items_center().justify_center();
    el = el.gap(px(PICKER_TRIGGER_GAP_PX));
    el = el.pl(px(PICKER_TRIGGER_PAD_START_PX));
    el = el.pr(px(spacing::PORTAL_SIDEBAR_ACTION_PAD));
    el = el
        .border_l_1()
        .border_color(theme.sidebar_action_rim())
        .rounded(px(0.0));
    el = el.bg(rest_bg).cursor_pointer();
    el = el
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(press_bg));
    el = el.debug_selector(|| "portal-new-session-picker".to_owned());
    el = el.child(render_picker_orb(
        &selected.card,
        selected.avatar.as_ref(),
        PICKER_TRIGGER_ORB_PX,
        theme,
    ));
    el.child(icon(chevron, PICKER_CHEVRON_PX, theme.text_tertiary()))
}

fn close_picker_inner(
    state: &Entity<PickerUiState>,
    notify: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let closed = state.update(cx, |s, cx| {
        if !s.open {
            return None;
        }
        new_session_keys::set_open(&mut s.open, false, window, cx);
        if notify {
            cx.notify();
        }
        Some((s.focus.clone(), s.previous_focus.take()))
    });
    if let Some((focus, Some(prev))) = closed
        && focus.is_focused(window)
    {
        window.focus(&prev, cx);
    }
}

fn close_picker(state: &Entity<PickerUiState>, window: &mut Window, cx: &mut App) {
    close_picker_inner(state, true, window, cx);
}

fn stop_mouse_down(_: &MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

fn picker_row_shell(id: impl Into<ElementId>, hover_bg: Hsla, theme: &Theme) -> Stateful<Div> {
    let mut row = menu_row_base(theme).id(id).w_full().min_w_0();
    row = row
        .min_h(px(PICKER_OPTION_MIN_HEIGHT_PX))
        .pr(px(PICKER_OPTION_PAD_END_PX));
    row.text_size(px(font_size::PORTAL_TYPE_META_SIZE))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
}

/// Returns the scrollable block-layout wrapper for picker option rows.
///
/// Keeps `overflow_y_scroll()` on a block container wrapping an inner flex column so GPUI 0.3.0
/// never collapses vertical scroll overflow when many agents are listed.
fn build_picker_options_list(
    options: &[NewSessionOption],
    max_height_px: f32,
    theme: &Theme,
    picker_state: &Option<Entity<PickerUiState>>,
    handler: &SidebarActionHandler,
) -> Stateful<Div> {
    let (hover_bg, mut seen) = (theme.floating_hover(), IdCounter::default());
    let mut inner = div().w_full().min_w_0().flex().flex_col();
    for option in options {
        let action = pick_option_action(option);
        let click_handler = Rc::clone(handler);
        let row_state = picker_state.clone();
        let mut name = div().flex_1().min_w_0().truncate();
        name = name
            .font_weight(Theme::weight_medium())
            .text_color(theme.text_primary());
        let row_id = seen.next_id("new-session-option", &option.action_key);
        let row = picker_row_shell(row_id, hover_bg, theme)
            .on_click(move |_, window, cx| {
                if let Some(ref state) = row_state {
                    close_picker(state, window, cx);
                }
                click_handler(action.clone(), window, cx);
            })
            .child(render_picker_orb(
                &option.card,
                option.avatar.as_ref(),
                PICKER_OPTION_ORB_PX,
                theme,
            ))
            .child(name.child(SharedString::from(option.display_name.clone())))
            .when(!option.gateway_label.is_empty(), |el| {
                let mut meta = div().flex_none().min_w_0().truncate();
                meta = meta.max_w(relative(PICKER_OPTION_META_MAX_FRACTION));
                meta = meta.text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE));
                meta = meta
                    .font_weight(Theme::weight_regular())
                    .text_color(theme.text_tertiary());
                el.child(meta.child(SharedString::from(option.gateway_label.clone())))
            });
        inner = inner.child(row);
    }
    let mut list = div().id("new-session-picker-list").w_full().min_w_0();
    list = list.min_h_0().max_h(px(clamp_list_height(max_height_px)));
    list.overflow_y_scroll().child(inner)
}

/// Builds the floating `.new-session-picker` surface (`portal-sidebar.css:270-341`).
fn build_picker_menu_surface(
    options: &[NewSessionOption],
    width_px: f32,
    max_list_height_px: f32,
    theme: &Theme,
    picker_state: Option<Entity<PickerUiState>>,
    handler: &SidebarActionHandler,
) -> Div {
    let hover_bg = theme.floating_hover();
    let tracking = font_size::PORTAL_TYPE_CAPTION_SIZE * letter_spacing_em::PORTAL_TRACKING_CAPTION;
    let mut heading = div().flex_none().w_full().min_w_0().overflow_hidden();
    heading = heading
        .px(px(PICKER_HEADING_PAD_X_PX))
        .pt(px(8.0))
        .pb(px(4.0));
    heading = heading.text_color(theme.text_brand());
    heading = heading.text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE));
    heading = heading.line_height(relative(line_height_ratio::TEXT_DS_CAPTION_LINE_HEIGHT));
    heading = heading
        .font_weight(Theme::weight_medium())
        .child(TrackedDisplayText::new(
            strings::REDESIGN_NEW_SESSION_NEW_SESSION_IN.to_ascii_uppercase(),
            tracking,
        ));

    let list =
        build_picker_options_list(options, max_list_height_px, theme, &picker_state, handler);
    let mut surface = menu_surface(theme).min_w(px(PICKER_MENU_MIN_WIDTH_PX));
    surface = surface.w(px(clamp_menu_width(width_px))).overflow_hidden();
    surface = surface.debug_selector(|| "new-session-picker-menu".to_owned());
    surface = surface.on_mouse_down(MouseButton::Left, stop_mouse_down);
    surface = surface.on_mouse_down(MouseButton::Right, stop_mouse_down);
    surface = surface.child(heading).child(list);

    if let Some(ref state) = picker_state {
        let dismiss_state = state.clone();
        surface = surface.on_mouse_down_out(move |event, window, cx| {
            let trigger = dismiss_state.read(cx).bounds.trigger.get();
            if should_dismiss_on_outside_mouse_down(event.button, event.position, trigger) {
                close_picker(&dismiss_state, window, cx);
            }
        });
    }

    let blank_action = blank_chat_action(options);
    let blank_handler = Rc::clone(handler);
    let mut tile = div().flex_none().flex().items_center().justify_center();
    tile = tile
        .size(px(PICKER_OPTION_ORB_PX))
        .rounded(px(radius::PORTAL_RADIUS_CARD));
    tile = tile.bg(theme.control_hover());
    tile = tile.child(icon(
        Icon::CircleOutline,
        PICKER_BLANK_ICON_PX,
        theme.text_tertiary(),
    ));
    let mut title = div()
        .min_w_0()
        .truncate()
        .font_weight(Theme::weight_medium());
    title = title
        .text_color(theme.text_primary())
        .child(strings::REDESIGN_NEW_SESSION_BLANK);
    let mut hint = div().min_w_0().whitespace_normal();
    hint = hint.text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE));
    hint = hint
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_tertiary());
    hint = hint.child(strings::REDESIGN_NEW_SESSION_BLANK_HINT);
    let copy = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(title)
        .child(hint);
    let blank_row = picker_row_shell("new-session-option-blank", hover_bg, theme)
        .on_click(move |_, window, cx| {
            if let Some(ref state) = picker_state {
                close_picker(state, window, cx);
            }
            blank_handler(blank_action.clone(), window, cx);
        })
        .child(tile)
        .child(copy);

    surface
        .child(build_context_menu_separator(theme))
        .child(blank_row)
}

fn wrap_picker_deferred(
    split_bounds: Option<Bounds<Pixels>>,
    surface: Div,
    focus: &FocusHandle,
    picker_state: Entity<PickerUiState>,
) -> Deferred {
    let keyed = div()
        .track_focus(focus)
        .on_key_down(move |event, window, cx| {
            if is_escape_keystroke(event) {
                cx.stop_propagation();
                close_picker(&picker_state, window, cx);
            }
        })
        .child(surface);
    match split_bounds.filter(is_valid_bounds) {
        Some(target) => deferred_attached_menu(
            target,
            Anchor::BottomRight,
            Anchor::TopRight,
            Some(point(px(0.0), px(PICKER_MENU_OFFSET_Y_PX))),
            keyed,
            z_order::POPOVER,
        ),
        None => deferred_menu(keyed, z_order::POPOVER),
    }
}

#[derive(IntoElement)]
struct NewSessionSplit {
    options: Vec<NewSessionOption>,
    theme: Theme,
    handler: SidebarActionHandler,
}

impl RenderOnce for NewSessionSplit {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(PICKER_STATE_KEY, cx, |_, cx| PickerUiState {
            open: false,
            bounds: PickerBounds::default(),
            focus: cx.focus_handle(),
            previous_focus: None,
        });
        let (raw_open, bounds_cells, focus) = {
            let guard = state.read(cx);
            (guard.open, guard.bounds.clone(), guard.focus.clone())
        };
        let can_pick = self.options.len() > 1;
        let is_open = can_pick && raw_open && new_session_keys::is_picker_open(window, cx);
        if raw_open && !is_open {
            close_picker_inner(&state, false, window, cx);
        }

        let current_split = bounds_cells.split.get();
        let main = render_new_chat_main_button(
            should_hide_keycaps(current_split),
            &self.theme,
            Some(state.clone()),
            &self.handler,
        );
        let record_cells = bounds_cells.clone();
        let row = flex_fill_row()
            .on_children_prepainted(move |children, window, cx| {
                let next_split = union_split_bounds(&children);
                let next_trigger = children.get(1).copied().filter(is_valid_bounds);
                let prev_split = record_cells.split.replace(next_split);
                record_cells.trigger.set(next_trigger);
                if should_refresh_bounds(prev_split, next_split, is_open) {
                    window.defer(cx, |w, _| w.refresh());
                }
            })
            .child(main)
            .when_some(
                can_pick.then(|| self.options.first()).flatten(),
                |el, sel| {
                    let (toggle_state, toggle_focus) = (state.clone(), focus.clone());
                    let trigger = render_picker_trigger(sel, is_open, &self.theme)
                        .on_mouse_down(MouseButton::Left, stop_mouse_down)
                        .on_click(move |_, window, cx| {
                            if toggle_state.read(cx).open {
                                close_picker(&toggle_state, window, cx);
                            } else {
                                let current = window.focused(cx).filter(|h| h != &toggle_focus);
                                toggle_state.update(cx, |s, cx| {
                                    new_session_keys::set_open(&mut s.open, true, window, cx);
                                    s.previous_focus = current;
                                    cx.notify();
                                });
                                window.focus(&toggle_focus, cx);
                            }
                        });
                    el.child(trigger)
                },
            );

        flex_fill_row().child(row).when(is_open, |el| {
            let vp = window.viewport_size();
            let width =
                clamp_menu_width_in_viewport(resolved_menu_width(current_split), design(vp.width));
            let max_list_h = resolved_list_max_height(design(vp.height));
            let surface = build_picker_menu_surface(
                &self.options,
                width,
                max_list_h,
                &self.theme,
                Some(state.clone()),
                &self.handler,
            );
            el.child(wrap_picker_deferred(
                current_split,
                surface,
                &focus,
                state.clone(),
            ))
        })
    }
}

#[cfg(test)]
#[path = "new_session_tests.rs"]
mod tests;
