//! Geometry checks on finished drawings: no line behind an unrelated box, no line through a
//! text, no overlapping or clipped texts, nothing dropped.

use usvg::Tree;
use usvg::roxmltree::{Document, Node};
use wings_ui::Theme;

use super::layout::{EdgeRoute, GraphLayout, LayoutRect, PathStep};
use super::model::{
    Deadline, Diagram, FenceKind, FlowEdge, LineStyle, RenderLimits, SeqEvent, Subgraph,
};
use super::raster::rasterize_svg;
use super::stress_cases::CASES;
use super::xml::DiagramPalette;
use super::{parse_mermaid, render_diagram_to_png, svg, svg_charts, svg_seq};

fn roomy() -> RenderLimits {
    // Debug builds on a loaded machine; the time limit has its own test.
    RenderLimits {
        max_time: std::time::Duration::from_secs(60),
        ..Default::default()
    }
}

/// Layout, edges, containers, and the container of each node.
type Graph = (
    GraphLayout,
    Vec<FlowEdge>,
    Vec<Subgraph>,
    Vec<Option<usize>>,
);

struct Drawing {
    svg: String,
    graph: Option<Graph>,
    diagram: Diagram,
}

fn draw(name: &str, src: &str) -> Drawing {
    let limits = roomy();
    let diagram = parse_mermaid(src, &limits).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    let pal = DiagramPalette::from_theme(&Theme::dark());
    let mut dl = Deadline::start(limits.max_time).expect("deadline");
    let max = limits.max_svg_bytes;
    let fail = |e| panic!("{name}: {e:?}");
    let (svg, graph) = match &diagram {
        Diagram::Flow(g) => {
            let (s, l) = svg::render_flow_svg(g, &pal, max, &mut dl).unwrap_or_else(fail);
            let of = g.nodes.iter().map(|n| n.subgraph).collect();
            (s, Some((l, g.edges.clone(), g.subgraphs.clone(), of)))
        }
        Diagram::Class(c) => {
            let (s, l) = svg::render_class_svg(c, &pal, max, &mut dl).unwrap_or_else(fail);
            let of = c.classes.iter().map(|n| n.namespace).collect();
            (s, Some((l, c.edges.clone(), c.namespaces.clone(), of)))
        }
        Diagram::Er(e) => {
            let (s, l) = svg::render_er_svg(e, &pal, max, &mut dl).unwrap_or_else(fail);
            let of = vec![None; e.entities.len()];
            (s, Some((l, e.edges.clone(), Vec::new(), of)))
        }
        Diagram::Sequence(q) => {
            let s = svg_seq::render_sequence_svg(q, &pal, max, &mut dl);
            (s.unwrap_or_else(|e| panic!("{name}: {e:?}")), None)
        }
        Diagram::Pie(p) => {
            let s = svg_charts::render_pie_svg(p, &pal, max);
            (s.unwrap_or_else(|e| panic!("{name}: {e:?}")), None)
        }
        Diagram::Gantt(g) => {
            let s = svg_charts::render_gantt_svg(g, &pal, max, &mut dl);
            (s.unwrap_or_else(|e| panic!("{name}: {e:?}")), None)
        }
    };
    Drawing {
        svg,
        graph,
        diagram,
    }
}

fn walk(route: &EdgeRoute) -> Vec<(f32, f32)> {
    let mut out = vec![route.start];
    let mut at = route.start;
    for step in &route.steps {
        for i in 1..=24 {
            let t = i as f32 / 24.0;
            let u = 1.0 - t;
            out.push(match *step {
                PathStep::Line(p) => (at.0 * u + p.0 * t, at.1 * u + p.1 * t),
                PathStep::Curve(a, b, p) => {
                    let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                    (
                        w[0] * at.0 + w[1] * a.0 + w[2] * b.0 + w[3] * p.0,
                        w[0] * at.1 + w[1] * a.1 + w[2] * b.1 + w[3] * p.1,
                    )
                }
            });
        }
        at = step.end();
    }
    out
}

fn hits(path: &[(f32, f32)], r: LayoutRect, slack: f32) -> bool {
    path.iter().any(|p| {
        p.0 > r.x + slack
            && p.0 < r.right() - slack
            && p.1 > r.y + slack
            && p.1 < r.bottom() - slack
    })
}

fn inside_of(groups: &[Subgraph], mut g: Option<usize>, target: usize) -> bool {
    while let Some(c) = g {
        if c == target {
            return true;
        }
        g = groups[c].parent;
    }
    false
}

/// Faults in how edges, boxes and labels of a layered diagram relate.
fn graph_faults(
    l: &GraphLayout,
    edges: &[FlowEdge],
    groups: &[Subgraph],
    node_group: &[Option<usize>],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut boxes: Vec<(String, LayoutRect, usize)> = Vec::new();
    for (ei, e) in edges.iter().enumerate() {
        let Some(route) = &l.routes[ei] else {
            if e.style != LineStyle::Invisible {
                out.push(format!("edge {ei} is not drawn"));
            }
            continue;
        };
        if route.label.is_some() != e.label.is_some()
            || route.from_text.is_some() != e.from_card.is_some()
            || route.to_text.is_some() != e.to_card.is_some()
        {
            out.push(format!("edge {ei} lost a text"));
        }
        for (what, r) in [
            ("label", route.label),
            ("start text", route.from_text),
            ("end text", route.to_text),
        ] {
            if let Some(r) = r {
                boxes.push((format!("{what} of edge {ei}"), r, ei));
            }
        }
    }
    for (g, r) in l.titles.iter().enumerate() {
        boxes.push((format!("title {g}"), *r, usize::MAX));
    }
    for (ei, e) in edges.iter().enumerate() {
        let Some(route) = &l.routes[ei] else { continue };
        let path = walk(route);
        for (n, r) in l.nodes.iter().enumerate() {
            let own =
                (n == e.from && e.from_group.is_none()) || (n == e.to && e.to_group.is_none());
            // Slanted outlines sit inside their own box, so an end may too, but never deep.
            let slack = if own { r.w.min(r.h) * 0.5 - 0.5 } else { 0.5 };
            if hits(&path, *r, slack) {
                out.push(format!("edge {ei} runs through node {n}"));
            }
        }
        for (what, r, owner) in &boxes {
            if *owner != ei && hits(&path, *r, 0.5) {
                out.push(format!("edge {ei} runs through {what}"));
            }
        }
        for (g, r) in l.subgraphs.iter().enumerate() {
            let related = e.from_group == Some(g)
                || e.to_group == Some(g)
                || inside_of(groups, e.from_group.or(node_group[e.from]), g)
                || inside_of(groups, e.to_group.or(node_group[e.to]), g);
            if !related && hits(&path, *r, 0.5) {
                out.push(format!("edge {ei} runs through container {g}"));
            }
        }
        if let (Some(a), Some(b)) = (route.from_text, route.label)
            && a.overlaps(b)
        {
            out.push(format!("edge {ei} texts overlap"));
        }
    }
    for (i, (what, r, _)) in boxes.iter().enumerate() {
        for (other, o, _) in &boxes[i + 1..] {
            if r.overlaps(*o) {
                out.push(format!("{what} overlaps {other}"));
            }
        }
        for (n, o) in l.nodes.iter().enumerate() {
            if r.overlaps(*o) {
                out.push(format!("{what} overlaps node {n}"));
            }
        }
    }
    for (i, a) in l.nodes.iter().enumerate() {
        for (j, b) in l.nodes.iter().enumerate().skip(i + 1) {
            if a.overlaps(*b) {
                out.push(format!("nodes {i} and {j} overlap"));
            }
        }
        for (g, r) in l.subgraphs.iter().enumerate() {
            let member = node_group
                .get(i)
                .is_some_and(|of| inside_of(groups, *of, g));
            let within =
                a.x >= r.x && a.right() <= r.right() && a.y >= r.y && a.bottom() <= r.bottom();
            if member != within && (member || a.overlaps(*r)) {
                // Class notes come after the classes and have no group entry here.
                if i < node_group.len() {
                    out.push(format!("node {i} and container {g} disagree"));
                }
            }
        }
    }
    let canvas = LayoutRect::new(0.0, 0.0, l.width, l.height);
    for (ei, route) in l.routes.iter().enumerate() {
        let Some(route) = route else { continue };
        let off = |p: &(f32, f32)| {
            p.0 < 0.0 || p.1 < 0.0 || p.0 > canvas.right() || p.1 > canvas.bottom()
        };
        if walk(route).iter().any(off) {
            out.push(format!("edge {ei} leaves the canvas"));
        }
    }
    out
}

#[derive(Debug)]
enum Shape {
    /// Something that hides what is below it.
    Cover(LayoutRect),
    Stroke(Vec<(f32, f32)>),
    Text(String, LayoutRect),
}

fn number(n: Node<'_, '_>, name: &str) -> f32 {
    n.attribute(name)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

fn path_points(d: &str) -> Vec<(f32, f32)> {
    let mut route = EdgeRoute {
        start: (0.0, 0.0),
        steps: Vec::new(),
        label: None,
        from_text: None,
        to_text: None,
    };
    let mut points: Vec<(f32, f32)> = Vec::new();
    let mut curve = Vec::new();
    let mut is_curve = false;
    for word in d.split_whitespace() {
        let op = word.chars().next().unwrap_or(' ');
        if op.is_ascii_alphabetic() {
            is_curve = op == 'C';
        }
        let mut xy = word
            .trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .split(',')
            .filter_map(|v| v.parse::<f32>().ok());
        let (Some(x), Some(y)) = (xy.next(), xy.next()) else {
            continue;
        };
        if op == 'M' {
            route.start = (x, y);
        } else if is_curve {
            curve.push((x, y));
            if let [a, b, c] = curve[..] {
                route.steps.push(PathStep::Curve(a, b, c));
                curve.clear();
            }
        } else {
            route.steps.push(PathStep::Line((x, y)));
        }
        points.push((x, y));
    }
    walk(&route)
}

/// Shapes of a drawing in paint order, with texts measured by the real text engine.
fn shapes(svg: &str) -> Vec<Shape> {
    let opt = super::raster::locked_options(None);
    let tree = Tree::from_str(svg, &opt).expect("own SVG parses");
    let mut boxes = Vec::new();
    text_boxes(tree.root(), &mut boxes);
    let mut boxes = boxes.into_iter();
    let doc = Document::parse(svg).expect("own SVG is XML");
    let mut out = Vec::new();
    for n in doc.root_element().children().filter(Node::is_element) {
        let filled = n.attribute("fill").is_some_and(|f| f != "none")
            && n.attribute("fill-opacity").is_none();
        match n.tag_name().name() {
            "rect" if filled => out.push(Shape::Cover(LayoutRect::new(
                number(n, "x"),
                number(n, "y"),
                number(n, "width"),
                number(n, "height"),
            ))),
            "line" => {
                let (a, b) = (
                    (number(n, "x1"), number(n, "y1")),
                    (number(n, "x2"), number(n, "y2")),
                );
                let at = |t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                out.push(Shape::Stroke(
                    (0..=600).map(|i| at(i as f32 / 600.0)).collect(),
                ));
            }
            "path" if !filled => {
                let d = n.attribute("d").unwrap_or("");
                if !d.contains('A') {
                    out.push(Shape::Stroke(path_points(d)));
                }
            }
            "polygon" if filled => {
                let pts: Vec<(f32, f32)> = n
                    .attribute("points")
                    .unwrap_or("")
                    .split(' ')
                    .filter_map(|p| p.split_once(','))
                    .filter_map(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))
                    .collect();
                let (mut lo, mut hi) = (pts[0], pts[0]);
                for p in pts {
                    lo = (lo.0.min(p.0), lo.1.min(p.1));
                    hi = (hi.0.max(p.0), hi.1.max(p.1));
                }
                out.push(Shape::Cover(LayoutRect::new(
                    lo.0,
                    lo.1,
                    hi.0 - lo.0,
                    hi.1 - lo.1,
                )));
            }
            "text" => {
                let text = n.text().unwrap_or("").to_owned();
                if !text.trim().is_empty() {
                    let r = boxes.next().expect("every text is measured");
                    out.push(Shape::Text(text, r));
                }
            }
            _ => {}
        }
    }
    assert!(boxes.next().is_none());
    out
}

fn text_boxes(group: &usvg::Group, out: &mut Vec<LayoutRect>) {
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => text_boxes(g, out),
            usvg::Node::Text(t) => {
                let b = t.abs_bounding_box();
                out.push(LayoutRect::new(b.x(), b.y(), b.width(), b.height()));
            }
            _ => {}
        }
    }
}

/// Faults visible in the finished SVG, whatever the diagram type.
fn drawing_faults(svg: &str) -> Vec<String> {
    let all = shapes(svg);
    let Some(Shape::Cover(canvas)) = all.first() else {
        panic!("background first");
    };
    let mut out = Vec::new();
    for (i, s) in all.iter().enumerate() {
        let Shape::Text(text, r) = s else { continue };
        if r.x < 2.0
            || r.y < 2.0
            || r.right() > canvas.right() - 2.0
            || r.bottom() > canvas.bottom() - 2.0
        {
            out.push(format!("{text:?} is cut off"));
        }
        for (j, other) in all.iter().enumerate() {
            match other {
                Shape::Text(t, o) if j > i => {
                    let slim = LayoutRect::new(o.x + 0.5, o.y + 2.0, o.w - 1.0, o.h - 4.0);
                    if r.overlaps(slim) {
                        out.push(format!("{text:?} overlaps {t:?}"));
                    }
                }
                Shape::Stroke(points) if hits(points, *r, 1.0) => {
                    let covered = j < i
                        && all[j..i].iter().any(|c| {
                            matches!(c, Shape::Cover(c) if c.x <= r.x + 1.0
                                && c.right() >= r.right() - 1.0
                                && c.y <= r.y + 1.5
                                && c.bottom() >= r.bottom() - 1.5)
                        });
                    if !covered {
                        out.push(format!("a line crosses {text:?}"));
                    }
                }
                Shape::Cover(c) if j > i && r.overlaps(*c) => {
                    out.push(format!("a box covers {text:?}"));
                }
                _ => {}
            }
        }
    }
    out
}

/// Every text of the source that must appear in the drawing.
fn expected_texts(d: &Diagram) -> Vec<String> {
    let mut out: Vec<String> = d.title().into_iter().map(str::to_owned).collect();
    let edges = |edges: &[FlowEdge], out: &mut Vec<String>| {
        for e in edges {
            out.extend(
                [&e.label, &e.from_card, &e.to_card]
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
        }
    };
    match d {
        Diagram::Flow(g) => {
            for n in &g.nodes {
                out.push(n.label.clone());
                out.extend(n.detail_lines.iter().cloned());
            }
            out.extend(g.subgraphs.iter().map(|s| s.title.clone()));
            edges(&g.edges, &mut out);
        }
        Diagram::Class(c) => {
            for k in &c.classes {
                out.push(k.label.clone());
                out.extend(k.attributes.iter().chain(&k.methods).cloned());
            }
            out.extend(c.notes.iter().map(|n| n.1.clone()));
            out.extend(c.namespaces.iter().map(|s| s.title.clone()));
            edges(&c.edges, &mut out);
        }
        Diagram::Er(e) => {
            for t in &e.entities {
                out.push(t.label.clone());
                for a in &t.attributes {
                    out.extend([a.kind.clone(), a.name.clone()]);
                    out.extend(a.key.iter().chain(&a.comment).cloned());
                }
            }
            edges(&e.edges, &mut out);
        }
        Diagram::Sequence(s) => {
            out.extend(s.participants.iter().map(|p| p.label.clone()));
            for ev in &s.events {
                match ev {
                    SeqEvent::Message { text, number, .. } => {
                        out.push(text.clone());
                        out.extend(number.map(|n| n.to_string()));
                    }
                    SeqEvent::Note { text, .. } => out.push(text.clone()),
                    SeqEvent::BlockStart { label, kind } if kind != "rect" => {
                        out.push(kind.clone());
                        if !label.is_empty() {
                            out.push(format!("[{label}]"));
                        }
                    }
                    SeqEvent::BlockDivider { label, kind } if !label.is_empty() => {
                        out.push(format!("[{kind}: {label}]"));
                    }
                    _ => {}
                }
            }
        }
        Diagram::Pie(_) => {}
        Diagram::Gantt(g) => out.extend(g.tasks.iter().map(|t| t.label.clone())),
    }
    out.iter()
        .flat_map(|t| t.split('\n'))
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect()
}

fn missing_texts(d: &Drawing) -> Vec<String> {
    let mut drawn: Vec<String> = shapes(&d.svg)
        .into_iter()
        .filter_map(|s| match s {
            Shape::Text(t, _) => Some(t),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    for want in expected_texts(&d.diagram) {
        match drawn.iter().position(|t| *t == want) {
            Some(i) => {
                drawn.swap_remove(i);
            }
            None => out.push(format!("{want:?} is not drawn")),
        }
    }
    out
}

fn faults(name: &str, src: &str) -> Vec<String> {
    let d = draw(name, src);
    let mut out = drawing_faults(&d.svg);
    out.extend(missing_texts(&d));
    if let Some((layout, edges, groups, of)) = &d.graph {
        out.extend(graph_faults(layout, edges, groups, of));
    }
    out.iter().map(|f| format!("{name}: {f}")).collect()
}

#[test]
fn agent_diagrams_are_drawn_without_faults() {
    assert!(CASES.len() == 10);
    let dump = std::env::var_os("WINGS_DUMP_MERMAID_PNGS").map(std::path::PathBuf::from);
    let mut all = Vec::new();
    for (name, src) in CASES {
        all.extend(faults(name, src));
        if let Some(dir) = &dump {
            for (variant, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
                let png = render_diagram_to_png(FenceKind::Mermaid, src, &theme, 2.0, &roomy())
                    .unwrap_or_else(|e| panic!("{name}: {e:?}"));
                std::fs::write(dir.join(format!("s-{name}-{variant}.png")), &png.png_bytes)
                    .expect("write png");
            }
        }
    }
    assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
}

#[test]
fn sample_diagrams_are_drawn_without_faults() {
    let mut all = Vec::new();
    for (name, kind, src) in super::runtime_tests::sample_diagrams() {
        if kind == FenceKind::Mermaid {
            all.extend(faults(name, src));
        }
    }
    assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
}

#[test]
fn a_relation_that_skips_a_layer_goes_around_the_table_between() {
    let src = "erDiagram\nWORKSPACE ||--o{ PROJECT : owns\nPROJECT ||--o{ TASK : tracks\n\
               WORKSPACE ||--o{ TASK : audits\nUSER ||--o{ TASK : assigned";
    assert_eq!(faults("skip", src), Vec::<String>::new());
}

#[test]
fn every_numbered_message_has_its_badge() {
    let src = "sequenceDiagram\nautonumber\nA->>B: one\nB->>B: two\nB-->>A: three\nA->>A: four";
    let d = draw("badges", src);
    let drawn = shapes(&d.svg);
    for n in 1..=4 {
        let badge = |s: &Shape| matches!(s, Shape::Text(t, _) if *t == n.to_string());
        assert_eq!(drawn.iter().filter(|s| badge(s)).count(), 1, "badge {n}");
    }
}

#[test]
fn class_members_show_generics_and_inline_stereotypes() {
    let src = "classDiagram\nclass Drawable { <<interface>> +draw(at: List~Point~) void }\n\
               class Cache {\n+Map~String, List~Int~~ rows\n~touch() void\n}\nclass Box~T~";
    let Diagram::Class(c) = parse_mermaid(src, &roomy()).expect("parse") else {
        panic!("class diagram");
    };
    assert_eq!(c.classes[0].stereotype.as_deref(), Some("interface"));
    assert_eq!(c.classes[0].methods, ["+draw(at: List<Point>) void"]);
    assert_eq!(c.classes[1].attributes, ["+Map<String, List<Int>> rows"]);
    assert_eq!(c.classes[1].methods, ["~touch() void"]);
    assert_eq!(c.classes[2].label, "Box<T>");
}

#[test]
fn long_lines_in_a_wide_state_diagram_bend_rarely() {
    let src = CASES
        .iter()
        .find(|c| c.0 == "state-composite")
        .expect("case")
        .1;
    let (layout, ..) = draw("state", src).graph.expect("graph");
    let bends: Vec<usize> = layout
        .routes
        .iter()
        .flatten()
        .map(|r| {
            r.steps
                .iter()
                .filter(|s| matches!(s, PathStep::Curve(..)))
                .count()
        })
        .collect();
    let most = bends.iter().max().copied().unwrap_or(0);
    assert!(most <= 3, "bends per line: {bends:?}");
}

/// Small deterministic generator, so a failing graph can be reproduced from its seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % below.max(1)
    }
}

fn random_flow(seed: u64) -> String {
    let mut d = Dice(seed.wrapping_mul(0x9e37_79b9) + 1);
    let dir = ["TD", "BT", "LR", "RL"][d.roll(4)];
    let nodes = 2 + d.roll(22);
    let groups = d.roll(5);
    let mut src = format!("flowchart {dir}\n");
    let shapes = [
        ("[", "]"),
        ("(", ")"),
        ("{", "}"),
        ("((", "))"),
        ("([", "])"),
        ("[(", ")]"),
        ("{{", "}}"),
        (">", "]"),
        ("[/", "/]"),
        ("[/", "\\]"),
    ];
    let mut next = 0;
    let mut open = 0;
    for g in 0..groups {
        src += &format!("subgraph g{g} [Container {g}]\n");
        for _ in 0..1 + d.roll(4) {
            if next < nodes {
                let (a, b) = shapes[d.roll(shapes.len())];
                src += &format!("n{next}{a}Node number {next}{b}\n");
                next += 1;
            }
        }
        if d.roll(3) == 0 {
            open += 1;
        } else {
            src += "end\n";
        }
    }
    src += &"end\n".repeat(open);
    for i in next..nodes {
        src += &format!("n{i}[Free {i}]\n");
    }
    for _ in 0..nodes + d.roll(nodes) {
        let end = |d: &mut Dice| {
            if groups > 0 && d.roll(12) == 0 {
                format!("g{}", d.roll(groups))
            } else {
                format!("n{}", d.roll(nodes))
            }
        };
        let (a, b) = (end(&mut d), end(&mut d));
        let label = match d.roll(4) {
            0 => "|short|",
            1 => "|a somewhat longer label|",
            _ => "",
        };
        src += &format!("{a} -->{label} {b}\n");
    }
    src
}

#[test]
fn random_graphs_are_drawn_without_faults() {
    let mut all = Vec::new();
    let mut drawn = 0;
    for seed in 0..120u64 {
        let src = random_flow(seed);
        // Links between a container and its own content fall back to the code block.
        if parse_mermaid(&src, &roomy()).is_err() {
            continue;
        }
        drawn += 1;
        let d = draw(&format!("seed {seed}"), &src);
        let (layout, edges, groups, of) = d.graph.as_ref().expect("flow");
        let found = graph_faults(layout, edges, groups, of);
        all.extend(found.iter().map(|f| format!("seed {seed}: {f}")));
    }
    assert!(drawn > 60, "only {drawn} graphs were drawable");
    assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
}

#[test]
fn stress_diagrams_rasterize_at_both_densities() {
    let pal = DiagramPalette::from_theme(&Theme::light());
    let limits = roomy();
    for (name, src) in CASES {
        let d = draw(name, src);
        for scale in [1.0, 2.0] {
            let mut dl = Deadline::start(limits.max_time).expect("deadline");
            rasterize_svg(&d.svg, false, scale, &pal, &limits, &mut dl)
                .unwrap_or_else(|e| panic!("{name} at {scale}: {e:?}"));
        }
    }
}
