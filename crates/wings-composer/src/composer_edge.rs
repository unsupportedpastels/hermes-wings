//! Rounded-bottom 2px three-stop sRGB spectrum edge for `[data-portal-composer]`.
//!
//! Matches `6ecdb1f5` `portal-composer.css:131-144,815-829`, where the `2px` edge sits inside the
//! `12px`-rounded, `1px`-bordered card and is clipped to its `11px` padding-box corners.

use gpui::{
    Bounds, ContentMask, Corners, Div, Hsla, InteractiveElement, ParentElement, Pixels, Rgba,
    Styled, Window, canvas, div, fill, point, size,
};
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::scale::{design, device_scale, px};

use super::{COMPOSER_EDGE_HEIGHT_PX, COMPOSER_EDGE_MID_STOP};
use crate::model::ComposerState;

pub(crate) fn sample_composer_edge_srgb(stops: [Hsla; 3], t: f32, alpha: f32) -> Hsla {
    let clamped = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (a, b, local) = if clamped <= COMPOSER_EDGE_MID_STOP {
        (stops[0], stops[1], clamped / COMPOSER_EDGE_MID_STOP)
    } else {
        (
            stops[1],
            stops[2],
            (clamped - COMPOSER_EDGE_MID_STOP) / (1.0 - COMPOSER_EDGE_MID_STOP),
        )
    };
    let ra = Rgba::from(a);
    let rb = Rgba::from(b);
    let mut out = ra;
    out.r = ra.r + (rb.r - ra.r) * local;
    out.g = ra.g + (rb.g - ra.g) * local;
    out.b = ra.b + (rb.b - ra.b) * local;
    out.a = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    out.into()
}

/// Number of horizontal sRGB slices painted across the 2px spectrum edge bar.
const COMPOSER_EDGE_STEPS: usize = 128;
/// Border width of `[data-portal-composer]` (`border_1()` / `1px`).
const COMPOSER_BORDER_WIDTH_PX: f32 = 1.0;
/// Inner padding-box corner radius matching `PORTAL_RADIUS_COMPOSER - 1px` (`11px`).
pub(crate) const COMPOSER_EDGE_INNER_RADIUS_PX: f32 =
    radius::PORTAL_RADIUS_COMPOSER - COMPOSER_BORDER_WIDTH_PX;
/// Anti-alias padding kept beyond the top-of-strip arc inset so the GPU SDF handles corner AA.
const CORNER_AA_MARGIN_PX: f32 = 1.0;

/// Rounded-bottom quad geometry aligned to the padding box of `[data-portal-composer]`.
///
/// GPUI `0.3.0`'s `ContentMask` is strictly rectangular and `Div::paint` clamps corner radii to
/// half the element's height (`1px` for a `2px` strip). Extending `rounded_bounds` upward to
/// `max(2 * radius, height)` keeps the full bottom arc radius (`11px`) in the lower quadrant of
/// the SDF while `Window::with_content_mask` clips output strictly to the `2px` strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EdgeCornerGeometry {
    pub(crate) radius_px: f32,
    pub(crate) rounded_bounds: Bounds<Pixels>,
    pub(crate) corner_radii: Corners<Pixels>,
    pub(crate) top_inset_px: f32,
}

/// One horizontal gradient slice of the 2px edge bar, with its clip mask and quad geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EdgeSliceQuad {
    pub(crate) mask: Bounds<Pixels>,
    pub(crate) quad_bounds: Bounds<Pixels>,
    pub(crate) corner_radii: Corners<Pixels>,
    pub(crate) t: f32,
}

/// Horizontal inset from a side edge to the circular bottom corner arc at `dist_from_bottom`.
pub(crate) fn corner_inset_at(radius_px: f32, dist_from_bottom: f32) -> f32 {
    if !radius_px.is_finite() || radius_px <= 0.0 || !dist_from_bottom.is_finite() {
        return 0.0;
    }
    if dist_from_bottom <= 0.0 {
        return radius_px;
    }
    if dist_from_bottom >= radius_px {
        return 0.0;
    }
    let dy = radius_px - dist_from_bottom;
    (radius_px - (radius_px * radius_px - dy * dy).max(0.0).sqrt()).max(0.0)
}

/// Computes the rounded-bottom mask quad aligned to `bounds` with inner corner radius
/// `inner_radius_px`, returning `None` for empty or non-finite bounds.
pub(crate) fn edge_corner_geometry(
    bounds: Bounds<Pixels>,
    inner_radius_px: f32,
) -> Option<EdgeCornerGeometry> {
    let (ox, oy) = (design(bounds.origin.x), design(bounds.origin.y));
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    if ![ox, oy, w, h, inner_radius_px]
        .into_iter()
        .all(f32::is_finite)
        || w <= 0.0
        || h <= 0.0
        || !(ox + w).is_finite()
        || !(oy + h).is_finite()
        || ox + w <= ox
        || oy + h <= oy
    {
        return None;
    }
    let r = inner_radius_px.max(0.0).min(w * 0.5);
    let quad_h = (2.0 * r).max(h);
    let quad_y = oy + h - quad_h;
    if !quad_h.is_finite() || !quad_y.is_finite() || !(quad_y + quad_h).is_finite() {
        return None;
    }
    Some(EdgeCornerGeometry {
        radius_px: r,
        rounded_bounds: Bounds::new(point(px(ox), px(quad_y)), size(px(w), px(quad_h))),
        corner_radii: Corners {
            top_left: px(0.0),
            top_right: px(0.0),
            bottom_right: px(r),
            bottom_left: px(r),
        },
        top_inset_px: corner_inset_at(r, h),
    })
}

fn snap_edge_x(x: f32, scale: f32, lo: f32, hi: f32) -> f32 {
    let snapped = if scale.is_finite() && scale > 0.0 && (x * scale).is_finite() {
        (x * scale).round() / scale
    } else {
        x.round()
    };
    snapped.clamp(lo, hi)
}

/// Builds the contiguous slice quads covering the visible portion of `bounds`.
///
/// Slices touching either rounded bottom corner reuse `geom.rounded_bounds` and
/// `geom.corner_radii` clipped to their slice mask so no square corner pixel extends outside the
/// inner arc; slices strictly beyond the top-edge arc margin are omitted.
pub(crate) fn build_edge_slices(
    bounds: Bounds<Pixels>,
    geom: EdgeCornerGeometry,
    scale_factor: f32,
) -> Vec<EdgeSliceQuad> {
    let (ox, oy) = (design(bounds.origin.x), design(bounds.origin.y));
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    let right = ox + w;
    let skip_x = (geom.top_inset_px - CORNER_AA_MARGIN_PX).max(0.0);
    let steps = COMPOSER_EDGE_STEPS as f32;
    let mut out = Vec::with_capacity(COMPOSER_EDGE_STEPS);
    for idx in 0..COMPOSER_EDGE_STEPS {
        let raw_x0 = ox + w * (idx as f32) / steps;
        let raw_x1 = ox + w * ((idx + 1) as f32) / steps;
        let x0 = if idx == 0 {
            ox
        } else {
            snap_edge_x(raw_x0, scale_factor, ox, right)
        };
        let x1 = if idx + 1 == COMPOSER_EDGE_STEPS {
            right
        } else {
            snap_edge_x(raw_x1, scale_factor, ox, right)
        };
        if x1 <= x0 || x1 <= ox + skip_x || x0 >= right - skip_x {
            continue;
        }
        let mask = Bounds::new(point(px(x0), px(oy)), size(px(x1 - x0), px(h)));
        let in_corner =
            geom.radius_px > 0.0 && (x0 < ox + geom.radius_px || x1 > right - geom.radius_px);
        let (quad_bounds, corner_radii) = if in_corner {
            (geom.rounded_bounds, geom.corner_radii)
        } else {
            (mask, Corners::default())
        };
        out.push(EdgeSliceQuad {
            mask,
            quad_bounds,
            corner_radii,
            t: ((idx as f32) + 0.5) / steps,
        });
    }
    out
}

/// Composites a sampled sRGB edge slice over the stage backing so corner quads stay opaque
/// without double-blending overlapping slice edges or an unrounded `div` backing fill.
pub(crate) fn edge_slice_color(stops: [Hsla; 3], t: f32, alpha: f32, backing: Hsla) -> Hsla {
    backing.blend(sample_composer_edge_srgb(stops, t, alpha))
}

fn paint_composer_edge(
    bounds: Bounds<Pixels>,
    stops: [Hsla; 3],
    alpha: f32,
    backing: Hsla,
    window: &mut Window,
) {
    let Some(geom) = edge_corner_geometry(bounds, COMPOSER_EDGE_INNER_RADIUS_PX) else {
        return;
    };
    let scale = device_scale(window);
    let square = Corners::default();
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for slice in build_edge_slices(bounds, geom, scale) {
            let color = edge_slice_color(stops, slice.t, alpha, backing);
            if slice.corner_radii == square {
                window.paint_quad(fill(slice.quad_bounds, color));
            } else {
                window.with_content_mask(Some(ContentMask { bounds: slice.mask }), |window| {
                    window.paint_quad(
                        fill(slice.quad_bounds, color).corner_radii(slice.corner_radii),
                    );
                });
            }
        }
    });
}

/// Renders the 2px bottom spectrum edge clipped to the card's rounded bottom corners.
pub(crate) fn render_composer_edge(state: &ComposerState, theme: &Theme) -> Div {
    let alpha = state.edge_opacity();
    let stops = theme.composer_gradient_stops();
    let backing = theme.stage();

    // portal-composer.css:95-100: CSS `linear-gradient(to right, ...)` interpolates in sRGB.
    // Solid-fill slices in a single 2px canvas interpolate strictly in sRGB over `theme.stage()`
    // while clipping the left/right ends to the 11px inner corner arc instead of painting an
    // unrounded backing rectangle over the card's bottom corners.
    let strip = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            paint_composer_edge(bounds, stops, alpha, backing, window);
        },
    )
    .size_full();

    div()
        .flex_none()
        .w_full()
        .h(px(COMPOSER_EDGE_HEIGHT_PX))
        .debug_selector(|| "portal-composer-edge".to_owned())
        .child(strip)
}

/// Renders the 2px bottom spectrum edge clipped to square bottom corners (`portal-composer.css:642`).
pub(crate) fn render_flat_composer_edge(alpha: f32, theme: &Theme) -> Div {
    let stops = theme.composer_gradient_stops();
    let backing = theme.stage();
    let strip = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let right = ox + w;
            let scale = window.scale_factor();
            let steps = COMPOSER_EDGE_STEPS as f32;
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for idx in 0..COMPOSER_EDGE_STEPS {
                    let x0 = if idx == 0 {
                        ox
                    } else {
                        snap_edge_x(ox + w * (idx as f32) / steps, scale, ox, right)
                    };
                    let x1 = if idx + 1 == COMPOSER_EDGE_STEPS {
                        right
                    } else {
                        snap_edge_x(ox + w * ((idx + 1) as f32) / steps, scale, ox, right)
                    };
                    if x1 <= x0 {
                        continue;
                    }
                    let quad = Bounds::new(point(px(x0), px(oy)), size(px(x1 - x0), px(h)));
                    let color =
                        edge_slice_color(stops, ((idx as f32) + 0.5) / steps, alpha, backing);
                    window.paint_quad(fill(quad, color));
                }
            });
        },
    )
    .size_full();
    div()
        .flex_none()
        .w_full()
        .h(px(COMPOSER_EDGE_HEIGHT_PX))
        .debug_selector(|| "portal-composer-edge".to_owned())
        .child(strip)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact CPU mirror of GPUI's `quad_sdf` (`shaders.wgsl:338-384`), negative inside the quad.
    fn quad_sdf(px_x: f32, px_y: f32, bounds: Bounds<Pixels>, radii: Corners<Pixels>) -> f32 {
        let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        let (hx, hy) = (
            f32::from(bounds.size.width) * 0.5,
            f32::from(bounds.size.height) * 0.5,
        );
        let (cx, cy) = (px_x - (ox + hx), px_y - (oy + hy));
        let r = f32::from(match (cx < 0.0, cy < 0.0) {
            (true, true) => radii.top_left,
            (true, false) => radii.bottom_left,
            (false, true) => radii.top_right,
            (false, false) => radii.bottom_right,
        });
        let (qx, qy) = (cx.abs() - hx + r, cy.abs() - hy + r);
        if r == 0.0 {
            qx.max(qy)
        } else {
            qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
        }
    }

    fn min_slice_sdf(slices: &[EdgeSliceQuad], x: f32, y: f32) -> f32 {
        slices
            .iter()
            .filter(|s| {
                let (mx, my) = (f32::from(s.mask.origin.x), f32::from(s.mask.origin.y));
                let (mw, mh) = (f32::from(s.mask.size.width), f32::from(s.mask.size.height));
                x >= mx && x < mx + mw && y >= my && y < my + mh
            })
            .map(|s| quad_sdf(x, y, s.quad_bounds, s.corner_radii))
            .fold(f32::INFINITY, f32::min)
    }

    #[test]
    fn corner_geometry_matches_inner_radius_and_guards_degenerate_bounds() {
        let strip = Bounds::new(point(px(668.0), px(514.0)), size(px(638.0), px(2.0)));
        let geom = edge_corner_geometry(strip, COMPOSER_EDGE_INNER_RADIUS_PX).expect("valid");
        assert_eq!(geom.radius_px, 11.0);
        assert_eq!(
            geom.rounded_bounds,
            Bounds::new(point(px(668.0), px(494.0)), size(px(638.0), px(22.0)))
        );
        assert_eq!(geom.corner_radii.top_left, px(0.0));
        assert_eq!(geom.corner_radii.top_right, px(0.0));
        assert_eq!(geom.corner_radii.bottom_left, px(11.0));
        assert_eq!(geom.corner_radii.bottom_right, px(11.0));
        assert!((corner_inset_at(11.0, 0.0) - 11.0).abs() < 1e-5);
        assert!((corner_inset_at(11.0, 2.0) - (11.0 - 40.0_f32.sqrt())).abs() < 1e-4);
        assert_eq!(corner_inset_at(11.0, 11.0), 0.0);
        assert_eq!(corner_inset_at(f32::NAN, 1.0), 0.0);

        let tiny = Bounds::new(point(px(0.0), px(10.0)), size(px(1.0), px(2.0)));
        let tiny_geom = edge_corner_geometry(tiny, 11.0).expect("tiny valid");
        assert_eq!(tiny_geom.radius_px, 0.5);
        assert_eq!(tiny_geom.rounded_bounds.size.height, px(2.0));

        for bad in [
            Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(2.0))),
            Bounds::new(point(px(0.0), px(0.0)), size(px(10.0), px(-1.0))),
            Bounds::new(point(px(f32::NAN), px(0.0)), size(px(10.0), px(2.0))),
            Bounds::new(point(px(f32::MAX), px(0.0)), size(px(10.0), px(2.0))),
        ] {
            assert_eq!(edge_corner_geometry(bad, 11.0), None);
        }
    }

    #[test]
    fn edge_slices_keep_outer_corner_pixels_strictly_outside_rounded_arc() {
        for (ox, oy, w) in [
            (668.0, 514.0, 638.0),
            (558.0, 844.0, 858.0),
            (10.0, 20.0, 128.0),
        ] {
            let strip = Bounds::new(point(px(ox), px(oy)), size(px(w), px(2.0)));
            let geom = edge_corner_geometry(strip, COMPOSER_EDGE_INNER_RADIUS_PX).expect("valid");
            let slices = build_edge_slices(strip, geom, 1.0);
            assert!(!slices.is_empty());
            for (dx, dy) in [(0.5, 0.5), (1.5, 0.5), (2.5, 0.5), (0.5, 1.5), (4.5, 1.5)] {
                assert!(
                    min_slice_sdf(&slices, ox + dx, oy + dy) > 0.5,
                    "left outer pixel ({dx},{dy}) leaked at w={w}"
                );
                assert!(
                    min_slice_sdf(&slices, ox + w - dx, oy + dy) > 0.5,
                    "right outer pixel ({dx},{dy}) leaked at w={w}"
                );
            }
            let mid_x = ox + (w * 0.5).floor() + 0.5;
            assert!(min_slice_sdf(&slices, mid_x, oy + 0.5) <= -0.5);
            assert!(min_slice_sdf(&slices, ox + 7.5, oy + 0.5) <= -0.5);
            if (w - 128.0).abs() < 0.01 {
                assert!(f32::from(slices[0].mask.origin.x) >= ox + 3.0);
                assert!(f32::from(slices[slices.len() - 1].mask.right()) <= ox + w - 3.0);
            }
            for slice in &slices {
                let x0 = f32::from(slice.mask.origin.x);
                let x1 = x0 + f32::from(slice.mask.size.width);
                if x0 < ox + geom.radius_px || x1 > ox + w - geom.radius_px {
                    assert_eq!(slice.corner_radii, geom.corner_radii);
                } else {
                    assert_eq!(slice.corner_radii, Corners::default());
                }
            }
        }
    }

    #[test]
    fn fractional_origin_slices_do_not_overlap_and_stage_backing_blends_cleanly() {
        let strip = Bounds::new(point(px(668.4), px(514.0)), size(px(638.0), px(2.0)));
        let geom = edge_corner_geometry(strip, COMPOSER_EDGE_INNER_RADIUS_PX).expect("valid");
        let slices = build_edge_slices(strip, geom, 1.0);
        for pair in slices.windows(2) {
            assert!(pair[0].mask.right() <= pair[1].mask.left());
        }
        for theme in [Theme::dark(), Theme::light()] {
            let mut edge = render_composer_edge(&ComposerState::default(), &theme);
            assert_eq!(edge.style().background, None);
            let stops = theme.composer_gradient_stops();
            assert_eq!(
                edge_slice_color(stops, 0.5, 0.0, theme.stage()),
                theme.stage()
            );
        }
    }
}
