//! Layered directed-graph layout shared by flowchart, class, state, and ER diagrams.
//!
//! [`super::graph`] assigns layers and slots, [`super::order`] sorts them, and
//! [`super::place`] turns them into coordinates and edge routes.

use super::model::{
    Deadline, DiagramError, Direction, FlowEdge, NodeShape, Subgraph, split_label_lines,
};
use super::text::char_width;

/// Axis-aligned rectangle in logical SVG coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl LayoutRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn right(self) -> f32 {
        self.x + self.w
    }

    pub const fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub const fn cx(self) -> f32 {
        self.x + self.w * 0.5
    }

    pub const fn cy(self) -> f32 {
        self.y + self.h * 0.5
    }

    /// Returns `true` if `self` and `other` have strictly positive overlapping area.
    pub fn overlaps(self, other: Self) -> bool {
        self.x + 0.5 < other.right()
            && other.x + 0.5 < self.right()
            && self.y + 0.5 < other.bottom()
            && other.y + 0.5 < self.bottom()
    }
}

/// Height reserved for a container title.
pub(crate) const TITLE_H: f32 = 18.0;

/// Everything the layered layout needs to know about a diagram.
pub(crate) struct LayoutInput<'a> {
    pub(crate) sizes: &'a [(f32, f32)],
    pub(crate) shapes: &'a [NodeShape],
    pub(crate) node_group: &'a [Option<usize>],
    pub(crate) groups: &'a [Subgraph],
    pub(crate) edges: &'a [FlowEdge],
    pub(crate) direction: Direction,
    pub(crate) title: Option<&'a str>,
    /// Straight run kept free at each node for arrowheads and cardinality marks.
    pub(crate) stub: f32,
}

type Point = (f32, f32);

/// One piece of an edge route, continuing from where the previous one ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathStep {
    Line(Point),
    Curve(Point, Point, Point),
}

impl PathStep {
    pub(crate) const fn end(self) -> Point {
        match self {
            Self::Line(p) | Self::Curve(_, _, p) => p,
        }
    }
}

/// Drawn path of one edge from its source to its target, with the boxes of its texts.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeRoute {
    pub start: Point,
    pub steps: Vec<PathStep>,
    pub label: Option<LayoutRect>,
    pub from_text: Option<LayoutRect>,
    pub to_text: Option<LayoutRect>,
}

impl EdgeRoute {
    pub(crate) fn reversed(self) -> Self {
        let mut points = vec![self.start];
        points.extend(self.steps.iter().map(|s| s.end()));
        let steps = (0..self.steps.len())
            .rev()
            .map(|i| match self.steps[i] {
                PathStep::Line(_) => PathStep::Line(points[i]),
                PathStep::Curve(a, b, _) => PathStep::Curve(b, a, points[i]),
            })
            .collect();
        Self {
            start: points[self.steps.len()],
            steps,
            label: self.label,
            from_text: self.to_text,
            to_text: self.from_text,
        }
    }

    pub(crate) fn end(&self) -> Point {
        self.steps.last().map_or(self.start, |s| s.end())
    }

    /// Directions the path points in as it arrives at its start (walked backward) and end.
    pub(crate) fn end_directions(&self) -> (Point, Point) {
        let differs = |a: Point, b: Point| (a.0 - b.0).hypot(a.1 - b.1) > 0.01;
        let mut points = vec![self.start];
        for step in &self.steps {
            if let PathStep::Curve(a, b, _) = *step {
                points.extend([a, b]);
            }
            points.push(step.end());
        }
        let toward = |tip: Point, from: Option<&Point>| {
            from.map_or((0.0, 1.0), |p| (tip.0 - p.0, tip.1 - p.1))
        };
        let (start, end) = (self.start, self.end());
        (
            toward(start, points.iter().find(|&&p| differs(p, start))),
            toward(end, points.iter().rev().find(|&&p| differs(p, end))),
        )
    }
}

/// Complete layout output for a layered graph.
#[derive(Clone, Debug, Default)]
pub struct GraphLayout {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<LayoutRect>,
    pub subgraphs: Vec<LayoutRect>,
    /// Text box of each container title.
    pub titles: Vec<LayoutRect>,
    /// One route per edge; `None` only for invisible links.
    pub routes: Vec<Option<EdgeRoute>>,
}

/// Display width in logical pixels of a single line of text in the bundled fonts.
pub(crate) fn estimate_text_width(text: &str, font_size: f32, mono: bool, bold: bool) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    text.chars().map(|c| char_width(c, mono, bold)).sum::<f32>() * font_size
}

/// Measures a multi-line label returning `(width, height)`.
pub(crate) fn measure_label(
    label: &str,
    font_size: f32,
    line_height: f32,
    mono: bool,
    bold: bool,
) -> (f32, f32) {
    let lines = split_label_lines(label);
    let w = lines
        .iter()
        .map(|l| estimate_text_width(l, font_size, mono, bold))
        .fold(0.0f32, f32::max);
    let h = (lines.len().max(1) as f32) * line_height;
    (w, h)
}

/// Computes the padded bounding `(width, height)` for a flowchart or state node.
pub(crate) fn size_flow_node(label: &str, details: &[String], shape: NodeShape) -> (f32, f32) {
    match shape {
        NodeShape::StateStart => return (22.0, 22.0),
        NodeShape::StateEnd => return (26.0, 26.0),
        NodeShape::StateFork => return (88.0, 8.0),
        _ => {}
    }
    let font_size = 13.0;
    let line_h = 18.0;
    let (mut tw, mut th) = measure_label(label, font_size, line_h, false, !details.is_empty());
    if !details.is_empty() {
        for d in details {
            let (dw, dh) = measure_label(d, 11.5, 16.0, false, false);
            tw = tw.max(dw);
            th += dh;
        }
        th += 10.0; // divider spacing
    }
    let base_w = (tw + 34.0).max(68.0);
    let base_h = (th + 20.0).max(40.0);
    match shape {
        NodeShape::Note => (tw + 26.0, th + 16.0),
        NodeShape::Rect | NodeShape::Rounded | NodeShape::Asymmetric => {
            if matches!(shape, NodeShape::Asymmetric) {
                (base_w + 14.0, base_h)
            } else {
                (base_w, base_h)
            }
        }
        NodeShape::Stadium => (base_w + 14.0, base_h.max(40.0)),
        NodeShape::Subroutine => (base_w + 20.0, base_h),
        NodeShape::Cylinder => (base_w + 8.0, base_h + 20.0),
        NodeShape::Circle => {
            let d = (tw.hypot(th) + 26.0).max(52.0);
            (d, d)
        }
        NodeShape::DoubleCircle => {
            let d = (tw.hypot(th) + 34.0).max(60.0);
            (d, d)
        }
        NodeShape::Diamond => {
            if label.trim().is_empty() && details.is_empty() {
                (32.0, 32.0)
            } else {
                let w = (tw * 1.48 + 44.0).max(68.0);
                let h = (th * 1.48 + 40.0).max(64.0);
                (w, h)
            }
        }
        NodeShape::Hexagon => (base_w + base_h * 0.55 + 8.0, base_h + 4.0),
        NodeShape::Parallelogram
        | NodeShape::ParallelogramAlt
        | NodeShape::Trapezoid
        | NodeShape::TrapezoidAlt => (base_w + 26.0, base_h),
        NodeShape::StateStart | NodeShape::StateEnd | NodeShape::StateFork => (base_w, base_h),
    }
}

/// Lays out `input` so that no edge touches a box or label it does not belong to.
pub(crate) fn layout_layered(
    input: &LayoutInput<'_>,
    deadline: &mut Deadline,
) -> Result<GraphLayout, DiagramError> {
    let (mut graph, sizes) = super::graph::build(input, deadline)?;
    super::order::order(&mut graph, deadline)?;
    super::place::place(&graph, input, &sizes, deadline)
}
