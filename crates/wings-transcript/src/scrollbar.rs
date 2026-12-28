//! Overlay vertical scrollbar for GPUI scroll containers (`QA-9`).
//!
//! Renders an `8px` (`spacing::PORTAL_SCROLLBAR_SIZE`) right-edge hit lane with a
//! rounded pill thumb via `window.defer_draw` (zero `.absolute()` calls). Stays at
//! opacity `0.0` at rest and is omitted completely when `max_offset.y <= 0.5`.

use std::cell::RefCell;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    App, AppContext, AvailableSpace, Bounds, ContentMask, Div, DragMoveEvent, Element, ElementId,
    Empty, GlobalElementId, InspectorElementId, InteractiveElement, IntoElement, LayoutId,
    MouseButton, MouseDownEvent, ParentElement, Pixels, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Style, Styled, Window, div, point, size,
};
use wings_tokens::generated::spacing;
use wings_ui::{Theme, z_order};

use crate::timeline_data::{
    ScrollbarGeometry, offset_from_thumb_y, offset_from_track_y, scrollbar_geometry,
};
use crate::view::sticky_prompt::is_valid_viewport;

/// Static GPUI `.group(...)` identifier for the transcript overlay scrollbar lane.
pub const SCROLLBAR_LANE_GROUP: &str = "portal-transcript-scrollbar-lane";
/// Static GPUI element ID for the overlay scrollbar thumb.
const SCROLLBAR_THUMB_ID: &str = "portal-transcript-scrollbar-thumb";
/// Width of the right-edge scrollbar hit lane (`--portal-scrollbar-size`, `8px`).
pub const SCROLLBAR_LANE_WIDTH_PX: f32 = spacing::PORTAL_SCROLLBAR_SIZE;
/// Horizontal inset (px) on each side of the pill thumb inside the hit lane.
pub const SCROLLBAR_THUMB_INSET_X_PX: f32 = 2.0;
/// Thumb opacity when the lane is hovered or scroll-revealed (`styles.css:1713`, `18%`).
pub const SCROLLBAR_THUMB_REVEALED_OPACITY: f32 = 0.18;
/// Thumb opacity while hovered directly or actively dragged (`styles.css:1717`, `40%`).
pub const SCROLLBAR_THUMB_ACTIVE_OPACITY: f32 = 0.40;
/// Deferred draw priority for the overlay scrollbar (above sticky prompt, below popover).
pub const SCROLLBAR_LAYER_PRIORITY: usize = z_order::STAGE_OVERLAY + 1;

#[derive(Clone, Debug, Default, PartialEq)]
struct ScrollbarStateInner {
    hovered: bool,
    thumb_hovered: bool,
    dragging: bool,
    drag_started: bool,
    revealed: bool,
    drag_anchor_y: Option<f32>,
    motion: Option<ThumbMotion>,
}

/// Shared interior-mutable hover, reveal, and drag state for [`render_overlay_scrollbar`].
#[derive(Clone, Debug, Default)]
pub struct ScrollbarState(Rc<RefCell<ScrollbarStateInner>>);

impl PartialEq for ScrollbarState {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0) || *self.0.borrow() == *other.0.borrow()
    }
}

impl ScrollbarState {
    /// Returns `true` when the pointer is over the scrollbar hit lane.
    pub fn is_hovered(&self) -> bool {
        self.0.borrow().hovered
    }

    /// Returns `true` while a thumb pointer drag is in progress.
    pub fn is_dragging(&self) -> bool {
        self.0.borrow().dragging
    }

    /// Returns `true` while an external wheel/touch scroll timer holds the thumb visible.
    pub fn is_revealed(&self) -> bool {
        self.0.borrow().revealed
    }

    /// Returns `true` when the scrollbar thumb should be visibly painted.
    pub fn is_visible(&self) -> bool {
        let s = self.0.borrow();
        s.hovered || s.thumb_hovered || s.dragging || s.revealed
    }

    /// Returns the pointer's vertical offset (px) inside the thumb captured at drag start.
    pub fn drag_anchor_y(&self) -> Option<f32> {
        self.0.borrow().drag_anchor_y
    }

    /// Updates lane hover state; returns `true` when the value changed.
    pub fn set_hovered(&self, hovered: bool) -> bool {
        let mut s = self.0.borrow_mut();
        if s.hovered == hovered {
            return false;
        }
        s.hovered = hovered;
        if !hovered {
            s.thumb_hovered = false;
        }
        true
    }

    /// Updates thumb hover state; returns `true` when the value changed.
    pub fn set_thumb_hovered(&self, hovered: bool) -> bool {
        let mut s = self.0.borrow_mut();
        if s.thumb_hovered == hovered {
            return false;
        }
        s.thumb_hovered = hovered;
        true
    }

    /// Updates external scroll-reveal state; returns `true` when the value changed.
    pub fn set_revealed(&self, revealed: bool) -> bool {
        let mut s = self.0.borrow_mut();
        if s.revealed == revealed {
            return false;
        }
        s.revealed = revealed;
        true
    }

    /// Begins a thumb drag anchored at `anchor_y` pixels below the thumb top.
    pub fn begin_drag(&self, anchor_y: f32) {
        let mut s = self.0.borrow_mut();
        s.dragging = true;
        s.drag_started = false;
        s.motion = None;
        s.drag_anchor_y = anchor_y.is_finite().then_some(anchor_y.max(0.0));
    }

    fn mark_drag_started(&self) {
        let mut s = self.0.borrow_mut();
        // A scope change can reset the press before the first move.
        s.drag_started = s.dragging;
    }

    fn has_started_drag(&self) -> bool {
        let s = self.0.borrow();
        s.dragging && s.drag_started
    }

    /// Ends any active thumb drag; returns `true` when a drag was cleared.
    pub fn end_drag(&self) -> bool {
        let mut s = self.0.borrow_mut();
        let was = s.dragging || s.drag_started || s.drag_anchor_y.is_some();
        s.dragging = false;
        s.drag_started = false;
        s.drag_anchor_y = None;
        s.motion = None;
        was
    }

    /// Resets hover, drag, and reveal flags back to resting defaults.
    pub fn reset(&self) {
        *self.0.borrow_mut() = ScrollbarStateInner::default();
    }

    /// Computes the thumb opacity for the current state (`0.0` at rest).
    pub fn thumb_opacity(&self) -> f32 {
        let s = self.0.borrow();
        if s.dragging || s.thumb_hovered {
            SCROLLBAR_THUMB_ACTIVE_OPACITY
        } else if s.hovered || s.revealed {
            SCROLLBAR_THUMB_REVEALED_OPACITY
        } else {
            0.0
        }
    }

    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone)]
struct ScrollbarDrag {
    state: ScrollbarState,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ThumbMotion {
    origin: f32,
    viewport_h: f32,
    thumb_h: f32,
    last_y: f32,
    offset: f32,
    max: f32,
    pivot: Option<(f32, f32)>,
}

impl ThumbMotion {
    /// A page already in flight can shift the handle to keep the same text on screen.
    /// Re-anchor the drag there, mapping either side of the pointer to the corresponding
    /// end of the track. Replaying the original absolute offset would undo the prepend.
    fn move_to(&mut self, pointer_y: f32, scroll: &ScrollHandle) -> f32 {
        let travel = (self.viewport_h - self.thumb_h).max(0.0);
        let y = (pointer_y - self.origin).clamp(0.0, travel);
        let current = -design(scroll.offset().y);
        let max = design(scroll.max_offset().y);
        if (current - self.offset).abs() > 0.5 || max != self.max {
            self.pivot = Some((self.last_y, current));
        }
        let next = match self.pivot {
            None => offset_from_thumb_y(y, max, self.viewport_h, self.thumb_h),
            Some((at, offset)) if y < at => offset * (y / at),
            Some((at, offset)) if y > at => offset + (max - offset) * ((y - at) / (travel - at)),
            Some((_, offset)) => offset,
        };
        (self.last_y, self.offset, self.max) = (y, next, max);
        next
    }
}

#[derive(Clone, Copy)]
struct LaneMetrics {
    track_top: f32,
    viewport_h: f32,
    max_offset_y: f32,
    geom: ScrollbarGeometry,
}

fn apply_scroll_offset(handle: &ScrollHandle, scroll_top_y: f32) {
    let clamped = if scroll_top_y.is_finite() {
        scroll_top_y.max(0.0)
    } else {
        0.0
    };
    let current_x = handle.offset().x;
    handle.set_offset(point(current_x, px(-clamped)));
}

pub(crate) fn build_scrollbar_thumb(
    state: &ScrollbarState,
    geom: ScrollbarGeometry,
    theme: &Theme,
) -> Stateful<Div> {
    let group = SharedString::new_static(SCROLLBAR_LANE_GROUP);
    let rest_opacity = state.thumb_opacity();
    let lane_hover_opacity = rest_opacity.max(SCROLLBAR_THUMB_REVEALED_OPACITY);
    div()
        .id(SCROLLBAR_THUMB_ID)
        .w_full()
        .mt(px(geom.thumb_y))
        .h(px(geom.thumb_h))
        .rounded_full()
        .bg(theme.scrollbar_thumb())
        .opacity(rest_opacity)
        .cursor_pointer()
        .group_hover(group, move |s| s.opacity(lane_hover_opacity))
        .hover(|s| s.opacity(SCROLLBAR_THUMB_ACTIVE_OPACITY))
}

fn build_scrollbar_lane_with_metrics(
    scroll: &ScrollHandle,
    state: &ScrollbarState,
    metrics: LaneMetrics,
    theme: &Theme,
) -> Stateful<Div> {
    let group = SharedString::new_static(SCROLLBAR_LANE_GROUP);
    let mut thumb = build_scrollbar_thumb(state, metrics.geom, theme);

    let st_hover = state.clone();
    thumb = thumb.on_hover(move |hovered, window, _| {
        if st_hover.set_thumb_hovered(*hovered) {
            window.refresh();
        }
    });

    let st_down = state.clone();
    let offset = -design(scroll.offset().y);
    thumb = thumb.on_mouse_down(
        MouseButton::Left,
        move |event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let local_y = design(event.position.y) - metrics.track_top;
            let anchor = (local_y - metrics.geom.thumb_y).clamp(0.0, metrics.geom.thumb_h);
            st_down.begin_drag(anchor);
            // Capture on press, before a redraw can replace the drag listener.
            st_down.0.borrow_mut().motion = Some(ThumbMotion {
                origin: metrics.track_top + anchor,
                viewport_h: metrics.viewport_h,
                thumb_h: metrics.geom.thumb_h,
                last_y: metrics.geom.thumb_y,
                offset,
                max: metrics.max_offset_y,
                pivot: None,
            });
            window.refresh();
        },
    );

    let st_up = state.clone();
    let st_up_out = state.clone();
    let drag_payload = ScrollbarDrag {
        state: state.clone(),
    };
    thumb = thumb
        .on_drag(drag_payload, |drag, _, _, cx| {
            drag.state.mark_drag_started();
            cx.new(|_| Empty)
        })
        .on_mouse_up(MouseButton::Left, move |_, window, _| {
            if st_up.end_drag() {
                window.refresh();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, _| {
            if st_up_out.end_drag() {
                window.refresh();
            }
        });

    let lane_hover_state = state.clone();
    let lane_down_scroll = scroll.clone();
    let lane_down_state = state.clone();
    let lane_drag_scroll = scroll.clone();
    let lane_drag_state = state.clone();
    let lane_up_state = state.clone();
    let lane_up_out_state = state.clone();

    div()
        .id(SCROLLBAR_LANE_GROUP)
        .group(group)
        .debug_selector(|| "portal-transcript-scrollbar".to_owned())
        .w(px(SCROLLBAR_LANE_WIDTH_PX))
        .h(px(metrics.viewport_h))
        .px(px(SCROLLBAR_THUMB_INSET_X_PX))
        .bg(theme.transparent())
        .on_hover(move |hovered, window, _| {
            if lane_hover_state.set_hovered(*hovered) {
                window.refresh();
            }
        })
        .on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let local_y = design(event.position.y) - metrics.track_top;
                let next = offset_from_track_y(
                    local_y,
                    metrics.max_offset_y,
                    metrics.viewport_h,
                    metrics.geom.thumb_h,
                );
                let _ = lane_down_state.end_drag();
                apply_scroll_offset(&lane_down_scroll, next);
                window.refresh();
            },
        )
        .on_drag_move::<ScrollbarDrag>(move |event: &DragMoveEvent<ScrollbarDrag>, window, cx| {
            let drag = event.drag(cx);
            if !drag.state.ptr_eq(&lane_drag_state) {
                return;
            }
            let Some(motion) = &mut lane_drag_state.0.borrow_mut().motion else {
                return; // The transcript changed owners during the press.
            };
            let next = motion.move_to(design(event.event.position.y), &lane_drag_scroll);
            apply_scroll_offset(&lane_drag_scroll, next);
            window.refresh();
        })
        .on_mouse_up(MouseButton::Left, move |_, window, _| {
            if lane_up_state.end_drag() {
                window.refresh();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, _| {
            if lane_up_out_state.end_drag() {
                window.refresh();
            }
        })
        .child(thumb)
}

#[cfg(test)]
pub(crate) fn build_scrollbar_lane_for_test(
    scroll: &ScrollHandle,
    state: &ScrollbarState,
    viewport_h: f32,
    max_offset_y: f32,
    offset_y: f32,
    theme: &Theme,
) -> Option<Stateful<Div>> {
    let geom = scrollbar_geometry(offset_y, max_offset_y, viewport_h)?;
    Some(build_scrollbar_lane_with_metrics(
        scroll,
        state,
        LaneMetrics {
            track_top: 0.0,
            viewport_h,
            max_offset_y,
            geom,
        },
        theme,
    ))
}

/// Zero-size overlay sentinel that reads `scroll`'s prepainted bounds and overflow and
/// paints the vertical scrollbar along its right edge via `window.defer_draw`.
pub struct OverlayScrollbar {
    scroll: ScrollHandle,
    state: ScrollbarState,
    theme: Theme,
}

impl Element for OverlayScrollbar {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.state.has_started_drag() && !cx.has_active_drag() && self.state.end_drag() {
            window.defer(cx, |window, _| window.refresh());
        }
        let bounds = self.scroll.bounds();
        if !is_valid_viewport(bounds) || design(bounds.size.width) < SCROLLBAR_LANE_WIDTH_PX {
            return;
        }
        let viewport_h = design(bounds.size.height);
        let max_offset_y = design(self.scroll.max_offset().y);
        let offset_y = -design(self.scroll.offset().y);
        let Some(geom) = scrollbar_geometry(offset_y, max_offset_y, viewport_h) else {
            let _ = self.state.end_drag();
            return;
        };
        let metrics = LaneMetrics {
            track_top: design(bounds.origin.y),
            viewport_h,
            max_offset_y,
            geom,
        };
        let mut lane =
            build_scrollbar_lane_with_metrics(&self.scroll, &self.state, metrics, &self.theme)
                .into_any_element();
        lane.layout_as_root(
            size(
                AvailableSpace::Definite(px(SCROLLBAR_LANE_WIDTH_PX)),
                AvailableSpace::Definite(bounds.size.height),
            ),
            window,
            cx,
        );
        let origin = point(
            bounds.right() - px(SCROLLBAR_LANE_WIDTH_PX),
            bounds.origin.y,
        );
        window.defer_draw(
            lane,
            origin,
            SCROLLBAR_LAYER_PRIORITY,
            Some(ContentMask { bounds }),
        );
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// Renders an overlay vertical scrollbar bound to `scroll` and `state`.
///
/// Mount as a sibling immediately after the tracked `.overflow_y_scroll()` element inside
/// a `.relative()` wrapper so `scroll.bounds()` and `scroll.max_offset()` are current.
pub fn render_overlay_scrollbar(
    scroll: &ScrollHandle,
    state: &ScrollbarState,
    theme: &Theme,
) -> OverlayScrollbar {
    OverlayScrollbar {
        scroll: scroll.clone(),
        state: state.clone(),
        theme: *theme,
    }
}
