//! Intermediate representation, limits, and shared parsing helpers for native
//! Mermaid and fenced SVG diagrams.

use std::time::{Duration, Instant};

/// Maximum accepted raw fence source length (`64 KiB`).
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// Maximum graph nodes (or sequence participants, pie slices, gantt tasks).
pub const MAX_NODES: usize = 256;
/// Maximum graph edges (or sequence messages/notes, class/ER relations).
pub const MAX_EDGES: usize = 512;
/// Maximum nested container depth (subgraphs, composite states, fragments).
pub const MAX_SUBGRAPH_DEPTH: usize = 8;
/// Maximum generated or sanitized SVG document size (`512 KiB`).
pub const MAX_SVG_BYTES: usize = 512 * 1024;
/// Maximum intrinsic width or height accepted for raw fenced SVG input.
pub const MAX_SVG_INTRINSIC_DIM: f32 = 4096.0;
/// Maximum element count inside a raw fenced SVG document.
pub const MAX_SVG_ELEMENTS: usize = 2048;
/// Maximum nesting depth inside a raw fenced SVG document.
pub const MAX_SVG_DEPTH: usize = 64;
/// Maximum raster output width or height in physical pixels.
pub const MAX_RASTER_DIM: u32 = 2048;
/// Maximum total raster output pixels (`2048 * 2048`).
pub const MAX_RASTER_PIXELS: u64 = 2048 * 2048;
/// Default cooperative time budget per diagram render.
pub const MAX_RENDER_TIME: Duration = Duration::from_millis(250);
/// Maximum lines processed from a single Mermaid diagram.
pub const MAX_LINES: usize = 4096;

/// Configurable hard bounds enforced during parse, layout, emission, and rasterization.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderLimits {
    pub max_source_bytes: usize,
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_subgraph_depth: usize,
    pub max_svg_bytes: usize,
    pub max_svg_intrinsic_dim: f32,
    pub max_raster_dim: u32,
    pub max_raster_pixels: u64,
    pub max_time: Duration,
}

impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: MAX_SOURCE_BYTES,
            max_nodes: MAX_NODES,
            max_edges: MAX_EDGES,
            max_subgraph_depth: MAX_SUBGRAPH_DEPTH,
            max_svg_bytes: MAX_SVG_BYTES,
            max_svg_intrinsic_dim: MAX_SVG_INTRINSIC_DIM,
            max_raster_dim: MAX_RASTER_DIM,
            max_raster_pixels: MAX_RASTER_PIXELS,
            max_time: MAX_RENDER_TIME,
        }
    }
}

/// Fenced code language handled by the native diagram renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FenceKind {
    Mermaid,
    Svg,
}

/// Classifies a fenced code block language tag (ASCII case-insensitive).
///
/// Mirrors Hermes Desktop: `mermaid` (plus `mmd` alias) and `svg`.
pub fn classify_fence(lang: Option<&str>) -> Option<FenceKind> {
    let raw = lang?.split(',').next()?.trim();
    if raw.eq_ignore_ascii_case("mermaid") || raw.eq_ignore_ascii_case("mmd") {
        Some(FenceKind::Mermaid)
    } else if raw.eq_ignore_ascii_case("svg") {
        Some(FenceKind::Svg)
    } else {
        None
    }
}

/// Failure reason causing a fence to fall back to the normal highlighted code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagramError {
    Empty,
    SourceTooLarge,
    TooManyNodes,
    TooManyEdges,
    NestingTooDeep,
    SvgTooLarge,
    DimensionsTooLarge,
    Timeout,
    Unsupported,
    UnsupportedMath,
    UnsafeSvg,
    InvalidSyntax,
    RasterFailed,
}

/// Cooperative deadline checked throughout parse, layout, and emission.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadline {
    start: Instant,
    budget: Duration,
    ticks: u32,
}

impl Deadline {
    pub(crate) fn start(budget: Duration) -> Result<Self, DiagramError> {
        if budget.is_zero() {
            return Err(DiagramError::Timeout);
        }
        Ok(Self {
            start: Instant::now(),
            budget,
            ticks: 0,
        })
    }

    #[inline]
    pub(crate) fn check(&mut self) -> Result<(), DiagramError> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(32) && self.start.elapsed() >= self.budget {
            return Err(DiagramError::Timeout);
        }
        Ok(())
    }

    pub(crate) fn check_now(&self) -> Result<(), DiagramError> {
        if self.start.elapsed() >= self.budget {
            return Err(DiagramError::Timeout);
        }
        Ok(())
    }
}

/// Primary flow direction for layered diagrams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    TopDown,
    BottomTop,
    LeftRight,
    RightLeft,
}

impl Direction {
    pub(crate) fn parse(token: &str) -> Option<Self> {
        if token.eq_ignore_ascii_case("TD") || token.eq_ignore_ascii_case("TB") {
            Some(Self::TopDown)
        } else if token.eq_ignore_ascii_case("BT") {
            Some(Self::BottomTop)
        } else if token.eq_ignore_ascii_case("LR") {
            Some(Self::LeftRight)
        } else if token.eq_ignore_ascii_case("RL") {
            Some(Self::RightLeft)
        } else {
            None
        }
    }

    pub(crate) const fn is_horizontal(self) -> bool {
        matches!(self, Self::LeftRight | Self::RightLeft)
    }

    pub(crate) const fn is_reversed(self) -> bool {
        matches!(self, Self::BottomTop | Self::RightLeft)
    }
}

/// Visual shape of a node in a flowchart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NodeShape {
    #[default]
    Rect,
    Rounded,
    Stadium,
    Subroutine,
    Cylinder,
    Circle,
    DoubleCircle,
    Diamond,
    Hexagon,
    Asymmetric,
    Parallelogram,
    ParallelogramAlt,
    Trapezoid,
    TrapezoidAlt,
    StateStart,
    StateEnd,
    StateFork,
    Note,
}

/// Visual line stroke style for edges and sequence arrows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineStyle {
    #[default]
    Solid,
    Dotted,
    Thick,
    Invisible,
}

/// Visual marker drawn at an edge endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EdgeMarker {
    #[default]
    None,
    Arrow,
    OpenArrow,
    Circle,
    Cross,
    HollowTriangle,
    FilledDiamond,
    HollowDiamond,
    ErOnlyOne,
    ErZeroOrOne,
    ErOneOrMore,
    ErZeroOrMore,
}

/// A flowchart or state-diagram node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowNode {
    pub id: String,
    pub label: String,
    pub shape: NodeShape,
    pub subgraph: Option<usize>,
    pub detail_lines: Vec<String>,
}

/// A directed or undirected edge between two node indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowEdge {
    pub from: usize,
    pub to: usize,
    pub label: Option<String>,
    pub style: LineStyle,
    pub start_marker: EdgeMarker,
    pub end_marker: EdgeMarker,
    pub from_card: Option<String>,
    pub to_card: Option<String>,
    /// Container the edge really starts at; `from` is then only one of its members.
    pub from_group: Option<usize>,
    /// Container the edge really ends at; `to` is then only one of its members.
    pub to_group: Option<usize>,
}

/// A grouping container (subgraph, composite state, or class namespace).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subgraph {
    pub id: String,
    pub title: String,
    pub parent: Option<usize>,
    pub direction: Option<Direction>,
    pub members: Vec<usize>,
}

/// Parsed flowchart or state graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowGraph {
    pub title: Option<String>,
    pub direction: Direction,
    pub nodes: Vec<FlowNode>,
    pub edges: Vec<FlowEdge>,
    pub subgraphs: Vec<Subgraph>,
    pub is_state: bool,
}

impl FlowGraph {
    pub(crate) fn find_node(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    pub(crate) fn ensure_node(
        &mut self,
        id: &str,
        label: Option<&str>,
        shape: Option<NodeShape>,
        subgraph: Option<usize>,
        limits: &RenderLimits,
    ) -> Result<usize, DiagramError> {
        if let Some(idx) = self.find_node(id) {
            if let Some(lbl) = label {
                self.nodes[idx].label = lbl.to_owned();
            }
            if let Some(sh) = shape {
                self.nodes[idx].shape = sh;
            }
            if self.nodes[idx].subgraph.is_none()
                && let Some(sg) = subgraph
            {
                self.nodes[idx].subgraph = Some(sg);
                self.subgraphs[sg].members.push(idx);
            }
            return Ok(idx);
        }
        if self.nodes.len() >= limits.max_nodes {
            return Err(DiagramError::TooManyNodes);
        }
        let idx = self.nodes.len();
        self.nodes.push(FlowNode {
            id: id.to_owned(),
            label: label.unwrap_or(id).to_owned(),
            shape: shape.unwrap_or_default(),
            subgraph,
            detail_lines: Vec::new(),
        });
        if let Some(sg) = subgraph {
            self.subgraphs[sg].members.push(idx);
        }
        Ok(idx)
    }

    fn is_in_subgraph(&self, mut sg: Option<usize>, ancestor: usize) -> bool {
        let mut steps = 0;
        while let Some(cur) = sg {
            if cur == ancestor {
                return true;
            }
            steps += 1;
            if steps > self.subgraphs.len() {
                break;
            }
            sg = self.subgraphs[cur].parent;
        }
        false
    }

    /// First node inside container `sg`, at any depth.
    fn first_member(&self, sg: usize) -> Option<usize> {
        (0..self.nodes.len()).find(|&i| self.is_in_subgraph(self.nodes[i].subgraph, sg))
    }

    /// Points edges written against a container id at the container itself.
    ///
    /// The parsers create a stand-in node for such an id. It is removed here once a container
    /// with that id exists; an empty container keeps its node and loses its frame.
    pub(crate) fn resolve_containers(&mut self) -> Result<(), DiagramError> {
        let mut target: Vec<Option<usize>> = vec![None; self.nodes.len()];
        for (g, sg) in self.subgraphs.iter().enumerate() {
            for (i, node) in self.nodes.iter().enumerate() {
                if node.id != sg.id {
                    continue;
                }
                if !self.is_in_subgraph(node.subgraph, g) && node.detail_lines.is_empty() {
                    target[i] = Some(g);
                } else if self.is_state {
                    return Err(DiagramError::Unsupported);
                }
            }
        }
        let real: Vec<bool> = target.iter().map(Option::is_none).collect();
        let filled = |g: usize| {
            (0..self.nodes.len()).any(|i| real[i] && self.is_in_subgraph(self.nodes[i].subgraph, g))
        };
        let keep: Vec<bool> = (0..self.subgraphs.len()).map(filled).collect();
        // An empty container becomes a plain box with its title.
        for g in (0..self.subgraphs.len()).filter(|&g| !keep[g]) {
            let sg = &self.subgraphs[g];
            let (id, title, mut parent) = (sg.id.clone(), sg.title.clone(), sg.parent);
            while let Some(p) = parent.filter(|&p| !keep[p]) {
                parent = self.subgraphs[p].parent;
            }
            if let Some(i) = target.iter().position(|&t| t == Some(g)) {
                target[i] = None;
                self.nodes[i].label = title;
                self.nodes[i].subgraph = parent;
            } else {
                target.push(None);
                self.nodes.push(FlowNode {
                    id,
                    label: title,
                    shape: NodeShape::Rect,
                    subgraph: parent,
                    detail_lines: Vec::new(),
                });
            }
        }
        let mut new_group = vec![usize::MAX; keep.len()];
        for (new, old) in (0..keep.len()).filter(|&g| keep[g]).enumerate() {
            new_group[old] = new;
        }
        // Drop the stand-ins and renumber.
        let mut new_node = vec![usize::MAX; self.nodes.len()];
        let mut nodes = Vec::with_capacity(self.nodes.len());
        for (i, mut node) in std::mem::take(&mut self.nodes).into_iter().enumerate() {
            if target[i].is_none() {
                new_node[i] = nodes.len();
                node.subgraph = node.subgraph.map(|g| new_group[g]);
                nodes.push(node);
            }
        }
        self.nodes = nodes;
        let mut g = 0;
        self.subgraphs.retain(|_| {
            g += 1;
            keep[g - 1]
        });
        for (g, sg) in self.subgraphs.iter_mut().enumerate() {
            sg.parent = sg.parent.map(|p| new_group[p]);
            sg.members = (0..self.nodes.len())
                .filter(|&i| self.nodes[i].subgraph == Some(g))
                .collect();
        }
        let resolved: Vec<(usize, Option<usize>)> = (0..target.len())
            .map(|i| match target[i] {
                Some(g) => {
                    let g = new_group[g];
                    (self.first_member(g).unwrap_or(0), Some(g))
                }
                None => (new_node[i], None),
            })
            .collect();
        for e in &mut self.edges {
            (e.from, e.from_group) = resolved[e.from];
            (e.to, e.to_group) = resolved[e.to];
        }
        // An edge between a container and something inside it has no honest drawing here.
        let around = |node: usize, g: Option<usize>| match g {
            Some(g) => self.group_path(Some(g)),
            None => self.group_path(self.nodes[node].subgraph),
        };
        let nested = self.edges.iter().any(|e| {
            e.from_group
                .is_some_and(|g| around(e.to, e.to_group).contains(&g))
                || e.to_group
                    .is_some_and(|g| around(e.from, e.from_group).contains(&g))
        });
        if nested {
            return Err(DiagramError::Unsupported);
        }
        Ok(())
    }

    fn group_path(&self, mut sg: Option<usize>) -> Vec<usize> {
        let mut path = Vec::new();
        while let Some(g) = sg.filter(|_| path.len() <= self.subgraphs.len()) {
            path.push(g);
            sg = self.subgraphs[g].parent;
        }
        path
    }
}

/// Sequence diagram participant kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticipantKind {
    Box,
    Actor,
}

/// Sequence diagram lifeline participant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeqParticipant {
    pub id: String,
    pub label: String,
    pub kind: ParticipantKind,
}

/// Sequence diagram arrow style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqArrow {
    SolidLine,
    DottedLine,
    SolidArrow,
    DottedArrow,
    SolidCross,
    DottedCross,
    SolidAsync,
    DottedAsync,
    SolidBi,
    DottedBi,
}

/// Placement for a sequence diagram note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotePos {
    LeftOf(usize),
    RightOf(usize),
    Over(usize, usize),
}

/// Activation change attached to a sequence message arrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    None,
    Activate,
    Deactivate,
}

/// One chronological item inside a sequence diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeqEvent {
    Message {
        from: usize,
        to: usize,
        arrow: SeqArrow,
        text: String,
        activation: Activation,
        /// Shown at the arrow when `autonumber` is on.
        number: Option<u32>,
    },
    Note {
        pos: NotePos,
        text: String,
    },
    Activate(usize),
    Deactivate(usize),
    BlockStart {
        kind: String,
        label: String,
    },
    BlockDivider {
        kind: String,
        label: String,
    },
    BlockEnd,
}

/// Parsed sequence diagram.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SequenceDiagram {
    pub title: Option<String>,
    /// `true` when any part of the diagram is numbered.
    pub autonumber: bool,
    pub participants: Vec<SeqParticipant>,
    pub events: Vec<SeqEvent>,
}

/// One class box inside a class diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassDef {
    pub id: String,
    pub label: String,
    pub stereotype: Option<String>,
    pub attributes: Vec<String>,
    pub methods: Vec<String>,
    pub namespace: Option<usize>,
}

/// Parsed UML class diagram.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassDiagram {
    pub title: Option<String>,
    pub direction: Direction,
    pub classes: Vec<ClassDef>,
    pub edges: Vec<FlowEdge>,
    pub namespaces: Vec<Subgraph>,
    /// Notes, each with the class it is attached to.
    pub notes: Vec<(Option<usize>, String)>,
}

/// One attribute row inside an ER entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErAttribute {
    pub kind: String,
    pub name: String,
    pub key: Option<String>,
    pub comment: Option<String>,
}

/// One entity box inside an ER diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErEntity {
    pub id: String,
    pub label: String,
    pub attributes: Vec<ErAttribute>,
}

/// Parsed entity-relationship diagram.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErDiagram {
    pub title: Option<String>,
    pub direction: Direction,
    pub entities: Vec<ErEntity>,
    pub edges: Vec<FlowEdge>,
}

/// One slice of a pie chart.
#[derive(Clone, Debug, PartialEq)]
pub struct PieSlice {
    pub label: String,
    pub value: f64,
}

/// Parsed pie chart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PieChart {
    pub title: Option<String>,
    pub show_data: bool,
    pub slices: Vec<PieSlice>,
}

/// Visual status tag on a Gantt chart task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GanttStatus {
    #[default]
    Normal,
    Done,
    Active,
    Crit,
    Milestone,
}

/// Resolved Gantt chart task bar (in fractional days from an arbitrary civil epoch).
#[derive(Clone, Debug, PartialEq)]
pub struct GanttTask {
    pub id: Option<String>,
    pub label: String,
    pub section: String,
    pub status: GanttStatus,
    pub start_day: f64,
    pub duration_days: f64,
}

/// Parsed Gantt chart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GanttChart {
    pub title: Option<String>,
    pub date_format: String,
    pub tasks: Vec<GanttTask>,
}

/// Top-level parsed Mermaid diagram.
#[derive(Clone, Debug, PartialEq)]
pub enum Diagram {
    Flow(FlowGraph),
    Sequence(SequenceDiagram),
    Class(ClassDiagram),
    Er(ErDiagram),
    Pie(PieChart),
    Gantt(GanttChart),
}

impl Diagram {
    pub fn title(&self) -> Option<&str> {
        match self {
            Self::Flow(g) => g.title.as_deref(),
            Self::Sequence(s) => s.title.as_deref(),
            Self::Class(c) => c.title.as_deref(),
            Self::Er(e) => e.title.as_deref(),
            Self::Pie(p) => p.title.as_deref(),
            Self::Gantt(g) => g.title.as_deref(),
        }
    }
}

/// Preprocessed Mermaid source lines plus optional frontmatter/header title.
pub(crate) struct Preprocessed {
    pub(crate) title: Option<String>,
    pub(crate) lines: Vec<String>,
}

pub(crate) use super::text::{
    clean_label, consume_metadata_line, parse_quoted, split_colon_outside_quotes,
    split_label_lines, split_statements, strip_ascii_ci_prefix, strip_keyword, unquote,
};

/// Normalizes line endings, strips YAML frontmatter, `%%{init:...}%%`, and `%%` comments.
pub(crate) fn preprocess(
    source: &str,
    limits: &RenderLimits,
) -> Result<Preprocessed, DiagramError> {
    if source.len() > limits.max_source_bytes {
        return Err(DiagramError::SourceTooLarge);
    }
    if source.contains('\0') {
        return Err(DiagramError::InvalidSyntax);
    }
    let trimmed = source.strip_prefix('\u{feff}').unwrap_or(source);
    let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.lines().collect();
    if raw_lines.len() > MAX_LINES {
        return Err(DiagramError::SourceTooLarge);
    }
    let mut title: Option<String> = None;
    let mut idx = 0usize;
    while idx < raw_lines.len() && raw_lines[idx].trim().is_empty() {
        idx += 1;
    }
    // Optional YAML frontmatter (`---\ntitle: ...\n---`).
    if raw_lines.get(idx).is_some_and(|l| l.trim() == "---") {
        idx += 1;
        let mut closed = false;
        while idx < raw_lines.len() {
            let line = raw_lines[idx].trim();
            idx += 1;
            if line == "---" {
                closed = true;
                break;
            }
            if let Some(rest) = strip_ascii_ci_prefix(line, "title:") {
                let t = unquote(rest.trim());
                if !t.is_empty() {
                    title = Some(t);
                }
            }
        }
        if !closed {
            return Err(DiagramError::InvalidSyntax);
        }
    }
    let mut lines = Vec::new();
    let mut in_directive = false;
    while idx < raw_lines.len() {
        let mut line = raw_lines[idx];
        idx += 1;
        if in_directive {
            if let Some(end) = line.find("}%%") {
                line = &line[end + 3..];
                in_directive = false;
            } else {
                continue;
            }
        }
        let cleaned = strip_inline_directives_and_comment(line, &mut in_directive);
        let t = cleaned.trim();
        if !t.is_empty() {
            lines.push(t.to_owned());
        }
    }
    if in_directive {
        return Err(DiagramError::InvalidSyntax);
    }
    if lines.is_empty() {
        return Err(DiagramError::Empty);
    }
    Ok(Preprocessed { title, lines })
}

fn strip_inline_directives_and_comment(line: &str, in_directive: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push_str(&line[i..i + 2]);
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_quote = Some(b);
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'%' && bytes.get(i + 1) == Some(&b'%') {
            if bytes.get(i + 2) == Some(&b'{') {
                if let Some(end) = line[i + 3..].find("}%%") {
                    i += 3 + end + 3;
                    continue;
                }
                *in_directive = true;
                break;
            }
            break;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
