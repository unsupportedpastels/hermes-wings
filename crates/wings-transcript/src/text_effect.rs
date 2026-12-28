//! Short-lived transcript text effects (ripple and scatter) drawn on native glyphs.
//!
//! An effect never edits text, layout or the selection registry. It only changes how
//! already shaped glyphs are painted, as a function of the current time, so every letter
//! is back as soon as the effect ends, is cancelled, or a frame is drawn after its
//! deadline. With no effect running the paint path is one empty-list check per line.
//!
//! Limits and motion follow Hermes Desktop's `app/chat/overlay/{text-effect,scatter}.ts`.

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wings_ui::scale::{design, px};

use gpui::{Bounds, Hsla, LineLayout, Pixels, point, size};

use crate::selection::{SelectableBlock, SelectionBlockId, TranscriptSelection};

#[path = "text_effect_collect.rs"]
mod collect;
#[path = "text_effect_paint.rs"]
mod paint;

pub(crate) use collect::{is_byte_ordered, span_layout};
pub use paint::{TextEffectLayer, text_effect_layer};
pub(crate) use paint::{effect_title, paint_effect_line, paint_effect_spans, skip_effects};

const DEFAULT_RADIUS_PX: f32 = 160.0;
const MAX_RADIUS_PX: f32 = 480.0;
const RIPPLE_DEFAULT_MS: f32 = 900.0;
const RIPPLE_MAX_MS: f32 = 2000.0;
const REDUCED_MOTION_MS: f32 = 500.0;
const SCATTER_DEFAULT_MS: f32 = 5500.0;
const SCATTER_MAX_MS: f32 = 6000.0;
const RIPPLE_BAND_PX: f32 = 28.0;
/// Effects alive at once across every overlay contribution of one chat.
const MAX_LIVE_EFFECTS: usize = 8;
/// Registry id of the landing title, which has no transcript message.
pub(crate) const TITLE_BLOCK: SelectionBlockId = SelectionBlockId {
    msg_idx: usize::MAX,
    block_seq: 0,
};

/// Splits text into user-perceived characters, returning each one's end byte offset.
pub type GraphemeEnds = fn(&str) -> Vec<usize>;

/// How a text effect moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextEffectMode {
    /// Words near the point light up as a ring passes over them.
    #[default]
    Ripple,
    /// Letters near the point fall onto the composer and fly back.
    Scatter,
}

/// One effect request in window coordinates.
#[derive(Clone, Debug)]
pub struct TextEffectRequest {
    /// Caller-chosen id used to cancel this effect.
    pub id: u64,
    pub mode: TextEffectMode,
    pub x: f32,
    pub y: f32,
    pub radius: Option<f32>,
    pub duration_ms: Option<f32>,
    /// The chat pane the effect belongs to.
    pub pane: Bounds<Pixels>,
    /// Window `y` of the topmost composer edge, where scattered letters land.
    pub floor_y: f32,
    /// Whether the pane shows the landing title instead of a transcript.
    pub landing: bool,
    pub accent: Hsla,
    pub reduced_motion: bool,
    pub graphemes: GraphemeEnds,
}

/// How one painted glyph range currently looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EffectInk {
    Hidden,
    Crest(Hsla),
    Wake(Hsla),
}

#[derive(Clone, Debug)]
struct WordHit {
    block: SelectionBlockId,
    msg_id: Arc<str>,
    range: Range<usize>,
    distance: f32,
}

#[derive(Clone, Debug)]
struct FlyingGlyph {
    block: SelectionBlockId,
    msg_id: Arc<str>,
    range: Range<usize>,
    layout: Arc<LineLayout>,
    line_height: f32,
    /// Resting center, relative to the pane.
    x: f32,
    y: f32,
    half_width: f32,
    dx: f32,
    drop: f32,
    lift: f32,
    delay: f32,
    /// The text color, learned when the letter is first hidden.
    color: Option<Hsla>,
}

/// Where a scattered block sat when its letters were lifted.
#[derive(Clone, Debug)]
struct BlockStamp {
    id: SelectionBlockId,
    msg_id: Arc<str>,
    text: Arc<str>,
    x: f32,
    y: f32,
}

#[derive(Clone, Debug)]
enum EffectKind {
    Ripple {
        words: Vec<WordHit>,
        radius: f32,
    },
    /// Reduced motion: the words stay tinted and nothing moves.
    Still {
        words: Vec<WordHit>,
    },
    Scatter {
        glyphs: Vec<FlyingGlyph>,
        blocks: Vec<BlockStamp>,
        pane: Bounds<Pixels>,
        floor: f32,
    },
}

#[derive(Clone, Debug)]
struct LiveEffect {
    id: u64,
    start: Instant,
    duration: Duration,
    accent: Hsla,
    kind: EffectKind,
}

impl LiveEffect {
    /// Fraction of the effect that has passed; `1.0` and above means it is over.
    fn progress(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.start).as_secs_f32()
            / self.duration.as_secs_f32().max(f32::EPSILON)
    }

    fn is_animated(&self) -> bool {
        !matches!(self.kind, EffectKind::Still { .. })
    }
}

/// Running effects and the text they must leave alone, stored with the block registry.
#[derive(Default)]
pub(crate) struct EffectStore {
    live: Vec<LiveEffect>,
    pending: Vec<TextEffectRequest>,
    skip: Vec<(SelectionBlockId, Range<usize>)>,
    /// The pinned prompt's message index and bottom edge.
    sticky: Option<(usize, f32)>,
    title: Option<SelectableBlock>,
}

impl EffectStore {
    pub(crate) fn is_idle(&self) -> bool {
        self.live.is_empty() && self.pending.is_empty()
    }

    /// Forgets per-frame marks before the transcript registers its blocks again.
    pub(crate) fn begin_frame(&mut self) {
        self.skip.clear();
        self.sticky = None;
    }

    /// Keeps effects off `range` of block `id` (code, links and shortened text).
    pub(crate) fn skip_range(&mut self, id: SelectionBlockId, range: Range<usize>) {
        self.skip.push((id, range));
    }

    /// Notes the bottom edge of the pinned prompt, which covers the rows behind it.
    pub(crate) fn note_sticky(&mut self, prompt: &SelectableBlock) {
        let (msg_idx, bottom) = (prompt.msg_idx, design(prompt.bounds.bottom()));
        if bottom.is_finite() {
            let lowest = self.sticky.map_or(bottom, |(_, b)| b.max(bottom));
            self.sticky = Some((msg_idx, lowest));
        }
    }

    /// Returns the pinned sticky prompt's message index and bottom edge, if active this frame.
    pub(crate) fn sticky_cover(&self) -> Option<(usize, f32)> {
        self.sticky
    }

    fn remove(&mut self, keep: impl Fn(&LiveEffect) -> bool) -> bool {
        let before = self.live.len();
        self.live.retain(keep);
        before != self.live.len()
    }

    /// Looks for effect ink over `range` of one block, sorted and without overlaps.
    fn ink_for(
        &self,
        id: SelectionBlockId,
        msg_id: &str,
        range: &Range<usize>,
        now: Instant,
    ) -> Vec<(Range<usize>, EffectInk)> {
        let mut runs: Vec<(Range<usize>, EffectInk)> = Vec::new();
        let mut push = |hit: &Range<usize>, ink: EffectInk| {
            let clipped = hit.start.max(range.start)..hit.end.min(range.end);
            if clipped.start < clipped.end {
                runs.push((clipped, ink));
            }
        };
        for effect in &self.live {
            let progress = effect.progress(now);
            if progress >= 1.0 {
                continue;
            }
            let same = |b: SelectionBlockId, m: &Arc<str>| b == id && m.as_ref() == msg_id;
            match &effect.kind {
                EffectKind::Ripple { words, radius } => {
                    let front = radius * progress;
                    for word in words.iter().filter(|w| same(w.block, &w.msg_id)) {
                        if let Some(ink) = ripple_ink(word.distance, front, effect.accent) {
                            push(&word.range, ink);
                        }
                    }
                }
                EffectKind::Still { words } => {
                    for word in words.iter().filter(|w| same(w.block, &w.msg_id)) {
                        push(&word.range, EffectInk::Wake(effect.accent));
                    }
                }
                EffectKind::Scatter { glyphs, .. } => {
                    let count = glyphs.len();
                    for (index, glyph) in glyphs.iter().enumerate() {
                        if same(glyph.block, &glyph.msg_id)
                            && flight_time(progress, glyph.delay, index, count) >= 0.0
                        {
                            push(&glyph.range, EffectInk::Hidden);
                        }
                    }
                }
            }
        }
        // A letter in flight must not also be painted in place by another effect.
        runs.sort_by_key(|(r, ink)| (r.start, *ink != EffectInk::Hidden, r.end));
        let hidden: Vec<Range<usize>> = runs
            .iter()
            .filter(|(_, ink)| *ink == EffectInk::Hidden)
            .map(|(r, _)| r.clone())
            .collect();
        let mut out: Vec<(Range<usize>, EffectInk)> = Vec::with_capacity(runs.len());
        for (run, ink) in runs {
            for part in cut_out(
                run,
                if ink == EffectInk::Hidden {
                    &[]
                } else {
                    &hidden
                },
            ) {
                out.push((part, ink));
            }
        }
        out.sort_by_key(|(r, _)| r.start);
        let mut end = range.start;
        out.retain_mut(|(r, _)| {
            r.start = r.start.max(end);
            let keep = r.start < r.end;
            end = end.max(r.end);
            keep
        });
        out
    }

    /// Learns the paint color of letters that are about to fly.
    fn learn_color(
        &mut self,
        id: SelectionBlockId,
        msg_id: &str,
        range: &Range<usize>,
        color: Hsla,
    ) {
        for effect in &mut self.live {
            if let EffectKind::Scatter { glyphs, .. } = &mut effect.kind {
                for glyph in glyphs.iter_mut().filter(|g| {
                    g.color.is_none()
                        && g.block == id
                        && g.msg_id.as_ref() == msg_id
                        && g.range.start >= range.start
                        && g.range.end <= range.end
                }) {
                    glyph.color = Some(color);
                }
            }
        }
    }
}

/// Removes every `holes` range (sorted) from `run`.
fn cut_out(run: Range<usize>, holes: &[Range<usize>]) -> Vec<Range<usize>> {
    let (mut out, mut at) = (Vec::new(), run.start);
    for hole in holes
        .iter()
        .filter(|h| h.end > run.start && h.start < run.end)
    {
        if hole.start > at {
            out.push(at..hole.start);
        }
        at = at.max(hole.end);
    }
    if at < run.end {
        out.push(at..run.end);
    }
    out
}

fn ripple_ink(distance: f32, front: f32, accent: Hsla) -> Option<EffectInk> {
    if (distance - front).abs() <= RIPPLE_BAND_PX * 0.5 {
        Some(EffectInk::Crest(accent))
    } else if distance < front && front - distance <= RIPPLE_BAND_PX * 2.0 {
        Some(EffectInk::Wake(accent))
    } else {
        None
    }
}

/// The letter's own clock: negative while it still rests in its line.
///
/// It runs forward after `delay` and backward before its turn to return, so the way back
/// is the fall in reverse.
fn flight_time(progress: f32, delay: f32, index: usize, count: usize) -> f32 {
    let last = count.saturating_sub(1).max(1) as f32;
    let finish = 0.77 + 0.22 * index as f32 / last;
    (progress - delay).min(finish - progress)
}

/// Offset from the resting position at flight time `time`, with two small bounces.
fn flight_offset(dx: f32, drop: f32, lift: f32, time: f32) -> (f32, f32) {
    let u = (time / 0.21).clamp(0.0, 1.0);
    let v = ((time - 0.21) / 0.055).clamp(0.0, 1.0);
    let w = ((time - 0.265) / 0.035).clamp(0.0, 1.0);
    let bounce = 4.0 * (15.0 * v * (1.0 - v) + 4.0 * w * (1.0 - w));
    (
        dx * (0.93 * u * (2.0 - u) + 0.05 * v + 0.02 * w),
        drop * u * u - 4.0 * lift * u * (1.0 - u) - bounce,
    )
}

fn clamp_option(value: Option<f32>, fallback: f32, max: f32) -> f32 {
    value
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(fallback, |v| v.min(max))
}

fn duration_for(request: &TextEffectRequest) -> Duration {
    let ms = match request.mode {
        _ if request.reduced_motion => REDUCED_MOTION_MS,
        TextEffectMode::Ripple => {
            clamp_option(request.duration_ms, RIPPLE_DEFAULT_MS, RIPPLE_MAX_MS)
        }
        TextEffectMode::Scatter => {
            clamp_option(request.duration_ms, SCATTER_DEFAULT_MS, SCATTER_MAX_MS)
        }
    };
    Duration::from_secs_f64((f64::from(ms) / 1000.0).max(0.001))
}

fn pane_rect(pane: Bounds<Pixels>, floor: f32) -> Bounds<Pixels> {
    let height = (floor - design(pane.origin.y)).clamp(0.0, design(pane.size.height));
    Bounds::new(
        point(pane.origin.x, pane.origin.y),
        size(pane.size.width, px(height)),
    )
}

impl TranscriptSelection {
    /// Starts an effect on the text painted in the last frame.
    ///
    /// Returns how long it can run, or `None` when nothing near the point can animate.
    pub fn play_text_effect(&self, request: TextEffectRequest, now: Instant) -> Option<Duration> {
        if !(request.x.is_finite() && request.y.is_finite() && request.floor_y.is_finite()) {
            return None;
        }
        let duration = duration_for(&request);
        let mut inner = self.0.borrow_mut();
        inner.effects.remove(|e| e.id != request.id);
        if inner.effects.live.len() + inner.effects.pending.len() >= MAX_LIVE_EFFECTS {
            return None;
        }
        // Focusing the composer drops the block registry until the next frame.
        if !request.landing && !inner.sealed {
            inner.effects.pending.push(request);
            return Some(duration);
        }
        let effect = collect::build_effect(&inner, &request, duration, now)?;
        inner.effects.live.push(effect);
        Some(duration)
    }

    /// Ends effect `id` at once; returns `true` when it was running.
    pub fn cancel_text_effect(&self, id: u64) -> bool {
        let store = &mut self.0.borrow_mut().effects;
        let waiting = store.pending.len();
        store.pending.retain(|r| r.id != id);
        store.remove(|e| e.id != id) || waiting != store.pending.len()
    }

    /// Ends every scatter effect, as Desktop does on scroll, typing and resize.
    pub fn cancel_scatter_effects(&self) -> bool {
        let store = &mut self.0.borrow_mut().effects;
        let waiting = store.pending.len();
        store.pending.retain(|r| r.mode != TextEffectMode::Scatter);
        store.remove(|e| !matches!(e.kind, EffectKind::Scatter { .. }))
            || waiting != store.pending.len()
    }

    /// Ends every effect and forgets the landing title.
    pub fn clear_text_effects(&self) -> bool {
        let store = &mut self.0.borrow_mut().effects;
        let had = !store.is_idle();
        store.live.clear();
        store.pending.clear();
        store.title = None;
        had
    }

    /// Returns `true` while any effect is running or waiting for its first frame.
    pub fn has_text_effects(&self) -> bool {
        !self.0.borrow().effects.is_idle()
    }

    /// Text currently hidden from its line because it is in flight, in reading order.
    #[doc(hidden)]
    pub fn debug_hidden_text(&self, now: Instant) -> Vec<String> {
        let inner = self.0.borrow();
        let blocks = inner.blocks.iter().chain(inner.effects.title.iter());
        blocks
            .flat_map(|b| {
                inner
                    .effects
                    .ink_for(b.id, &b.msg_id, &(0..b.text.len()), now)
                    .into_iter()
                    .filter(|(_, ink)| *ink == EffectInk::Hidden)
                    .map(|(r, _)| b.text[r].to_owned())
            })
            .collect()
    }

    /// Text currently tinted by a ripple, in reading order.
    #[doc(hidden)]
    pub fn debug_tinted_text(&self, now: Instant) -> Vec<String> {
        let inner = self.0.borrow();
        let blocks = inner.blocks.iter().chain(inner.effects.title.iter());
        blocks
            .flat_map(|b| {
                inner
                    .effects
                    .ink_for(b.id, &b.msg_id, &(0..b.text.len()), now)
                    .into_iter()
                    .filter(|(_, ink)| *ink != EffectInk::Hidden)
                    .map(|(r, _)| b.text[r].to_owned())
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "text_effect_tests.rs"]
mod tests;
