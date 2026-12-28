//! Viewport-aware layout and margin clamping helpers for deferred shell overlays.
//!
//! Mirrors `wings_ui::menu`'s crate-private `ViewportMarginClamp` math without
//! nesting a second `Deferred` layer (so round-1 z-order hitbox ordering stays intact).

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, Empty, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Point, Size, Window, point,
};
use wings_ui::scale::{design, px};

type ViewportBuild = Box<dyn FnOnce(Size<Pixels>, Option<Pixels>) -> AnyElement>;

/// Lazily builds a child with the current window viewport/client-inset and/or
/// clamps its prepainted bounds strictly inside `[margin, viewport - margin]`.
pub(super) struct ViewportClamped {
    margin: Option<f32>,
    build: Option<ViewportBuild>,
    child: Option<AnyElement>,
}

impl ViewportClamped {
    /// Builds a child from `(viewport_size, client_inset)` during layout and clamps
    /// its prepainted bounds to at least `margin` (+ `client_inset`) from all edges.
    pub(super) fn new(
        margin: f32,
        build: impl FnOnce(Size<Pixels>, Option<Pixels>) -> AnyElement + 'static,
    ) -> Self {
        Self {
            margin: Some(margin),
            build: Some(Box::new(build)),
            child: None,
        }
    }

    /// Builds a child from `(viewport_size, client_inset)` during layout without
    /// translating its own bounds (used around `anchored()`, which translates itself).
    pub(super) fn lazy(
        build: impl FnOnce(Size<Pixels>, Option<Pixels>) -> AnyElement + 'static,
    ) -> Self {
        Self {
            margin: None,
            build: Some(Box::new(build)),
            child: None,
        }
    }

    /// Wraps an already-built element and clamps its prepainted bounds to `margin`.
    pub(super) fn wrap(margin: f32, content: impl IntoElement) -> Self {
        Self {
            margin: Some(margin),
            build: None,
            child: Some(content.into_any_element()),
        }
    }
}

impl Element for ViewportClamped {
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
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let (vp, inset) = (window.viewport_size(), window.client_inset());
        let child = self.child.get_or_insert_with(|| {
            self.build
                .take()
                .map_or_else(|| Empty.into_any_element(), |f| f(vp, inset))
        });
        (child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let Some(base_margin) = self.margin else {
            child.prepaint(window, cx);
            return;
        };
        let margin = effective_margin(base_margin, window.client_inset());
        let delta = clamp_rect_delta(bounds, window.viewport_size(), margin);
        if let Some(abs) = resolve_clamped_offset(window.element_offset(), bounds.origin, delta) {
            window.with_absolute_element_offset(abs, |w| child.prepaint(w, cx));
        } else {
            window.with_element_offset(delta, |w| child.prepaint(w, cx));
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = self.child.as_mut() {
            child.paint(window, cx);
        }
    }
}

pub(super) fn finite_non_neg_inset(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

pub(super) fn effective_margin(base: f32, client_inset: Option<Pixels>) -> f32 {
    let b = finite_non_neg_inset(base);
    let i = client_inset.map_or(0.0, |v| finite_non_neg_inset(design(v)));
    if (b + i).is_finite() { b + i } else { b }
}

fn clamp_axis(origin: f32, extent: f32, viewport: f32, margin: f32) -> f32 {
    let m = finite_non_neg_inset(margin);
    if !viewport.is_finite() {
        return m;
    }
    let vp = viewport.max(0.0);
    let min = m.min(vp * 0.5);
    if !origin.is_finite() || !extent.is_finite() {
        return min;
    }
    origin.clamp(min, (vp - extent.max(0.0) - min).max(min))
}

fn delta_axis(origin: f32, clamped: f32) -> Pixels {
    if !origin.is_finite() {
        return px(clamped.round());
    }
    let d = clamped - origin;
    px(if d.is_finite() {
        d.round()
    } else if d.is_sign_negative() {
        -f32::MAX
    } else {
        f32::MAX
    })
}

pub(super) fn clamp_rect_delta(
    painted: Bounds<Pixels>,
    viewport: Size<Pixels>,
    margin: f32,
) -> Point<Pixels> {
    let (ox, oy) = (design(painted.origin.x), design(painted.origin.y));
    let cx = clamp_axis(
        ox,
        design(painted.size.width),
        design(viewport.width),
        margin,
    );
    let cy = clamp_axis(
        oy,
        design(painted.size.height),
        design(viewport.height),
        margin,
    );
    point(delta_axis(ox, cx), delta_axis(oy, cy))
}

fn resolve_clamped_offset(
    cur: Point<Pixels>,
    origin: Point<Pixels>,
    delta: Point<Pixels>,
) -> Option<Point<Pixels>> {
    let axis = |c: Pixels, o: Pixels, s: Pixels| {
        let (c, o, s) = (design(c), design(o), design(s));
        if o.is_finite() && c.is_finite() && (c + s).is_finite() {
            (false, px(c + s))
        } else {
            (true, px(s))
        }
    };
    let (rx, nx) = axis(cur.x, origin.x, delta.x);
    let (ry, ny) = axis(cur.y, origin.y, delta.y);
    (rx || ry).then_some(point(nx, ny))
}
