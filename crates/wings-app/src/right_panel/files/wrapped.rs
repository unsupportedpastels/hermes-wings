//! A window of measured source rows. Keep the first visible source position,
//! not a prefix sum of heights: a width change never walks the file. A jump
//! starts at its target and fills in both directions, including within a line
//! taller than the viewport.

use std::{cell::RefCell, collections::VecDeque, ops::Range, rc::Rc};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, HighlightStyle, MouseButton, Pixels, Point,
    Stateful, TextLayout, canvas, point, size,
};
use wings_transcript::find::FindState;

use super::*;

// Bound shaping even for a single very large paragraph. Cuts are presentation
// only, at UTF-8 boundaries; no separators are inserted in the source.
const PIECE_BYTES: usize = 2048;

#[derive(Clone, Copy, Default)]
struct Piece {
    line: usize,
    part: usize,
}

impl Piece {
    fn bytes(self, doc: &Doc) -> Range<usize> {
        let range = doc.range(self.line);
        let raw = &doc.text()[range.clone()];
        let cut = |n| range.start + raw.ceil_char_boundary(n * PIECE_BYTES);
        cut(self.part)..cut(self.part + 1)
    }

    fn parts(doc: &Doc, line: usize) -> usize {
        // The last scalar may straddle the nominal cut. Count the part that
        // contains its first byte, not an extra empty one after that scalar.
        let raw = &doc.text()[doc.range(line)];
        raw.floor_char_boundary(raw.len().saturating_sub(1)) / PIECE_BYTES + 1
    }

    fn next(self, doc: &Doc) -> Option<Self> {
        if self.part + 1 < Self::parts(doc, self.line) {
            Some(Self {
                part: self.part + 1,
                ..self
            })
        } else {
            (self.line + 1 < doc.count()).then_some(Self {
                line: self.line + 1,
                part: 0,
            })
        }
    }

    fn previous(self, doc: &Doc) -> Option<Self> {
        if self.part > 0 {
            Some(Self {
                part: self.part - 1,
                ..self
            })
        } else {
            let line = self.line.checked_sub(1)?;
            Some(Self {
                line,
                part: Self::parts(doc, line) - 1,
            })
        }
    }
}

/// The line ends, tabs and control characters still belong to the source.
/// Only the shaped slice uses expanded tabs and replacement marks.
struct Slice {
    key: Piece,
    bytes: Range<usize>,
    // (original, displayed) offsets immediately following each substitution.
    changes: Vec<(usize, usize)>,
}

impl Slice {
    fn new(key: Piece, doc: &Doc) -> Self {
        let bytes = key.bytes(doc);
        let raw = &doc.text()[bytes.clone()];
        let mut changes = Vec::new();
        let mut extra = 0;
        for (i, ch) in raw.char_indices().filter(|(_, c)| c.is_control()) {
            let end = i + ch.len_utf8();
            extra += if ch == '\t' {
                4
            } else {
                char::REPLACEMENT_CHARACTER.len_utf8()
            } - ch.len_utf8();
            changes.push((end, end + extra));
        }
        Self {
            key,
            bytes,
            changes,
        }
    }

    fn drawn(&self, byte: usize) -> usize {
        let local = byte.clamp(self.bytes.start, self.bytes.end) - self.bytes.start;
        let before = self.changes.partition_point(|&(raw, _)| raw <= local);
        let &(a, b) = self.changes[..before].last().unwrap_or(&(0, 0));
        local + b - a
    }

    fn source(&self, index: usize) -> usize {
        let before = self.changes.partition_point(|&(_, drawn)| drawn <= index);
        let &(a, b) = self.changes[..before].last().unwrap_or(&(0, 0));
        let next = self
            .changes
            .get(before)
            .map_or(self.bytes.len(), |&(raw, _)| raw - 1);
        self.bytes.start + (index - b + a).min(next)
    }

    fn span(&self, raw: Range<usize>) -> Range<usize> {
        self.drawn(raw.start)..self.drawn(raw.end)
    }
}

struct Visible {
    slice: Slice,
    layout: TextLayout,
}

impl Visible {
    /// GPUI's caret at a soft boundary belongs to the preceding visual row.
    /// For Find the *next* glyph, not that caret, has to be visible.
    fn y(&self, byte: usize) -> Pixels {
        let index = self.slice.drawn(byte);
        let Some(line) = self.layout.line_layout_for_index(0) else {
            return Pixels::ZERO;
        };
        let row = line
            .wrap_boundaries()
            .partition_point(|b| line.runs()[b.run_ix].glyphs[b.glyph_ix].index <= index);
        self.layout.line_height() * row
    }
}

struct Row {
    hit: Visible,
    element: AnyElement,
    height: Pixels,
}

struct Source {
    doc: Doc,
    theme: Theme,
    number: Box<dyn Fn(usize) -> Stateful<Div>>,
    pick: Option<Pick>,
    found: Option<Rc<FindState>>,
}

impl Source {
    fn measure(&self, key: Piece, width: Pixels, window: &mut Window, cx: &mut App) -> Row {
        let slice = Slice::new(key, &self.doc);
        let i = key.line;
        let start = self.doc.range(i).start;
        let local = (i, slice.bytes.start - start)..(i, slice.bytes.end - start);
        let matches = self
            .found
            .as_ref()
            .map(|f| find::marks(f, local, &self.theme))
            .unwrap_or_default();
        let marks = matches
            .into_iter()
            .map(|(_, r, style)| (slice.span(start + r.start..start + r.end), style));
        let selection = self
            .pick
            .and_then(|p| p.bytes)
            .map(|(a, b)| slice.span(a..b))
            .filter(|r| !r.is_empty())
            .map(|r| {
                (
                    r,
                    HighlightStyle {
                        background_color: Some(self.theme.token_color(
                            "ui-selection-background",
                            colors::UI_SELECTION_BACKGROUND,
                        )),
                        ..Default::default()
                    },
                )
            });
        let raw = &self.doc.text()[slice.bytes.clone()];
        let text = StyledText::new(api::display_text(raw, raw.len()))
            .with_highlights(combine_highlights(marks, selection));
        let layout = text.layout().clone();
        let gutter = if key.part == 0 {
            (self.number)(i).into_any_element()
        } else {
            div()
                .flex_none()
                .w(px(gutter_px(self.doc.count())))
                .into_any_element()
        };
        let mut element = div()
            .debug_selector(move || format!("file-line-{i}"))
            .flex()
            .items_start()
            .w(width)
            .min_h(px(LINE_PX))
            .font_family(FONT_MONO)
            .font_weight(Theme::weight_regular())
            .text_size(px(TEXT_PX))
            .line_height(px(LINE_PX))
            .text_color(self.theme.text_primary())
            .child(gutter)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(INSET_PX))
                    .whitespace_normal()
                    .cursor_text()
                    .child(text),
            )
            .into_any_element();
        let space = size(AvailableSpace::Definite(width), AvailableSpace::MinContent);
        let height = element.layout_as_root(space, window, cx).height;
        Row {
            hit: Visible { slice, layout },
            element,
            height,
        }
    }
}

#[derive(Default)]
struct State {
    id: u64,
    bounds: Bounds<Pixels>,
    rows: Vec<Visible>,
    delta: Pixels,
    jump: Option<(usize, Option<usize>)>,
    follow_match: bool,
    // Replacement document id and the new index of the first painted line.
    relocated: Option<(u64, usize)>,
    dragging: Option<(usize, usize)>,
}

#[derive(Default, Clone)]
pub(super) struct Viewport(Rc<RefCell<State>>);

impl Viewport {
    pub(super) fn top_line(&self) -> Option<usize> {
        self.0.borrow().rows.first().map(|r| r.slice.key.line)
    }

    pub(super) fn reread(&self, old: &Doc, next: &Doc) {
        let mut state = self.0.borrow_mut();
        state.follow_match = false;
        let line = state
            .relocated
            .filter(|(id, _)| *id == old.id())
            .map(|(_, line)| line)
            .or_else(|| state.rows.first().map(|row| row.slice.key.line));
        state.relocated = line
            .and_then(|i| old.moved_line(i, next))
            .map(|i| (next.id(), i));
    }

    pub(super) fn reveal(&self, line: usize, byte: Option<usize>) {
        let mut state = self.0.borrow_mut();
        state.follow_match = byte.is_some();
        state.jump = Some((line, byte));
    }
}

impl State {
    fn anchor(&self, doc: &Doc, width: Pixels) -> (Piece, usize, Pixels) {
        let Some(row) = self.rows.first() else {
            return Default::default();
        };
        let key = row.slice.key;
        if self.id != doc.id() {
            if let Some((_, line)) = self.relocated.filter(|(id, _)| *id == doc.id()) {
                return (
                    Piece { line, ..key },
                    0,
                    row.layout.bounds().top() - self.bounds.top(),
                );
            }
            let line = key.line.min(doc.count() - 1);
            return (Piece { line, part: 0 }, 0, Pixels::ZERO);
        }
        // Save a byte on the first visual row, not the previous width's row number.
        let layout = &row.layout;
        let hidden = (self.bounds.top() - layout.bounds().top()).max(Pixels::ZERO);
        let height = layout.line_height();
        if width == self.bounds.size.width && height == px(LINE_PX) {
            // A wrap can fall inside an expanded tab. Preserve its exact
            // sub-row offset rather than losing it to a byte round trip.
            return (key, 0, -hidden);
        }
        let y = height * (hidden / height).floor();
        let at = layout.bounds().origin + point(Pixels::ZERO, y + height * 0.5);
        let index = layout.index_for_position(at).unwrap_or_else(|end| end);
        (key, row.slice.source(index), y - hidden)
    }

    fn layout(
        &mut self,
        source: &Source,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let doc = &source.doc;
        let height = bounds.size.height;
        let mut measure = |key| source.measure(key, bounds.size.width, window, cx);
        let mut jump = self.jump.take();
        if self.follow_match
            && bounds.size != self.bounds.size
            && let Some(f) = &source.found
            && let Some(hit) = f.matches.get(f.active_index)
        {
            jump = Some((hit.message_index, Some(hit.byte_start)));
        }
        let visible = |line| {
            self.rows.iter().any(|row| {
                let y = row.layout.bounds().top();
                row.slice.key.line == line
                    && row.slice.key.part == 0
                    && y >= bounds.top()
                    && y + px(LINE_PX) <= bounds.bottom()
            })
        };
        let (key, byte, y) = match jump.filter(|(i, _)| *i < doc.count()) {
            Some((line, Some(at))) => {
                let part = (at / PIECE_BYTES).min(Piece::parts(doc, line) - 1);
                (
                    Piece { line, part },
                    doc.range(line).start + at,
                    (height - px(LINE_PX)) * 0.5,
                )
            }
            Some((line, None)) if !visible(line) => {
                let below = self
                    .rows
                    .last()
                    .is_some_and(|last| last.slice.key.line <= line);
                let y = if below {
                    height - px(LINE_PX)
                } else {
                    Pixels::ZERO
                };
                (Piece { line, part: 0 }, 0, y)
            }
            _ => self.anchor(doc, bounds.size.width),
        };
        let row = measure(key);
        let delta = std::mem::take(&mut self.delta).clamp(-height * 2., height * 2.);
        let mut top = y - row.hit.y(byte) + delta;
        let mut rows = VecDeque::from([row]);
        // Fill around the anchor, backing up again if we reached the end with
        // room to spare. Never ask for an estimate of the intervening rows.
        for pass in 0..2 {
            while top > Pixels::ZERO {
                let Some(previous) = rows[0].hit.slice.key.previous(doc) else {
                    top = Pixels::ZERO;
                    break;
                };
                let row = measure(previous);
                top -= row.height;
                rows.push_front(row);
            }
            let mut bottom = top + rows.iter().map(|r| r.height).sum::<Pixels>();
            while bottom < height {
                let Some(next) = rows.back().unwrap().hit.slice.key.next(doc) else {
                    break;
                };
                let row = measure(next);
                bottom += row.height;
                rows.push_back(row);
            }
            if bottom >= height || pass == 1 {
                break;
            }
            top += height - bottom;
        }
        self.rows.clear();
        if self.id != doc.id() {
            self.dragging = None;
        }
        self.relocated = None;
        self.id = doc.id();
        self.bounds = bounds;
        let mut elements = Vec::new();
        for mut row in rows {
            if top >= height {
                break;
            }
            let y = top;
            top += row.height;
            if top <= Pixels::ZERO {
                continue;
            }
            row.element
                .prepaint_at(point(bounds.left(), bounds.top() + y), window, cx);
            self.rows.push(row.hit);
            elements.push(row.element);
        }
        elements
    }

    fn hit(&self, at: Point<Pixels>) -> Option<(usize, usize)> {
        let row = self.rows.iter().find(|row| {
            let bounds = row.layout.bounds();
            at.y >= bounds.top() && at.y < bounds.top() + bounds.size.height.max(px(LINE_PX))
        })?;
        if at.x < row.layout.bounds().left() - px(INSET_PX) {
            return None;
        }
        let index = row.layout.index_for_position(at).unwrap_or_else(|end| end);
        Some((row.slice.key.line, row.slice.source(index)))
    }
}

fn select(ws: &mut Ws, at: Point<Pixels>, begin: bool, cx: &mut Cx<'_>) {
    let Some(shown) = state(ws)
        .files
        .preview
        .as_mut()
        .filter(|s| s.shows_source())
    else {
        return;
    };
    let Content::Text { doc, .. } = &shown.content else {
        return;
    };
    let mut view = shown.scroll.prose.0.borrow_mut();
    if view.id != doc.id() {
        return;
    }
    let hit = view.hit(at);
    if begin {
        view.dragging = hit;
    }
    let (Some((anchor, from)), Some((head, to))) = (view.dragging, hit) else {
        return;
    };
    let pick = (from != to).then_some(Pick {
        anchor,
        head,
        bytes: Some((from.min(to), from.max(to))),
    });
    if shown.pick != pick {
        shown.pick = pick;
        cx.notify();
    }
}

pub(super) fn render(
    shown: &Shown,
    doc: Doc,
    theme: Theme,
    number: impl Fn(usize) -> Stateful<Div> + 'static,
    cx: &Cx<'_>,
) -> Div {
    let source = Source {
        doc,
        theme,
        number: Box::new(number),
        pick: shown.pick,
        found: shown.find.as_ref().map(|f| f.found.clone()),
    };
    let view = &shown.scroll.prose.0;
    let (paint, wheel, up, out) = (view.clone(), view.clone(), view.clone(), view.clone());
    div()
        .debug_selector(|| "file-preview-text".to_owned())
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .on_scroll(move |e, window, cx| {
            let mut state = wheel.borrow_mut();
            state.delta += e.delta.pixel_delta(px(LINE_PX)).y;
            state.follow_match = false;
            cx.stop_propagation();
            window.refresh();
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|ws, e: &gpui::MouseDownEvent, _, cx| select(ws, e.position, true, cx)),
        )
        .on_mouse_move(cx.listener(|ws, e: &gpui::MouseMoveEvent, _, cx| {
            if e.pressed_button == Some(MouseButton::Left) {
                select(ws, e.position, false, cx);
            }
        }))
        .on_mouse_up(MouseButton::Left, move |_, _, _| {
            up.borrow_mut().dragging = None
        })
        .on_mouse_up_out(MouseButton::Left, move |_, _, _| {
            out.borrow_mut().dragging = None
        })
        .child(
            canvas(
                move |bounds, window, cx| paint.borrow_mut().layout(&source, bounds, window, cx),
                |_, elements, window, cx| {
                    for mut element in elements {
                        element.paint(window, cx);
                    }
                },
            )
            .size_full(),
        )
}
#[cfg(test)]
impl super::Scroll {
    pub(in super::super) fn mounted(&self) -> Vec<(usize, TextLayout)> {
        self.prose
            .0
            .borrow()
            .rows
            .iter()
            .map(|r| (r.slice.key.line, r.layout.clone()))
            .collect()
    }
}
