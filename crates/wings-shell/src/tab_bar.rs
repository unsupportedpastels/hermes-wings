//! Top workspace tab bar for the Portal shell center column.
//!
//! Holds the scrolling tab strip (`tab_strip`), the `+N` button with its list of all tabs, the
//! sidebar and overview toggles, and the View menu.

use std::cell::Cell;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    Anchor, App, ClickEvent, Deferred, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, RenderOnce, Stateful, StatefulInteractiveElement, Styled, Window, anchored, div,
    point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_VIEWPORT_MARGIN, menu_heading, menu_row, menu_separator, menu_surface, menu_toggle_row,
};
use wings_ui::window::drag_region;
use wings_ui::z_order;

use crate::frame::{PaneBudget, budgeted_pane_widths, should_show_tab_bar};
use crate::model::{NavDestination, ShellAction, ShellActionHandler, ShellState, TabItem};
use crate::narrow::Side;
use crate::overlays::{
    clamp_to_viewport, stop_mouse_down, transparent_dismiss_backdrop, viewport_effective_margin,
};
use crate::window_controls::WINDOW_CONTROLS_WIDTH;

#[path = "tab_bar_menu.rs"]
mod tab_bar_menu;
#[path = "tab_mark.rs"]
mod tab_mark;
#[path = "tab_strip.rs"]
mod tab_strip;

pub(crate) use tab_mark::build_toast_action_button;
pub use tab_mark::{
    TAB_MARK_DOT_SIZE, TAB_MARK_GLYPH_SIZE, TAB_MARK_SIZE, TabMarkKind, effective_tab_activity,
    render_tab_mark, resolve_tab_mark, tab_mark_color,
};
use tab_strip::TabStrip;

/// Height of the Portal conversation/workspace tab bar (48px).
pub const TAB_BAR_HEIGHT: f32 = spacing::PORTAL_CHAT_BAR_HEIGHT;
/// Least width of a content-sized tab.
pub const TAB_MIN_WIDTH: f32 = 52.0;
/// Greatest width of a content-sized tab.
pub const TAB_MAX_WIDTH: f32 = 192.0;
/// Square size of trailing chat-bar chrome toggles and height of the `+N`
/// overflow chip (`1.75rem` / 28px, `stage.css:129-132`, `portal-shell.css:1420`).
pub const CHROME_TOGGLE_SIZE: f32 = 28.0;
/// Glyph size inside the `+N` overflow chip (`0.6875rem` / 11px, `portal-tab-overflow.tsx:102`).
const OVERFLOW_CHEVRON_SIZE: f32 = 11.0;
/// Horizontal padding inside `portal-tab-bar` (`px(8.0)`).
const TAB_BAR_PADDING_X: f32 = 8.0;
/// Default horizontal fallback anchor when neither explicit anchor nor viewport width is finite.
const DEFAULT_MENU_ANCHOR_X: f32 = 1420.0;

/// The workspace gives each title an 11rem track. Share any shortfall down
/// to 5rem before scrolling; the add button keeps its full target in the same row.
fn title_track(tab: Stateful<Div>, workspace: bool) -> Stateful<Div> {
    if workspace {
        let basis = px(176.0);
        tab.flex_initial()
            .flex_basis(basis)
            .min_w(px(80.0))
            .max_w(basis)
    } else {
        tab.min_w(px(TAB_MIN_WIDTH))
            .max_w(px(TAB_MAX_WIDTH))
            .flex_none()
    }
}

/// Returns `true` when `tab` may be closed via its hover `×` or middle-click.
///
/// Per Desktop `519585b` (`tab-close-affordance.test.tsx:12-14`, `pane-tab.tsx:100`),
/// the hover `×` and middle-click share the same closeability gate.
const fn tab_is_closeable(tab: &TabItem) -> bool {
    tab.closeable && !tab.pinned
}

/// Resolves an auxiliary click on a tab pill into `ShellAction::CloseTab` when
/// both press and release used the middle button on a closeable, unpinned tab.
///
/// Mirrors `pane-tab.tsx:100, 159-182` and `lib/middle-click.ts:37-64` (same-tab
/// press/release via GPUI `on_aux_click`, ignoring right-clicks and pinned tabs).
fn tab_aux_click_action(
    tab_id: &str,
    closeable: bool,
    pinned: bool,
    event: &ClickEvent,
) -> Option<ShellAction> {
    match event {
        ClickEvent::Mouse(click)
            if closeable
                && !pinned
                && click.down.button == MouseButton::Middle
                && click.up.button == MouseButton::Middle =>
        {
            Some(ShellAction::CloseTab(tab_id.to_string()))
        }
        _ => None,
    }
}

/// Visual state for a trailing chat-bar `.portal-chrome-button` (`portal-shell.css:252-267`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChromeToggleState {
    Rest,
    Expanded,
    ExpandedPressed,
    Menu { open: bool },
}

fn render_chrome_toggle(
    id: &'static str,
    kind: Icon,
    state: ChromeToggleState,
    theme: &Theme,
    action: ShellAction,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    use ChromeToggleState as S;
    let handler = on_action.clone();
    let brand_rim = theme.accent_color("portal-raw-brand-60", colors::PORTAL_RAW_BRAND_60);
    let (h, sec, pri) = (
        theme.chrome_hover(),
        theme.text_secondary(),
        theme.text_primary(),
    );
    let (bg, hover_bg, fg, hover_fg, rim) = match state {
        S::Rest => (theme.chrome(), h, theme.text_chrome(), sec, None),
        S::Menu { open: false } => (theme.chrome(), h, theme.text_chrome(), pri, None),
        S::Expanded => (h, h, sec, sec, None),
        S::ExpandedPressed => (h, h, sec, sec, Some(brand_rim)),
        S::Menu { open: true } => (h, h, pri, pri, None),
    };
    let mut b = div().id(id).flex_none().flex();
    b = b.debug_selector(move || id.to_string());
    b = b.items_center().justify_center().cursor_pointer();
    b = b.size(px(CHROME_TOGGLE_SIZE)).bg(bg).text_color(fg);
    b.rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .when_some(rim, |el, color| el.border_1().border_color(color))
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_click(move |_, window, cx| handler(action.clone(), window, cx))
        .child(icon(kind, spacing::TITLEBAR_ICON_SIZE, fg))
}

pub(crate) fn overflow_menu_anchor(anchor: Option<(f32, f32)>) -> (f32, f32) {
    anchor
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .unwrap_or((
            DEFAULT_MENU_ANCHOR_X,
            spacing::PORTAL_WORKSPACE_INSET_TOP + TAB_BAR_HEIGHT,
        ))
}

pub(crate) fn viewport_overflow_menu_anchor(
    explicit: Option<(f32, f32)>,
    viewport_w: f32,
    panes: PaneBudget,
) -> (f32, f32) {
    let (x_def, y) = overflow_menu_anchor(explicit);
    if explicit.is_some_and(|(x, y)| x.is_finite() && y.is_finite())
        || !viewport_w.is_finite()
        || viewport_w <= 0.0
    {
        return (x_def, y);
    }
    let (_, eff_ov) = budgeted_pane_widths(viewport_w, panes);
    fallback_anchor(viewport_w, eff_ov, y)
}

fn fallback_anchor(viewport_w: f32, end: f32, y: f32) -> (f32, f32) {
    let inset = spacing::PORTAL_WORKSPACE_INSET_END + 1.0 + end + TAB_BAR_PADDING_X;
    let max_x = (viewport_w - MENU_VIEWPORT_MARGIN).max(MENU_VIEWPORT_MARGIN);
    ((viewport_w - inset).clamp(MENU_VIEWPORT_MARGIN, max_x), y)
}

pub(crate) fn resolved_tab_menu_anchor(
    explicit: Option<(f32, f32)>,
    vw: f32,
    inset: Option<gpui::Pixels>,
    panes: PaneBudget,
) -> (f32, f32) {
    let finite_explicit = explicit.is_some_and(|(x, y)| x.is_finite() && y.is_finite());
    let (mut ax, ay) = viewport_overflow_menu_anchor(explicit, vw, panes);
    let pad = viewport_effective_margin(MENU_VIEWPORT_MARGIN, inset);
    if !finite_explicit && vw.is_finite() && vw > 0.0 {
        ax = ax.clamp(pad, (vw - pad).max(pad));
    }
    (ax, ay)
}

#[derive(IntoElement)]
struct AnchoredTabMenu {
    surface: Div,
    explicit: Option<(f32, f32)>,
    panes: PaneBudget,
    dock: Option<crate::frame::Dock>,
    /// Opens under the `+N` button instead of the View button.
    list: bool,
    /// Extra vertical offset when split headers sit below the window-controls band.
    y_offset: f32,
}

impl RenderOnce for AnchoredTabMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let vw = design(window.viewport_size().width);
        let anchor = self
            .explicit
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .or_else(|| {
                let end = self.dock?.end_width(vw);
                let (x, y) = fallback_anchor(vw, end, overflow_menu_anchor(None).1);
                let margin = viewport_effective_margin(MENU_VIEWPORT_MARGIN, window.client_inset());
                Some((x.clamp(margin, (vw - margin).max(margin)), y))
            });
        let (ax, ay) = resolved_tab_menu_anchor(anchor, vw, window.client_inset(), self.panes);
        let ay = if self.explicit.is_none() && !self.list {
            ay + self.y_offset
        } else {
            ay
        };
        let chip = crate::tab_drag::chip(window.window_handle().window_id(), cx);
        let (ax, ay) = match chip.filter(|_| self.list) {
            Some(chip) => (design(chip.right()), design(chip.bottom())),
            None => (ax, ay),
        };
        let content = clamp_to_viewport(MENU_VIEWPORT_MARGIN, div().occlude().child(self.surface));
        anchored()
            .anchor(Anchor::TopRight)
            .position(point(px(ax), px(ay)))
            .offset(point(px(0.0), px(6.0)))
            .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
            .child(content)
    }
}

/// Shell command IDs for `M-20` View-menu entries gated on capability registration.
pub const CMD_VIEW_TERMINAL: &str = "cmd:view-terminal";
pub const CMD_VIEW_LAYOUT_EDITOR: &str = "cmd:view-layout-editor";
pub const CMD_VIEW_HUD: &str = "cmd:view-hud";

fn has_enabled_view_command(state: &ShellState, cmd_id: &str) -> bool {
    state.commands.iter().any(|c| c.id == cmd_id && c.enabled)
}

pub(crate) fn build_view_menu_surface(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let click = |action: ShellAction| {
        let handler = on_action.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            handler(action.clone(), window, cx);
        }
    };
    let mut surface = menu_surface(theme)
        .debug_selector(|| "portal-tab-menu".to_string())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .on_any_mouse_down(stop_mouse_down);

    surface = surface.child(menu_heading(strings::KEYBINDS_CATEGORIES_VIEW, theme));
    use {Icon as I, ShellAction as SA};
    let tr = |id, l, g, on, a| menu_toggle_row(id, l, Some(g), on, theme).on_click(click(a));
    let sb_l = strings::SIMPLIFIED_AGENTS_CHATS;
    let ov_l = strings::REDESIGN_AGENT_SETTINGS_OVERVIEW;
    let st_l = strings::TITLEBAR_OPEN_SETTINGS;
    let (so, oo, bo) = (
        state.shows(Side::Left),
        state.overview_open,
        state.status_bar_open,
    );
    let (ts, to, tb) = (SA::ToggleSidebar, SA::ToggleOverview, SA::ToggleStatusBar);
    let (id_o, id_b) = (
        "portal-view-toggle-overview",
        "portal-view-toggle-statusbar",
    );
    let id_s = "portal-view-open-settings";
    let r1 = tr("portal-view-toggle-sidebar", sb_l, I::SidebarLeft, so, ts);
    let r2 = tr(id_o, ov_l, I::SidebarRight, oo, to);
    let r3 = tr(id_b, "Status bar", I::StatusBarToggle, bo, tb);
    let active_st = state.active_nav == NavDestination::Settings;
    let st = menu_row(id_s, st_l, Some(I::Settings), active_st, theme);
    let terminal = state
        .commands
        .iter()
        .find(|c| c.id == CMD_VIEW_TERMINAL && c.enabled);
    let show_layout = has_enabled_view_command(state, CMD_VIEW_LAYOUT_EDITOR);
    let show_hud = has_enabled_view_command(state, CMD_VIEW_HUD);
    let cmd_row = |id: &'static str, label: &'static str, glyph: I, cmd: &'static str| {
        menu_row(id, label, Some(glyph), false, theme)
            .debug_selector(move || id.to_owned())
            .on_click(click(SA::RunCommand(cmd.to_owned())))
    };
    let mut surface = surface.child(r1).child(r2).child(r3);
    if let Some(item) = terminal {
        let id = "portal-view-terminal";
        let row = tr(
            id,
            strings::SIDEBAR_TERMINAL,
            I::Terminal,
            item.active,
            SA::RunCommand(item.id.clone()),
        );
        surface = surface.child(row.debug_selector(move || id.to_owned()));
    }
    if show_layout || show_hud {
        surface = surface.child(menu_separator(theme));
    }
    if show_layout {
        surface = surface.child(cmd_row(
            "portal-view-layout-editor",
            strings::TITLEBAR_LAYOUT_EDITOR,
            I::Layout,
            CMD_VIEW_LAYOUT_EDITOR,
        ));
    }
    if show_hud {
        surface = surface.child(cmd_row(
            "portal-view-hud",
            strings::TITLEBAR_ENTER_HUD,
            I::Chats,
            CMD_VIEW_HUD,
        ));
    }
    let point = on_action.clone();
    surface.child(menu_separator(theme)).child(
        st.on_hover(move |on, w, cx| {
            let page = on.then_some(NavDestination::Settings);
            point(SA::PointAtNav(page), w, cx);
        })
        .on_click(click(SA::SelectNav(NavDestination::Settings))),
    )
}

/// Renders the transparent click-away backdrop and anchored tab overflow/view
/// menu when open while the tab bar is shown, reusing [`ShellAction::ToggleTabMenu`].
pub(crate) fn render_tab_menu(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<[Deferred; 2]> {
    render_dock_menu(state, theme, on_action, None, None, 0.0)
}

pub(crate) fn render_dock_menu(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
    dock: Option<crate::frame::Dock>,
    tab_list_input: Option<gpui::AnyElement>,
    y_offset: f32,
) -> Option<[Deferred; 2]> {
    if !should_show_tab_bar(state) {
        return None;
    }
    if !state.tab_menu_open {
        return tab_bar_menu::render_tab_context_menu(state, theme, on_action);
    }
    let fired = Rc::new(Cell::new(false));
    let dismiss_handler = on_action.clone();
    let dismiss: ShellActionHandler = Rc::new(move |action, window, cx| {
        if !fired.replace(true) {
            dismiss_handler(action, window, cx);
        }
    });
    let backdrop = transparent_dismiss_backdrop(
        z_order::POPOVER_BACKDROP,
        true,
        ShellAction::ToggleTabMenu,
        theme,
        &dismiss,
    );
    let surface = match &state.tab_list {
        Some(list) => crate::tab_list::surface(state, list, tab_list_input, theme, on_action),
        None => build_view_menu_surface(state, theme, on_action),
    };
    let panes = PaneBudget {
        rail_w: state.docked_rail_width(),
        has_sidebar: state.docks(Side::Left),
        sidebar_w: state.sidebar_width,
        has_overview: state.overview_open && state.docks(Side::Right),
        overview_w: state.overview_width,
    };
    let menu = z_order::deferred_layer(
        AnchoredTabMenu {
            surface,
            explicit: state.tab_menu_anchor,
            dock,
            panes,
            list: state.tab_list.is_some(),
            y_offset,
        },
        z_order::POPOVER + 1,
    );
    Some([backdrop, menu])
}

fn render_tab_bar_divider(theme: &Theme) -> Div {
    // wings:allow-absolute: 1px bottom divider matching portal-shell.css:51-60 ::after
    let mut d = div().absolute().bottom_0().left_0().right_0();
    d = d.h(px(1.0)).bg(theme.border_divider());
    d
}

fn build_overflow_chip(
    hidden_count: usize,
    open: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let (h, h_bg, h_fg) = (
        on_action.clone(),
        theme.chrome_hover(),
        theme.text_primary(),
    );
    let mut c = div().id("portal-tab-overflow-chip").flex_none();
    c = c.debug_selector(|| "portal-tab-overflow-chip".to_string());
    c = c.flex().items_center().gap(px(3.0));
    c = c.h(px(CHROME_TOGGLE_SIZE)).px(px(8.0));
    c = c.rounded(px(radius::PORTAL_RADIUS_SURFACE));
    c = c.text_size(px(font_size::PORTAL_TYPE_UI_SIZE));
    c = c.font_weight(Theme::weight_medium()).cursor_pointer();
    let ink = if open { h_fg } else { theme.text_secondary() };
    c.group("portal-tab-overflow-chip")
        .text_color(ink)
        .when(open, |el| el.bg(h_bg))
        .hover(move |s| s.bg(h_bg).text_color(h_fg))
        .on_click(move |_, w, cx| h(ShellAction::ToggleTabList, w, cx))
        .child(format!("+{hidden_count}"))
        .child(
            icon(Icon::ChevronDown, OVERFLOW_CHEVRON_SIZE, ink)
                .group_hover("portal-tab-overflow-chip", move |s| s.text_color(h_fg)),
        )
}

/// Flexible horizontal drag spacer with `min_w(0)` so narrow widths do not over-shrink tabs.
pub(crate) fn tab_bar_drag_spacer() -> Div {
    drag_region().flex_1().h_full().min_w_0()
}

/// Renders the Portal top workspace tab bar; its overflow menu and click-away
/// backdrop are mounted by [`crate::overlays::render_shell_popovers`].
pub fn render_tab_bar(state: &ShellState, theme: &Theme, on_action: &ShellActionHandler) -> Div {
    render_tab_bar_beside(state, false, theme, on_action)
}

/// [`render_tab_bar`], told whether a right pane separates it from the window's corner.
pub(crate) fn render_tab_bar_beside(
    state: &ShellState,
    right_pane_open: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    render_chat_group(state, right_pane_open, theme, on_action, None)
}

/// The first and last zones carry the window controls; every zone has an
/// independent close button that stacks its tabs, not a tab-close action.
pub type CloseGroup = Rc<dyn Fn(&mut Window, &mut App)>;

/// Pane logical width below which a trailing split header folds sidebar and overview toggles
/// into the View menu (which already lists both) so the active tab title stays legible.
pub const COMPACT_GROUP_TOOLS_BELOW_PX: f32 = 400.0;

pub struct GroupChrome {
    pub leading: bool,
    pub trailing: bool,
    pub compact_tools: bool,
    pub close: CloseGroup,
}

pub fn render_chat_group(
    state: &ShellState,
    right_pane_open: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
    group: Option<GroupChrome>,
) -> Div {
    let is_split = group.is_some();
    let leading = group.as_ref().is_none_or(|g| g.leading);
    let trailing = group.as_ref().is_none_or(|g| g.trailing);
    let compact = group.as_ref().is_some_and(|g| g.compact_tools);
    let close = group.map(|group| {
        let background = theme.chrome_hover();
        let fg = theme.text_secondary();
        let label = strings::ZONES_CLOSE_PANE;
        let button = div()
            .id("close-chat-group")
            .debug_selector(move || {
                if leading {
                    "close-leading-chat-group".to_owned()
                } else {
                    "close-chat-group".to_owned()
                }
            })
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .size(px(CHROME_TOGGLE_SIZE))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .hover(move |s| s.bg(background))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                (group.close)(window, cx);
            })
            .child(icon(Icon::Close, 14., fg));
        crate::status_chip::reachable(button, label, Some(label.into()), theme)
    });
    use {ChromeToggleState as CS, Icon as I, ShellAction as SA};
    let (sb_ic, sb_st) = if state.shows(Side::Left) {
        (I::SidebarLeft, CS::Expanded)
    } else {
        (I::SidebarLeftOff, CS::Rest)
    };
    let ov_st = if state.overview_open && state.shows(Side::Right) {
        CS::ExpandedPressed
    } else {
        CS::Rest
    };
    let tog = |id, ic, st, act| render_chrome_toggle(id, ic, st, theme, act, on_action);
    let tabs = tab_bar_menu::tabs_in_order(state);
    // In a wide bar only the lone chat (saved or unsaved) is unambiguous; Desktop applies
    // `flex: 0 1 11rem` (176px) to every workspace tab (`portal-shell.css:1338-1342`).
    // With several tabs, visual order (pinned first) does not identify the workspace pane.
    let lone_chat = matches!(tabs.as_slice(), [tab] if tab.active && tab_is_closeable(tab));
    let tabs_strip = TabStrip {
        tabs,
        workspace_track: !state.rail_docks() || (state.narrow.is_wide() && lone_chat),
        theme: *theme,
        on_action: on_action.clone(),
        numbers: state.tab_numbers,
    };
    let mut tools = div().flex_none().flex().items_center();
    tools = tools.gap(px(4.0)).pl(px(4.0));
    let t_sb = tog("portal-sidebar-toggle", sb_ic, sb_st, SA::ToggleSidebar);
    let (ov_id, mo_id) = ("portal-overview-toggle", "portal-tab-more-toggle");
    let t_ov = tog(ov_id, I::SidebarRight, ov_st, SA::ToggleOverview)
        .child(wings_ui::tour_marks::mark("right-pane-toggle"))
        .when(!state.narrow.is_wide(), |el| {
            let open = state.shows(Side::Right);
            let name = if open {
                strings::TITLEBAR_HIDE_RIGHT_SIDEBAR
            } else {
                strings::TITLEBAR_SHOW_RIGHT_SIDEBAR
            };
            crate::status_chip::reachable(
                el.aria_expanded(open),
                name,
                Some(name.to_owned()),
                theme,
            )
        });
    let m_st = CS::Menu {
        open: state.tab_menu_open && state.tab_list.is_none(),
    };
    let t_mo = tog(mo_id, I::ChevronDown, m_st, SA::ToggleTabMenu);
    let p_tools = crate::plugin_contrib::plugin_titlebar_tools_group(
        &state.plugin_titlebar_tools,
        theme,
        on_action,
    );
    let menu = crate::narrow::compact_menu_button(state, theme, on_action);
    let t_sb = (trailing && !compact && menu.is_none()).then_some(t_sb);
    let t_ov = (trailing && !compact).then_some(t_ov);
    let menu = menu.filter(|_| leading);
    let p_tools = p_tools.filter(|_| trailing);
    let tools = tools
        .children(close)
        .children(t_sb)
        .children(t_ov)
        .children(trailing.then_some(t_mo));
    let hidden = state.tabs.len().saturating_sub(state.max_visible_tabs);
    let list_open = state.tab_menu_open && state.tab_list.is_some();
    let ov = (hidden > 0).then(|| {
        let chip = build_overflow_chip(hidden, list_open, theme, on_action);
        div()
            .flex_none()
            .on_children_prepainted(|bounds, window, cx| {
                let id = window.window_handle().window_id();
                crate::tab_drag::note_chip(id, bounds.first().copied(), cx);
            })
            .child(chip)
    });
    // Overlaid 1px bottom hairline keeps the 48px inner flex height (`portal-shell.css:51-60`).
    let mut bar = div().debug_selector(|| "portal-tab-bar".to_string());
    bar = bar.relative().flex_none().w_full();
    bar = bar.h(px(TAB_BAR_HEIGHT)).px(px(TAB_BAR_PADDING_X));
    // Split headers sit below `window_controls_band()` when no right column is docked,
    // so only a single-pane bar shares its row with the caption buttons.
    if !is_split && trailing && state.window_controls && !right_pane_open {
        bar = bar.pr(px(TAB_BAR_PADDING_X + WINDOW_CONTROLS_WIDTH));
    }
    bar = bar.flex().items_center().gap(px(4.0));
    bar = bar.children(menu).child(tabs_strip);
    bar = match p_tools {
        Some(g) => bar.when_some(ov, |e, c| e.child(c)).child(g).child(tools),
        None => {
            let tr = div().flex_none().flex().items_center().gap(px(4.0));
            bar.child(tr.when_some(ov, |e, c| e.child(c)).child(tools))
        }
    };
    bar.child(render_tab_bar_divider(theme))
}

#[cfg(test)]
#[path = "tab_bar_menu_tests.rs"]
mod tests;

#[cfg(test)]
mod view_menu_extra_tests {
    use super::*;
    use crate::model::CommandItem;

    #[test]
    fn view_menu_gates_terminal_layout_and_hud_on_enabled_commands() {
        let mut state = ShellState::default();
        let h: ShellActionHandler = Rc::new(|_, _, _| {});
        let theme = Theme::dark();

        let b0 = Rc::strong_count(&h);
        let _ = build_view_menu_surface(&state, &theme, &h);
        // Three view toggles and Open settings, which is clicked and pointed at.
        assert_eq!(Rc::strong_count(&h) - b0, 5);

        // Disabled commands must not mount clickable handlers.
        let mut disabled = CommandItem::new(CMD_VIEW_TERMINAL, strings::SIDEBAR_TERMINAL);
        disabled.enabled = false;
        state.commands.push(disabled);
        let b1 = Rc::strong_count(&h);
        let _ = build_view_menu_surface(&state, &theme, &h);
        assert_eq!(Rc::strong_count(&h) - b1, 5);

        // Enabling each gated command adds one handler clone (5 + 3 = 8).
        state.commands[0].enabled = true;
        state.commands.push(CommandItem::new(
            CMD_VIEW_LAYOUT_EDITOR,
            strings::TITLEBAR_LAYOUT_EDITOR,
        ));
        state
            .commands
            .push(CommandItem::new(CMD_VIEW_HUD, strings::TITLEBAR_ENTER_HUD));
        let b2 = Rc::strong_count(&h);
        let surf = build_view_menu_surface(&state, &theme, &h);
        assert_eq!(Rc::strong_count(&h) - b2, 8);
        let _ = surf.into_any_element();
        assert_eq!(strings::SIDEBAR_TERMINAL, "Terminal");
        assert_eq!(strings::TITLEBAR_LAYOUT_EDITOR, "Layout editor");
        assert_eq!(strings::TITLEBAR_ENTER_HUD, "HUD mode");
    }
}
