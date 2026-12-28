//! Rounded-corner spandrel masks and post-child paint wrappers for embedded native views.
//!
//! GPUI `0.3.0` clips `overflow_hidden()` to an axis-aligned rectangle and punches each
//! `NativeView` into the Metal layer with an unblended `float4(0.0)` clear across that
//! rectangle, erasing the four outer corner spandrels behind rounded borders. Repainting
//! those spandrels after child native views (and before the frame's 1pt border) with a
//! ring quad whose inner edge sits on the border centerline restores the exact window
//! backdrop without touching the interior of the web view.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Corners, Edges, Element, ElementId,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Point,
    Rgba, Size, Style, Window, point, quad, size,
};

use super::{GlassScope, PlateKey, Plates, over};
use crate::scale::{design, px};
use crate::theme::Theme;

/// Which corners of a rounded container need their outer spandrel repainted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CornerSet(u8);

impl CornerSet {
    pub const NONE: Self = Self(0);
    pub const TOP_LEFT: Self = Self(1 << 0);
    pub const TOP_RIGHT: Self = Self(1 << 1);
    pub const BOTTOM_LEFT: Self = Self(1 << 2);
    pub const BOTTOM_RIGHT: Self = Self(1 << 3);
    pub const BOTTOM: Self = Self((1 << 2) | (1 << 3));
    pub const ALL: Self = Self(0b1111);

    /// Returns `true` when no corner is enabled.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every corner in `other` is enabled.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the union of two corner sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the raw 4-bit mask (`TL=1, TR=2, BL=4, BR=8`).
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// Inner `CALayer.cornerRadius` in logical window points matching a frame of
/// `outer_design_px` (scaled by `interface_scale`) inset by a fixed `border_pt` stroke.
#[must_use]
pub fn inner_corner_radius_pt(
    outer_design_px: f32,
    border_pt: f32,
    interface_scale: f32,
    framed: bool,
) -> f32 {
    if !framed || !outer_design_px.is_finite() || !interface_scale.is_finite() {
        return 0.0;
    }
    let scale = interface_scale.max(0.0);
    let border = if border_pt.is_finite() {
        border_pt.max(0.0)
    } else {
        0.0
    };
    (outer_design_px * scale - border).max(0.0)
}

/// One corner's clip square and outer anchor point inside the rounded container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CornerSlice {
    pub flag: CornerSet,
    pub clip: Bounds<Pixels>,
    pub anchor: Point<Pixels>,
}

/// Ring-quad geometry whose inner SDF equals `-outer_sdf(bounds, mid_radius)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpandrelQuad {
    pub expanded: Bounds<Pixels>,
    pub corner_radii: Corners<Pixels>,
    pub border_widths: Edges<Pixels>,
    pub mid_radius: Pixels,
    pub pad: Pixels,
    pub slices: [CornerSlice; 4],
}

/// Computes the device-pixel-snapped ring-quad geometry for a rounded frame at `bounds`.
///
/// Expanding `bounds` by a `pad` that is an exact device-pixel multiple keeps GPUI's
/// `snap_bounds` and `snap_border_widths` aligned across 1x, 2x, and fractional scales.
/// Setting `mid_radius = clamped_outer - border_width / 2` hides the ring's inner
/// antialiasing ramp beneath the frame's opaque border stroke.
#[must_use]
pub fn spandrel_quad_params(
    bounds: Bounds<Pixels>,
    outer_radius: Pixels,
    border_width: Pixels,
    scale_factor: f32,
) -> Option<SpandrelQuad> {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let raw_r = f32::from(outer_radius);
    if !w.is_finite()
        || !h.is_finite()
        || !raw_r.is_finite()
        || w <= 0.0
        || h <= 0.0
        || raw_r <= 0.0
    {
        return None;
    }
    let clamped = raw_r.min(w * 0.5).min(h * 0.5);
    let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let bw = f32::from(border_width);
    let bw = if bw.is_finite() { bw.max(0.0) } else { 0.0 };
    let pad_val = (clamped * sf).ceil() / sf;
    // Snap the inward half-border inset up to a whole device pixel so `expanded` stays
    // aligned after GPUI's `round()` snapping while keeping the arc center at `clamped`.
    let inset_val = ((bw * 0.5) * sf).ceil() / sf;
    let inset_val = inset_val.min(clamped);
    let mid = (clamped - inset_val).max(0.0);
    let expand_val = (pad_val - inset_val).max(0.0);
    let pad = Pixels::from(pad_val);
    let mid_radius = Pixels::from(mid);
    let expanded = bounds.extend(Edges::all(Pixels::from(expand_val)));
    let corner_radii = Corners::all(pad + mid_radius);
    let border_widths = Edges::all(pad);
    let side = size(pad, pad);
    let slices = [
        CornerSlice {
            flag: CornerSet::TOP_LEFT,
            clip: Bounds::new(bounds.origin, side),
            anchor: bounds.origin,
        },
        CornerSlice {
            flag: CornerSet::TOP_RIGHT,
            clip: Bounds::new(point(bounds.right() - pad, bounds.top()), side),
            anchor: bounds.top_right(),
        },
        CornerSlice {
            flag: CornerSet::BOTTOM_LEFT,
            clip: Bounds::new(point(bounds.left(), bounds.bottom() - pad), side),
            anchor: bounds.bottom_left(),
        },
        CornerSlice {
            flag: CornerSet::BOTTOM_RIGHT,
            clip: Bounds::new(point(bounds.right() - pad, bounds.bottom() - pad), side),
            anchor: bounds.bottom_right(),
        },
    ];
    Some(SpandrelQuad {
        expanded,
        corner_radii,
        border_widths,
        mid_radius,
        pad,
        slices,
    })
}

/// Samples a premultiplied-free BGRA8 image buffer at normalized `(u, v)` over `base`.
#[must_use]
pub(crate) fn sample_bgra(
    bytes: &[u8],
    width: usize,
    height: usize,
    u: f32,
    v: f32,
    base: Hsla,
) -> Hsla {
    if width == 0 || height == 0 || !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
        return base;
    }
    let ix = ((u * width as f32) as usize).min(width - 1);
    let iy = ((v * height as f32) as usize).min(height - 1);
    let Some(off) = iy
        .checked_mul(width)
        .and_then(|row| row.checked_add(ix))
        .and_then(|i| i.checked_mul(4))
    else {
        return base;
    };
    let Some(texel) = bytes.get(off..off + 4) else {
        return base;
    };
    let unit = |c: u8| f32::from(c) / 255.0;
    let top = Hsla::from(Rgba {
        r: unit(texel[2]),
        g: unit(texel[1]),
        b: unit(texel[0]),
        a: unit(texel[3]),
    });
    over(base, top)
}

/// Resolves the window backdrop color at a corner, matching [`super::paint_window`].
#[must_use]
pub fn window_spandrel_color(
    theme: &Theme,
    glass_edge: Pixels,
    corner_center_x: Pixels,
    anchor: Point<Pixels>,
    viewport: Size<Pixels>,
    cx: &App,
) -> Hsla {
    if let Some(glass) = theme.glass() {
        let kept = f32::from(100 - glass.tint.min(100)) / 100.0;
        let tint = theme.canvas().opacity(kept);
        return match glass.scope {
            GlassScope::Window => tint,
            GlassScope::Sidebar => {
                let edge = glass_edge.clamp(px(0.0), viewport.width);
                if corner_center_x < edge {
                    tint
                } else {
                    theme.canvas()
                }
            }
        };
    }
    let base = theme.canvas();
    let Some(key) = PlateKey::of(theme) else {
        return base;
    };
    let Some(image) = cx
        .try_global::<Plates>()
        .and_then(|store| store.plates.get(&key))
        .and_then(|plate| plate.image.as_ref())
    else {
        return base;
    };
    let art = key
        .0
        .placed(design(viewport.width), design(viewport.height));
    let (dx, dy) = (design(anchor.x), design(anchor.y));
    if art.w <= 0.0 || art.h <= 0.0 || dy < art.y || dy >= art.y + art.h {
        return base;
    }
    let u = if art.repeat_x {
        (dx - art.x).rem_euclid(art.w) / art.w
    } else {
        (dx - art.x) / art.w
    };
    let v = (dy - art.y) / art.h;
    let sz = image.size(0);
    let (w, h) = (sz.width.0.max(0) as usize, sz.height.0.max(0) as usize);
    let Some(bytes) = image.as_bytes(0) else {
        return base;
    };
    sample_bgra(bytes, w, h, u, v, base)
}

type PaintAfter = Box<dyn FnOnce(Bounds<Pixels>, &mut Window, &mut App)>;

/// An element with something painted after (on top of) it. Lays out identically to `child`.
pub struct After {
    child: AnyElement,
    paint: Option<PaintAfter>,
}

/// Paints `child`, then `paint` over `child`'s exact laid-out bounds.
pub fn after(
    child: impl IntoElement,
    paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> After {
    After {
        child: child.into_any_element(),
        paint: Some(Box::new(paint)),
    }
}

impl Element for After {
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        if let Some(paint) = self.paint.take() {
            paint(bounds, window, cx);
        }
    }
}

type CornerColorFn = Box<dyn Fn(Pixels, Point<Pixels>, Size<Pixels>, &App) -> Hsla>;

struct BoundsRecorder {
    child: AnyElement,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Element for BoundsRecorder {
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
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.bounds.set(Some(bounds));
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

struct SpandrelPainter {
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    outer_radius: Pixels,
    border_width: Pixels,
    corners: CornerSet,
    color_for: CornerColorFn,
}

impl Element for SpandrelPainter {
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
            flex_shrink: 0.0,
            size: size(px(0.0).into(), px(0.0).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _state: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(frame_bounds) = self.bounds.get() else {
            return;
        };
        let Some(params) = spandrel_quad_params(
            frame_bounds,
            self.outer_radius,
            self.border_width,
            window.scale_factor(),
        ) else {
            return;
        };
        let parent_mask = window.content_mask().bounds;
        let viewport = window.viewport_size();
        for slice in params.slices {
            if !self.corners.contains(slice.flag) {
                continue;
            }
            let clipped = slice.clip.intersect(&parent_mask);
            if clipped.is_empty() {
                continue;
            }
            let color = (self.color_for)(slice.clip.center().x, slice.anchor, viewport, cx);
            if color.is_transparent() {
                continue;
            }
            let mut bg = color;
            bg.a = 0.0;
            window.with_content_mask(Some(ContentMask { bounds: clipped }), |window| {
                window.paint_quad(quad(
                    params.expanded,
                    params.corner_radii,
                    bg,
                    params.border_widths,
                    color,
                    BorderStyle::Solid,
                ));
            });
        }
    }
}

/// Attaches a zero-size spandrel repaint inside `frame` (after its children, before its border).
///
/// `frame` must be a rounded container with `overflow_hidden()` and no flex `gap`. When `corners`
/// is empty or `outer_radius <= 0`, `frame` is returned untouched with zero extra elements.
pub fn wrap_rounded_frame_corners<E: ParentElement + IntoElement>(
    frame: E,
    outer_radius: Pixels,
    border_width: Pixels,
    corners: CornerSet,
    color_for: impl Fn(Pixels, Point<Pixels>, Size<Pixels>, &App) -> Hsla + 'static,
) -> AnyElement {
    if corners.is_empty() || outer_radius <= px(0.0) {
        return frame.into_any_element();
    }
    let bounds = Rc::new(Cell::new(None));
    let painter = SpandrelPainter {
        bounds: Rc::clone(&bounds),
        outer_radius,
        border_width,
        corners,
        color_for: Box::new(color_for),
    };
    BoundsRecorder {
        child: frame.child(painter).into_any_element(),
        bounds,
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop::{Backdrop, Frost, Glass, WindowLook};
    use crate::theme::ThemeMode;

    fn quad_inner_sdf(p: Point<f32>, q: &SpandrelQuad, sf: f32) -> f32 {
        let bx = f32::from(q.expanded.origin.x) * sf;
        let by = f32::from(q.expanded.origin.y) * sf;
        let bw = f32::from(q.expanded.size.width) * sf;
        let bh = f32::from(q.expanded.size.height) * sf;
        let hx = bw * 0.5;
        let hy = bh * 0.5;
        let cx = (p.x * sf - bx - hx).abs() - hx;
        let cy = (p.y * sf - by - hy).abs() - hy;
        let r = f32::from(q.corner_radii.top_left) * sf;
        let pad = f32::from(q.border_widths.left) * sf;
        let ccx = cx + r;
        let ccy = cy + r;
        if ccx <= 0.0 || ccy <= 0.0 {
            -(cx + pad).max(cy + pad)
        } else {
            let outer = (ccx.max(0.0).hypot(ccy.max(0.0))) - r;
            -(outer + pad)
        }
    }

    #[test]
    fn spandrel_quad_covers_corners_and_leaves_interior_and_straight_edges_clear() {
        let bounds = Bounds::new(point(px(240.0), px(52.0)), size(px(1154.0), px(715.0)));
        for sf in [1.0f32, 2.0, 1.5] {
            let q = spandrel_quad_params(bounds, px(15.0), Pixels::from(1.0), sf).unwrap();
            // `pad` is an exact device-pixel multiple so GPUI snapping cannot drift.
            let pad_dev = f32::from(q.pad) * sf;
            assert!((pad_dev - pad_dev.round()).abs() < 1e-4, "sf={sf}");
            // Exact corner pixel inside the 1pt border is fully covered (alpha = 1).
            for corner in [
                point(241.5, 53.5),
                point(240.0 + 1152.5, 53.5),
                point(241.5, 52.0 + 713.5),
                point(240.0 + 1152.5, 52.0 + 713.5),
            ] {
                let alpha = (0.5 - quad_inner_sdf(corner, &q, sf)).clamp(0.0, 1.0);
                assert_eq!(alpha, 1.0, "corner {corner:?} at sf={sf} must be solid");
            }
            // Exhaustively verify the top-left corner matches GPUI's Metal shader with zero
            // alpha leak outside the outer arc and zero intrusion inside the inner border edge.
            let r_out = 15.0 * sf;
            let bw_dev = 1.0 * sf;
            let mut outer_pixels = 0usize;
            for py in (bw_dev as usize)..(r_out as usize) {
                for px_i in (bw_dev as usize)..(r_out as usize) {
                    let fx = px_i as f32 + 0.5;
                    let fy = py as f32 + 0.5;
                    let outer_sdf = (r_out - fx).max(0.0).hypot((r_out - fy).max(0.0)) - r_out;
                    let border_a = (0.5 - outer_sdf).clamp(0.0, 1.0)
                        * (0.5 + (outer_sdf + bw_dev)).clamp(0.0, 1.0);
                    let pt = point(240.0 + fx / sf, 52.0 + fy / sf);
                    let sp_a = (0.5 - quad_inner_sdf(pt, &q, sf)).clamp(0.0, 1.0);
                    if outer_sdf > 0.5 {
                        outer_pixels += 1;
                        assert_eq!(sp_a, 1.0, "leak at ({px_i},{py}) sf={sf}");
                    } else if outer_sdf >= 0.0 {
                        let combined = border_a + sp_a * (1.0 - border_a);
                        assert!(combined >= 1.0 - 1e-5, "AA gap at ({px_i},{py}) sf={sf}");
                    } else if outer_sdf + bw_dev < -0.5 {
                        assert_eq!(sp_a, 0.0, "intrusion at ({px_i},{py}) sf={sf}");
                    }
                }
            }
            if sf == 2.0 {
                assert_eq!(outer_pixels, 94);
            }
            // Points strictly inside the rounded inner edge stay completely transparent.
            for inside in [
                point(260.0, 72.0),
                point(240.0 + 1134.0, 72.0),
                point(241.5, 400.0),
                point(800.0, 53.5),
            ] {
                let alpha = (0.5 - quad_inner_sdf(inside, &q, sf)).clamp(0.0, 1.0);
                assert_eq!(alpha, 0.0, "inside {inside:?} at sf={sf} must stay clear");
            }
        }
    }

    #[test]
    fn spandrel_quad_clamps_small_bounds_and_rejects_empty() {
        let empty = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(100.0)));
        assert!(spandrel_quad_params(empty, px(15.0), Pixels::from(1.0), 2.0).is_none());
        let tiny = Bounds::new(point(px(0.0), px(0.0)), size(px(12.0), px(20.0)));
        let q = spandrel_quad_params(tiny, px(15.0), Pixels::from(1.0), 1.0).unwrap();
        assert_eq!(f32::from(q.mid_radius), 5.0);
        let q2 = spandrel_quad_params(tiny, px(15.0), Pixels::from(1.0), 2.0).unwrap();
        assert_eq!(f32::from(q2.mid_radius), 5.5);
    }

    #[test]
    fn inner_corner_radius_scales_with_zoom_and_zeroes_when_unframed() {
        assert_eq!(inner_corner_radius_pt(15.0, 1.0, 1.0, true), 14.0);
        assert_eq!(inner_corner_radius_pt(15.0, 1.0, 1.25, true), 17.75);
        assert_eq!(inner_corner_radius_pt(15.0, 1.0, 1.0, false), 0.0);
        assert_eq!(inner_corner_radius_pt(0.5, 1.0, 1.0, true), 0.0);
        assert_eq!(inner_corner_radius_pt(f32::NAN, 1.0, 1.0, true), 0.0);
    }

    #[test]
    fn sample_bgra_decodes_channel_order_and_falls_back_out_of_bounds() {
        let base = Theme::dark().canvas();
        // One BGRA texel: B=0x10, G=0x20, R=0x30, A=0xff.
        let bytes = [0x10, 0x20, 0x30, 0xff];
        let got = Rgba::from(sample_bgra(&bytes, 1, 1, 0.5, 0.5, base));
        assert_eq!((got.r * 255.0).round() as u8, 0x30);
        assert_eq!((got.g * 255.0).round() as u8, 0x20);
        assert_eq!((got.b * 255.0).round() as u8, 0x10);
        assert_eq!((got.a * 255.0).round() as u8, 0xff);
        assert_eq!(sample_bgra(&bytes, 1, 1, -0.1, 0.5, base), base);
        assert_eq!(sample_bgra(&bytes, 1, 1, 1.0, 0.5, base), base);
    }

    #[gpui::test]
    fn window_spandrel_color_matches_solid_sidebar_glass_and_window_glass(
        cx: &mut gpui::TestAppContext,
    ) {
        let viewport = size(px(1440.0), px(900.0));
        cx.update(|cx| {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let solid = if mode.is_dark() {
                    Theme::dark()
                } else {
                    Theme::light()
                };
                assert_eq!(
                    window_spandrel_color(
                        &solid,
                        px(240.0),
                        px(247.5),
                        point(px(240.0), px(52.0)),
                        viewport,
                        cx
                    ),
                    solid.canvas()
                );

                let sidebar_glass = solid.with_backdrop(Backdrop {
                    artwork: None,
                    dark: WindowLook {
                        glass: Some(Glass {
                            tint: 29,
                            scope: GlassScope::Sidebar,
                            frost: Frost::Titlebar,
                        }),
                        fade: 0,
                    },
                    light: WindowLook {
                        glass: Some(Glass {
                            tint: 29,
                            scope: GlassScope::Sidebar,
                            frost: Frost::Header,
                        }),
                        fade: 0,
                    },
                });
                let expected_tint = solid.canvas().opacity(0.71);
                // Right of rail (x >= glass_edge): opaque canvas.
                assert_eq!(
                    window_spandrel_color(
                        &sidebar_glass,
                        px(240.0),
                        px(247.5),
                        point(px(240.0), px(52.0)),
                        viewport,
                        cx
                    ),
                    solid.canvas()
                );
                // Left of glass_edge (e.g. flipped docked tool pane): glass tint.
                assert_eq!(
                    window_spandrel_color(
                        &sidebar_glass,
                        px(1433.0),
                        px(247.5),
                        point(px(240.0), px(52.0)),
                        viewport,
                        cx
                    ),
                    expected_tint
                );

                let window_glass = solid.with_backdrop(Backdrop {
                    artwork: None,
                    dark: WindowLook {
                        glass: Some(Glass {
                            tint: 40,
                            scope: GlassScope::Window,
                            frost: Frost::UnderWindow,
                        }),
                        fade: 0,
                    },
                    light: WindowLook {
                        glass: Some(Glass {
                            tint: 40,
                            scope: GlassScope::Window,
                            frost: Frost::UnderWindow,
                        }),
                        fade: 0,
                    },
                });
                assert_eq!(
                    window_spandrel_color(
                        &window_glass,
                        px(0.0),
                        px(1400.0),
                        point(px(1430.0), px(52.0)),
                        viewport,
                        cx
                    ),
                    solid.canvas().opacity(0.60)
                );
            }
        });
    }
}
