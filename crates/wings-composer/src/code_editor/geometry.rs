//! One logical line, measured once. Breaks never become bytes in the buffer.
//! Stops index both the original graphemes and the tab-expanded text GPUI sees.

use super::*;
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Default)]
struct Stop {
    raw: usize,
    shown: usize,
    x: Pixels,
}

#[derive(Default)]
pub(super) struct Display {
    pub text: String,
    stops: Vec<Stop>,
}

impl Display {
    pub fn new(line: &str) -> Self {
        let mut out = Self::default();
        let mut column = 0;
        let mut end = 0;
        let mut chars = 0;
        for (raw, cluster) in line.grapheme_indices(true) {
            if chars >= MAX_SHOWN {
                break;
            }
            out.stops.push(Stop {
                raw,
                shown: out.text.len(),
                ..Stop::default()
            });
            for c in cluster.chars() {
                chars += 1;
                if c == '\t' {
                    let step = TAB - column % TAB;
                    out.text.extend(std::iter::repeat_n(' ', step));
                    column += step;
                } else {
                    out.text.push(if c.is_control() {
                        char::REPLACEMENT_CHARACTER
                    } else {
                        c
                    });
                    column += 1;
                }
            }
            end = raw + cluster.len();
        }
        out.stops.push(Stop {
            raw: end,
            shown: out.text.len(),
            ..Stop::default()
        });
        out
    }

    pub fn index(&self, col: usize) -> usize {
        self.stops[self.stops.partition_point(|s| s.raw <= col) - 1].shown
    }
}

struct Piece {
    first: usize,
    last: usize,
    shaped: ShapedLine,
}

pub(super) struct Line {
    stops: Vec<Stop>,
    parts: Vec<Piece>,
    number: ShapedLine,
}

impl CodeEditor {
    pub(super) fn measure(&self, line: usize, window: &Window) -> Rc<Line> {
        let raw = self.buffer.line(line);

        let display = Display::new(raw);
        let runs = self.runs(line, &display);
        let shaped = shape(display.text, &runs, window);
        let mut stops = display.stops;
        // Walk the shaped glyphs once, rather than scanning from byte zero per stop.
        let mut glyphs = shaped.runs.iter().flat_map(|r| r.glyphs.iter()).peekable();
        for stop in &mut stops {
            while glyphs.peek().is_some_and(|g| g.index < stop.shown) {
                glyphs.next();
            }
            stop.x = glyphs.peek().map_or(shaped.width(), |g| g.position.x);
        }
        let parts = split(shaped, &stops, self.wrap_width, &runs, window);
        let number = (line + 1).to_string();
        let ink = run(number.len(), self.theme.text_primary());
        let number = shape(number, &[ink], window);
        Rc::new(Line {
            stops,
            parts,
            number,
        })
    }
}

/// Prefer line breaks, falling back to the last fitting grapheme for long tokens.
fn split(
    shaped: ShapedLine,
    stops: &[Stop],
    width: Option<Pixels>,
    runs: &[TextRun],
    window: &Window,
) -> Vec<Piece> {
    let last = stops.len() - 1;
    let Some(width) = width.filter(|&width| shaped.width() > width) else {
        return vec![Piece {
            first: 0,
            last,
            shaped,
        }];
    };
    let mut cursor = shaped.cursor();
    let mut parts = Vec::new();
    // Ask for the same Unicode line breaks as the preview. The window reuses
    // the unwrapped glyph layout for this text, size and set of runs.
    let wrapped = window
        .text_system()
        .shape_text(shaped.text.clone(), px(TEXT_PX), runs, Some(width), None)
        .unwrap_or_default();
    let mut breaks = wrapped
        .iter()
        .flat_map(|line| {
            line.wrap_boundaries()
                .iter()
                .map(move |b| line.runs()[b.run_ix].glyphs[b.glyph_ix].index)
        })
        .peekable();
    let (mut first, mut candidate) = (0, 0);
    for i in 0..last {
        // A glyph break inside a grapheme or an expanded tab is not an
        // editable position. Fall back to fitting whole stops below.
        let at = stops[i].shown;
        while breaks.next_if(|&b| b < at).is_some() {}
        if breaks.next_if_eq(&at).is_some() {
            candidate = i;
        }
        // A short word following a break can itself be wider than the viewport.
        while i > first && stops[i + 1].x - stops[first].x > width {
            let cut = if candidate > first { candidate } else { i };
            parts.push(Piece {
                first,
                last: cut,
                shaped: cursor.take_until(stops[cut].shown),
            });
            first = cut;
        }
    }
    parts.push(Piece {
        first,
        last,
        shaped: cursor.take_until(shaped.len()),
    });
    parts
}

/// The two ends of a soft break have the same byte offset. Remember which
/// side the user clicked or reached with End; otherwise prefer the next row.
#[derive(Clone)]
pub(super) struct Row {
    pub line: usize,
    pub layout: Rc<Line>,
    pub part: usize,
    pub top: Pixels,
}

impl Row {
    pub fn at(line: usize, layout: Rc<Line>, col: usize, upstream: bool) -> Self {
        let part = layout
            .parts
            .partition_point(|p| {
                let end = layout.stops[p.last].raw;
                col > end || (!upstream && col == end)
            })
            .min(layout.parts.len() - 1);
        Self {
            line,
            layout,
            part,
            top: px(0.),
        }
    }
    pub fn count(&self) -> usize {
        self.layout.parts.len()
    }
    pub fn final_part(&self) -> bool {
        self.part + 1 == self.count()
    }
    pub fn number(&self) -> Option<&ShapedLine> {
        (self.part == 0).then_some(&self.layout.number)
    }
    pub fn shaped(&self) -> &ShapedLine {
        &self.layout.parts[self.part].shaped
    }
    fn stops(&self) -> &[Stop] {
        let p = &self.layout.parts[self.part];
        &self.layout.stops[p.first..=p.last]
    }
    pub fn start(&self) -> Pos {
        (self.line, self.stops()[0].raw)
    }
    pub fn end(&self) -> Pos {
        (
            self.line,
            self.layout.stops[self.layout.parts[self.part].last].raw,
        )
    }
    pub fn contains(&self, pos: Pos, upstream: bool) -> bool {
        pos.0 == self.line
            && (pos > self.start() || (pos == self.start() && (!upstream || self.part == 0)))
            && (pos < self.end() || self.final_part() || (pos == self.end() && upstream))
    }
    pub fn x(&self, col: usize) -> Pixels {
        let stops = self.stops();
        let i = stops.partition_point(|s| s.raw <= col).saturating_sub(1);
        stops[i].x - stops[0].x
    }
    pub fn hit(&self, x: Pixels) -> Pos {
        let stops = self.stops();
        let x = x + stops[0].x;
        let after = stops.partition_point(|s| s.x < x);
        let mut nearest = after.min(stops.len() - 1);
        if nearest > 0 && x - stops[nearest - 1].x < stops[nearest].x - x {
            nearest -= 1;
        }
        (self.line, stops[nearest].raw)
    }
}
