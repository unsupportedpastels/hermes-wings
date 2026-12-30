//! Root 3-column Portal shell frame composing the left nav rail, optional
//! sidebar, center workspace (`tab_bar` + `main_content`), optional overview
//! right panel, optional bottom status bar, and deferred overlays.

use gpui::{
    AnyElement, Bounds, Div, Hsla, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    Styled, Window, canvas, div, fill, point, prelude::FluentBuilder, size,
};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::scale::{design, device_scale, px};
use wings_ui::window::drag_region;
use wings_ui::{Theme, z_order};

use crate::frame_backdrop as behind;
use crate::model::{
    EmptyPlace, ShellActionHandler, ShellState, clamp_overview_width, clamp_sidebar_width,
};
use crate::narrow::{Side, edge_strips, render_sheet};
use crate::nav_rail::render_nav_rail;
use crate::overlays::{
    render_command_palette_with_input, render_dock_popovers, stop_mouse_down, toast_region_insets,
};
use crate::rail_handle::rail_edge;
use crate::sash::{self, SashEdge, ToolResize};

#[path = "frame_dock.rs"]
mod dock;
use crate::status_bar::{
    STATUS_BAR_BAND_HEIGHT, render_collapsed_status_bar_toggle, render_status_bar_band_for_state,
};
use crate::tab_bar::{TAB_BAR_HEIGHT, render_tab_bar_beside};
use crate::toast_deck::render_toast_deck;
use crate::window_controls::WINDOW_CONTROLS_HEIGHT;
pub(crate) use dock::Dock;

/// Default width of the docked chat sidebar column (340px / `--sessions-pane-width`).
pub const DEFAULT_SIDEBAR_WIDTH: f32 = spacing::SESSIONS_PANE_WIDTH;
/// Default width of the docked right-hand overview column (380px / `--portal-tool-panel-width`).
pub const DEFAULT_OVERVIEW_WIDTH: f32 = spacing::PORTAL_TOOL_PANEL_WIDTH;
/// Minimum width of an optional docked right pane (such as the preview drawer, `22rem`).
pub const MIN_RIGHT_PANE_WIDTH: f32 = 352.0;
/// Default width of an optional docked right pane when no explicit width is given.
pub const DEFAULT_RIGHT_PANE_WIDTH: f32 = 440.0;
/// Maximum width of an optional docked right pane in logical pixels.
pub const MAX_RIGHT_PANE_WIDTH: f32 = 960.0;
/// Minimum chat-stage height (`34rem` / `544px`, `stage.css:65`) to vertically center landing.
pub const LANDING_CENTER_MIN_HEIGHT: f32 = 544.0;
/// Vertical landing offset padding (`2 * 15px = 30px`, centering at `50% - 15px`, `stage.css:69`).
pub const LANDING_CENTER_BOTTOM_PAD: f32 = 30.0;
/// Height of the continuous top window-drag strip spanning the 6px canvas inset plus the
/// workspace frame's 1px top hairline (`28e866ada7` `portal-shell.css:115-123`).
pub const TOP_DRAG_STRIP_HEIGHT: f32 = spacing::PORTAL_WORKSPACE_INSET_TOP + 1.0;
const TOP_DRAG_STRIP_PRIORITY: usize = 1;
/// Minimum width reserved for `portal-center-slot` when docked panes are open (240px).
pub const MIN_CENTER_WIDTH: f32 = 240.0;
const FRAME_HORIZONTAL_CHROME: f32 = spacing::PORTAL_WORKSPACE_INSET_END + 2.0;

/// Inputs describing docked rail/pane presence and target widths for viewport budgeting.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneBudget {
    pub(crate) rail_w: f32,
    pub(crate) has_sidebar: bool,
    pub(crate) sidebar_w: f32,
    pub(crate) has_overview: bool,
    pub(crate) overview_w: f32,
}

/// Clamps a docked right-pane width to `[MIN_RIGHT_PANE_WIDTH, MAX_RIGHT_PANE_WIDTH]`,
/// returning [`DEFAULT_RIGHT_PANE_WIDTH`] for `NaN` or infinity.
pub fn clamp_right_pane_width(width_px: f32) -> f32 {
    if width_px.is_finite() {
        width_px.clamp(MIN_RIGHT_PANE_WIDTH, MAX_RIGHT_PANE_WIDTH)
    } else {
        DEFAULT_RIGHT_PANE_WIDTH
    }
}

fn fit_pane_widths(viewport_w: f32, rail_w: f32, sw: f32, ow: f32) -> (f32, f32) {
    if !viewport_w.is_finite() || viewport_w <= 0.0 {
        return (sw, ow);
    }
    let avail = viewport_w - rail_w - FRAME_HORIZONTAL_CHROME;
    let budget = (avail - MIN_CENTER_WIDTH).max(0.0);
    let total = sw + ow;
    if total <= budget || total <= 0.0 {
        return (sw, ow);
    }
    if sw > 0.0 && ow > 0.0 {
        let eff_sw = (sw * (budget / total)).floor();
        (eff_sw, (budget - eff_sw).floor().max(0.0))
    } else if sw > 0.0 {
        (budget.floor(), 0.0)
    } else {
        (0.0, budget.floor())
    }
}

fn budgeted_slot_widths(viewport_w: f32, panes: PaneBudget, right_is_custom: bool) -> (f32, f32) {
    let sw = if panes.has_sidebar {
        clamp_sidebar_width(panes.sidebar_w)
    } else {
        0.0
    };
    let ow = if panes.has_overview {
        if right_is_custom {
            clamp_right_pane_width(panes.overview_w)
        } else {
            clamp_overview_width(panes.overview_w)
        }
    } else {
        0.0
    };
    fit_pane_widths(viewport_w, panes.rail_w, sw, ow)
}

/// Resolves `(sidebar_w, overview_w)` within `viewport_w`, shrinking docked panes
/// proportionally only when the remaining center column would fall below [`MIN_CENTER_WIDTH`].
pub(crate) fn budgeted_pane_widths(viewport_w: f32, panes: PaneBudget) -> (f32, f32) {
    budgeted_slot_widths(viewport_w, panes, false)
}

fn build_top_drag_strip() -> Div {
    drag_region()
        .debug_selector(|| "portal-top-drag-strip".to_owned())
        .w_full()
        .h(px(TOP_DRAG_STRIP_HEIGHT))
}

/// Returns vertical chrome height consumed outside `portal-main-content` (top/bottom insets,
/// 1px workspace frame hairlines, optional tab bar, and optional status bar).
pub fn stage_chrome_height(state: &ShellState) -> f32 {
    let tab_bar = if should_show_tab_bar(state) {
        TAB_BAR_HEIGHT
    } else {
        0.0
    };
    if !state.rail_docks() {
        return state.frame_top() + tab_bar;
    }
    let bottom = if state.status_bar_shown() {
        STATUS_BAR_BAND_HEIGHT
    } else {
        spacing::PORTAL_WORKSPACE_INSET_BOTTOM
    };
    spacing::PORTAL_WORKSPACE_INSET_TOP + 2.0 + tab_bar + bottom
}

/// Returns `true` when the viewport leaves at least [`LANDING_CENTER_MIN_HEIGHT`] for centering.
pub fn can_center_landing(viewport_height: f32, state: &ShellState) -> bool {
    viewport_height - stage_chrome_height(state) >= LANDING_CENTER_MIN_HEIGHT
}

/// Renders the vertically centered landing stage (`stage.css:65`) pairing `greeting` and `composer`,
/// clearing any standalone vertical-centering refinement on `greeting` so both share one dock column.
pub fn render_landing_stage(mut greeting: Div, composer: impl IntoElement, stage_bg: Hsla) -> Div {
    let s = greeting.style();
    (s.flex_grow, s.flex_shrink, s.flex_basis) = (None, None, None);
    (s.min_size.height, s.padding.bottom, s.justify_content) = (None, None, None);
    let mut el = div()
        .debug_selector(|| "portal-chat-stage".to_owned())
        .size_full();
    el = el.flex().flex_col().items_center();
    el = el.justify_center().min_h_0().bg(stage_bg);
    el = el
        .px(px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER))
        .pb(px(LANDING_CENTER_BOTTOM_PAD));
    let mut col = div()
        .w_full()
        .min_w_0()
        .max_w(px(spacing::PORTAL_COLUMN_LANDING));
    col = col.flex().flex_col().gap(px(spacing::PORTAL_PAGE_RHYTHM));
    el.child(col.child(greeting).child(composer))
}

/// Returns `theme.stage_landing()` when `landing` is `true`, otherwise `theme.stage()`. Over a
/// backdrop the frame paints the stage itself, so what lies on it has no fill.
pub fn center_slot_background(landing: bool, theme: &Theme) -> Hsla {
    if theme.has_backdrop() {
        theme.stage_fill()
    } else if landing {
        theme.stage_landing()
    } else {
        theme.stage()
    }
}

/// Returns `true` when the center chat tab bar should render.
///
/// Desktop `519585b` mounts secondary routes as full-page overlays over the
/// workspace frame without the chat tab bar (`portal-shell.css:171-211`).
pub(crate) fn should_show_tab_bar(state: &ShellState) -> bool {
    state.show_tab_bar && state.active_nav.is_native()
}

/// Pre-blends the 1px workspace frame perimeter border over `theme.canvas()` so GPUI `fs_quad`
/// matches CSS (`portal-shell.css:165-169`) without exposing the unmasked outer drop shadow.
pub(crate) fn workspace_frame_border(theme: &Theme) -> Hsla {
    theme.canvas().blend(theme.border_hairline())
}

/// Returns `(offset_x_px, width_px, color)` for the 1px trailing pane sash hairline
/// (`tree-split.tsx:1138`, `portal-shell.css:1647-1650`): 2px at half alpha `< 1.5x`, else 1px.
pub(crate) fn pane_sash_geometry(divider: Hsla, scale_factor: f32) -> (f32, f32, Hsla) {
    if scale_factor < 1.5 {
        (0.0, 2.0, divider.opacity(0.5))
    } else {
        (0.5, 1.0, divider)
    }
}

fn render_pane_sash(divider: Hsla) -> Div {
    let hairline = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (offset_x, width, color) = pane_sash_geometry(divider, device_scale(window));
            let rect = Bounds::new(
                point(bounds.origin.x + px(offset_x), bounds.origin.y),
                size(px(width), bounds.size.height),
            );
            window.paint_quad(fill(rect, color));
        },
    )
    .w_0()
    .h_full();
    // wings:allow-absolute: zero-width trailing pane sash hairline matching tree-split.tsx:1138
    let mut d = div().absolute().top_0().bottom_0().left_0();
    d = d.flex().w(px(sash::SASH_HIT_WIDTH_PX)).child(hairline);
    d
}

fn sash_width_for_slot(
    edge: SashEdge,
    viewport_w: f32,
    panes: PaneBudget,
    right_is_custom: bool,
) -> f32 {
    let (sw, ow) = budgeted_slot_widths(viewport_w, panes, right_is_custom);
    match edge {
        SashEdge::Sidebar => sw,
        SashEdge::Overview => ow,
    }
}

#[cfg(test)]
pub(crate) fn sash_width_for_viewport(edge: SashEdge, viewport_w: f32, panes: PaneBudget) -> f32 {
    sash_width_for_slot(edge, viewport_w, panes, false)
}

fn toast_insets_for_slot(
    viewport_w: f32,
    open: bool,
    floor: Option<f32>,
    panes: PaneBudget,
    right_is_custom: bool,
) -> (f32, f32) {
    let (_, ow) = budgeted_slot_widths(viewport_w, panes, right_is_custom);
    toast_region_insets(open, panes.has_overview, ow, floor)
}

#[cfg(test)]
pub(crate) fn toast_insets_for_viewport(
    viewport_w: f32,
    open: bool,
    floor: Option<f32>,
    panes: PaneBudget,
) -> (f32, f32) {
    toast_insets_for_slot(viewport_w, open, floor, panes, false)
}

fn pane_resize_sash_for_slot(
    edge: SashEdge,
    panes: PaneBudget,
    right_is_custom: bool,
    state: &ShellState,
    has_slot: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<sash::Handle> {
    let open = match edge {
        SashEdge::Sidebar => state.docks(Side::Left),
        SashEdge::Overview => state.overview_open && state.docks(Side::Right),
    };
    (state.active_nav.is_native() && open && has_slot).then(|| {
        let flipped = state.mirrored_dock();
        sash::dock_handle(edge, flipped, *theme, on_action.clone(), move |vw| {
            sash_width_for_slot(edge, vw, panes, right_is_custom)
        })
    })
}

#[cfg(test)]
fn pane_resize_sash(
    edge: SashEdge,
    panes: PaneBudget,
    state: &ShellState,
    has_slot: bool,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<AnyElement> {
    pane_resize_sash_for_slot(edge, panes, false, state, has_slot, theme, on_action)
        .map(IntoElement::into_any_element)
}

fn render_sidebar_slot(slot: AnyElement, width_px: f32) -> Div {
    side_slot("portal-sidebar-slot", slot, width_px)
}

fn side_slot(selector: &'static str, slot: AnyElement, width_px: f32) -> Div {
    div()
        .debug_selector(move || selector.to_string())
        .relative()
        .flex_none()
        .w(px(width_px))
        .h_full()
        .overflow_hidden()
        .child(slot)
}

fn render_right_slot(
    selector: &'static str,
    slot: AnyElement,
    width_px: f32,
    divider: Hsla,
    resize_sash: Option<AnyElement>,
) -> Div {
    side_slot(selector, slot, width_px).child(render_pane_sash(divider).children(resize_sash))
}

fn render_overview_slot(
    slot: AnyElement,
    width_px: f32,
    divider: Hsla,
    resize_sash: Option<AnyElement>,
) -> Div {
    render_right_slot("portal-overview-slot", slot, width_px, divider, resize_sash)
}

fn render_right_pane_slot(slot: AnyElement, width_px: f32, divider: Hsla) -> Div {
    render_right_slot("portal-right-pane-slot", slot, width_px, divider, None)
}

/// Draggable strip the window buttons sit over.
fn window_controls_band() -> Div {
    drag_region()
        .debug_selector(|| "window-controls-band".to_owned())
        .flex_none()
        .w_full()
        .h(px(WINDOW_CONTROLS_HEIGHT))
}

/// Starts a right pane below the window buttons, which cover its corner.
fn below_window_controls(slot: AnyElement, state: &ShellState) -> AnyElement {
    if !state.window_controls {
        return slot;
    }
    let body = div().flex_1().min_h_0().w_full().child(slot);
    let pane = div().size_full().flex().flex_col();
    pane.child(window_controls_band())
        .child(body)
        .into_any_element()
}

enum ActiveRightSlot {
    None,
    RightPane(AnyElement, f32),
    Overview(AnyElement, f32),
}

/// Builder composing the Portal shell around caller-supplied pane slots.
pub struct ShellFrame {
    sidebar: Option<AnyElement>,
    sidebar_width: Option<f32>,
    overview: Option<AnyElement>,
    overview_width: Option<f32>,
    right_pane: Option<AnyElement>,
    right_pane_width: Option<f32>,
    tool_resize: Option<ToolResize>,
    status_bar: Option<AnyElement>,
    landing: bool,
    toast_floor_height: Option<f32>,
    toasts_hidden: bool,
    group_headers: bool,
    command_input: Option<AnyElement>,
    tab_list_input: Option<AnyElement>,
    mask_corners: wings_ui::backdrop::corners::CornerSet,
}

impl Default for ShellFrame {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellFrame {
    /// Creates an empty shell frame using pane widths from [`ShellState`] unless overridden.
    pub fn new() -> Self {
        Self {
            sidebar: None,
            sidebar_width: None,
            overview: None,
            overview_width: None,
            right_pane: None,
            right_pane_width: None,
            tool_resize: None,
            status_bar: None,
            landing: false,
            toast_floor_height: None,
            toasts_hidden: false,
            group_headers: false,
            command_input: None,
            tab_list_input: None,
            mask_corners: wings_ui::backdrop::corners::CornerSet::NONE,
        }
    }

    /// Each chat group supplies its own strip, but the window still owns
    /// tab menus and their dismiss backdrops.
    pub fn with_group_headers(mut self) -> Self {
        self.group_headers = true;
        self
    }

    /// Repaints the selected outer corner spandrels of `portal-workspace-frame` after its
    /// children and before its 1pt border so embedded native views cannot erase them.
    pub fn mask_frame_corners(mut self, corners: wings_ui::backdrop::corners::CornerSet) -> Self {
        self.mask_corners = self.mask_corners.union(corners);
        self
    }

    /// Supplies the editable search input mounted inside the open command palette.
    pub fn command_palette_input(mut self, element: impl IntoElement) -> Self {
        self.command_input = Some(element.into_any_element());
        self
    }

    /// Supplies the editable search input mounted inside the open "All tabs" dropdown.
    pub fn tab_list_input(mut self, element: impl IntoElement) -> Self {
        self.tab_list_input = Some(element.into_any_element());
        self
    }

    /// Draws no toasts.
    pub fn without_toasts(mut self) -> Self {
        self.toasts_hidden = true;
        self
    }

    /// Sets the bottom anchor height (e.g. docked composer top or sheet footer, `portal-shell.css:1673`).
    pub fn toast_floor_height(mut self, height_px: f32) -> Self {
        self.toast_floor_height = Some(height_px);
        self
    }

    /// Paints `portal-center-slot` with [`Theme::stage_landing`] when `true` (default `false`).
    pub fn landing(mut self, is_landing: bool) -> Self {
        self.landing = is_landing;
        self
    }

    /// Supplies a pre-built (for example cached) status-bar chip band rendered when shown.
    pub fn status_bar(mut self, element: impl IntoElement) -> Self {
        self.status_bar = Some(element.into_any_element());
        self
    }

    /// Attaches an optional left sidebar slot rendered when `state.sidebar_open` on native routes.
    pub fn sidebar(mut self, element: impl IntoElement) -> Self {
        self.sidebar = Some(element.into_any_element());
        self
    }

    /// Overrides the docked sidebar slot width in logical pixels (clamped to valid bounds).
    pub fn sidebar_width(mut self, width_px: f32) -> Self {
        self.sidebar_width = Some(width_px);
        self
    }

    /// Attaches an optional right overview slot rendered when `state.overview_open` on native routes.
    pub fn overview(mut self, element: impl IntoElement) -> Self {
        self.overview = Some(element.into_any_element());
        self
    }

    /// Overrides the docked overview slot width in logical pixels (clamped to valid bounds).
    pub fn overview_width(mut self, width_px: f32) -> Self {
        self.overview_width = Some(width_px);
        self
    }

    /// Attaches an optional docked right pane (for example the in-app preview drawer)
    /// rendered on native routes, mutually exclusive with [`Self::overview`].
    ///
    /// When present, the right pane replaces any attached overview slot even when
    /// `state.overview_open` is `false`. Passing `None` for `width_px` selects
    /// [`DEFAULT_RIGHT_PANE_WIDTH`]; explicit widths are clamped via
    /// [`clamp_right_pane_width`] (`>= MIN_RIGHT_PANE_WIDTH`).
    pub fn right_pane(mut self, element: impl IntoElement, width_px: Option<f32>) -> Self {
        self.right_pane = Some(element.into_any_element());
        self.right_pane_width = width_px;
        self
    }

    /// Attach the tabbed tool panel's own width/reset sink. Standalone viewers
    /// still have a divider but do not acquire a tool or Overview resize target.
    pub fn tool_resize(mut self, resize: impl Fn(Option<f32>, &mut gpui::App) + 'static) -> Self {
        self.tool_resize = Some(std::rc::Rc::new(resize));
        self
    }

    fn resolved_pane_widths(&self, state: &ShellState) -> (f32, f32) {
        (
            clamp_sidebar_width(self.sidebar_width.unwrap_or(state.sidebar_width)),
            clamp_overview_width(self.overview_width.unwrap_or(state.overview_width)),
        )
    }

    fn resolved_right_pane_width(&self) -> f32 {
        clamp_right_pane_width(self.right_pane_width.unwrap_or(DEFAULT_RIGHT_PANE_WIDTH))
    }

    fn take_right_slot(&mut self, state: &ShellState) -> ActiveRightSlot {
        let overview = self.overview.take();
        let right_pane = self.right_pane.take();
        if !state.shows(Side::Right) {
            return ActiveRightSlot::None;
        }
        if let Some(el) = right_pane {
            ActiveRightSlot::RightPane(el, self.resolved_right_pane_width())
        } else if state.overview_open
            && let Some(el) = overview
        {
            let (_, overview_width) = self.resolved_pane_widths(state);
            ActiveRightSlot::Overview(el, overview_width)
        } else {
            ActiveRightSlot::None
        }
    }

    /// Builds the full-viewport Portal shell root element.
    pub fn build(
        mut self,
        state: &ShellState,
        main_content: impl IntoElement,
        theme: &Theme,
        on_action: &ShellActionHandler,
    ) -> Div {
        let is_native = state.active_nav.is_native();
        let (sidebar_width, _) = self.resolved_pane_widths(state);
        let sidebar_slot = self.sidebar.take().filter(|_| state.shows(Side::Left));
        let right_slot = self.take_right_slot(state);
        // A sheet's panel leaves the row, and everything below is laid out without it.
        let over = state.sheet_over();
        let (sidebar_slot, left_sheet) = match over {
            Some(Side::Left) => (None, sidebar_slot.map(|el| (el, sidebar_width))),
            _ => (sidebar_slot, None),
        };
        let overview_sheet = matches!(right_slot, ActiveRightSlot::Overview(..));
        let (right_slot, right_sheet) = match (over, right_slot) {
            (
                Some(Side::Right),
                ActiveRightSlot::RightPane(el, w) | ActiveRightSlot::Overview(el, w),
            ) => (ActiveRightSlot::None, Some((el, w))),
            (_, slot) => (slot, None),
        };
        let sheet = left_sheet.or(right_sheet).zip(over);
        let sheet = sheet.map(|((panel, width), side)| {
            let panel = if side == Side::Left {
                let list = div().size_full().child(panel);
                crate::empty_menu::opens(list, EmptyPlace::ChatList, on_action).into_any_element()
            } else {
                panel
            };
            render_sheet(side, panel, width, overview_sheet, state, theme, on_action)
        });

        let (has_right, right_is_custom, right_width) = match &right_slot {
            ActiveRightSlot::None => (false, false, 0.0),
            ActiveRightSlot::RightPane(_, w) => (true, true, *w),
            ActiveRightSlot::Overview(_, w) => (true, false, *w),
        };
        let has_sidebar = sidebar_slot.is_some();
        let panes = PaneBudget {
            rail_w: state.docked_rail_width(),
            has_sidebar,
            sidebar_w: sidebar_width,
            has_overview: has_right,
            overview_w: right_width,
        };
        let dock = Dock {
            panes,
            custom: right_is_custom,
            flipped: state.mirrored_dock(),
        };
        let (start, end) = dock.columns(sidebar_slot, right_slot, state, on_action);
        let (left_sash, right_sash) = dock.sashes(state, self.tool_resize, theme, on_action);
        let has_end = end.is_some();
        let show_tab_bar = should_show_tab_bar(state);
        let center_bg = center_slot_background(self.landing, theme);
        let mut main = div()
            .debug_selector(|| "portal-main-content".to_string())
            .flex_1();
        main = main
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(main_content);
        if is_native {
            main = crate::empty_menu::opens(main, EmptyPlace::Chat, on_action);
        }
        let mut center = div()
            .debug_selector(|| "portal-center-slot".to_string())
            .relative();
        center = center.flex_1().min_w_0().h_full();
        center = center.flex().flex_col().overflow_hidden();
        // Pages and split headers sit below the window buttons so a narrow trailing pane
        // keeps its strip for tabs instead of losing 138px to the caption cluster.
        let split_band = state.window_controls && self.group_headers && !has_end;
        let page_band = state.window_controls && !show_tab_bar && !has_end;
        center = center.when(page_band || split_band, |el| {
            let mut band = window_controls_band();
            if split_band {
                band = band.border_b_1().border_color(theme.border_divider());
            }
            el.child(band)
        });
        center = center
            .bg(center_bg)
            .when(show_tab_bar && !self.group_headers, |el| {
                // Desktop opens no menu on the strip's own space.
                let strip = render_tab_bar_beside(state, has_end, theme, on_action);
                el.child(strip.on_mouse_down(gpui::MouseButton::Right, stop_mouse_down))
            });
        let (inset_shadows, outer_shadows): (Vec<_>, Vec<_>) =
            theme.shadow_workspace().into_iter().partition(|s| s.inset);
        // Below the rail breakpoint the chat runs to the viewport edges. Only
        // the drag strip remains, not the desktop card's stroke and gutters.
        let framed = state.rail_docks();
        let wc = div()
            .debug_selector(|| "portal-workspace-frame".to_string())
            .size_full()
            .min_h_0()
            .flex()
            .flex_row()
            .overflow_hidden()
            .bg(theme.stage_fill())
            .when(framed, |el| {
                el.rounded(px(radius::PORTAL_RADIUS_FRAME))
                    .border_1()
                    .border_color(workspace_frame_border(theme))
                    .when(!theme.has_backdrop(), |el| el.shadow(outer_shadows))
            });
        let workspace_card = dock::Row {
            dock,
            frame: wc,
            center: center.child(main),
            start,
            end,
            left_sash,
            right_sash,
            theme: *theme,
            landing: self.landing,
            framed,
            is_native,
            mask_corners: self.mask_corners,
        };

        let r = radius::PORTAL_RADIUS_FRAME;
        let e = if framed || state.window_controls {
            spacing::PORTAL_WORKSPACE_INSET_END
        } else {
            0.0
        };
        let t = state.frame_top();
        let workspace_card = if framed {
            behind::card(workspace_card, theme)
        } else {
            workspace_card.into_any_element()
        };
        let workspace_cover = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(workspace_card)
            .when(
                framed && theme.is_dark() && !inset_shadows.is_empty(),
                |el| {
                    let mut hi = div();
                    // wings:allow-absolute: layout-cover::after top highlight overlay (portal-shell.css:148-156)
                    hi = hi.absolute().top_0().left_0().right_0();
                    hi = hi.h(px(r * 2.0)).rounded_tl(px(r));
                    el.child(hi.rounded_tr(px(r)).shadow(inset_shadows))
                },
            );
        let workspace_bottom_pad = if !framed || state.status_bar_shown() {
            0.0
        } else {
            spacing::PORTAL_WORKSPACE_INSET_BOTTOM
        };
        let mut rc = div().flex_1().min_w_0().h_full();
        rc = rc.flex().flex_col().pr(px(e));
        let right_column = rc
            .pb(px(workspace_bottom_pad))
            .child(div().flex_none().w_full().h(px(t)))
            .child(workspace_cover)
            .when(state.status_bar_shown(), |el| {
                let band = self.status_bar.unwrap_or_else(|| {
                    render_status_bar_band_for_state(state, theme, on_action).into_any_element()
                });
                el.child(band)
            });
        let (open_bar, floor) = (state.status_bar_shown(), self.toast_floor_height);
        let mut root = div().debug_selector(|| "portal-shell-frame".to_string());
        root = root.relative().size_full().flex().flex_row();
        root = root.overflow_hidden().font_family(wings_ui::faces::body());
        let (fs, lh) = (
            font_size::PORTAL_TYPE_UI_SIZE,
            line_height_px::PORTAL_SIDEBAR_ROW_LINE,
        );
        root = root.text_size(px(fs)).line_height(px(lh));
        root = root
            .font_weight(Theme::weight_regular())
            .bg(theme.canvas_fill());
        let insets = move |vw| dock.toast_insets(vw, open_bar, floor);
        let toasts = (!self.toasts_hidden)
            .then(|| render_toast_deck(state, insets, theme, on_action))
            .flatten();
        let glass_edge = move |vw| dock.glass_edge(vw, is_native);
        let rail = if state.rail_docks() {
            render_nav_rail(state, theme, on_action)
        } else {
            div().flex_none()
        };
        root.child(behind::window(rail, glass_edge, theme))
            .child(right_column)
            .child(z_order::deferred_layer(
                build_top_drag_strip().absolute().top_0().left_0().right_0(),
                TOP_DRAG_STRIP_PRIORITY,
            ))
            .when(
                !state.status_bar_open && !state.narrow.no_status_bar,
                |el| el.child(render_collapsed_status_bar_toggle(theme, on_action)),
            )
            .children(edge_strips(state, on_action))
            .children(sheet.into_iter().flatten())
            .children(
                (state.rail_docks() && over.is_none()).then(|| rail_edge(state, theme, on_action)),
            )
            .children(render_command_palette_with_input(
                state,
                self.command_input.take(),
                theme,
                on_action,
            ))
            .children(render_dock_popovers(
                state,
                theme,
                on_action,
                Some(dock),
                self.tab_list_input.take(),
                if split_band {
                    WINDOW_CONTROLS_HEIGHT
                } else {
                    0.0
                },
            ))
            .when(state.status_bar_shown(), |el| {
                el.children(crate::context_usage_panel::render_context_usage_panel(
                    state, theme, on_action,
                ))
            })
            .when_some(toasts, |el, stack| el.child(stack))
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tab_bar_narrow_tests.rs"]
mod narrow_tests;
