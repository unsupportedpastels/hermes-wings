//! Window the visual rows around a logical byte anchor. The only retained
//! layouts belong to lines intersecting the viewport, even after jumping to EOF.

use super::geometry::Line;
use super::*;
use std::collections::BTreeMap;
use std::rc::Rc;

struct Layout<'a> {
    editor: &'a CodeEditor,
    window: &'a Window,
    lines: BTreeMap<usize, Rc<Line>>,
}

impl<'a> Layout<'a> {
    fn new(editor: &'a CodeEditor, window: &'a Window) -> Self {
        let mut lines = BTreeMap::new();
        if !editor.stale {
            for row in &editor.rows {
                lines.entry(row.line).or_insert_with(|| row.layout.clone());
            }
        }
        Self {
            editor,
            window,
            lines,
        }
    }

    fn row(&mut self, pos: Pos, upstream: bool) -> Row {
        let (line, col) = self.editor.buffer.clamp(pos);
        let layout = self
            .lines
            .entry(line)
            .or_insert_with(|| self.editor.measure(line, self.window));
        Row::at(line, layout.clone(), col, upstream)
    }

    fn step(&mut self, row: &Row, up: bool) -> Option<Row> {
        if up && row.part == 0 {
            return Some(self.row((row.line.checked_sub(1)?, usize::MAX), true));
        }
        if !up && row.final_part() {
            return (row.line + 1 < self.editor.buffer.count())
                .then(|| self.row((row.line + 1, 0), false));
        }
        let mut next = row.clone();
        next.part = if up { row.part - 1 } else { row.part + 1 };
        Some(next)
    }

    /// Put `row` at `y`, filling in both directions. At the end of the file
    /// work backwards from its last row so there is no empty space below it.
    fn fill(&mut self, mut row: Row, mut y: Pixels) -> Vec<Row> {
        let bounds = self.editor.bounds;
        let h = px(LINE_PX);
        while y > bounds.top() {
            let Some(prev) = self.step(&row, true) else {
                y = bounds.top();
                break;
            };
            row = prev;
            y -= h;
        }
        while y + h <= bounds.top() {
            let Some(next) = self.step(&row, false) else {
                break;
            };
            row = next;
            y += h;
        }
        let mut rows = Vec::new();
        loop {
            row.top = y;
            rows.push(row.clone());
            y += h;
            if y >= bounds.bottom() {
                break;
            }
            if let Some(next) = self.step(&row, false) {
                row = next;
            } else {
                let mut first = rows[0].clone();
                let mut top = first.top + bounds.bottom() - y;
                let mut prior = Vec::new();
                while top > bounds.top() {
                    let Some(prev) = self.step(&first, true) else {
                        top = bounds.top();
                        break;
                    };
                    top -= h;
                    first = prev;
                    prior.push(first.clone());
                }
                prior.reverse();
                prior.append(&mut rows);
                for (i, row) in prior.iter_mut().enumerate() {
                    row.top = top + h * i as f32;
                }
                return prior;
            }
        }
        rows
    }

    fn visible(&mut self, margin: Option<Pixels>, jump: Option<f32>) -> Vec<Row> {
        let e = self.editor;
        let b = e.bounds;
        let h = px(LINE_PX);
        if let Some(fraction) = jump {
            let logical = fraction * e.buffer.count() as f32;
            let mut row = self.row((logical as usize, 0), false);
            let part = if fraction >= 1. {
                row.count() as f32 - 1.
            } else {
                logical.fract() * row.count() as f32
            };
            row.part = (part as usize).min(row.count() - 1);
            return self.fill(row, b.top() - h * part.fract());
        }
        let start = self.row(e.anchor, false);
        let shift = e.scroll.y.clamp(-b.size.height * 2., b.size.height * 2.);
        let rows = self.fill(start, b.top() - shift);
        let Some(margin) = margin else {
            return rows;
        };
        let caret = e.buffer.caret;
        let margin = margin.min(((b.size.height - h) / 2.).max(px(0.)));
        let low = b.bottom() - h - margin;
        let high = b.top() + margin;
        let at = rows.iter().find(|r| r.contains(caret, e.upstream));
        let above = at.map_or_else(|| caret <= rows[0].start(), |r| r.top < high);
        if at.is_some_and(|r| r.top >= high && r.top <= low) {
            return rows;
        }
        let row = self.row(caret, e.upstream);
        self.fill(row, if above { high } else { low.max(high) })
    }
}

impl CodeEditor {
    pub(super) fn navigate(&mut self, step: Move, select: bool, window: &Window) {
        if self.wrap_width.is_none()
            || !matches!(
                step,
                Move::Up(_) | Move::Down(_) | Move::LineStart | Move::LineEnd
            )
        {
            self.goal = None;
            self.upstream = false;
            self.buffer.go(step, select);
            return;
        }
        let mut layout = Layout::new(self, window);
        let caret = self.buffer.caret;
        let mut row = layout.row(caret, self.upstream);
        let mut goal = None;
        let next = match step {
            Move::Up(n) | Move::Down(n) => {
                let x = self.goal.unwrap_or_else(|| row.x(caret.1));
                let up = matches!(step, Move::Up(_));
                goal = Some(x);
                for _ in 0..n {
                    if let Some(next) = layout.step(&row, up) {
                        row = next;
                    } else {
                        self.goal = goal;
                        self.upstream = false;
                        self.buffer
                            .place(if up { row.start() } else { row.end() }, select);
                        return;
                    }
                }
                row.hit(x)
            }
            Move::LineStart if row.part > 0 => row.start(),
            Move::LineEnd if !row.final_part() => row.end(),
            _ => {
                self.goal = None;
                self.upstream = false;
                self.buffer.go(step, select);
                return;
            }
        };
        self.goal = goal;
        self.upstream = next == row.end() && !row.final_part();
        self.buffer.place(next, select);
    }

    pub(super) fn visible(
        &mut self,
        bounds: Bounds<Pixels>,
        wrap: bool,
        window: &Window,
    ) -> Vec<Row> {
        let scale = wings_ui::scale::cache_key();
        let room = (bounds.size.width - self.gutter() - px(2. * INSET_PX)).max(px(1.));
        let width = wrap.then_some(room);
        let reflow = width != self.wrap_width || self.scale != scale;
        let was_visible = self
            .rows
            .iter()
            .any(|r| r.contains(self.buffer.caret, self.upstream));
        // Movement requests context around the caret. A passive resize only
        // needs to reveal it if reflow would otherwise push it out of view.
        let follow_margin = if std::mem::take(&mut self.follow) {
            Some(px(LINE_PX * MARGIN))
        } else if was_visible && (reflow || bounds.size != self.bounds.size) {
            Some(px(0.))
        } else {
            None
        };
        self.bounds = bounds;
        if reflow || self.stale {
            self.rows.clear();
            self.widest = px(0.);
            self.goal = None;
            self.scale = scale;
            self.wrap_width = width;
        }
        if std::mem::take(&mut self.stale) {
            self.color();
        }
        let jump = self.jump.take();
        let rows = Layout::new(self, window).visible(follow_margin, jump);
        self.anchor = rows[0].start();
        self.scroll.y = bounds.top() - rows[0].top;
        if wrap {
            self.scroll.x = px(0.);
        } else {
            for row in &rows {
                self.widest = self.widest.max(row.shaped().width());
            }
            if follow_margin.is_some()
                && let Some(row) = rows.iter().find(|r| r.line == self.buffer.caret.0)
            {
                let x = row.x(self.buffer.caret.1);
                self.scroll.x = self.scroll.x.max(x - room).min(x - px(INSET_PX));
            }
            self.scroll.x = self.scroll.x.min(self.widest - room).max(px(0.));
        }
        self.thumb = wrap.then(|| self.scrollbar(&rows)).flatten();
        rows
    }

    // Each source line owns one interval on the track. Subdivide it by its
    // measured wraps; no global height scan is needed for a thumb jump.
    fn scrollbar(&self, rows: &[Row]) -> Option<Bounds<Pixels>> {
        let b = self.bounds;
        let height = b.size.height;
        let min = px(20.);
        if height <= min {
            return None;
        }
        let first = rows.first()?;
        let last = rows.last()?;
        let fraction = |r: &Row, y: Pixels| {
            (r.line as f32
                + (r.part as f32 + ((y - r.top) / px(LINE_PX)).clamp(0., 1.)) / r.count() as f32)
                / self.buffer.count() as f32
        };
        let start = fraction(first, b.top());
        let end = fraction(last, b.bottom());
        if start <= 0. && end >= 1. {
            return None;
        }
        let top = b.top() + (height - min) * start;
        let bottom = b.top() + min + (height - min) * end;
        Some(Bounds::from_corners(
            point(b.right() - px(7.), top),
            point(b.right() - px(2.), bottom),
        ))
    }

    pub(super) fn drag_scroll(&mut self, y: Pixels, offset: Pixels, cx: &mut Context<Self>) {
        let top = y - self.bounds.top() - offset;
        let bottom = self.bounds.size.height;
        self.jump = Some(
            if self.thumb.is_some_and(|t| top + t.size.height >= bottom) {
                1.
            } else {
                (top / (bottom - px(20.))).clamp(0., 1.)
            },
        );
        self.follow = false;
        cx.notify();
    }
}
