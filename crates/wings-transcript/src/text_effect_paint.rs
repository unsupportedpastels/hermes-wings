//! Paints lines that an effect touches, letters in flight, and the landing title.

use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Bounds, ContentMask, DecorationRun, Deferred, Element, ElementId,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, LineLayout, Pixels, Point,
    Rgba, SharedString, Style, TextAlign, UnderlineStyle, Window, point,
};
use wings_ui::tracked_text::TrackedDisplayText;
use wings_ui::z_order::{STAGE_OVERLAY, deferred_layer};

use super::{EffectInk, EffectKind, TITLE_BLOCK, collect, flight_offset, flight_time, pane_rect};
use crate::model::ReplyToAuthor;
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBinding, SpanMetric, TranscriptSelection, VisualSpan,
};
use crate::view::display_text::has_finite_non_neg_bounds;

/// One decoration covering a whole piece of a line.
fn decoration(len: usize, color: Hsla, underline: Option<UnderlineStyle>) -> [DecorationRun; 1] {
    [DecorationRun {
        len: u32::try_from(len).unwrap_or(u32::MAX),
        color,
        background_color: None,
        underline,
        strikethrough: None,
    }]
}

/// CSS `color-mix(in srgb, a share, b)` for opaque text colors.
fn mix(a: Hsla, share: f32, b: Hsla) -> Hsla {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let blend = |x: f32, y: f32| x * share + y * (1.0 - share);
    Rgba {
        r: blend(a.r, b.r),
        g: blend(a.g, b.g),
        b: blend(a.b, b.b),
        a: blend(a.a, b.a),
    }
    .into()
}

fn paint_piece(
    layout: &LineLayout,
    origin: Point<Pixels>,
    line_height: Pixels,
    ink: Option<EffectInk>,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let mut paint = |origin, runs: &[DecorationRun]| {
        let _ = layout.paint(origin, line_height, TextAlign::Left, None, runs, window, cx);
    };
    match ink {
        None => paint(origin, &decoration(layout.len, color, None)),
        Some(EffectInk::Hidden) => {}
        Some(EffectInk::Wake(accent)) => {
            paint(
                origin,
                &decoration(layout.len, mix(accent, 0.55, color), None),
            );
        }
        Some(EffectInk::Crest(accent)) => {
            let lifted = point(origin.x, origin.y - px(1.0));
            paint(lifted, &decoration(layout.len, accent.opacity(0.3), None));
            let wave = UnderlineStyle {
                thickness: px(1.0),
                color: Some(accent.opacity(0.55)),
                wavy: true,
            };
            paint(origin, &decoration(layout.len, accent, Some(wave)));
        }
    }
}

/// Paints one span piece by piece when an effect touches it.
///
/// Returns `false`, having painted nothing, when the caller should paint as usual.
pub(crate) fn paint_effect_line(
    binding: &SelectionBinding,
    span: &VisualSpan,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if binding.state.0.borrow().effects.is_idle() {
        return false;
    }
    let now = cx.background_executor().now();
    paint_span(
        &binding.state,
        (binding.id, &binding.msg_id),
        span,
        (color, now),
        window,
        cx,
    )
}

fn paint_span(
    state: &TranscriptSelection,
    (id, msg_id): (crate::selection::SelectionBlockId, &Arc<str>),
    span: &VisualSpan,
    (color, now): (Hsla, Instant),
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let range = span.text_range.clone();
    let inks = {
        let store = &mut state.0.borrow_mut().effects;
        store.learn_color(id, msg_id, &range, color);
        store.ink_for(id, msg_id, &range, now)
    };
    if inks.is_empty() {
        return false;
    }
    let Some((layout, base, _)) = collect::span_layout(span) else {
        return false;
    };
    let local = |byte: usize| (base + byte - range.start).min(layout.len);
    let x0 = layout.x_for_index(local(range.start));
    let mut piece = |part: Range<usize>, ink: Option<EffectInk>| {
        let (from, to) = (local(part.start), local(part.end));
        if from < to {
            let glyphs = layout.split_at(to).0.split_at(from).1;
            let origin = point(span.origin.x + layout.x_for_index(from) - x0, span.origin.y);
            paint_piece(&glyphs, origin, span.line_height, ink, color, window, cx);
        }
    };
    let mut at = range.start;
    for (run, ink) in inks {
        piece(at..run.start, None);
        at = run.end;
        piece(run, Some(ink));
    }
    piece(at..range.end, None);
    true
}

/// Paints a whole block span by span when an effect touches any of its lines.
///
/// Returns `false`, having painted nothing, when the block should paint as usual.
pub(crate) fn paint_effect_spans(
    binding: &SelectionBinding,
    spans: &[VisualSpan],
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let now = cx.background_executor().now();
    let touched = {
        let effects = &binding.state.0.borrow().effects;
        !effects.is_idle()
            && spans.iter().any(|s| {
                let range = &s.text_range;
                !effects
                    .ink_for(binding.id, &binding.msg_id, range, now)
                    .is_empty()
            })
    };
    if touched {
        let block = (binding.id, &binding.msg_id);
        for span in spans {
            if !paint_span(&binding.state, block, span, (color, now), window, cx) {
                paint_plain(span, color, window, cx);
            }
        }
    }
    touched
}

fn paint_plain(span: &VisualSpan, color: Hsla, window: &mut Window, cx: &mut App) {
    if let Some((layout, from, _)) = collect::span_layout(span) {
        let to = (from + span.text_range.len()).min(layout.len);
        if from < to {
            let glyphs = layout.split_at(to).0.split_at(from).1;
            paint_piece(
                &glyphs,
                span.origin,
                span.line_height,
                None,
                color,
                window,
                cx,
            );
        }
    }
}

/// Keeps effects off `range`: code, addresses, or a line shortened with an ellipsis.
pub(crate) fn skip_effects(binding: &SelectionBinding, range: Range<usize>) {
    let mut inner = binding.state.0.borrow_mut();
    inner.effects.skip_range(binding.id, range);
}

/// Zero-size element that ages effects and paints letters in flight above the chat.
pub struct TextEffectLayer {
    state: TranscriptSelection,
}

/// Returns the effect layer, or `None` (and no work at all) when nothing is running.
pub fn text_effect_layer(state: &TranscriptSelection) -> Option<Deferred> {
    state.has_text_effects().then(|| {
        let layer = TextEffectLayer {
            state: state.clone(),
        };
        deferred_layer(layer, STAGE_OVERLAY)
    })
}

impl TextEffectLayer {
    /// Starts waiting effects and drops finished or outdated ones.
    fn settle(&self, now: Instant) {
        let pending = std::mem::take(&mut self.state.0.borrow_mut().effects.pending);
        for request in pending {
            let _ = self.state.play_text_effect(request, now);
        }
        let mut inner = self.state.0.borrow_mut();
        let inner = &mut *inner;
        let (blocks, title) = (&inner.blocks, &inner.effects.title);
        inner.effects.live.retain(|effect| {
            if effect.progress(now) >= 1.0 {
                return false;
            }
            let EffectKind::Scatter { blocks: stamps, .. } = &effect.kind else {
                return true;
            };
            // The text moved, changed or scrolled away: put every letter back at once.
            stamps.iter().all(|stamp| {
                let current = if stamp.id == TITLE_BLOCK {
                    title.as_ref()
                } else {
                    blocks
                        .binary_search_by_key(&stamp.id, |b| b.id)
                        .ok()
                        .map(|i| &blocks[i])
                };
                current.is_some_and(|b| {
                    b.msg_id == stamp.msg_id
                        && b.text == stamp.text
                        && (design(b.bounds.origin.x) - stamp.x).abs() < 0.5
                        && (design(b.bounds.origin.y) - stamp.y).abs() < 0.5
                })
            })
        });
    }

    fn paint_flights(&self, now: Instant, window: &mut Window, cx: &mut App) -> bool {
        let live = self.state.0.borrow().effects.live.clone();
        let animated = live.iter().any(super::LiveEffect::is_animated);
        for effect in &live {
            let EffectKind::Scatter {
                glyphs,
                pane,
                floor,
                ..
            } = &effect.kind
            else {
                continue;
            };
            let progress = effect.progress(now);
            let top = design(pane.origin.y);
            let mask = ContentMask {
                bounds: pane_rect(*pane, top + floor),
            };
            let width = design(pane.size.width).max(1.0);
            window.with_content_mask(Some(mask), |window| {
                for (index, glyph) in glyphs.iter().enumerate() {
                    let time = flight_time(progress, glyph.delay, index, glyphs.len());
                    let Some(rest) = glyph.color.filter(|_| time >= 0.0) else {
                        continue;
                    };
                    let (dx, dy) = flight_offset(glyph.dx, glyph.drop, glyph.lift, time);
                    let glint =
                        ((progress - 0.36) / 0.1 - (glyph.x + glyph.dx) / width).abs() < 0.09;
                    let landing = progress > 0.5 && time < 0.035;
                    let color = if glint || landing {
                        effect.accent
                    } else {
                        rest
                    };
                    let origin = point(
                        pane.origin.x + px(glyph.x - glyph.half_width + dx),
                        pane.origin.y + px(glyph.y - glyph.line_height * 0.5 + dy),
                    );
                    let runs = decoration(glyph.layout.len, color, None);
                    let height = px(glyph.line_height);
                    let _ = glyph.layout.paint(
                        origin,
                        height,
                        TextAlign::Left,
                        None,
                        &runs,
                        window,
                        cx,
                    );
                }
            });
        }
        animated
    }
}

impl Element for TextEffectLayer {
    type RequestLayoutState = ();
    type PrepaintState = Option<Instant>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Instant> {
        let now = cx.background_executor().now();
        self.settle(now);
        Some(now)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        now: &mut Option<Instant>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(now) = *now
            && self.paint_flights(now, window, cx)
        {
            window.request_animation_frame();
        }
    }
}

/// Landing title whose letters effects can move.
struct EffectTitle {
    inner: TrackedDisplayText,
    text: SharedString,
    state: TranscriptSelection,
}

/// Wraps the landing title so text effects can reach it.
pub(crate) fn effect_title(
    text: impl Into<SharedString>,
    inner: TrackedDisplayText,
    state: &TranscriptSelection,
) -> AnyElement {
    EffectTitle {
        inner,
        text: text.into(),
        state: state.clone(),
    }
    .into_any_element()
}

impl EffectTitle {
    /// One span per letter, since tracked text moves each glyph by its letter spacing.
    fn spans(&self, bounds: Bounds<Pixels>, window: &Window) -> Option<Vec<VisualSpan>> {
        let style = window.text_style();
        let rem = window.rem_size();
        let font_size = style.font_size.to_pixels(rem);
        let line_height = style.line_height_in_pixels(rem);
        // A title wrapped onto several lines stays still.
        if !has_finite_non_neg_bounds(bounds) || bounds.size.height > line_height * 1.5 {
            return None;
        }
        let run = style.to_run(self.text.len());
        let line = window
            .text_system()
            .shape_line(self.text.clone(), font_size, &[run], None);
        let mut starts: Vec<usize> = line
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.index))
            .collect();
        starts.dedup();
        if !starts.is_sorted() {
            return None;
        }
        let tracking = self.inner.tracking_px();
        let ends = starts.iter().skip(1).copied().chain([self.text.len()]);
        let spans = starts
            .iter()
            .zip(ends)
            .enumerate()
            .map(|(step, (&start, end))| {
                let x = line.x_for_index(start);
                VisualSpan {
                    origin: point(
                        bounds.origin.x + x + px(tracking * step as f32),
                        bounds.origin.y,
                    ),
                    line_height,
                    width: line.x_for_index(end) - x,
                    text_range: start..end,
                    metric: SpanMetric::Shaped(Arc::new(line.split_at(end).0.split_at(start).1)),
                }
            });
        Some(spans.collect())
    }
}

impl Element for EffectTitle {
    type RequestLayoutState = <TrackedDisplayText as Element>::RequestLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner
            .prepaint(id, inspector, bounds, layout, window, cx);
        let title = self.spans(bounds, window).map(|spans| SelectableBlock {
            id: TITLE_BLOCK,
            msg_idx: TITLE_BLOCK.msg_idx,
            msg_id: Arc::from(""),
            author: ReplyToAuthor::Assistant,
            can_reply: false,
            is_reply_content: true,
            kind: BlockKind::Flow,
            text: Arc::from(self.text.as_ref()),
            bounds,
            clip_mask: window.content_mask().bounds,
            hitbox: None,
            spans,
            links: Vec::new(),
        });
        self.state.0.borrow_mut().effects.title = title;
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let now = cx.background_executor().now();
        let touched = {
            let inner = self.state.0.borrow();
            let text = 0..self.text.len();
            !inner.effects.is_idle()
                && !inner
                    .effects
                    .ink_for(TITLE_BLOCK, "", &text, now)
                    .is_empty()
        };
        let title = touched
            .then(|| self.state.0.borrow_mut().effects.title.take())
            .flatten();
        let Some(title) = title else {
            self.inner
                .paint(id, inspector, bounds, layout, prepaint, window, cx);
            return;
        };
        let color = window.text_style().color;
        for span in &title.spans {
            let block = (title.id, &title.msg_id);
            if !paint_span(&self.state, block, span, (color, now), window, cx) {
                paint_plain(span, color, window, cx);
            }
        }
        self.state.0.borrow_mut().effects.title = Some(title);
    }
}
