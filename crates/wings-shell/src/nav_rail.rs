//! Portal left navigation rail, collapsed to icons or expanded with labels.
//!
//! Geometry and icon mappings follow `docs/architecture/codegen-spec.md`,
//! `tools/gen_design.py`, `simplified-global-nav.tsx` and `portal-shell.css` (`6ecdb1f`).

use gpui::{
    AnyView, App, AppContext, Context, Div, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Transformation, Window, div, prelude::FluentBuilder, radians,
};
use wings_i18n::generated::strings;
use wings_i18n::rail as copy;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, letter_spacing_px, line_height_px, radius, spacing};
use wings_ui::controls::{icon_button, status_dot};
use wings_ui::icon::icon_sized;
use wings_ui::scale::{design, px};
use wings_ui::window::drag_region;
use wings_ui::{
    Theme, TrackedDisplayText,
    tooltip::{TipKind, TooltipTimingExt as _},
};

use crate::model::{NavDestination, ShellAction, ShellActionHandler, ShellState, UpdatePhase};
use crate::rail_order::{rail_body, rail_rows};
use crate::rail_row::{RailLook, RailRow, RailTip};
use crate::rail_size::rail_progress;

/// Width of the collapsed icon-only global nav rail (80px).
pub const RAIL_COLLAPSED_WIDTH: f32 = spacing::PORTAL_RAIL_WIDTH;
/// Default width of the expanded labeled global nav rail (200px).
pub const RAIL_EXPANDED_WIDTH: f32 = 200.0;
/// Square hit-target size for collapsed rail destination tiles (40px / `--portal-rail-button`).
pub const RAIL_TILE_SIZE: f32 = spacing::PORTAL_RAIL_BUTTON;
/// Compact collapsed-rail metrics applied strictly below 600px viewport height.
pub(crate) const RAIL_COMPACT_VIEWPORT_HEIGHT: f32 = 600.0;
pub(crate) const RAIL_TILE_SIZE_COMPACT: f32 = RAIL_ROW_HEIGHT_EXPANDED;
pub(crate) const RAIL_GAP_COMPACT: f32 = 4.0;
pub(crate) const RAIL_HEADER_MB_COLLAPSED: f32 = 4.0;
pub(crate) const RAIL_BODY_BOTTOM_PAD: f32 = 16.0;
/// Row height for expanded labeled rail destinations (32px).
pub const RAIL_ROW_HEIGHT_EXPANDED: f32 = spacing::PORTAL_SIDEBAR_ROW;
/// Top clearance for the macOS window buttons at 100% (`portal-shell.css:321`).
pub const RAIL_TOP_MACOS: f32 = 56.0;
/// Top padding when native macOS traffic lights are not present (20px).
pub const RAIL_TOP_DEFAULT: f32 = spacing::PORTAL_FRAME_INSET;
/// Glyph size rendered inside collapsed 40x40 rail tiles (20px).
pub const RAIL_ICON_COLLAPSED: f32 = spacing::PORTAL_RAIL_GLYPH;
/// Glyph size rendered inside expanded 32px rail rows (16px).
pub const RAIL_ICON_EXPANDED: f32 = spacing::PORTAL_ICON_SIZE;
/// Brand wing badge container width (20px / 1.25rem).
pub const BRAND_BADGE_WIDTH: f32 = 20.0;
/// Brand wing badge container height (28px / 1.75rem).
pub const BRAND_BADGE_HEIGHT: f32 = 28.0;
/// Wing glyph width inside the brand badge, preserving the 78.1:156.92 ratio.
pub const BRAND_WING_WIDTH: f32 = 12.0;
/// Wing glyph height inside the brand badge, preserving the 78.1:156.92 ratio.
pub const BRAND_WING_HEIGHT: f32 = 24.0;
/// Clockwise rotation (degrees) applied to the brand wing glyph (`portal-shell.css:403`).
pub const BRAND_WING_ROTATE_DEG: f32 = 15.0;
/// Diameter of the rail alert / unread dot (6px / 0.375rem).
pub const RAIL_ALERT_DOT_SIZE: f32 = 6.0;
/// Top offset of the 6px rail alert dot relative to its icon box (`-0.125rem`, `portal-shell.css:586, 598`).
const RAIL_ALERT_DOT_TOP: f32 = -2.0;
/// Right offset of the 6px rail alert dot relative to its icon box (`-0.25rem`, `portal-shell.css:587, 599`).
const RAIL_ALERT_DOT_RIGHT: f32 = -4.0;
/// Outward canvas halo thickness around the rail alert dot (`box-shadow: 0 0 0 2px`, `portal-shell.css:592, 603`).
const RAIL_ALERT_DOT_RING: f32 = 2.0;
const RAIL_BRAND_WORDMARK: &str = strings::REDESIGN_FIRST_TIME_SPLASH_EYEBROW;
const BRAND_WING_ICON: Icon = Icon::HermesWingMask;

/// Descriptor for a single rendered entry in the left navigation rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavRailItem {
    pub destination: NavDestination,
    pub label: &'static str,
    pub icon: Icon,
    pub active: bool,
    pub alert_dot: bool,
    pub news_dot: bool,
    pub unread_count: usize,
    /// Said after the name in the entry's hint; for Updates, in place of it.
    pub note: Option<String>,
}

/// Returns the rail width in pixels for the requested collapsed state.
pub const fn rail_width(collapsed: bool) -> f32 {
    if collapsed {
        RAIL_COLLAPSED_WIDTH
    } else {
        RAIL_EXPANDED_WIDTH
    }
}

/// Returns the top inset, clearing macOS window buttons, which keep their size at any scale.
pub fn rail_top_inset(is_macos: bool) -> f32 {
    if is_macos {
        RAIL_TOP_MACOS / wings_ui::scale::interface_scale()
    } else {
        RAIL_TOP_DEFAULT
    }
}

/// Returns `(tile_size, group_gap)` for the collapsed rail at `viewport_h`.
/// Keeps resting `40px`/`8px` tokens at `>= 600px` and on non-finite/non-positive heights.
pub(crate) fn collapsed_rail_metrics(viewport_h: f32) -> (f32, f32) {
    if viewport_h.is_finite() && viewport_h > 0.0 && viewport_h < RAIL_COMPACT_VIEWPORT_HEIGHT {
        (RAIL_TILE_SIZE_COMPACT, RAIL_GAP_COMPACT)
    } else {
        (RAIL_TILE_SIZE, spacing::PORTAL_RAIL_GAP)
    }
}

/// Resolves the generated [`Icon`] for `destination` in the Portal nav rail.
///
/// Notable pinned `519585b` mappings (`tools/gen_design.py`):
/// - `Agents` -> `Icon::Bot` (`figma-rail-robot.svg`, 12x12 rail grid)
/// - `Connections` -> `Icon::Connections` (`pixelarticons:circle-square`)
/// - `Market` -> `Icon::Plug` (`pixelarticons:plug`)
/// - `Library` -> `Icon::Files` (`pixelarticons:file`)
/// - `Updates` -> `Icon::Updates` (`pixelarticons:download`), switching to
///   `Icon::UpdatesSync` (`pixelarticons:refresh`) while installing or ready.
pub const fn nav_icon(destination: NavDestination, update_phase: Option<UpdatePhase>) -> Icon {
    match destination {
        NavDestination::Chats => Icon::Chats,
        NavDestination::Agents => Icon::Bot,
        NavDestination::Connections => Icon::Connections,
        NavDestination::Market => Icon::Plug,
        NavDestination::Library => Icon::Files,
        NavDestination::Routines => Icon::Clock,
        NavDestination::Inbox => Icon::Inbox,
        NavDestination::Notifications => Icon::Bell,
        NavDestination::Updates => match update_phase {
            Some(UpdatePhase::Installing | UpdatePhase::Ready) => Icon::UpdatesSync,
            Some(UpdatePhase::Available) | None => Icon::Updates,
        },
        NavDestination::Settings => Icon::Settings,
        NavDestination::Account => Icon::User,
        NavDestination::Onboarding => Icon::Sparkle,
        NavDestination::Plugins => Icon::Blocks,
        NavDestination::LocalModels => Icon::Server,
    }
}

/// Builds the ordered top (primary) navigation items for `state`.
pub fn top_nav_items(state: &ShellState) -> Vec<NavRailItem> {
    let mut items = vec![
        NavRailItem {
            alert_dot: state.agents_waiting > 0,
            note: copy::agents_waiting(state.agents_waiting),
            ..base_item(NavDestination::Chats, state)
        },
        base_item(NavDestination::Agents, state),
        base_item(NavDestination::Connections, state),
        base_item(NavDestination::Market, state),
        base_item(NavDestination::Library, state),
        NavRailItem {
            alert_dot: state.routines_attention > 0,
            note: copy::routines_attention(state.routines_attention),
            ..base_item(NavDestination::Routines, state)
        },
    ];
    if state.show_inbox {
        items.push(NavRailItem {
            news_dot: state.inbox_unread > 0,
            unread_count: state.inbox_unread,
            note: copy::unread(state.inbox_unread),
            ..base_item(NavDestination::Inbox, state)
        });
    }
    items
}

/// Builds the ordered bottom (footer) navigation items for `state`.
pub fn bottom_nav_items(state: &ShellState) -> Vec<NavRailItem> {
    let mut items = vec![NavRailItem {
        // `portal-shell.css:484-491`: keep the bell highlighted while its tray is open.
        active: (!crate::plugin_contrib::has_active_plugin_route(state)
            && state.active_nav == NavDestination::Notifications)
            || state.notifications_open,
        news_dot: state.unread_notifications > 0,
        unread_count: state.unread_notifications,
        ..base_item(NavDestination::Notifications, state)
    }];
    if let Some(phase) = state.update_phase {
        items.push(NavRailItem {
            label: phase.label(),
            // Main never marks this row as the open page.
            active: false,
            news_dot: phase != UpdatePhase::Installing,
            note: copy::machines_waiting(&state.update_machines)
                .filter(|_| phase == UpdatePhase::Available),
            ..base_item(NavDestination::Updates, state)
        });
    }
    items.push(base_item(NavDestination::Settings, state));
    items
}

fn base_item(destination: NavDestination, state: &ShellState) -> NavRailItem {
    NavRailItem {
        destination,
        label: destination.label(),
        icon: nav_icon(destination, state.update_phase),
        active: !crate::plugin_contrib::has_active_plugin_route(state)
            && state.active_nav == destination,
        alert_dot: false,
        news_dot: false,
        unread_count: 0,
        note: None,
    }
}

fn render_brand_wordmark(theme: &Theme) -> Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .debug_selector(|| "portal-nav-brand".to_string())
        .font_family(wings_ui::faces::display())
        .text_size(px(font_size::PORTAL_TYPE_DISPLAY_SM_SIZE))
        .line_height(px(32.0))
        .font_weight(Theme::weight_display())
        .text_color(theme.nav_brand_ink())
        .child(TrackedDisplayText::new(
            RAIL_BRAND_WORDMARK,
            letter_spacing_px::PORTAL_TRACKING_DISPLAY,
        ))
}

fn render_brand_badge(
    collapsed: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let toggle_handler = on_action.clone();
    let (brand_hover, ring) = (theme.brand_hover(), theme.text_on_brand());
    let brand_pressed = theme.brand_pressed();
    let tip_label = if collapsed {
        strings::TITLEBAR_SHOW_SIDEBAR
    } else {
        strings::TITLEBAR_HIDE_SIDEBAR
    };
    let tip_theme = *theme;

    div()
        .id("portal-brand-tile")
        .debug_selector(|| "portal-brand-tile".to_string())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(px(BRAND_BADGE_WIDTH))
        .h(px(BRAND_BADGE_HEIGHT))
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_CHIP))
        .bg(theme.brand())
        .text_color(theme.text_on_brand())
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(if collapsed {
            copy::EDGE_NAME_FOLDED
        } else {
            copy::BADGE_NAME_UNFOLDED
        })
        .tab_index(0)
        .border_2()
        .border_color(theme.transparent())
        .focus_visible(move |s| s.border_color(ring))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .hover(move |s| s.bg(brand_hover))
        .active(move |s| s.bg(brand_pressed))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            text_tooltip(tip_label, tip_theme, cx)
        })
        .on_click(move |_, window, cx| toggle_handler(ShellAction::ToggleRail, window, cx))
        .child(
            icon_sized(
                BRAND_WING_ICON,
                BRAND_WING_WIDTH,
                BRAND_WING_HEIGHT,
                theme.text_on_brand(),
            )
            .with_transformation(Transformation::rotate(radians(
                BRAND_WING_ROTATE_DEG.to_radians(),
            ))),
        )
}

pub(crate) fn render_brand_header(
    look: RailLook,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Div {
    let (search_handler, search_tip_theme) = (on_action.clone(), *theme);
    let search = look.search_opacity();
    let wordmark = div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(look.place_label(render_brand_wordmark(theme)));
    let below = if look.folded() {
        RAIL_HEADER_MB_COLLAPSED
    } else {
        8.0
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .h(px(RAIL_ROW_HEIGHT_EXPANDED))
        .mb(px(below))
        .pl(px(look.between(18.0, 6.0)))
        .gap(px(look.between(0.0, 8.0)))
        .child(render_brand_badge(look.folded(), theme, on_action))
        .when(!look.folded(), |el| el.child(wordmark))
        .when(search > 0.0, |el| {
            el.child(
                icon_button("portal-nav-search", Icon::Search, 16.0, 28.0, theme)
                    .debug_selector(|| "portal-nav-search".to_string())
                    .w(px(28.0 * search))
                    .overflow_hidden()
                    .opacity(search)
                    .timed_tooltip(TipKind::Default, move |_, cx| {
                        text_tooltip(strings::TITLEBAR_SEARCH, search_tip_theme, cx)
                    })
                    .on_click(move |_, window, cx| {
                        search_handler(ShellAction::OpenCommandPalette, window, cx);
                    }),
            )
        })
}

pub(crate) fn render_alert_pip(color: gpui::Hsla, theme: &Theme) -> Div {
    // `portal-shell.css:584-604`: 6px dot at `top: -2px; right: -4px` with an
    // outward `2px` canvas halo (`box-shadow: 0 0 0 2px`).
    let outer = RAIL_ALERT_DOT_SIZE + 2.0 * RAIL_ALERT_DOT_RING;
    div()
        // wings:allow-absolute: 6px alert pip + 2px canvas halo pinned to top-right of nav icon box
        .absolute()
        .top(px(RAIL_ALERT_DOT_TOP - RAIL_ALERT_DOT_RING))
        .right(px(RAIL_ALERT_DOT_RIGHT - RAIL_ALERT_DOT_RING))
        .size(px(outer))
        .rounded_full()
        .bg(theme.canvas())
        .flex()
        .items_center()
        .justify_center()
        .child(status_dot(RAIL_ALERT_DOT_SIZE, color))
}

pub(crate) fn nav_tooltip_surface(label: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .py(px(spacing::PORTAL_SPACE_TIGHT))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_LABEL_LINE))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .whitespace_nowrap()
        .child(label.into())
}

struct NavTooltip {
    label: SharedString,
    theme: Theme,
}

impl Render for NavTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        nav_tooltip_surface(self.label.clone(), &self.theme)
    }
}

pub(crate) fn text_tooltip(label: impl Into<SharedString>, theme: Theme, cx: &mut App) -> AnyView {
    let label = label.into();
    cx.new(|_| NavTooltip { label, theme }).into()
}

/// Builds what the rail draws for `item`.
pub(crate) fn item_row(item: &NavRailItem, state: &ShellState) -> RailRow {
    use NavDestination as D;
    // Picking the open Chats folds its list, as the hint says; main keeps no other panel.
    let folds_list = item.destination == D::Chats && item.active;
    let text = match (&item.note, folds_list) {
        (_, true) if state.sidebar_open => strings::SIMPLIFIED_AGENTS_HIDE_CHATS.into(),
        (_, true) => strings::SIMPLIFIED_AGENTS_SHOW_CHATS.into(),
        (Some(note), _) if item.destination == D::Updates => SharedString::from(note.clone()),
        (Some(note), _) => format!("{} · {note}", item.label).into(),
        (None, _) => item.label.into(),
    };
    let shortcut = match item.destination {
        D::Chats if folds_list => Some("view.toggleSidebar"),
        D::Market => Some("nav.capabilities"),
        D::Connections => Some("nav.messaging"),
        D::Library => Some("nav.artifacts"),
        D::Routines => Some("nav.cron"),
        D::Settings => Some("nav.settings"),
        _ => None,
    };
    RailRow {
        selector: format!("portal-nav-item-{}", item.destination.id()),
        label: item.label.into(),
        tip: RailTip {
            text,
            shortcut,
            // The row has no room to name the machine an update waits on.
            always: item.destination == D::Updates && item.note.is_some(),
        },
        icon: item.icon,
        spinning: item.destination == D::Updates
            && state.update_phase == Some(UpdatePhase::Installing),
        active: item.active,
        alert: item.alert_dot,
        news: item.news_dot,
        count: (item.unread_count > 0).then(|| item.unread_count.to_string().into()),
        action: if folds_list {
            ShellAction::ToggleSidebar
        } else {
            ShellAction::SelectNav(item.destination)
        },
    }
}

/// Renders the Portal global left navigation rail.
pub fn render_nav_rail(state: &ShellState, theme: &Theme, on_action: &ShellActionHandler) -> Div {
    let width = state.rail_width();
    let progress = rail_progress(width);
    let narrowing = state
        .rail
        .drag
        .map_or(state.rail_collapsed, |d| d.narrowing);
    let rows = rail_rows(state);
    let fade = (state.rail.folds > 0 && state.rail.drag.is_none()).then_some(state.rail.folds);
    let (theme_now, handler) = (*theme, on_action.clone());
    let look = move |metrics| {
        let mut look = RailLook::new(progress, metrics, narrowing);
        look.fade = fade;
        look
    };
    let body = if progress < 1.0 {
        crate::overlays::lazy_in_viewport(move |vp, _| {
            let look = look(collapsed_rail_metrics(design(vp.height)));
            rail_body(rows, look, &theme_now, &handler).into_any_element()
        })
    } else {
        let look = look((RAIL_TILE_SIZE, spacing::PORTAL_RAIL_GAP));
        rail_body(rows, look, theme, on_action).into_any_element()
    };
    let top_band = drag_region()
        .flex_none()
        .w_full()
        .h(px(rail_top_inset(state.is_macos)));
    div()
        .debug_selector(|| "portal-nav-rail".to_string())
        .flex_none()
        .w(px(width))
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(theme.canvas_fill())
        .child(top_band)
        .child(body)
}

#[cfg(test)]
#[path = "nav_rail_tests.rs"]
mod tests;
