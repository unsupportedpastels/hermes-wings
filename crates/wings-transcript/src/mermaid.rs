//! Native Mermaid and sanitized SVG fenced-block renderer (zero webviews).
//!
//! Renders `mermaid`, `mmd` (alias), and `svg` fenced blocks off the UI thread using a
//! pure-Rust parser, layered/chart layout engine, theme-token SVG serializer, and
//! `usvg`/`resvg`/`tiny-skia` rasterization with bundled fonts only. Any unsupported,
//! invalid, oversized, streaming, unclosed, or unsafe block falls back cleanly to the
//! normal syntax-highlighted code block.

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{AnyElement, App, Div, Window};
use wings_ui::Theme;

use crate::model::{ActionHandler, TranscriptAction};

#[path = "mermaid_budget.rs"]
mod budget;
#[path = "mermaid_cache.rs"]
pub(crate) mod cache;
#[path = "mermaid_graph.rs"]
mod graph;
#[path = "mermaid_layout.rs"]
pub(crate) mod layout;
#[path = "mermaid_modal.rs"]
mod modal;
#[path = "mermaid_model.rs"]
pub(crate) mod model;
#[path = "mermaid_order.rs"]
mod order;
#[path = "mermaid_parse_charts.rs"]
mod parse_charts;
#[path = "mermaid_parse_class.rs"]
mod parse_class;
#[path = "mermaid_parse_flow.rs"]
mod parse_flow;
#[path = "mermaid_parse_seq.rs"]
mod parse_seq;
#[path = "mermaid_parse_state_er.rs"]
mod parse_state_er;
#[path = "mermaid_place.rs"]
mod place;
#[path = "mermaid_raster.rs"]
pub(crate) mod raster;
#[path = "mermaid_shape.rs"]
mod shape;
#[path = "mermaid_svg.rs"]
mod svg;
#[path = "mermaid_svg_charts.rs"]
mod svg_charts;
#[path = "mermaid_svg_seq.rs"]
mod svg_seq;
#[path = "mermaid_text.rs"]
pub(crate) mod text;
#[path = "mermaid_view.rs"]
mod view;
#[path = "mermaid_xml.rs"]
pub(crate) mod xml;

pub use cache::{MAX_CACHE_BYTES, MAX_CACHE_ENTRIES};
pub use layout::LayoutRect;
pub use model::{
    Diagram, DiagramError, Direction, FenceKind, MAX_EDGES, MAX_LINES, MAX_NODES, MAX_RASTER_DIM,
    MAX_RASTER_PIXELS, MAX_RENDER_TIME, MAX_SOURCE_BYTES, MAX_SUBGRAPH_DEPTH, MAX_SVG_BYTES,
    MAX_SVG_DEPTH, MAX_SVG_ELEMENTS, MAX_SVG_INTRINSIC_DIM, RenderLimits, classify_fence,
};
pub use raster::RenderedPng;
pub use xml::{DiagramPalette, SvgColor};

/// Payload handed to an optional host-registered lightbox handler in `wings-app`.
#[derive(Clone, Debug)]
pub struct DiagramOpenRequest {
    pub key: String,
    pub source: String,
    pub kind: FenceKind,
    pub png_bytes: Arc<[u8]>,
    pub logical_width: f32,
    pub logical_height: f32,
    pub pixel_width: u32,
    pub pixel_height: u32,
}

/// Optional host callback overriding the built-in deferred zoom overlay.
pub type DiagramOpenHandler = Rc<dyn Fn(DiagramOpenRequest, &mut Window, &mut App)>;

/// Installs or clears an optional host-side lightbox handler for diagram clicks.
pub fn set_diagram_open_handler(handler: Option<DiagramOpenHandler>) {
    view::set_open_handler(handler);
}

/// Returns `true` while the built-in deferred diagram zoom overlay is open.
pub fn is_diagram_modal_open() -> bool {
    view::is_modal_open()
}

/// Backdrop and dialog of the open diagram overlay, for the host to mount on its window root.
pub fn render_diagram_modal(
    theme: &Theme,
    window: &Window,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Option<(AnyElement, AnyElement)> {
    let handler: ActionHandler = Rc::new(on_action);
    view::render_modal(theme, window, &handler)
}

/// Closes the built-in deferred diagram zoom overlay if open; returns `true` when closed.
pub fn close_diagram_modal() -> bool {
    view::close_modal()
}

#[cfg(test)]
thread_local! {
    static PARSE_INVOCATIONS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn parse_invocations() -> usize {
    PARSE_INVOCATIONS.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_parse_invocations() {
    PARSE_INVOCATIONS.with(|c| c.set(0));
}

const MAX_UNCLOSED_FENCES: usize = 256;

#[derive(Default)]
struct UnclosedFenceSet {
    set: HashSet<(usize, usize)>,
    order: VecDeque<(usize, usize)>,
}

thread_local! {
    static UNCLOSED_FENCES: RefCell<UnclosedFenceSet> = RefCell::new(UnclosedFenceSet::default());
}

/// Records whether a parsed `mermaid`/`mmd`/`svg` fenced code block had a closing fence line.
///
/// Keyed by `(code.as_ptr().addr(), code.len())` (the owned `String` heap buffer remains stable
/// across `Vec<Block>` -> `Arc<[Block]>` moves) so `Block::CodeBlock` keeps its existing shape.
pub(crate) fn record_fence_closed(lang: Option<&str>, code: &str, closed: bool) {
    if classify_fence(lang).is_none() || code.is_empty() {
        return;
    }
    let key = (code.as_ptr().addr(), code.len());
    UNCLOSED_FENCES.with(|cell| {
        let mut store = cell.borrow_mut();
        if closed {
            store.set.remove(&key);
            return;
        }
        if store.set.insert(key) {
            while store.set.len() > MAX_UNCLOSED_FENCES {
                if let Some(old) = store.order.pop_front() {
                    store.set.remove(&old);
                } else {
                    break;
                }
            }
            store.order.push_back(key);
        }
    });
}

/// Returns `true` when `code` came from an unclosed fenced block.
pub(crate) fn is_fence_unclosed(code: &str) -> bool {
    if code.is_empty() {
        return false;
    }
    let key = (code.as_ptr().addr(), code.len());
    UNCLOSED_FENCES.with(|cell| cell.borrow().set.contains(&key))
}

/// Parses Mermaid source text into a structured [`Diagram`] subject to `limits`.
pub fn parse_mermaid(source: &str, limits: &RenderLimits) -> Result<Diagram, DiagramError> {
    let mut deadline = model::Deadline::start(limits.max_time)?;
    parse_mermaid_with_deadline(source, limits, &mut deadline)
}

pub(crate) fn parse_mermaid_with_deadline(
    source: &str,
    limits: &RenderLimits,
    deadline: &mut model::Deadline,
) -> Result<Diagram, DiagramError> {
    #[cfg(test)]
    PARSE_INVOCATIONS.with(|c| c.set(c.get() + 1));

    let pre = model::preprocess(source, limits)?;
    let header = pre.lines[0].trim();
    let body = &pre.lines[1..];

    if let Some(rest) = model::strip_keyword(header, "flowchart")
        .or_else(|| model::strip_keyword(header, "flowchart-v2"))
        .or_else(|| model::strip_keyword(header, "flowchart-elk"))
        .or_else(|| model::strip_keyword(header, "graph"))
    {
        return Ok(Diagram::Flow(parse_flow::parse_flowchart(
            rest, body, pre.title, limits, deadline,
        )?));
    }
    if model::strip_keyword(header, "sequenceDiagram").is_some() {
        return Ok(Diagram::Sequence(parse_seq::parse_sequence(
            body, pre.title, limits, deadline,
        )?));
    }
    if model::strip_keyword(header, "classDiagram-v2").is_some()
        || model::strip_keyword(header, "classDiagram").is_some()
    {
        return Ok(Diagram::Class(parse_class::parse_class(
            body, pre.title, limits, deadline,
        )?));
    }
    if model::strip_keyword(header, "stateDiagram-v2").is_some()
        || model::strip_keyword(header, "stateDiagram").is_some()
    {
        return Ok(Diagram::Flow(parse_state_er::parse_state(
            body, pre.title, limits, deadline,
        )?));
    }
    if model::strip_keyword(header, "erDiagram").is_some() {
        return Ok(Diagram::Er(parse_state_er::parse_er(
            body, pre.title, limits, deadline,
        )?));
    }
    if let Some(rest) = model::strip_keyword(header, "pie") {
        return Ok(Diagram::Pie(parse_charts::parse_pie(
            rest, body, pre.title, limits, deadline,
        )?));
    }
    if model::strip_keyword(header, "gantt").is_some() {
        return Ok(Diagram::Gantt(parse_charts::parse_gantt(
            body, pre.title, limits, deadline,
        )?));
    }
    Err(DiagramError::Unsupported)
}

/// Renders a Mermaid or fenced SVG source into a self-contained SVG string using `theme`.
pub fn render_diagram_to_svg(
    kind: FenceKind,
    source: &str,
    theme: &Theme,
    limits: &RenderLimits,
) -> Result<String, DiagramError> {
    let mut deadline = model::Deadline::start(limits.max_time)?;
    let pal = DiagramPalette::from_theme(theme);
    match kind {
        FenceKind::Svg => raster::validate_untrusted_svg(source, limits, &mut deadline),
        FenceKind::Mermaid => {
            let diagram = parse_mermaid_with_deadline(source, limits, &mut deadline)?;
            let (svg, _) = emit_diagram_svg(&diagram, &pal, limits.max_svg_bytes, &mut deadline)?;
            Ok(svg)
        }
    }
}

pub(crate) fn emit_diagram_svg(
    diagram: &Diagram,
    pal: &DiagramPalette,
    svg_limit: usize,
    deadline: &mut model::Deadline,
) -> Result<(String, Vec<LayoutRect>), DiagramError> {
    match diagram {
        Diagram::Flow(g) => {
            let (s, l) = svg::render_flow_svg(g, pal, svg_limit, deadline)?;
            Ok((s, l.nodes))
        }
        Diagram::Class(c) => {
            let (s, l) = svg::render_class_svg(c, pal, svg_limit, deadline)?;
            Ok((s, l.nodes))
        }
        Diagram::Er(e) => {
            let (s, l) = svg::render_er_svg(e, pal, svg_limit, deadline)?;
            Ok((s, l.nodes))
        }
        Diagram::Sequence(seq) => {
            let s = svg_seq::render_sequence_svg(seq, pal, svg_limit, deadline)?;
            Ok((s, Vec::new()))
        }
        Diagram::Pie(pie) => {
            let s = svg_charts::render_pie_svg(pie, pal, svg_limit)?;
            Ok((s, Vec::new()))
        }
        Diagram::Gantt(g) => {
            let s = svg_charts::render_gantt_svg(g, pal, svg_limit, deadline)?;
            Ok((s, Vec::new()))
        }
    }
}

/// Parses, lays out, and rasterizes a Mermaid or fenced SVG source into PNG bytes.
pub fn render_diagram_to_png(
    kind: FenceKind,
    source: &str,
    theme: &Theme,
    scale: f32,
    limits: &RenderLimits,
) -> Result<RenderedPng, DiagramError> {
    let mut deadline = model::Deadline::start(limits.max_time)?;
    let pal = DiagramPalette::from_theme(theme);
    match kind {
        FenceKind::Svg => raster::rasterize_svg(source, true, scale, &pal, limits, &mut deadline),
        FenceKind::Mermaid => {
            let diagram = parse_mermaid_with_deadline(source, limits, &mut deadline)?;
            let (svg, _) = emit_diagram_svg(&diagram, &pal, limits.max_svg_bytes, &mut deadline)?;
            raster::rasterize_svg(&svg, false, scale, &pal, limits, &mut deadline)
        }
    }
}

/// Renders a Mermaid or SVG fence (or delegates to `fallback` for all other languages,
/// streaming/unclosed fences, group chat messages, and invalid/unsupported diagrams).
pub(crate) fn render_fence(
    id_prefix: &str,
    block_key: &str,
    lang: Option<&str>,
    code: &str,
    theme: &Theme,
    handler: &crate::model::ActionHandler,
    fallback: impl FnOnce() -> Div,
) -> Div {
    view::render_fence(id_prefix, block_key, lang, code, theme, handler, fallback)
}

#[cfg(test)]
#[path = "mermaid_hostile_tests.rs"]
mod hostile_tests;
#[cfg(test)]
#[path = "mermaid_layout_tests.rs"]
mod layout_tests;
#[cfg(test)]
#[path = "mermaid_parse_tests.rs"]
mod parse_tests;
#[cfg(test)]
#[path = "mermaid_runtime_tests.rs"]
mod runtime_tests;
#[cfg(test)]
#[path = "mermaid_stress_cases.rs"]
mod stress_cases;
#[cfg(test)]
#[path = "mermaid_stress_tests.rs"]
mod stress_tests;
