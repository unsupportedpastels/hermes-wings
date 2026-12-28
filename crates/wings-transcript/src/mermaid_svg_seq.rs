//! SVG renderer for Mermaid `sequenceDiagram`.

use super::layout::{LayoutRect, estimate_text_width, measure_label};
use super::model::{
    Activation, Deadline, DiagramError, EdgeMarker, NotePos, ParticipantKind, SeqArrow, SeqEvent,
    SequenceDiagram,
};
use super::svg::draw_note_box;
use super::xml::{
    DiagramPalette, Paint, SvgColor, TextSpec, XmlBuf, draw_marker, draw_multiline, draw_title,
};

const MARGIN: f32 = 28.0;
/// Step between the frames of nested blocks.
const NEST: f32 = 10.0;
const HEAD_GAP: f32 = 24.0;

struct Block {
    kind: String,
    label: String,
    depth: usize,
    top: f32,
    bottom: f32,
    dividers: Vec<(f32, String)>,
}

impl Block {
    fn has_header(&self) -> bool {
        self.kind != "rect"
    }

    fn tab_width(&self) -> f32 {
        (estimate_text_width(&self.kind, 10.5, false, true) + 20.0).max(42.0)
    }
}

struct Bar {
    participant: usize,
    depth: usize,
    top: f32,
    bottom: f32,
}

/// Vertical positions of everything in the diagram.
struct Rows {
    at: Vec<f32>,
    /// Blocks open around each event.
    depth: Vec<usize>,
    blocks: Vec<Block>,
    bars: Vec<Bar>,
    bottom: f32,
}

/// Where a self-message arrow sits below its text.
const fn self_drop(numbered: bool) -> f32 {
    if numbered { 12.0 } else { 5.0 }
}

fn message_size(text: &str) -> (f32, f32) {
    measure_label(text, 12.0, 16.0, false, false)
}

fn note_size(text: &str) -> (f32, f32) {
    let (w, h) = measure_label(text, 11.5, 15.0, false, false);
    (w + 24.0, h + 14.0)
}

fn lay_rows(
    seq: &SequenceDiagram,
    top: f32,
    deadline: &mut Deadline,
) -> Result<Rows, DiagramError> {
    let mut rows = Rows {
        at: Vec::with_capacity(seq.events.len()),
        depth: Vec::with_capacity(seq.events.len()),
        blocks: Vec::new(),
        bars: Vec::new(),
        bottom: 0.0,
    };
    let mut open: Vec<Block> = Vec::new();
    let mut active: Vec<Vec<f32>> = vec![Vec::new(); seq.participants.len()];
    let mut y = top;
    // Activations start and stop at the message written before them.
    let mut last_arrow = top;
    let stop = |p: usize, at: f32, active: &mut Vec<Vec<f32>>, bars: &mut Vec<Bar>| {
        if let Some(from) = active[p].pop() {
            bars.push(Bar {
                participant: p,
                depth: active[p].len(),
                top: from,
                bottom: at,
            });
        }
    };
    for ev in &seq.events {
        deadline.check()?;
        rows.at.push(y);
        rows.depth.push(open.len());
        match ev {
            SeqEvent::Message {
                from,
                to,
                text,
                activation,
                number,
                ..
            } => {
                let h = message_size(text).1;
                if from == to {
                    last_arrow = y + h + self_drop(number.is_some()) + 24.0;
                    y = last_arrow + 14.0;
                } else {
                    last_arrow = y + h + 6.0;
                    y = last_arrow + 20.0;
                }
                match activation {
                    Activation::Activate => active[*to].push(last_arrow),
                    Activation::Deactivate => {
                        stop(*from, last_arrow, &mut active, &mut rows.bars);
                    }
                    Activation::None => {}
                }
            }
            SeqEvent::Note { text, .. } => y += note_size(text).1 + 12.0,
            SeqEvent::Activate(p) => active[*p].push(last_arrow),
            SeqEvent::Deactivate(p) => stop(*p, last_arrow, &mut active, &mut rows.bars),
            SeqEvent::BlockStart { kind, label } => {
                let block = Block {
                    kind: kind.clone(),
                    label: label.replace('\n', " "),
                    depth: open.len(),
                    top: y,
                    bottom: y,
                    dividers: Vec::new(),
                };
                y += if block.has_header() { 32.0 } else { 12.0 };
                open.push(block);
            }
            SeqEvent::BlockDivider { kind, label } => {
                if let Some(b) = open.last_mut() {
                    let text = if label.is_empty() {
                        format!("[{kind}]")
                    } else {
                        format!("[{kind}: {}]", label.replace('\n', " "))
                    };
                    b.dividers.push((y, text));
                }
                y += 26.0;
            }
            SeqEvent::BlockEnd => {
                if let Some(mut b) = open.pop() {
                    b.bottom = y + 2.0;
                    rows.blocks.push(b);
                }
                y += 16.0;
            }
        }
    }
    rows.bottom = y + 12.0;
    for p in 0..active.len() {
        while !active[p].is_empty() {
            stop(p, rows.bottom, &mut active, &mut rows.bars);
        }
    }
    rows.blocks.sort_by_key(|b| b.depth);
    rows.bars.sort_by_key(|b| b.depth);
    Ok(rows)
}

/// Horizontal positions: participant centers and the free room beside the outer two.
struct Columns {
    x: Vec<f32>,
    /// How far activation bars reach to the right of each lifeline.
    reach: Vec<f32>,
    left: f32,
    right: f32,
    width: f32,
}

fn lay_columns(seq: &SequenceDiagram, rows: &Rows, widths: &[f32]) -> Columns {
    let n = widths.len();
    let mut reach = vec![0.0f32; n];
    for b in &rows.bars {
        let r = 6.0 + b.depth as f32 * 4.0;
        reach[b.participant] = reach[b.participant].max(r);
    }
    let mut gaps = vec![130.0f32; n.saturating_sub(1)];
    for i in 0..gaps.len() {
        gaps[i] = gaps[i].max((widths[i] + widths[i + 1]) * 0.5 + 32.0);
    }
    // Room needed left of the first and right of the last lifeline.
    let (mut before, mut after) = (widths[0] * 0.5, widths[n - 1] * 0.5);
    let spread = |gaps: &mut [f32], lo: usize, hi: usize, need: f32| {
        let have: f32 = gaps[lo..hi].iter().sum();
        let add = ((need - have) / (hi - lo) as f32).max(0.0);
        for g in &mut gaps[lo..hi] {
            *g += add;
        }
    };
    for ev in &seq.events {
        match ev {
            SeqEvent::Message { from, to, text, .. } => {
                let w = message_size(text).0;
                if from == to {
                    let need = reach[*from] + (w + 14.0).max(52.0);
                    if *from + 1 < n {
                        gaps[*from] = gaps[*from].max(need + 14.0);
                    } else {
                        after = after.max(need);
                    }
                } else {
                    spread(&mut gaps, *from.min(to), *from.max(to), w + 60.0);
                }
            }
            SeqEvent::Note { pos, text } => {
                let w = note_size(text).0;
                match *pos {
                    NotePos::LeftOf(0) => before = before.max(w + 14.0),
                    NotePos::LeftOf(p) => gaps[p - 1] = gaps[p - 1].max(w + reach[p - 1] + 26.0),
                    NotePos::RightOf(p) if p + 1 == n => after = after.max(w + reach[p] + 8.0),
                    NotePos::RightOf(p) => gaps[p] = gaps[p].max(w + reach[p] + 26.0),
                    NotePos::Over(a, b) if a == b => {
                        // A note over one participant must not reach the lifelines beside it.
                        let half = w * 0.5;
                        if a == 0 {
                            before = before.max(half);
                        } else {
                            gaps[a - 1] = gaps[a - 1].max(half + reach[a - 1] + 10.0);
                        }
                        if a + 1 == n {
                            after = after.max(half);
                        } else {
                            gaps[a] = gaps[a].max(half + 16.0);
                        }
                    }
                    NotePos::Over(a, b) => spread(&mut gaps, a, b, w),
                }
            }
            _ => {}
        }
    }
    let nest = rows.blocks.iter().map(|b| b.depth + 1).max().unwrap_or(0);
    let side = if nest > 0 {
        nest as f32 * NEST + 6.0
    } else {
        0.0
    };
    // The longest block label must fit inside its own frame.
    let inner: f32 = before + gaps.iter().sum::<f32>() + after;
    let need = rows
        .blocks
        .iter()
        .map(|b| {
            let head = b.tab_width() + estimate_text_width(&b.label, 11.0, false, false) + 34.0;
            let lines = b.dividers.iter();
            let lines = lines.map(|d| estimate_text_width(&d.1, 10.5, false, false) + 24.0);
            lines.fold(head, f32::max) - 2.0 * (side - b.depth as f32 * NEST)
        })
        .fold(0.0, f32::max);
    after += (need - inner).max(0.0);
    let title = seq
        .title
        .as_deref()
        .map_or(0.0, |t| estimate_text_width(t, 15.0, false, true));
    let body = before + gaps.iter().sum::<f32>() + after + side * 2.0;
    let width = (body.max(title) + MARGIN * 2.0).max(240.0);
    let left = (width - body) * 0.5;
    let mut x = vec![left + side + before];
    for g in &gaps {
        x.push(x[x.len() - 1] + g);
    }
    Columns {
        x,
        reach,
        left,
        right: left + body,
        width,
    }
}

/// Renders a parsed `sequenceDiagram` to SVG.
pub(crate) fn render_sequence_svg(
    seq: &SequenceDiagram,
    pal: &DiagramPalette,
    svg_limit: usize,
    deadline: &mut Deadline,
) -> Result<String, DiagramError> {
    let title_h = if seq.title.is_some() { 34.0 } else { 0.0 };
    let labels: Vec<(f32, f32)> = seq
        .participants
        .iter()
        .map(|p| measure_label(&p.label, 13.0, 16.0, false, true))
        .collect();
    let widths: Vec<f32> = labels.iter().map(|l| (l.0 + 32.0).max(96.0)).collect();
    let figure = if seq
        .participants
        .iter()
        .any(|p| p.kind == ParticipantKind::Actor)
    {
        31.0
    } else {
        0.0
    };
    let label_h = labels.iter().map(|l| l.1).fold(0.0, f32::max);
    let head_h = (label_h + figure).max(label_h + 28.0);
    let top = MARGIN + title_h;
    let rows = lay_rows(seq, top + head_h + HEAD_GAP, deadline)?;
    let cols = lay_columns(seq, &rows, &widths);
    let height = rows.bottom + head_h + MARGIN;

    let mut xml = XmlBuf::new(svg_limit);
    xml.open_root(cols.width, height, pal.bg);
    draw_title(&mut xml, cols.width, seq.title.as_deref(), pal);

    // Paint of the area inside `depth` nested blocks; texts repeat it behind themselves so no
    // lifeline runs through them.
    let area =
        |depth: usize| (0..depth).fold(pal.bg, |under, _| pal.surface.with_alpha(0.32).over(under));
    let frame = |b: &Block| {
        let inset = b.depth as f32 * NEST;
        LayoutRect::new(
            cols.left + inset,
            b.top,
            cols.right - cols.left - inset * 2.0,
            b.bottom - b.top,
        )
    };
    for b in &rows.blocks {
        xml.rect(
            frame(b),
            4.0,
            Paint::fill_stroke(area(b.depth + 1), pal.border, 1.2),
        );
    }
    let lifeline = Paint::stroke(pal.border, 1.2).dashed("5,4");
    for &x in &cols.x {
        xml.line((x, top + head_h), (x, rows.bottom), lifeline);
    }
    let bar_paint = Paint::fill_stroke(pal.accent.mix(pal.bg, 0.72), pal.accent, 1.1);
    for b in &rows.bars {
        let x = cols.x[b.participant] - 6.0 + b.depth as f32 * 4.0;
        let h = (b.bottom - b.top).max(8.0);
        xml.rect(LayoutRect::new(x, b.top, 12.0, h), 2.0, bar_paint);
    }
    for b in &rows.blocks {
        draw_block_texts(&mut xml, b, frame(b), area(b.depth + 1), pal);
    }
    for (i, p) in seq.participants.iter().enumerate() {
        for y in [top, rows.bottom] {
            let r = LayoutRect::new(cols.x[i] - widths[i] * 0.5, y, widths[i], head_h);
            draw_participant(&mut xml, r, p.kind, &p.label, pal);
        }
    }

    for (ei, ev) in seq.events.iter().enumerate() {
        deadline.check()?;
        let y = rows.at[ei];
        let behind = area(rows.depth[ei]);
        match ev {
            SeqEvent::Message {
                from,
                to,
                arrow,
                text,
                number,
                ..
            } => {
                let (w, h) = message_size(text);
                let (dash, start_m, end_m) = seq_arrow_style(*arrow);
                let stroke = Paint::stroke(pal.line, 1.5).with_dash(dash);
                let (x1, x2) = (cols.x[*from], cols.x[*to]);
                let spec = TextSpec::sans(12.0, pal.fg, 400, "middle");
                let badge = if from == to {
                    let edge = x1 + cols.reach[*from];
                    let (a, b) = (
                        y + h + self_drop(number.is_some()),
                        y + h + self_drop(number.is_some()) + 24.0,
                    );
                    let out = edge + 46.0;
                    let d = format!(
                        "M{x1:.2},{a:.2} L{out:.2},{a:.2} L{out:.2},{b:.2} L{x1:.2},{b:.2}"
                    );
                    xml.path(&d, stroke);
                    draw_marker(&mut xml, start_m, (x1, a), (-1.0, 0.0), pal);
                    draw_marker(&mut xml, end_m, (x1, b), (-1.0, 0.0), pal);
                    let center = (edge + 8.0 + w * 0.5, y + h * 0.5);
                    draw_multiline(&mut xml, center, text, 16.0, spec);
                    (edge + 18.0, a)
                } else {
                    let line_y = y + h + 6.0;
                    let dir = if x2 > x1 { 1.0 } else { -1.0 };
                    xml.line((x1, line_y), (x2, line_y), stroke);
                    draw_marker(&mut xml, start_m, (x1, line_y), (-dir, 0.0), pal);
                    draw_marker(&mut xml, end_m, (x2, line_y), (dir, 0.0), pal);
                    let center = ((x1 + x2) * 0.5, y + h * 0.5);
                    if from.abs_diff(*to) > 1 && !text.is_empty() {
                        xml.rect(
                            LayoutRect::new(center.0 - w * 0.5 - 4.0, y, w + 8.0, h),
                            2.0,
                            Paint::fill(behind),
                        );
                    }
                    draw_multiline(&mut xml, center, text, 16.0, spec);
                    (x1 + dir * 18.0, line_y)
                };
                if let Some(number) = number {
                    draw_badge(&mut xml, badge, *number, pal);
                }
            }
            SeqEvent::Note { pos, text } => {
                let (w, h) = note_size(text);
                let r = match *pos {
                    NotePos::LeftOf(p) => LayoutRect::new(cols.x[p] - w - 12.0, y, w, h),
                    NotePos::RightOf(p) => {
                        LayoutRect::new(cols.x[p] + cols.reach[p] + 8.0, y, w, h)
                    }
                    NotePos::Over(a, b) => {
                        let (xa, xb) = (cols.x[a], cols.x[b]);
                        let w = if a == b { w } else { w.max(xb - xa + 24.0) };
                        LayoutRect::new((xa + xb - w) * 0.5, y, w, h)
                    }
                };
                draw_note_box(&mut xml, r, pal);
                draw_multiline(
                    &mut xml,
                    (r.cx(), r.cy()),
                    text,
                    15.0,
                    TextSpec::sans(11.5, pal.fg, 400, "middle"),
                );
            }
            _ => {}
        }
    }
    xml.close_root();
    xml.finish()
}

fn draw_badge(xml: &mut XmlBuf, at: (f32, f32), number: u32, pal: &DiagramPalette) {
    let text = number.to_string();
    let w = (estimate_text_width(&text, 9.5, false, true) + 7.0).max(16.0);
    xml.rect(
        LayoutRect::new(at.0 - w * 0.5, at.1 - 8.0, w, 16.0),
        8.0,
        Paint::fill(pal.accent),
    );
    let spec = TextSpec::sans(9.5, pal.contrasting_text(pal.accent), 600, "middle");
    xml.text(at.0, at.1, &text, spec);
}

fn draw_block_texts(
    xml: &mut XmlBuf,
    b: &Block,
    r: LayoutRect,
    behind: SvgColor,
    pal: &DiagramPalette,
) {
    let mut label = |x: f32, y: f32, text: &str, size: f32| {
        let w = estimate_text_width(text, size, false, false);
        xml.rect(
            LayoutRect::new(x - 3.0, y - 8.0, w + 6.0, 16.0),
            2.0,
            Paint::fill(behind),
        );
        xml.text(x, y, text, TextSpec::sans(size, pal.muted, 500, "start"));
    };
    let tab = b.tab_width();
    if b.has_header() && !b.label.is_empty() {
        label(r.x + tab + 8.0, r.y + 11.0, &format!("[{}]", b.label), 11.0);
    }
    for (y, text) in &b.dividers {
        label(r.x + 10.0, y + 12.0, text, 10.5);
    }
    for (y, _) in &b.dividers {
        let paint = Paint::stroke(pal.border, 1.0).dashed("5,4");
        xml.line((r.x, *y), (r.right(), *y), paint);
    }
    if b.has_header() {
        let shape = [
            (r.x, r.y),
            (r.x + tab, r.y),
            (r.x + tab, r.y + 13.0),
            (r.x + tab - 7.0, r.y + 20.0),
            (r.x, r.y + 20.0),
        ];
        xml.polygon(&shape, Paint::fill_stroke(pal.surface, pal.border, 1.1));
        let spec = TextSpec::sans(10.5, pal.fg, 600, "middle");
        xml.text(r.x + (tab - 4.0) * 0.5, r.y + 10.5, &b.kind, spec);
    }
}

fn draw_participant(
    xml: &mut XmlBuf,
    r: LayoutRect,
    kind: ParticipantKind,
    label: &str,
    pal: &DiagramPalette,
) {
    let mut center = (r.cx(), r.cy());
    let mut size = 13.0;
    match kind {
        ParticipantKind::Box => {
            xml.rect(r, 6.0, Paint::fill_stroke(pal.surface_alt, pal.border, 1.4));
        }
        ParticipantKind::Actor => {
            let cx = r.cx();
            let line = Paint::stroke(pal.fg, 1.4);
            let head = Paint::fill_stroke(pal.surface_alt, pal.fg, 1.4);
            xml.circle(cx, r.y + 7.0, 5.5, head);
            xml.line((cx, r.y + 12.5), (cx, r.y + 22.0), line);
            xml.line((cx - 8.0, r.y + 16.0), (cx + 8.0, r.y + 16.0), line);
            xml.line((cx, r.y + 22.0), (cx - 6.0, r.y + 29.0), line);
            xml.line((cx, r.y + 22.0), (cx + 6.0, r.y + 29.0), line);
            center.1 = (r.y + 30.0 + r.bottom()) * 0.5;
            size = 12.0;
        }
    }
    draw_multiline(
        xml,
        center,
        label,
        16.0,
        TextSpec::sans(size, pal.fg, 600, "middle"),
    );
}

const fn seq_arrow_style(arrow: SeqArrow) -> (Option<&'static str>, EdgeMarker, EdgeMarker) {
    match arrow {
        SeqArrow::SolidLine => (None, EdgeMarker::None, EdgeMarker::None),
        SeqArrow::DottedLine => (Some("5,4"), EdgeMarker::None, EdgeMarker::None),
        SeqArrow::SolidArrow => (None, EdgeMarker::None, EdgeMarker::Arrow),
        SeqArrow::DottedArrow => (Some("5,4"), EdgeMarker::None, EdgeMarker::Arrow),
        SeqArrow::SolidCross => (None, EdgeMarker::None, EdgeMarker::Cross),
        SeqArrow::DottedCross => (Some("5,4"), EdgeMarker::None, EdgeMarker::Cross),
        SeqArrow::SolidAsync => (None, EdgeMarker::None, EdgeMarker::OpenArrow),
        SeqArrow::DottedAsync => (Some("5,4"), EdgeMarker::None, EdgeMarker::OpenArrow),
        SeqArrow::SolidBi => (None, EdgeMarker::Arrow, EdgeMarker::Arrow),
        SeqArrow::DottedBi => (Some("5,4"), EdgeMarker::Arrow, EdgeMarker::Arrow),
    }
}
