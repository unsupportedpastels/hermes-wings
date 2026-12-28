//! Outline geometry of node shapes: where a line meets a shape, and how much room its ends have.

use super::layout::LayoutRect;
use super::model::NodeShape;

/// Side of a node a line leaves from or arrives at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    pub(super) const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Slant of parallelograms and trapezoids.
pub(super) const SKEW: f32 = 12.0;

pub(super) fn hexagon_inset(w: f32, h: f32) -> f32 {
    (h * 0.28).min(w * 0.22)
}

pub(super) fn cylinder_cap(h: f32) -> f32 {
    8.0f32.min(h * 0.18)
}

fn round_radius(shape: NodeShape, w: f32, h: f32) -> Option<f32> {
    let half = w.min(h) * 0.5;
    match shape {
        NodeShape::Circle | NodeShape::DoubleCircle => Some(half),
        NodeShape::StateStart => Some(9.0),
        NodeShape::StateEnd => Some(11.0),
        _ => None,
    }
}

/// Distance from the center of a node to its outline on `side`, `off` away from the middle.
fn reach(shape: NodeShape, w: f32, h: f32, side: Side, off: f32) -> f32 {
    let (hw, hh) = (w * 0.5, h * 0.5);
    if let Some(r) = round_radius(shape, w, h) {
        return (r * r - off * off).max(0.0).sqrt();
    }
    let (along, out) = if side.is_horizontal() {
        (hh, hw)
    } else {
        (hw, hh)
    };
    let part = (off.abs() / along.max(1.0)).min(1.0);
    // 0 at the top of the node, 1 at the bottom.
    let down = ((off + along) / (along * 2.0).max(1.0)).clamp(0.0, 1.0);
    match shape {
        NodeShape::Diamond => out * (1.0 - part),
        NodeShape::Stadium | NodeShape::Rounded => {
            let r = if shape == NodeShape::Stadium {
                hh
            } else {
                10.0
            };
            let past = off.abs() - (along - r);
            if past > 0.0 {
                out - r + (r * r - past * past).max(0.0).sqrt()
            } else {
                out
            }
        }
        NodeShape::Hexagon => {
            let inset = hexagon_inset(w, h);
            if side.is_horizontal() {
                out - inset * part
            } else {
                out * ((hw - off.abs()) / inset.max(1.0)).clamp(0.0, 1.0)
            }
        }
        NodeShape::Cylinder if !side.is_horizontal() => {
            let cap = cylinder_cap(h);
            out - cap + cap * (1.0 - part * part).max(0.0).sqrt()
        }
        NodeShape::Asymmetric if side == Side::Right => out - SKEW * part,
        NodeShape::Asymmetric if side == Side::Left => out - SKEW * 0.6 * (1.0 - part),
        NodeShape::Parallelogram if side == Side::Right => out - SKEW * down,
        NodeShape::Parallelogram if side == Side::Left => out - SKEW * (1.0 - down),
        NodeShape::ParallelogramAlt if side == Side::Right => out - SKEW * (1.0 - down),
        NodeShape::ParallelogramAlt if side == Side::Left => out - SKEW * down,
        NodeShape::Trapezoid if side.is_horizontal() => out - SKEW * (1.0 - down),
        NodeShape::TrapezoidAlt if side.is_horizontal() => out - SKEW * down,
        _ => out,
    }
}

/// Point on the outline of `rect` on `side`, `off` away from the middle of that side.
pub(super) fn outline_point(
    rect: LayoutRect,
    shape: NodeShape,
    side: Side,
    off: f32,
) -> (f32, f32) {
    let d = reach(shape, rect.w, rect.h, side, off);
    match side {
        Side::Top => (rect.cx() + off, rect.cy() - d),
        Side::Bottom => (rect.cx() + off, rect.cy() + d),
        Side::Left => (rect.cx() - d, rect.cy() + off),
        Side::Right => (rect.cx() + d, rect.cy() + off),
    }
}

/// How far from the middle of a side line ends may attach.
pub(super) fn attach_range(shape: NodeShape, w: f32, h: f32, horizontal_side: bool) -> f32 {
    let (hw, hh) = (w * 0.5, h * 0.5);
    if let Some(r) = round_radius(shape, w, h) {
        return r * 0.6;
    }
    let half = if horizontal_side { hh } else { hw };
    let range = match shape {
        NodeShape::Diamond => half * 0.4,
        NodeShape::Stadium if horizontal_side => half * 0.6,
        NodeShape::Stadium => hw - hh * 0.6,
        NodeShape::Hexagon if horizontal_side => half * 0.7,
        NodeShape::Hexagon => hw - hexagon_inset(w, h) - 2.0,
        NodeShape::Cylinder if horizontal_side => hh - cylinder_cap(h) * 2.0,
        NodeShape::Cylinder => half * 0.8,
        NodeShape::Parallelogram
        | NodeShape::ParallelogramAlt
        | NodeShape::Trapezoid
        | NodeShape::TrapezoidAlt
        | NodeShape::Asymmetric
            if !horizontal_side =>
        {
            hw - SKEW - 6.0
        }
        NodeShape::StateFork => half - 4.0,
        _ => half - 10.0,
    };
    range.max(0.0)
}

/// Widens a node until `ends` line ends fit on one side without touching.
pub(super) fn grow_for_ends(
    shape: NodeShape,
    size: (f32, f32),
    ends: usize,
    horizontal_side: bool,
) -> (f32, f32) {
    let (mut w, mut h) = size;
    if ends < 2 || round_radius(shape, w, h).is_some() {
        return size;
    }
    let need = (ends - 1) as f32 * END_PITCH_MIN;
    let mut guard = 0;
    while attach_range(shape, w, h, horizontal_side) * 2.0 < need && guard < 400 {
        if horizontal_side {
            h += need * 0.1 + 2.0;
        } else {
            w += need * 0.1 + 2.0;
        }
        guard += 1;
    }
    (w, h)
}

/// Smallest distance between two line ends on one side.
pub(super) const END_PITCH_MIN: f32 = 15.0;
/// Distance used when there is room for it.
pub(super) const END_PITCH: f32 = 26.0;
