//! Picks the words and letters near a point from the last painted frame.

use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wings_ui::scale::design;

use gpui::{Bounds, LineLayout, Pixels};

use super::{
    BlockStamp, DEFAULT_RADIUS_PX, EffectKind, FlyingGlyph, LiveEffect, MAX_RADIUS_PX,
    TextEffectMode, TextEffectRequest, WordHit, clamp_option,
};
use crate::model::ReplyToAuthor;
use crate::selection::{BlockKind, SelectableBlock, SelectionInner, SpanMetric, VisualSpan};

const MAX_WORDS: usize = 160;
const MAX_MEASURED_WORDS: usize = 640;
const MAX_GLYPHS: usize = 360;
const MAX_MEASURED_GLYPHS: usize = 1024;

#[derive(Clone, Copy)]
struct Rect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Rect {
    fn of(b: Bounds<Pixels>) -> Self {
        let (x, y) = (design(b.origin.x), design(b.origin.y));
        Self {
            left: x,
            top: y,
            right: x + design(b.size.width),
            bottom: y + design(b.size.height),
        }
    }

    fn clip(self, o: Self) -> Self {
        Self {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }

    fn union(self, o: Self) -> Self {
        Self {
            left: self.left.min(o.left),
            top: self.top.min(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
        }
    }

    fn overlaps(self, o: Self) -> bool {
        self.left < o.right && self.right > o.left && self.top < o.bottom && self.bottom > o.top
    }

    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    fn within(self, x: f32, y: f32, radius: f32) -> bool {
        let dx = (self.left - x).max(0.0).max(x - self.right);
        let dy = (self.top - y).max(0.0).max(y - self.bottom);
        dx * dx + dy * dy <= radius * radius
    }
}

/// Shaped line behind a span, with the layout bytes and `x` where the span begins.
pub(crate) fn span_layout(span: &VisualSpan) -> Option<(&LineLayout, usize, f32)> {
    match &span.metric {
        SpanMetric::Shaped(line) => Some((line, 0, 0.0)),
        SpanMetric::Wrapped {
            layout,
            local_range,
            start_x,
        } => Some((
            &layout.unwrapped_layout,
            local_range.start,
            design(*start_x),
        )),
        SpanMetric::Atomic => None,
    }
}

/// Splitting a line by bytes only keeps its look when glyphs run in byte order.
pub(crate) fn is_byte_ordered(layout: &LineLayout) -> bool {
    layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|g| g.index))
        .is_sorted()
}

/// Window `x` range that `range` covers on `span`.
fn span_extent(span: &VisualSpan, range: &Range<usize>) -> Option<Rect> {
    let start = range.start.max(span.text_range.start);
    let end = range.end.min(span.text_range.end);
    if start >= end {
        return None;
    }
    let (layout, base, start_x) = span_layout(span)?;
    let x = |byte: usize| design(layout.x_for_index(base + byte - span.text_range.start)) - start_x;
    let (ox, oy) = (design(span.origin.x), design(span.origin.y));
    let (x0, x1) = (x(start), x(end));
    let rect = Rect {
        left: ox + x0,
        top: oy,
        right: ox + x1,
        bottom: oy + design(span.line_height),
    };
    let finite = [rect.left, rect.top, rect.right, rect.bottom]
        .into_iter()
        .all(f32::is_finite);
    (finite && rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

/// Prose of a sent or received message: never tool rows, reasoning, quotes or code.
fn is_target(block: &SelectableBlock) -> bool {
    block.kind != BlockKind::CodeLine
        && (block.is_reply_content || block.author == ReplyToAuthor::User)
}

struct Scan<'a> {
    inner: &'a SelectionInner,
    request: &'a TextEffectRequest,
    pane: Rect,
    band: Rect,
    radius: f32,
}

struct Word<'a> {
    block: &'a SelectableBlock,
    clip: Rect,
    range: Range<usize>,
    distance: f32,
}

impl<'a> Scan<'a> {
    fn clip_of(&self, block: &SelectableBlock) -> Rect {
        let mut clip = Rect::of(block.clip_mask).clip(self.pane);
        // Rows scroll behind the pinned prompt.
        if let Some((pinned, bottom)) = self.inner.effects.sticky
            && block.msg_idx != pinned
        {
            clip.top = clip.top.max(bottom);
        }
        clip
    }

    /// Runs of animatable text inside the band. Code, links and widgets split words.
    fn open_ranges(&self, block: &SelectableBlock) -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = Vec::new();
        for span in &block.spans {
            let top = design(span.origin.y);
            if top >= self.band.bottom || top + design(span.line_height) <= self.band.top {
                continue;
            }
            let skipped = self.inner.effects.skip.iter().any(|(id, r)| {
                *id == block.id && r.start < span.text_range.end && r.end > span.text_range.start
            });
            let usable = span_layout(span).is_some_and(|(layout, _, _)| is_byte_ordered(layout));
            if skipped || !usable {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == span.text_range.start => last.end = span.text_range.end,
                _ => out.push(span.text_range.clone()),
            }
        }
        out
    }

    fn words(&self) -> Vec<Word<'a>> {
        let mut words = Vec::new();
        let mut budget = MAX_MEASURED_WORDS;
        let blocks: Box<dyn Iterator<Item = &'a SelectableBlock>> = if self.request.landing {
            Box::new(self.inner.effects.title.iter())
        } else {
            Box::new(self.inner.blocks.iter().filter(|b| is_target(b)))
        };
        for block in blocks {
            if !Rect::of(block.bounds).within(self.request.x, self.request.y, self.radius) {
                continue;
            }
            let clip = self.clip_of(block);
            for open in self.open_ranges(block) {
                let Some(text) = block.text.get(open.clone()) else {
                    continue;
                };
                for piece in text.split_whitespace() {
                    if budget == 0 {
                        break;
                    }
                    budget -= 1;
                    let start = open.start + (piece.as_ptr() as usize - text.as_ptr() as usize);
                    let range = start..start + piece.len();
                    let rect = block
                        .spans
                        .iter()
                        .filter_map(|s| span_extent(s, &range))
                        .reduce(Rect::union);
                    let Some(rect) = rect else { continue };
                    if rect.overlaps(clip)
                        && rect.within(self.request.x, self.request.y, self.radius)
                    {
                        let cx = (rect.left + rect.right) * 0.5 - self.request.x;
                        let cy = (rect.top + rect.bottom) * 0.5 - self.request.y;
                        words.push(Word {
                            block,
                            clip,
                            range,
                            distance: cx.hypot(cy),
                        });
                    }
                }
            }
        }
        words.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        words.truncate(MAX_WORDS);
        words
    }
}

/// Small pseudo-random source; the scatter only needs varied, not secure, numbers.
struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Self {
        Self(RandomState::new().hash_one(seed) | 1)
    }

    fn roll(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn lift_glyph(
    scan: &Scan<'_>,
    word: &Word<'_>,
    range: Range<usize>,
    floor: f32,
    dice: &mut Dice,
) -> Option<FlyingGlyph> {
    let span = word
        .block
        .spans
        .iter()
        .find(|s| s.text_range.start <= range.start && s.text_range.end >= range.end)?;
    let rect = span_extent(span, &range)?;
    let (cx, cy) = (
        (rect.left + rect.right) * 0.5,
        (rect.top + rect.bottom) * 0.5,
    );
    let (x, y) = (cx - scan.pane.left, cy - scan.pane.top);
    let point_x = scan.request.x - scan.pane.left;
    let distance = (cx - scan.request.x).hypot(cy - scan.request.y);
    if !word.clip.contains(cx, cy) || y >= floor || distance > scan.radius {
        return None;
    }
    let (layout, base, _) = span_layout(span)?;
    let local = base + range.start - span.text_range.start;
    let piece = layout.split_at(local + range.len()).0.split_at(local).1;
    let half_width = (rect.right - rect.left) * 0.5;
    let half_height = (design(layout.ascent) + design(layout.descent)) * 0.5;
    let direction = if x < point_x { -1.0 } else { 1.0 };
    let width = scan.pane.right - scan.pane.left;
    let room = if direction < 0.0 { x } else { width - x };
    let reach = (room - half_width - 10.0).clamp(0.0, 230.0);
    let dx = direction * reach * dice.roll().powf(1.4);
    let mound = (1.0 - (x + dx - point_x).abs() / 300.0).max(0.0);
    Some(FlyingGlyph {
        block: word.block.id,
        msg_id: Arc::clone(&word.block.msg_id),
        range,
        layout: Arc::new(piece),
        line_height: rect.bottom - rect.top,
        x,
        y,
        half_width,
        dx,
        drop: floor - y - half_height - dice.roll() * (6.0 + mound * 28.0),
        lift: (y * 0.86).min(70.0 + dice.roll() * 150.0),
        delay: distance / scan.radius * 0.05,
        color: None,
    })
}

fn lift_glyphs(scan: &Scan<'_>, words: &[Word<'_>], floor: f32) -> Vec<FlyingGlyph> {
    let mut dice = Dice::new(scan.request.id);
    let mut glyphs = Vec::new();
    let mut budget = MAX_MEASURED_GLYPHS;
    'words: for word in words {
        let Some(text) = word.block.text.get(word.range.clone()) else {
            continue;
        };
        // An unspaced word can span thousands of lines: never segment all of it.
        let head = &text[..text.floor_char_boundary(4096)];
        let mut start = 0;
        for end in (scan.request.graphemes)(head) {
            if end <= start || end > head.len() || !head.is_char_boundary(end) {
                continue;
            }
            if budget == 0 || glyphs.len() == MAX_GLYPHS {
                break 'words;
            }
            // The cut at 4096 bytes may fall inside the last character.
            if end == head.len() && head.len() < text.len() {
                break;
            }
            budget -= 1;
            let range = word.range.start + start..word.range.start + end;
            start = end;
            glyphs.extend(lift_glyph(scan, word, range, floor, &mut dice));
        }
    }
    glyphs.sort_by(|a, b| {
        a.y.round()
            .total_cmp(&b.y.round())
            .then(a.x.total_cmp(&b.x))
    });
    glyphs
}

/// Builds the effect for `request`, or `None` when no nearby text can animate.
pub(super) fn build_effect(
    inner: &SelectionInner,
    request: &TextEffectRequest,
    duration: Duration,
    now: Instant,
) -> Option<LiveEffect> {
    let radius = clamp_option(request.radius, DEFAULT_RADIUS_PX, MAX_RADIUS_PX);
    let pane = Rect::of(request.pane);
    let mut band = pane;
    band.top = band.top.max(request.y - radius);
    band.bottom = band.bottom.min(request.y + radius);
    let scan = Scan {
        inner,
        request,
        pane,
        band,
        radius,
    };
    let words = scan.words();
    if words.is_empty() {
        return None;
    }
    let scatter = request.mode == TextEffectMode::Scatter && !request.reduced_motion;
    let kind = if scatter {
        let floor = (request.floor_y - pane.top).min(pane.bottom - pane.top);
        if floor <= 0.0 {
            return None;
        }
        let glyphs = lift_glyphs(&scan, &words, floor);
        if glyphs.is_empty() {
            return None;
        }
        let mut blocks: Vec<BlockStamp> = Vec::new();
        for word in &words {
            if !blocks.iter().any(|b| b.id == word.block.id)
                && glyphs.iter().any(|g| g.block == word.block.id)
            {
                blocks.push(BlockStamp {
                    id: word.block.id,
                    msg_id: Arc::clone(&word.block.msg_id),
                    text: Arc::clone(&word.block.text),
                    x: design(word.block.bounds.origin.x),
                    y: design(word.block.bounds.origin.y),
                });
            }
        }
        EffectKind::Scatter {
            glyphs,
            blocks,
            pane: request.pane,
            floor,
        }
    } else {
        let words = words
            .into_iter()
            .map(|w| WordHit {
                block: w.block.id,
                msg_id: Arc::clone(&w.block.msg_id),
                range: w.range,
                distance: w.distance,
            })
            .collect();
        if request.reduced_motion {
            EffectKind::Still { words }
        } else {
            EffectKind::Ripple { words, radius }
        }
    };
    Some(LiveEffect {
        id: request.id,
        start: now,
        duration,
        accent: request.accent,
        kind,
    })
}
