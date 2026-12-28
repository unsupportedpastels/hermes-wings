//! SVG renderers for flowchart, state, class, and ER diagrams.

use std::fmt::Write;

use super::layout::{
    GraphLayout, LayoutInput, LayoutRect, PathStep, estimate_text_width, layout_layered,
    size_flow_node,
};
use super::model::{
    ClassDiagram, Deadline, DiagramError, EdgeMarker, ErDiagram, FlowEdge, FlowGraph, LineStyle,
    NodeShape, Subgraph, split_label_lines,
};
use super::shape::{SKEW, cylinder_cap, hexagon_inset};
use super::xml::{
    DiagramPalette, Paint, TextSpec, XmlBuf, draw_marker, draw_multiline, draw_title,
};

/// Straight run kept free at a node for an arrowhead.
const ARROW_STUB: f32 = 14.0;
/// The same for class and ER end marks, which are longer.
const MARK_STUB: f32 = 20.0;

/// Renders a parsed flowchart or state diagram to SVG.
pub(crate) fn render_flow_svg(
    graph: &FlowGraph,
    pal: &DiagramPalette,
    svg_limit: usize,
    deadline: &mut Deadline,
) -> Result<(String, GraphLayout), DiagramError> {
    let sizes: Vec<(f32, f32)> = graph
        .nodes
        .iter()
        .map(|n| size_flow_node(&n.label, &n.detail_lines, n.shape))
        .collect();
    let sgs: Vec<Option<usize>> = graph.nodes.iter().map(|n| n.subgraph).collect();
    let shapes: Vec<NodeShape> = graph.nodes.iter().map(|n| n.shape).collect();
    let layout = layout_layered(
        &LayoutInput {
            sizes: &sizes,
            shapes: &shapes,
            node_group: &sgs,
            groups: &graph.subgraphs,
            edges: &graph.edges,
            direction: graph.direction,
            title: graph.title.as_deref(),
            stub: ARROW_STUB,
        },
        deadline,
    )?;
    let mut xml = XmlBuf::new(svg_limit);
    xml.open_root(layout.width, layout.height, pal.bg);
    draw_title(&mut xml, layout.width, graph.title.as_deref(), pal);
    draw_subgraphs(&mut xml, &graph.subgraphs, &layout, pal, graph.is_state);
    draw_edges(&mut xml, &graph.edges, &layout, pal, deadline)?;
    for (i, node) in graph.nodes.iter().enumerate() {
        deadline.check()?;
        draw_flow_node(
            &mut xml,
            layout.nodes[i],
            &node.label,
            &node.detail_lines,
            node.shape,
            pal,
        );
    }
    xml.close_root();
    Ok((xml.finish()?, layout))
}

fn draw_subgraphs(
    xml: &mut XmlBuf,
    subgraphs: &[Subgraph],
    layout: &GraphLayout,
    pal: &DiagramPalette,
    is_state: bool,
) {
    let fill = pal.surface.mix(pal.bg, 0.45);
    let dash = if is_state { None } else { Some("5,4") };
    let paint = Paint::fill_stroke(fill, pal.border, 1.2).with_dash(dash);
    // Outer containers first, so nested ones stay visible.
    let depth = |mut g: usize| {
        let mut d = 0;
        while let Some(p) = subgraphs[g].parent.filter(|_| d < subgraphs.len()) {
            (g, d) = (p, d + 1);
        }
        d
    };
    let mut order: Vec<usize> = (0..subgraphs.len()).collect();
    order.sort_by_key(|&g| depth(g));
    for g in order {
        let (r, title) = (layout.subgraphs[g], layout.titles[g]);
        xml.rect(r, 8.0, paint);
        if is_state {
            xml.line(
                (r.x, title.bottom() + 5.0),
                (r.right(), title.bottom() + 5.0),
                Paint::stroke(pal.border, 1.0),
            );
        }
        xml.text(
            title.x,
            title.cy(),
            &subgraphs[g].title,
            TextSpec::sans(12.0, pal.fg.mix(pal.muted, 0.30), 600, "start"),
        );
    }
}

fn draw_flow_node(
    xml: &mut XmlBuf,
    r: LayoutRect,
    label: &str,
    details: &[String],
    shape: NodeShape,
    pal: &DiagramPalette,
) {
    let base = Paint::fill_stroke(pal.surface_alt, pal.border, 1.4);
    let inner_line = Paint::stroke(pal.border, 1.2);
    match shape {
        NodeShape::StateStart => {
            xml.circle(r.cx(), r.cy(), 9.0, Paint::fill(pal.fg));
            return;
        }
        NodeShape::StateEnd => {
            xml.circle(
                r.cx(),
                r.cy(),
                11.0,
                Paint::fill_stroke(pal.bg, pal.fg, 1.8),
            );
            xml.circle(r.cx(), r.cy(), 6.0, Paint::fill(pal.fg));
            return;
        }
        NodeShape::StateFork => {
            xml.rect(r, 3.0, Paint::fill(pal.fg));
            return;
        }
        NodeShape::Rect => xml.rect(r, 4.0, base),
        NodeShape::Note => draw_note_box(xml, r, pal),
        NodeShape::Rounded => xml.rect(r, 10.0, base),
        NodeShape::Stadium => xml.rect(r, r.h * 0.5, base),
        NodeShape::Subroutine => {
            xml.rect(r, 4.0, base);
            xml.line((r.x + 8.0, r.y), (r.x + 8.0, r.bottom()), inner_line);
            xml.line(
                (r.right() - 8.0, r.y),
                (r.right() - 8.0, r.bottom()),
                inner_line,
            );
        }
        NodeShape::Cylinder => {
            let ry = cylinder_cap(r.h);
            let rx = r.w * 0.5;
            let body = format!(
                "M{x},{yt} A{rx},{ry} 0 0 1 {xr},{yt} L{xr},{yb} A{rx},{ry} 0 0 1 {x},{yb} Z",
                x = r.x,
                xr = r.right(),
                yt = r.y + ry,
                yb = r.bottom() - ry,
            );
            xml.path(&body, base);
            let cap = format!(
                "M{x},{yt} A{rx},{ry} 0 0 0 {xr},{yt}",
                x = r.x,
                xr = r.right(),
                yt = r.y + ry,
            );
            xml.path(&cap, inner_line);
        }
        NodeShape::Circle => xml.circle(r.cx(), r.cy(), r.w.min(r.h) * 0.5, base),
        NodeShape::DoubleCircle => {
            let rad = r.w.min(r.h) * 0.5;
            xml.circle(r.cx(), r.cy(), rad, base);
            xml.circle(r.cx(), r.cy(), (rad - 4.0).max(2.0), inner_line);
        }
        NodeShape::Diamond => {
            let pts = [
                (r.cx(), r.y),
                (r.right(), r.cy()),
                (r.cx(), r.bottom()),
                (r.x, r.cy()),
            ];
            xml.polygon(&pts, Paint::fill_stroke(pal.surface, pal.accent, 1.5));
        }
        NodeShape::Hexagon => {
            let ins = hexagon_inset(r.w, r.h);
            let pts = [
                (r.x + ins, r.y),
                (r.right() - ins, r.y),
                (r.right(), r.cy()),
                (r.right() - ins, r.bottom()),
                (r.x + ins, r.bottom()),
                (r.x, r.cy()),
            ];
            xml.polygon(&pts, base);
        }
        NodeShape::Asymmetric => {
            let ins = SKEW;
            let pts = [
                (r.x, r.y),
                (r.right() - ins, r.y),
                (r.right(), r.cy()),
                (r.right() - ins, r.bottom()),
                (r.x, r.bottom()),
                (r.x + ins * 0.6, r.cy()),
            ];
            xml.polygon(&pts, base);
        }
        NodeShape::Parallelogram => {
            let sk = SKEW;
            let pts = [
                (r.x + sk, r.y),
                (r.right(), r.y),
                (r.right() - sk, r.bottom()),
                (r.x, r.bottom()),
            ];
            xml.polygon(&pts, base);
        }
        NodeShape::ParallelogramAlt => {
            let sk = SKEW;
            let pts = [
                (r.x, r.y),
                (r.right() - sk, r.y),
                (r.right(), r.bottom()),
                (r.x + sk, r.bottom()),
            ];
            xml.polygon(&pts, base);
        }
        NodeShape::Trapezoid => {
            let sk = SKEW;
            let pts = [
                (r.x + sk, r.y),
                (r.right() - sk, r.y),
                (r.right(), r.bottom()),
                (r.x, r.bottom()),
            ];
            xml.polygon(&pts, base);
        }
        NodeShape::TrapezoidAlt => {
            let sk = SKEW;
            let pts = [
                (r.x, r.y),
                (r.right(), r.y),
                (r.right() - sk, r.bottom()),
                (r.x + sk, r.bottom()),
            ];
            xml.polygon(&pts, base);
        }
    }
    if details.is_empty() {
        let ty = if shape == NodeShape::Cylinder {
            r.cy() + 3.0
        } else {
            r.cy()
        };
        draw_multiline(
            xml,
            (r.cx(), ty),
            label,
            18.0,
            TextSpec::sans(13.0, pal.fg, 500, "middle"),
        );
    } else {
        let head_h = 28.0;
        xml.text(
            r.cx(),
            r.y + head_h * 0.5,
            label,
            TextSpec::sans(13.0, pal.fg, 600, "middle"),
        );
        xml.line(
            (r.x, r.y + head_h),
            (r.right(), r.y + head_h),
            Paint::stroke(pal.border, 1.0),
        );
        let mut y = r.y + head_h + 12.0;
        for d in details {
            for part in split_label_lines(d) {
                xml.text(
                    r.x + 12.0,
                    y,
                    part,
                    TextSpec::sans(11.5, pal.fg.mix(pal.muted, 0.30), 400, "start"),
                );
                y += 16.0;
            }
        }
    }
}

/// Draws the folded-corner box used for notes.
pub(super) fn draw_note_box(xml: &mut XmlBuf, r: LayoutRect, pal: &DiagramPalette) {
    let fold = 7.0;
    let (x, y) = (r.right() - fold, r.y + fold);
    xml.polygon(
        &[
            (r.x, r.y),
            (x, r.y),
            (r.right(), y),
            (r.right(), r.bottom()),
            (r.x, r.bottom()),
        ],
        Paint::fill_stroke(pal.surface, pal.border, 1.1),
    );
    let corner = format!("M{x:.2},{:.2} L{x:.2},{y:.2} L{:.2},{y:.2}", r.y, r.right());
    xml.path(&corner, Paint::stroke(pal.border, 0.9));
}

fn draw_edges(
    xml: &mut XmlBuf,
    edges: &[FlowEdge],
    layout: &GraphLayout,
    pal: &DiagramPalette,
    deadline: &mut Deadline,
) -> Result<(), DiagramError> {
    let drawn = || {
        edges
            .iter()
            .zip(&layout.routes)
            .filter_map(|(e, r)| r.as_ref().map(|r| (e, r)))
    };
    for (e, route) in drawn() {
        deadline.check()?;
        let (sw, dash) = match e.style {
            LineStyle::Solid => (1.5, None),
            LineStyle::Dotted => (1.4, Some("5,4")),
            LineStyle::Thick => (2.8, None),
            LineStyle::Invisible => continue,
        };
        let mut d = format!("M{:.2},{:.2}", route.start.0, route.start.1);
        for step in &route.steps {
            let _ = match step {
                PathStep::Line(p) => write!(d, " L{:.2},{:.2}", p.0, p.1),
                PathStep::Curve(a, b, p) => write!(
                    d,
                    " C{:.2},{:.2} {:.2},{:.2} {:.2},{:.2}",
                    a.0, a.1, b.0, b.1, p.0, p.1
                ),
            };
        }
        xml.path(&d, Paint::stroke(pal.line, sw).with_dash(dash));
        let (start_dir, end_dir) = route.end_directions();
        draw_marker(xml, e.start_marker, route.start, start_dir, pal);
        draw_marker(xml, e.end_marker, route.end(), end_dir, pal);
    }
    for (e, route) in drawn() {
        if let (Some(text), Some(r)) = (&e.label, route.label) {
            draw_edge_label(xml, r, text, pal);
        }
        let spec = TextSpec::mono(10.5, pal.fg.mix(pal.muted, 0.35), 500, "start");
        for (text, rect) in [(&e.from_card, route.from_text), (&e.to_card, route.to_text)] {
            if let (Some(text), Some(r)) = (text, rect) {
                xml.text(r.x, r.cy(), text, spec);
            }
        }
    }
    Ok(())
}

/// Room an edge's end marks need; plain arrows need less than class and ER marks.
fn mark_stub(edges: &[FlowEdge]) -> f32 {
    let short = |m: EdgeMarker| {
        matches!(
            m,
            EdgeMarker::None | EdgeMarker::Arrow | EdgeMarker::OpenArrow
        )
    };
    if edges
        .iter()
        .all(|e| short(e.start_marker) && short(e.end_marker))
    {
        ARROW_STUB
    } else {
        MARK_STUB
    }
}

fn draw_edge_label(xml: &mut XmlBuf, r: LayoutRect, label: &str, pal: &DiagramPalette) {
    xml.rect(
        r,
        4.0,
        Paint::fill_stroke(pal.bg, pal.border.with_alpha(0.65), 1.0),
    );
    draw_multiline(
        xml,
        (r.cx(), r.cy()),
        label,
        15.0,
        TextSpec::sans(11.5, pal.fg.mix(pal.muted, 0.35), 500, "middle"),
    );
}

fn draw_card_box(
    xml: &mut XmlBuf,
    r: LayoutRect,
    head_h: f32,
    has_body: bool,
    pal: &DiagramPalette,
) {
    let rad = 6.0f32.min(head_h * 0.5).min(r.w * 0.5);
    xml.rect(r, rad, Paint::fill(pal.surface_alt));
    if has_body {
        let d = format!(
            "M{x},{yr} Q{x},{y} {xr},{y} L{xrr},{y} Q{x2},{y} {x2},{yr} L{x2},{yh} L{x},{yh} Z",
            x = r.x,
            y = r.y,
            xr = r.x + rad,
            yr = r.y + rad,
            xrr = r.right() - rad,
            x2 = r.right(),
            yh = r.y + head_h,
        );
        xml.path(&d, Paint::fill(pal.surface));
        xml.line(
            (r.x, r.y + head_h),
            (r.right(), r.y + head_h),
            Paint::stroke(pal.border, 1.1),
        );
    } else {
        xml.rect(r, rad, Paint::fill(pal.surface));
    }
    xml.rect(r, rad, Paint::stroke(pal.border, 1.4));
}

/// Renders a parsed UML class diagram to SVG.
pub(crate) fn render_class_svg(
    cd: &ClassDiagram,
    pal: &DiagramPalette,
    svg_limit: usize,
    deadline: &mut Deadline,
) -> Result<(String, GraphLayout), DiagramError> {
    let row_h = 18.0;
    let mut sizes: Vec<(f32, f32)> = cd
        .classes
        .iter()
        .map(|c| {
            let mut w = estimate_text_width(&c.label, 13.0, false, true) + 28.0;
            if let Some(ref st) = c.stereotype {
                w = w.max(
                    estimate_text_width(&format!("\u{00ab}{st}\u{00bb}"), 11.0, false, false)
                        + 24.0,
                );
            }
            for m in c.attributes.iter().chain(&c.methods) {
                w = w.max(estimate_text_width(m, 11.5, true, false) + 24.0);
            }
            let head_h = if c.stereotype.is_some() { 42.0 } else { 30.0 };
            let attr_h = if c.attributes.is_empty() {
                0.0
            } else {
                c.attributes.len() as f32 * row_h + 10.0
            };
            let meth_h = if c.methods.is_empty() {
                0.0
            } else {
                c.methods.len() as f32 * row_h + 10.0
            };
            (w.max(120.0), (head_h + attr_h + meth_h).max(38.0))
        })
        .collect();
    let mut sgs: Vec<Option<usize>> = cd.classes.iter().map(|c| c.namespace).collect();
    let mut shapes = vec![NodeShape::Rect; cd.classes.len()];
    let mut edges = cd.edges.clone();
    for (class, text) in &cd.notes {
        if let Some(from) = *class {
            edges.push(FlowEdge {
                from,
                to: sizes.len(),
                label: None,
                style: LineStyle::Dotted,
                start_marker: EdgeMarker::None,
                end_marker: EdgeMarker::None,
                from_card: None,
                to_card: None,
                from_group: None,
                to_group: None,
            });
        }
        sizes.push(size_flow_node(text, &[], NodeShape::Note));
        sgs.push(class.and_then(|c| cd.classes[c].namespace));
        shapes.push(NodeShape::Note);
    }
    let layout = layout_layered(
        &LayoutInput {
            sizes: &sizes,
            shapes: &shapes,
            node_group: &sgs,
            groups: &cd.namespaces,
            edges: &edges,
            direction: cd.direction,
            title: cd.title.as_deref(),
            stub: mark_stub(&edges),
        },
        deadline,
    )?;
    let mut xml = XmlBuf::new(svg_limit);
    xml.open_root(layout.width, layout.height, pal.bg);
    draw_title(&mut xml, layout.width, cd.title.as_deref(), pal);
    draw_subgraphs(&mut xml, &cd.namespaces, &layout, pal, false);
    draw_edges(&mut xml, &edges, &layout, pal, deadline)?;
    for (i, (_, text)) in cd.notes.iter().enumerate() {
        let r = layout.nodes[cd.classes.len() + i];
        draw_flow_node(&mut xml, r, text, &[], NodeShape::Note, pal);
    }

    for (i, cls) in cd.classes.iter().enumerate() {
        let r = layout.nodes[i];
        let head_h = if cls.stereotype.is_some() { 42.0 } else { 30.0 };
        let has_body = !cls.attributes.is_empty() || !cls.methods.is_empty();
        draw_card_box(&mut xml, r, head_h, has_body, pal);
        if let Some(ref st) = cls.stereotype {
            xml.text(
                r.cx(),
                r.y + 13.0,
                &format!("\u{00ab}{st}\u{00bb}"),
                TextSpec::sans(10.5, pal.fg.mix(pal.muted, 0.35), 400, "middle"),
            );
            xml.text(
                r.cx(),
                r.y + 29.0,
                &cls.label,
                TextSpec::sans(13.0, pal.fg, 600, "middle"),
            );
        } else {
            xml.text(
                r.cx(),
                r.y + 15.5,
                &cls.label,
                TextSpec::sans(13.0, pal.fg, 600, "middle"),
            );
        }
        let member_spec = TextSpec::mono(11.5, pal.fg, 400, "start");
        let mut y = r.y + head_h;
        if !cls.attributes.is_empty() {
            for (ai, attr) in cls.attributes.iter().enumerate() {
                xml.text(r.x + 12.0, y + 14.0 + ai as f32 * row_h, attr, member_spec);
            }
            y += cls.attributes.len() as f32 * row_h + 10.0;
            if !cls.methods.is_empty() {
                xml.line((r.x, y), (r.right(), y), Paint::stroke(pal.border, 1.0));
            }
        }
        for (mi, meth) in cls.methods.iter().enumerate() {
            xml.text(r.x + 12.0, y + 14.0 + mi as f32 * row_h, meth, member_spec);
        }
    }
    xml.close_root();
    Ok((xml.finish()?, layout))
}

/// Renders a parsed ER diagram to SVG.
pub(crate) fn render_er_svg(
    er: &ErDiagram,
    pal: &DiagramPalette,
    svg_limit: usize,
    deadline: &mut Deadline,
) -> Result<(String, GraphLayout), DiagramError> {
    let row_h = 21.0;
    let head_h = 30.0;
    let col_widths: Vec<[f32; 4]> = er
        .entities
        .iter()
        .map(|e| {
            let tw = e
                .attributes
                .iter()
                .map(|a| estimate_text_width(&a.kind, 11.0, true, false))
                .fold(0.0f32, f32::max);
            let nw = e
                .attributes
                .iter()
                .map(|a| estimate_text_width(&a.name, 11.5, true, false))
                .fold(0.0f32, f32::max);
            let kw = e
                .attributes
                .iter()
                .filter_map(|a| a.key.as_deref())
                .map(|k| estimate_text_width(k, 9.5, true, true) + 10.0)
                .fold(0.0f32, f32::max);
            let cw = e
                .attributes
                .iter()
                .filter_map(|a| a.comment.as_deref())
                .map(|c| estimate_text_width(c, 11.0, false, false) + 14.0)
                .fold(0.0f32, f32::max);
            [tw, nw, kw, cw]
        })
        .collect();
    let sizes: Vec<(f32, f32)> = er
        .entities
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let [tw, nw, kw, cw] = col_widths[i];
            let title_w = estimate_text_width(&e.label, 12.5, false, true) + 28.0;
            let body_w = if e.attributes.is_empty() {
                0.0
            } else {
                tw + nw + kw + cw + 36.0 + if kw > 0.0 { 10.0 } else { 0.0 }
            };
            let pad = if e.attributes.is_empty() { 0.0 } else { 6.0 };
            (
                title_w.max(body_w).max(120.0),
                head_h + e.attributes.len() as f32 * row_h + pad,
            )
        })
        .collect();
    let sgs = vec![None; er.entities.len()];
    let shapes = vec![NodeShape::Rect; er.entities.len()];
    let layout = layout_layered(
        &LayoutInput {
            sizes: &sizes,
            shapes: &shapes,
            node_group: &sgs,
            groups: &[],
            edges: &er.edges,
            direction: er.direction,
            title: er.title.as_deref(),
            stub: mark_stub(&er.edges),
        },
        deadline,
    )?;
    let mut xml = XmlBuf::new(svg_limit);
    xml.open_root(layout.width, layout.height, pal.bg);
    draw_title(&mut xml, layout.width, er.title.as_deref(), pal);
    draw_edges(&mut xml, &er.edges, &layout, pal, deadline)?;

    for (i, ent) in er.entities.iter().enumerate() {
        let r = layout.nodes[i];
        let [tw, nw, ..] = col_widths[i];
        draw_card_box(&mut xml, r, head_h, !ent.attributes.is_empty(), pal);
        xml.text(
            r.cx(),
            r.y + head_h * 0.5,
            &ent.label,
            TextSpec::sans(12.5, pal.fg, 600, "middle"),
        );
        for (ri, attr) in ent.attributes.iter().enumerate() {
            let ry = r.y + head_h + ri as f32 * row_h + 2.0;
            if ri % 2 == 1 {
                xml.rect(
                    LayoutRect::new(r.x + 1.0, ry, r.w - 2.0, row_h),
                    0.0,
                    Paint::fill(pal.surface.with_alpha(0.45)),
                );
            }
            let cy = ry + row_h * 0.5;
            xml.text(
                r.x + 12.0,
                cy,
                &attr.kind,
                TextSpec::mono(11.0, pal.muted, 400, "start"),
            );
            xml.text(
                r.x + 24.0 + tw,
                cy,
                &attr.name,
                TextSpec::mono(11.5, pal.fg, 400, "start"),
            );
            if let Some(ref comment) = attr.comment {
                xml.text(
                    r.x + 38.0 + tw + nw,
                    cy,
                    comment,
                    TextSpec::sans(11.0, pal.muted, 400, "start"),
                );
            }
            if let Some(ref key) = attr.key {
                let bw = estimate_text_width(key, 9.5, true, true) + 8.0;
                xml.rect(
                    LayoutRect::new(r.right() - bw - 10.0, cy - 7.5, bw, 15.0),
                    3.0,
                    Paint::fill(pal.accent.with_alpha(0.16)),
                );
                xml.text(
                    r.right() - bw * 0.5 - 10.0,
                    cy,
                    key,
                    TextSpec::mono(9.5, pal.accent, 600, "middle"),
                );
            }
        }
    }
    xml.close_root();
    Ok((xml.finish()?, layout))
}
