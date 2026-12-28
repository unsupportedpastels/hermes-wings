//! Windows too narrow for docked side panels (`breakpoints.ts`, `shell-sheet.ts`,
//! `narrow-overlays.tsx`, `portal-shell.css:1765-1905`).
//!
//! Below 1024px the chat takes the whole stage and a side panel slides over it as a sheet; below
//! 640px the rail leaves too and rides the left sheet. Only this file knows which panel is a sheet:
//! everything else asks [`ShellState::shows`] and [`ShellState::docks`], so a stage split into
//! several chats is laid out the same way under a sheet.

use std::time::Duration;
use wings_ui::scale::{design, px};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Deferred, Div, ElementId, InteractiveElement,
    IntoElement, MouseButton, ParentElement, RenderOnce, Stateful, StatefulInteractiveElement,
    Styled, Window, div, ease_out_quint, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::{colors, duration_ms, radius, spacing, z_index};
use wings_ui::{Theme, z_order};

use crate::model::{ShellAction, ShellActionHandler, ShellState};
use crate::nav_rail::render_nav_rail;
use crate::status_chip::reachable;
use crate::tab_bar::TAB_BAR_HEIGHT;

const MEDIUM_PX: f32 = 640.0;
const WIDE_PX: f32 = 1024.0;
/// A window this low, or a compact one, has no status bar (`30rem`).
const SHORT_PX: f32 = 480.0;
/// The strip at a window edge that opens a panel (`w-1.5`).
pub const EDGE_STRIP: f32 = 6.0;
/// The part of the window a left sheet leaves to click (`3.5rem`).
const SCRIM_STRIP: f32 = 56.0;
/// The most of the window a right sheet takes (`85vw`).
const RIGHT_SHARE: f32 = 0.85;
/// How far a left sheet slides in (`portal-sheet-in`).
const SLIDE: f32 = 24.0;

/// The menu button is a full touch target with a 20px glyph.
const MENU_BUTTON_SIZE: f32 = 44.0;
const MENU_BAR_WIDTH: f32 = 15.0;

/// How much room a window has (`WidthClass`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WidthClass {
    Compact,
    Medium,
    #[default]
    Wide,
}

impl WidthClass {
    pub fn of(width: f32) -> Self {
        if width < MEDIUM_PX {
            Self::Compact
        } else if width < WIDE_PX {
            Self::Medium
        } else {
            Self::Wide
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// A side panel opened in a narrow window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sheet {
    pub side: Side,
    /// Opened by a button or shortcut. One opened by the pointer closes when the pointer leaves.
    pub pinned: bool,
}

/// What a narrow window does with its side panels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Narrow {
    pub width: WidthClass,
    pub sheet: Option<Sheet>,
    /// A card in the chat waits for an answer, so nothing may cover the chat.
    pub card_waits: bool,
    /// Whether touching a window edge opens the panel behind it.
    pub edges: bool,
    /// The right side has a panel to show.
    pub right_ready: bool,
    /// Too low or too narrow for the status bar.
    pub no_status_bar: bool,
}

impl Narrow {
    /// Follows the window's size. Panels dock again in a wide window.
    pub fn resize(&mut self, width: f32, height: f32) {
        self.width = WidthClass::of(width);
        self.no_status_bar = self.width == WidthClass::Compact || height <= SHORT_PX;
        if self.width == WidthClass::Wide {
            self.sheet = None;
        }
        self.settle();
    }

    /// Makes way for a card that waits: a panel the pointer opened closes, a pinned one moves
    /// beside the chat, and where there is no room for that it closes as well.
    pub fn set_card_waits(&mut self, waits: bool) {
        self.card_waits = waits;
        self.settle();
    }

    fn settle(&mut self) {
        let room = self.width != WidthClass::Compact;
        if self.card_waits {
            self.sheet = self.sheet.filter(|sheet| sheet.pinned && room);
        }
    }

    pub const fn is_wide(&self) -> bool {
        matches!(self.width, WidthClass::Wide)
    }

    /// Opens `side` until something closes it.
    pub fn pin(&mut self, side: Side) {
        if !self.is_wide() {
            self.sheet = Some(Sheet { side, pinned: true });
            self.settle();
        }
    }

    /// The shortcut and the band's buttons: closes a pinned panel, else opens or pins it.
    pub fn toggle(&mut self, side: Side) {
        if self.sheet == Some(Sheet { side, pinned: true }) {
            self.sheet = None;
        } else {
            self.pin(side);
        }
    }

    /// The pointer touched the window's edge. A pinned panel stays as it is.
    pub fn touch_edge(&mut self, side: Side) {
        if self.edge_opens(side) {
            self.sheet = Some(Sheet {
                side,
                pinned: false,
            });
        }
    }

    pub fn edge_opens(&self, side: Side) -> bool {
        let ready = side == Side::Left || self.right_ready;
        self.edges && ready && !self.is_wide() && !self.card_waits && self.sheet.is_none()
    }

    /// The pointer left the panel.
    pub fn leave(&mut self) {
        self.sheet = self.sheet.filter(|sheet| sheet.pinned);
    }

    fn open_side(&self) -> Option<Side> {
        self.sheet.map(|sheet| sheet.side)
    }
}

impl ShellState {
    /// Returns `true` when the docked sidebar and tool pane swap horizontal sides.
    pub fn mirrored_dock(&self) -> bool {
        self.panes_flipped && self.narrow.is_wide() && self.active_nav.is_native()
    }

    /// Logical contribution side (chat list / tools), independent of dock order.
    pub fn shows(&self, side: Side) -> bool {
        if !self.active_nav.is_native() {
            return false;
        }
        if self.narrow.is_wide() {
            return match side {
                Side::Left => self.sidebar_open,
                Side::Right => true,
            };
        }
        self.narrow.open_side() == Some(side)
    }

    /// Whether the panel on `side` takes room beside the chat instead of lying over it.
    pub fn docks(&self, side: Side) -> bool {
        self.shows(side) && (self.narrow.is_wide() || self.narrow.card_waits)
    }

    /// A sheet lies over the chat.
    pub(crate) fn sheet_over(&self) -> Option<Side> {
        [Side::Left, Side::Right]
            .into_iter()
            .find(|&side| self.shows(side) && !self.docks(side))
    }

    /// The rail has a column of its own. Pages keep it in every window: they have no other way
    /// back to the destinations.
    pub fn rail_docks(&self) -> bool {
        self.narrow.width != WidthClass::Compact || !self.active_nav.is_native()
    }

    /// Width occupied by the docked navigation rail, or `0.0` when hidden/compact.
    pub fn docked_rail_width(&self) -> f32 {
        if self.rail_docks() {
            self.rail_width()
        } else {
            0.0
        }
    }

    /// Where the chat's frame starts. Without the rail it is under the Mac window buttons.
    pub(crate) fn frame_top(&self) -> f32 {
        if self.is_macos && !self.rail_docks() {
            wings_ui::window::MAC_SAFE_TOP
        } else {
            spacing::PORTAL_WORKSPACE_INSET_TOP
        }
    }

    pub fn status_bar_shown(&self) -> bool {
        self.status_bar_open && !self.narrow.no_status_bar
    }

    /// Whether the `context-usage` status-bar item is currently shown in this window.
    pub fn context_usage_shown(&self) -> bool {
        self.status_bar_shown() && !self.hidden_items.contains("context-usage")
    }
}

/// Fades an element in, sliding it from the left if asked. Still when motion is reduced.
#[derive(IntoElement)]
struct SlideIn {
    id: ElementId,
    el: Stateful<Div>,
    slide: bool,
}

impl RenderOnce for SlideIn {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        if cx.reduce_motion() {
            return self.el.into_any_element();
        }
        let time = Duration::from_millis(u64::from(duration_ms::PORTAL_MOTION_SLOW));
        let motion = Animation::new(time).with_easing(ease_out_quint());
        let slide = if self.slide { SLIDE } else { 0.0 };
        self.el
            .with_animation(self.id, motion, move |el, t| {
                el.opacity(t).ml(px(slide * (t - 1.0)))
            })
            .into_any_element()
    }
}

/// A drag is not a tap even if it returns to the press point. Keep the
/// gesture with the mounted scrim so an intervening draw cannot reset it.
#[derive(IntoElement)]
struct Scrim {
    el: Stateful<Div>,
    handler: ShellActionHandler,
}

impl RenderOnce for Scrim {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use std::cell::Cell;
        let press = window.use_state(cx, |_, _| {
            Cell::<Option<gpui::Point<gpui::Pixels>>>::default()
        });
        let (start, moving, leaving, outside) =
            (press.clone(), press.clone(), press.clone(), press.clone());
        let el = self
            .el
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                start.read(cx).set(Some(event.position));
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_move(move |event, _, cx| {
                let press = moving.read(cx);
                if press.get().is_some_and(|p| {
                    let delta = event.position - p;
                    design(delta.x).hypot(design(delta.y)) > 8.0
                }) {
                    press.set(None);
                }
            })
            .on_hover(move |over, _, cx| {
                if !over {
                    leaving.read(cx).set(None);
                }
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                outside.read(cx).set(None)
            })
            .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                if press.read(cx).take().is_some() {
                    window.prevent_default();
                    cx.stop_propagation();
                    (self.handler)(ShellAction::CloseSheet, window, cx);
                }
            });
        SlideIn {
            id: "sheet-scrim-in".into(),
            el,
            slide: false,
        }
    }
}

fn scrim(theme: &Theme, on_action: &ShellActionHandler) -> Deferred {
    let el = div()
        .id("sheet-scrim")
        .debug_selector(|| "sheet-scrim".to_owned())
        .absolute()
        .inset_0()
        .bg(theme.scrim())
        .occlude();
    z_order::deferred_layer(
        Scrim {
            el,
            handler: on_action.clone(),
        },
        z_index::PORTAL_LAYER_SHEET_SCRIM as usize,
    )
}

/// The smallest windows' one way into the rail and the chats, before the tabs (`compact-nav.tsx`).
pub(crate) fn compact_menu_button(
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Stateful<Div>> {
    if state.rail_docks() {
        return None;
    }
    let name = if state.shows(Side::Left) {
        strings::TITLEBAR_HIDE_SIDEBAR
    } else {
        strings::TITLEBAR_SHOW_SIDEBAR
    };
    let (ink, hover) = (theme.text_chrome(), theme.chrome_hover());
    let handler = on_action.clone();
    let bars = (0..3).map(move |_| div().w(px(MENU_BAR_WIDTH)).h(px(1.0)).bg(ink));
    let button = div()
        .id("compact-nav-toggle")
        .debug_selector(|| "compact-nav-toggle".to_owned())
        .flex_none()
        .size(px(MENU_BUTTON_SIZE))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .hover(move |st| st.bg(hover))
        .on_click(move |_, window, cx| handler(ShellAction::ToggleSidebar, window, cx))
        .children(bars);
    Some(reachable(button, name, Some(name.to_owned()), theme))
}

/// Where a sheet's content starts: below the window's own buttons.
fn top_inset(state: &ShellState, side: Side) -> f32 {
    let inset = spacing::PORTAL_WORKSPACE_INSET_TOP;
    match side {
        Side::Left if state.is_macos && !state.rail_docks() => {
            crate::nav_rail::rail_top_inset(true)
        }
        Side::Right if state.window_controls => inset + TAB_BAR_HEIGHT,
        _ => inset,
    }
}

/// Lays `panel` over the chat with the layer that closes it.
pub(crate) fn render_sheet(
    side: Side,
    panel: AnyElement,
    width: f32,
    overview: bool,
    state: &ShellState,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> [Deferred; 2] {
    let leave = on_action.clone();
    let with_rail = side == Side::Left && !state.rail_docks();
    let start = state.docked_rail_width();
    let ground = theme.token_color(
        "portal-sidebar-background",
        colors::PORTAL_SIDEBAR_BACKGROUND,
    );
    let body = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .pt(px(top_inset(state, side)))
        .overflow_hidden()
        .bg(ground)
        .child(panel);
    let line = theme.border_hairline();
    let body = match side {
        Side::Left => body.border_r_1().border_color(line),
        Side::Right => body.border_l_1().border_color(line),
    };
    let rail = with_rail.then(|| {
        let folded = ShellState {
            rail_collapsed: true,
            ..state.clone()
        };
        render_nav_rail(&folded, theme, on_action).bg(theme.canvas())
    });
    let sheet = div()
        .id("side-sheet")
        .debug_selector(|| "side-sheet".to_owned())
        .absolute()
        .top_0()
        .bottom_0()
        .map(|el| match side {
            Side::Left => el.left(px(start)),
            Side::Right => el.right_0(),
        })
        .flex()
        .shadow(theme.shadow_floating())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_hover(move |over, window, cx| {
            if !*over {
                leave(ShellAction::LeaveSheet, window, cx);
            }
        })
        .children(rail)
        .child(body);
    let sheet = SheetWidth {
        side,
        width,
        sheet,
        overview,
    };
    [
        scrim(theme, on_action),
        z_order::deferred_layer(sheet, z_index::PORTAL_LAYER_SHEET as usize),
    ]
}

/// A sheet's width in a window `viewport` wide.
pub(crate) fn sheet_width(side: Side, wanted: f32, viewport: f32) -> f32 {
    match side {
        Side::Left => wanted.min(viewport - SCRIM_STRIP),
        Side::Right => wanted.min(viewport * RIGHT_SHARE),
    }
}

#[derive(IntoElement)]
struct SheetWidth {
    side: Side,
    width: f32,
    sheet: Stateful<Div>,
    overview: bool,
}

impl RenderOnce for SheetWidth {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let viewport = design(window.viewport_size().width);
        let sheet = self.sheet.when(self.overview, |el| {
            // Focus the surface once on mount, not the first button. A redraw
            // must not take the keyboard back from a control inside the sheet.
            let focus = window.use_state(cx, |window, cx| {
                let handle = cx.focus_handle();
                window.focus(&handle, cx);
                handle
            });
            el.track_focus(focus.read(cx))
                .role(gpui::Role::Group)
                .aria_label(strings::REDESIGN_AGENT_SETTINGS_OVERVIEW)
                .tab_group()
        });
        SlideIn {
            id: "side-sheet-in".into(),
            el: sheet.w(px(sheet_width(self.side, self.width, viewport))),
            slide: self.side == Side::Left,
        }
    }
}

/// The strips at the window's edges that open a panel when the pointer touches them.
pub(crate) fn edge_strips(
    state: &ShellState,
    on_action: &ShellActionHandler,
) -> impl Iterator<Item = Deferred> + use<> {
    let native = state.active_nav.is_native();
    let start = state.docked_rail_width();
    let open = [Side::Left, Side::Right].map(|side| native && state.narrow.edge_opens(side));
    let handler = on_action.clone();
    [Side::Left, Side::Right]
        .into_iter()
        .zip(open)
        .filter(|(_, open)| *open)
        .map(move |(side, _)| {
            let handler = handler.clone();
            let name = match side {
                Side::Left => "edge-strip-left",
                Side::Right => "edge-strip-right",
            };
            let strip = div()
                .id(name)
                .debug_selector(move || name.to_owned())
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(EDGE_STRIP))
                .map(|el| match side {
                    Side::Left => el.left(px(start)),
                    Side::Right => el.right_0(),
                })
                .on_mouse_move(move |event, window, cx| {
                    // Only a pointer that moves here asks: not one that rests where the strip
                    // appears, nor one that selects text or carries something.
                    if event.pressed_button.is_none() && !cx.has_active_drag() {
                        handler(ShellAction::TouchEdge(side), window, cx);
                    }
                });
            z_order::deferred_layer(strip, z_order::STAGE_OVERLAY)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn narrow(width: f32) -> Narrow {
        let mut n = Narrow {
            edges: true,
            right_ready: true,
            ..Narrow::default()
        };
        n.resize(width, 900.0);
        n
    }

    fn sheet(side: Side, pinned: bool) -> Option<Sheet> {
        Some(Sheet { side, pinned })
    }

    #[test]
    fn the_layout_changes_at_mains_widths() {
        use WidthClass::{Compact, Medium, Wide};
        let class = [400.0, 639.9, 640.0, 1023.9, 1024.0].map(WidthClass::of);
        assert_eq!(class, [Compact, Compact, Medium, Medium, Wide]);
        let bar = |w, h| {
            let mut n = Narrow::default();
            n.resize(w, h);
            !n.no_status_bar
        };
        let mut mac = ShellState {
            is_macos: true,
            ..ShellState::default()
        };
        let docked = mac.frame_top();
        mac.narrow.resize(420.0, 900.0);
        assert!(mac.frame_top() > docked, "clear of the window buttons");
        assert!(bar(640.0, 481.0) && !bar(639.0, 900.0) && !bar(1400.0, 480.0));
    }

    #[test]
    fn a_shortcut_pins_and_the_pointer_only_visits() {
        let mut n = narrow(900.0);
        n.touch_edge(Side::Left);
        assert_eq!(n.sheet, sheet(Side::Left, false));
        // The shortcut keeps a panel the pointer opened, and closes it the second time.
        n.toggle(Side::Left);
        n.leave();
        assert_eq!(n.sheet, sheet(Side::Left, true));
        n.touch_edge(Side::Right);
        assert_eq!(n.sheet, sheet(Side::Left, true));
        n.toggle(Side::Right);
        assert_eq!(n.sheet, sheet(Side::Right, true));
        n.toggle(Side::Right);
        n.touch_edge(Side::Right);
        n.leave();
        assert_eq!(n.sheet, None);
    }

    #[test]
    fn edges_open_nothing_when_off_wide_empty_or_waiting() {
        let opens = |change: fn(&mut Narrow)| {
            let mut n = narrow(900.0);
            change(&mut n);
            n.touch_edge(Side::Right);
            n.sheet.is_some()
        };
        assert!(opens(|_| {}));
        assert!(!opens(|n| n.edges = false));
        assert!(!opens(|n| n.right_ready = false));
        assert!(!opens(|n| n.set_card_waits(true)));
        assert!(!opens(|n| n.resize(1024.0, 900.0)));
    }

    #[test]
    fn a_waiting_card_is_never_covered() {
        let mut state = ShellState::default();
        for (width, pinned, stays) in [
            (900.0, true, true),
            (900.0, false, false),
            (500.0, true, false),
        ] {
            state.narrow = narrow(width);
            state.narrow.sheet = sheet(Side::Left, pinned);
            assert_eq!(state.sheet_over(), Some(Side::Left));
            state.narrow.set_card_waits(true);
            assert_eq!(state.sheet_over(), None, "{width} {pinned}");
            assert_eq!(state.docks(Side::Left), stays, "{width} {pinned}");
        }
        // Opening one while the card waits does not cover it either.
        state.narrow.toggle(Side::Right);
        assert_eq!(state.sheet_over(), None);
    }

    #[test]
    fn wide_windows_dock_as_before_and_drop_the_sheet() {
        let mut state = ShellState::default();
        assert!(state.docks(Side::Left) && state.docks(Side::Right));
        state.narrow = narrow(900.0);
        assert!(!state.shows(Side::Left) && !state.shows(Side::Right));
        state.narrow.pin(Side::Left);
        state.narrow.resize(1200.0, 900.0);
        assert_eq!(state.narrow.sheet, None);
        assert!(state.docks(Side::Left));
    }

    #[test]
    fn sheets_leave_room_to_click_beside_them() {
        assert_eq!(sheet_width(Side::Left, 340.0, 900.0), 340.0);
        assert_eq!(sheet_width(Side::Left, 480.0, 400.0), 344.0);
        assert_eq!(sheet_width(Side::Right, 700.0, 700.0), 595.0);
    }
}
