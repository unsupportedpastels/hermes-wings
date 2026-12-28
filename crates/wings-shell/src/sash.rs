//! Standalone vertical pane-resize sash helper and drag geometry.

use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    App, Deferred, Div, Entity, Hsla, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, RenderOnce, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window,
    accesskit::{Orientation, Role},
    canvas, div,
};
use wings_tokens::generated::{colors, z_index};
use wings_ui::{Theme, z_order};

use crate::model::{
    DEFAULT_OVERVIEW_WIDTH_PX, DEFAULT_SIDEBAR_WIDTH_PX, ShellAction, ShellActionHandler,
    clamp_overview_width, clamp_sidebar_width,
};

/// Interactive horizontal hit-target width for a vertical pane sash (8px on the
/// trailing side of the seam, matching `28e866ada7` `tree-split.tsx:1121`).
pub const SASH_HIT_WIDTH_PX: f32 = 8.0;
/// Hover indicator band width centered on the trailing `1px` seam (`0.25rem` / 4px,
/// matching `28e866ada7` `tree-split.tsx:1146`).
pub const SASH_HOVER_WIDTH_PX: f32 = 4.0;
/// Deferred z-order priority (`--portal-layer-nav-resize: 47`), above panes and below popovers.
pub const SASH_LAYER_PRIORITY: usize = z_index::PORTAL_LAYER_NAV_RESIZE as usize;

/// Docked pane edge controlled by a vertical resize sash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SashEdge {
    /// The sidebar / chat seam.
    Sidebar,
    /// The tools / chat seam.
    Overview,
}

impl SashEdge {
    /// Stable element ID and debug selector for this sash handle.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Sidebar => "portal-sidebar-sash",
            Self::Overview => "portal-overview-sash",
        }
    }

    /// Default pane width in logical pixels restored on double-click.
    pub const fn default_width(self) -> f32 {
        match self {
            Self::Sidebar => DEFAULT_SIDEBAR_WIDTH_PX,
            Self::Overview => DEFAULT_OVERVIEW_WIDTH_PX,
        }
    }

    /// Clamps `width_px` into this edge's bounds, returning default if non-finite.
    pub fn clamp_width(self, width_px: f32) -> f32 {
        match self {
            Self::Sidebar => clamp_sidebar_width(width_px),
            Self::Overview => clamp_overview_width(width_px),
        }
    }

    /// Wraps `width_px` in the matching [`ShellAction`] variant.
    pub const fn resize_action(self, width_px: f32) -> ShellAction {
        match self {
            Self::Sidebar => ShellAction::ResizeSidebar(width_px),
            Self::Overview => ShellAction::ResizeOverview(width_px),
        }
    }
}

/// Active GPUI drag payload capturing the edge, starting width, and anchor x-coordinate.
#[derive(Clone, Copy, Debug)]
pub struct SashDrag {
    pub edge: SashEdge,
    pub start_width: f32,
    start_x: Pixels,
}

/// Computes the next clamped pane width from `start_width` and pointer offset `delta_x`.
///
/// Positive `delta_x` widens [`SashEdge::Sidebar`] and narrows [`SashEdge::Overview`];
/// negative `delta_x` widens [`SashEdge::Overview`]. Non-finite `start_width` returns
/// the edge default; non-finite `delta_x` keeps the clamped `start_width`.
pub fn compute_resized_width(edge: SashEdge, start_width: f32, delta_x: f32) -> f32 {
    if !start_width.is_finite() {
        return edge.default_width();
    }
    let base = edge.clamp_width(start_width);
    if !delta_x.is_finite() {
        return base;
    }
    let signed = match edge {
        SashEdge::Sidebar => delta_x,
        SashEdge::Overview => -delta_x,
    };
    edge.clamp_width(base + signed)
}

/// Returns the default-width resize action on a primary double-click (`click_count == 2`).
pub fn action_for_click(edge: SashEdge, click_count: usize) -> Option<ShellAction> {
    (click_count == 2).then(|| edge.resize_action(edge.default_width()))
}

fn sash_hover_border(theme: &Theme) -> Hsla {
    theme.token_color("ui-sash-hover-border", colors::UI_SASH_HOVER_BORDER)
}

/// Builds the 4px hover indicator centered on `left: 1px` (`[-1, 3]`); transparent at rest so
/// `render_pane_sash` stays the sole seam.
fn build_sash_hairline(group: SharedString, theme: &Theme) -> Div {
    let hover_border = sash_hover_border(theme);
    div()
        .w(px(SASH_HOVER_WIDTH_PX))
        .ml(px(1.0 - SASH_HOVER_WIDTH_PX * 0.5))
        .h_full()
        .bg(theme.transparent())
        .group_hover(group, move |s| s.bg(hover_border))
}

pub(crate) type ToolResize = Rc<dyn Fn(Option<f32>, &mut App)>;

#[derive(Clone)]
enum Target {
    Pane(SashEdge, ShellActionHandler),
    Tools(ToolResize),
}

impl Target {
    fn id(&self) -> &'static str {
        match self {
            Self::Pane(edge, _) => edge.id(),
            Self::Tools(_) => "tool-panel-sash",
        }
    }

    fn edge(&self) -> SashEdge {
        match self {
            Self::Pane(edge, _) => *edge,
            Self::Tools(_) => SashEdge::Overview,
        }
    }

    fn set(&self, width: Option<f32>, w: &mut Window, cx: &mut App) {
        match self {
            Self::Pane(edge, send) => send(
                edge.resize_action(width.unwrap_or_else(|| edge.default_width())),
                w,
                cx,
            ),
            Self::Tools(resize) => resize(width, cx),
        }
    }

    fn moved(&self, width: f32, delta: f32, flipped: bool, w: &mut Window, cx: &mut App) {
        let dx = if flipped { -delta } else { delta };
        let next = match self {
            Self::Pane(edge, _) => compute_resized_width(*edge, width, dx),
            Self::Tools(_) => crate::frame::clamp_right_pane_width(width - dx),
        };
        self.set(Some(next), w, cx);
    }
}

#[derive(IntoElement)]
pub(crate) struct Handle {
    target: Target,
    width: Box<dyn FnOnce(f32) -> f32>,
    flipped: bool,
    theme: Theme,
}

// Key the press by placement, the keyboard stop by owner. Moving across the
// stage cancels the old drag even if another flip returns to the same edge.
// The fixed dock owns these stops even when a pane is hidden. Losing the
// currently focused splitter must not strand dispatch on a retired element.
pub(crate) struct Stops {
    sidebar: gpui::FocusHandle,
    overview: gpui::FocusHandle,
    tools: gpui::FocusHandle,
    _restore: gpui::Subscription,
}

impl Stops {
    pub(crate) fn for_row(w: &mut Window, cx: &mut App) -> Entity<Self> {
        w.use_keyed_state("dock-keyboard-stops", cx, |w, cx| Self {
            sidebar: cx.focus_handle().tab_stop(true),
            overview: cx.focus_handle().tab_stop(true),
            tools: cx.focus_handle().tab_stop(true),
            _restore: cx.on_focus_lost(w, |stops: &mut Self, w, cx| {
                if [&stops.sidebar, &stops.overview, &stops.tools]
                    .into_iter()
                    .any(|f| f.is_focused(w) && !f.is_rendered(w))
                    && let Some(parent) = w.focus_lost_restore_target(cx)
                {
                    w.focus(&parent, cx);
                }
            }),
        })
    }
}

impl RenderOnce for Handle {
    fn render(self, w: &mut Window, cx: &mut App) -> impl IntoElement {
        let stops = Stops::for_row(w, cx);
        self.mount(w, cx, &stops)
    }
}

impl Handle {
    pub(crate) fn mount(
        self,
        w: &mut Window,
        cx: &mut App,
        stops: &Entity<Stops>,
    ) -> impl IntoElement + use<> {
        let Self {
            target,
            width,
            flipped,
            theme,
        } = self;
        let width = width(design(w.viewport_size().width));
        let id = target.id();
        let stops = stops.read(cx);
        let focus = match &target {
            Target::Pane(SashEdge::Sidebar, _) => stops.sidebar.clone(),
            Target::Pane(SashEdge::Overview, _) => stops.overview.clone(),
            Target::Tools(_) => stops.tools.clone(),
        };
        let held = w.use_keyed_state((id, usize::from(flipped)), cx, |w, cx| {
            cx.observe_window_activation(w, |drag: &mut Option<SashDrag>, w, _| {
                if !w.is_window_active() {
                    *drag = None;
                }
            })
            .detach();
            None
        });
        let (press, moving, reset) = (held.clone(), target.clone(), target.clone());
        let listener = canvas(
            |_, _, _| {},
            move |_, _, w, cx| watch(held, moving, flipped, w, cx),
        )
        .size_0();
        let group = SharedString::new_static(id);
        let mut line = build_sash_hairline(group.clone(), &theme);
        if focus.is_focused(w) && w.last_input_was_keyboard() {
            line = line.bg(sash_hover_border(&theme));
        }
        let hover = theme.token_color("ui-sash-hover-background", colors::UI_SASH_HOVER_BACKGROUND);
        let hit = div()
            .id("dock-sash-hit")
            .group(group)
            .debug_selector(move || id.to_owned())
            .size_full()
            .cursor_col_resize()
            .occlude()
            .hover(move |s| s.bg(hover))
            .on_mouse_down(MouseButton::Left, move |event, w, cx| {
                cx.stop_propagation();
                w.prevent_default();
                if event.click_count == 2 {
                    reset.set(None, w, cx);
                } else {
                    press.update(cx, |drag, _| {
                        *drag = Some(SashDrag {
                            edge: reset.edge(),
                            start_width: width,
                            start_x: event.position.x,
                        })
                    });
                }
            })
            .child(line);
        div()
            .id(id)
            .relative()
            .size_full()
            .role(Role::Splitter)
            .aria_label(wings_i18n::generated::strings::ZONES_RESIZE_PANES)
            .aria_orientation(Orientation::Vertical)
            .track_focus(&focus)
            .on_key_down(move |event, w, cx| {
                let m = event.keystroke.modifiers;
                if m.control || m.platform || m.alt || m.function {
                    return;
                }
                let step = if m.shift { 64. } else { 16. };
                let delta = match event.keystroke.key.as_str() {
                    "left" => Some(-step),
                    "right" => Some(step),
                    "home" => Some(-f32::MAX),
                    "end" => Some(f32::MAX),
                    "enter" => None,
                    _ => return,
                };
                cx.stop_propagation();
                w.prevent_default();
                if let Some(dx) = delta {
                    target.moved(width, dx, flipped, w, cx);
                } else {
                    target.set(None, w, cx);
                }
            })
            .child(listener)
            .child(z_order::deferred_layer(
                hit.absolute().top_0().left_0(),
                SASH_LAYER_PRIORITY,
            ))
    }
}

fn watch(
    held: Entity<Option<SashDrag>>,
    target: Target,
    flipped: bool,
    w: &mut Window,
    cx: &mut App,
) {
    if held.read(cx).is_some() {
        w.set_window_cursor_style(gpui::CursorStyle::ResizeColumn);
    }
    let moving = held.clone();
    w.on_mouse_event(move |event: &MouseMoveEvent, phase, w, cx| {
        if phase.capture()
            && let Some(drag) = *moving.read(cx)
        {
            if event.pressed_button == Some(MouseButton::Left) {
                cx.stop_propagation();
                let dx = design(event.position.x - drag.start_x);
                target.moved(drag.start_width, dx, flipped, w, cx);
            } else {
                moving.update(cx, |drag, _| *drag = None);
                w.refresh();
            }
        }
    });
    w.on_mouse_event(move |event: &MouseUpEvent, phase, w, cx| {
        if phase.capture() && event.button == MouseButton::Left && held.read(cx).is_some() {
            held.update(cx, |drag, _| *drag = None);
            cx.stop_propagation();
            w.refresh();
        }
    });
}

pub(crate) fn dock_handle(
    edge: SashEdge,
    flipped: bool,
    theme: Theme,
    handler: ShellActionHandler,
    width: impl FnOnce(f32) -> f32 + 'static,
) -> Handle {
    Handle {
        target: Target::Pane(edge, handler),
        flipped,
        theme,
        width: Box::new(width),
    }
}

pub(crate) fn tool_handle(
    flipped: bool,
    theme: Theme,
    sink: ToolResize,
    width: impl FnOnce(f32) -> f32 + 'static,
) -> Handle {
    Handle {
        target: Target::Tools(sink),
        flipped,
        theme,
        width: Box::new(width),
    }
}

/// Builds the in-flow 8px interactive vertical resize handle.
pub fn pane_sash_handle(
    edge: SashEdge,
    current_width: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    div()
        .id(edge.id())
        .flex_none()
        .w(px(SASH_HIT_WIDTH_PX))
        .h_full()
        .cursor_col_resize()
        .child(dock_handle(
            edge,
            false,
            *theme,
            on_action.clone(),
            move |_| current_width,
        ))
}

/// Wraps [`pane_sash_handle`] as a deferred overlay anchored on a `.relative()` trailing pane's
/// leading edge so it never steals the leading pane's scrollbar (`tree-split.tsx:1117-1121`).
pub fn render_resize_sash(
    edge: SashEdge,
    current_width: f32,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Deferred {
    z_order::deferred_layer(
        pane_sash_handle(edge, current_width, theme, on_action)
            .absolute()
            .top_0()
            .bottom_0()
            .left_0(),
        SASH_LAYER_PRIORITY,
    )
}

#[cfg(test)]
mod tests {
    use super::{SashEdge::*, *};
    use crate::model::{ShellState, noop_action_handler};
    use gpui::{CursorStyle, IntoElement};

    #[test]
    fn sash_geometry_reset_and_builder() {
        let cases = [
            (Sidebar, 340.0, 50.0, 390.0),
            (Sidebar, 340.0, -500.0, 240.0),
            (Sidebar, 340.0, 500.0, 480.0),
            (Overview, 380.0, -45.0, 425.0),
            (Overview, 380.0, 45.0, 335.0),
            (Overview, 380.0, -900.0, 560.0),
            (Overview, 380.0, 900.0, 300.0),
        ];
        for (edge, start, dx, want) in cases {
            assert_eq!(compute_resized_width(edge, start, dx), want);
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(compute_resized_width(Sidebar, 360.0, bad), 360.0);
            assert_eq!(compute_resized_width(Overview, 410.0, bad), 410.0);
            assert_eq!(compute_resized_width(Sidebar, bad, 25.0), 340.0);
            assert_eq!(compute_resized_width(Overview, bad, -25.0), 380.0);
        }
        let mut s = ShellState::default();
        s.set_sidebar_width(420.0);
        s.set_overview_width(500.0);
        assert!(action_for_click(Sidebar, 1).is_none() && action_for_click(Sidebar, 3).is_none());
        s.apply_action(&action_for_click(Sidebar, 2).expect("sidebar reset"));
        assert_eq!((s.sidebar_width, s.overview_width), (340.0, 500.0));
        s.apply_action(&action_for_click(Overview, 2).expect("overview reset"));
        assert_eq!(s.overview_width, 380.0);
        const { assert!(SASH_LAYER_PRIORITY < z_order::POPOVER) };
        let h = noop_action_handler();
        for theme in [Theme::dark(), Theme::light()] {
            for edge in [Sidebar, Overview] {
                let mut el = pane_sash_handle(edge, edge.default_width(), &theme, &h);
                assert_eq!(el.style().size.width, Some(px(SASH_HIT_WIDTH_PX).into()));
                assert_eq!(el.style().mouse_cursor, Some(CursorStyle::ResizeColumn));
                let _ = el.into_any_element();
                let _ = render_resize_sash(edge, 360.0, &theme, &h).into_any_element();
            }
        }
    }

    #[test]
    fn sash_hairline_transparent_at_rest() {
        assert_eq!(SASH_HIT_WIDTH_PX, 8.0);
        assert_eq!(SASH_HOVER_WIDTH_PX, 4.0);
        for theme in [Theme::dark(), Theme::light()] {
            let rest = theme.transparent();
            assert_eq!(rest.a, 0.0);
            let hover_border = sash_hover_border(&theme);
            assert!(hover_border.a > 0.0 && !hover_border.is_transparent());
            for edge in [Sidebar, Overview] {
                let mut hairline = build_sash_hairline(SharedString::new_static(edge.id()), &theme);
                assert_eq!(
                    hairline.style().size.width,
                    Some(px(SASH_HOVER_WIDTH_PX).into())
                );
                assert_eq!(hairline.style().margin.left, Some(px(-1.0).into()));
                assert_eq!(hairline.style().background, Some(rest.into()));
                assert!(
                    hairline
                        .style()
                        .background
                        .as_ref()
                        .and_then(gpui::Fill::color)
                        .is_some_and(|bg| bg.is_transparent())
                );
                let _ = hairline.into_any_element();
            }
        }
    }
}
