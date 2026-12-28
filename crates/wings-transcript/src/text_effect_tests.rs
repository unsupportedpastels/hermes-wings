use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, GlyphId, Hsla, LineLayout, Pixels, ShapedGlyph, ShapedRun, WrappedLineLayout, hsla,
    point, px, size,
};

use super::{
    EffectInk, MAX_LIVE_EFFECTS, TextEffectMode, TextEffectRequest, flight_offset, flight_time,
};
use crate::model::ReplyToAuthor;
use crate::selection::{
    BlockKind, SelectableBlock, SelectionBlockId, SpanMetric, TranscriptSelection, VisualSpan,
};

const GLYPH: f32 = 10.0;
const LINE: f32 = 20.0;
const ACCENT: Hsla = Hsla {
    h: 0.6,
    s: 1.0,
    l: 0.5,
    a: 1.0,
};

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn mono(text: &str) -> Arc<WrappedLineLayout> {
    let glyphs = text
        .char_indices()
        .enumerate()
        .map(|(step, (index, _))| ShapedGlyph {
            id: GlyphId(1),
            position: point(px(step as f32 * GLYPH), px(0.0)),
            index,
            is_emoji: false,
        })
        .collect();
    Arc::new(WrappedLineLayout {
        unwrapped_layout: Arc::new(LineLayout {
            font_size: px(14.0),
            width: px(text.chars().count() as f32 * GLYPH),
            ascent: px(10.0),
            descent: px(4.0),
            runs: vec![ShapedRun {
                font_id: gpui::FontId(0),
                glyphs,
            }],
            len: text.len(),
        }),
        wrap_boundaries: Default::default(),
        wrap_width: None,
    })
}

/// A block whose `text` wraps every `columns` characters, starting at `(x, y)`.
fn block(msg_idx: usize, text: &str, columns: usize, (x, y): (f32, f32)) -> SelectableBlock {
    let layout = mono(text);
    let ends: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    let mut spans = Vec::new();
    let mut at = 0;
    while at + 1 < ends.len() {
        let next = (at + columns).min(ends.len() - 1);
        let range = ends[at]..ends[next];
        spans.push(VisualSpan {
            origin: point(px(x), px(y + spans.len() as f32 * LINE)),
            line_height: px(LINE),
            width: px((next - at) as f32 * GLYPH),
            text_range: range.clone(),
            metric: SpanMetric::Wrapped {
                layout: Arc::clone(&layout),
                local_range: range,
                start_x: px(at as f32 * GLYPH),
            },
        });
        at = next;
    }
    SelectableBlock {
        id: SelectionBlockId {
            msg_idx,
            block_seq: 0,
        },
        msg_idx,
        msg_id: Arc::from(format!("m-{msg_idx}")),
        author: ReplyToAuthor::Assistant,
        can_reply: true,
        is_reply_content: true,
        kind: BlockKind::Flow,
        text: Arc::from(text),
        bounds: rect(x, y, columns as f32 * GLYPH, spans.len() as f32 * LINE),
        clip_mask: rect(0.0, 0.0, 800.0, 600.0),
        hitbox: None,
        spans,
        links: Vec::new(),
    }
}

fn frame(blocks: Vec<SelectableBlock>) -> TranscriptSelection {
    let state = TranscriptSelection::default();
    {
        let mut inner = state.0.borrow_mut();
        inner.blocks = blocks;
        inner.sealed = true;
    }
    state
}

fn chars(text: &str) -> Vec<usize> {
    text.char_indices().map(|(i, c)| i + c.len_utf8()).collect()
}

fn request(id: u64, mode: TextEffectMode, (x, y): (f32, f32)) -> TextEffectRequest {
    TextEffectRequest {
        id,
        mode,
        x,
        y,
        radius: None,
        duration_ms: None,
        pane: rect(0.0, 0.0, 800.0, 600.0),
        floor_y: 500.0,
        landing: false,
        accent: ACCENT,
        reduced_motion: false,
        graphemes: chars,
    }
}

fn hidden_at(state: &TranscriptSelection, start: Instant, ms: u64) -> String {
    state
        .debug_hidden_text(start + Duration::from_millis(ms))
        .concat()
}

#[test]
fn scatter_hides_letters_then_gives_every_one_back() {
    let state = frame(vec![block(0, "alpha beta", 40, (100.0, 100.0))]);
    let start = Instant::now();
    let life = state.play_text_effect(request(1, TextEffectMode::Scatter, (150.0, 110.0)), start);
    assert_eq!(life, Some(Duration::from_millis(5500)));
    assert_eq!(
        hidden_at(&state, start, 0),
        "",
        "letters leave after a delay"
    );
    assert_eq!(hidden_at(&state, start, 2000), "alphabeta");
    assert_eq!(hidden_at(&state, start, 5499), "");
    // A frame drawn late, past the end, must never leave a hole either.
    assert_eq!(hidden_at(&state, start, 60_000), "");
    assert!(state.cancel_text_effect(1) && !state.has_text_effects());
    assert_eq!(hidden_at(&state, start, 2000), "");
}

#[test]
fn ripple_lights_words_as_the_ring_passes_and_never_hides() {
    let state = frame(vec![block(0, "aa bb cc dd ee ff", 40, (100.0, 100.0))]);
    let start = Instant::now();
    let mut ask = request(1, TextEffectMode::Ripple, (110.0, 110.0));
    ask.radius = Some(200.0);
    assert_eq!(
        state.play_text_effect(ask, start),
        Some(Duration::from_millis(900))
    );
    let lit = |ms| state.debug_tinted_text(start + Duration::from_millis(ms));
    assert_eq!(lit(0), ["aa"]);
    // Front at 100px: the word 90px away crests; words 60px away glow in its wake.
    assert_eq!(lit(450), ["cc", "dd"]);
    assert!(lit(900).is_empty());
    assert!((0..900).all(|ms| hidden_at(&state, start, ms).is_empty()));
}

#[test]
fn a_target_deep_inside_an_unbroken_run_only_lifts_nearby_letters() {
    let text = "x".repeat(3000);
    let state = frame(vec![block(0, &text, 60, (100.0, 0.0))]);
    let start = Instant::now();
    let mut ask = request(1, TextEffectMode::Scatter, (400.0, 210.0));
    ask.radius = Some(45.0);
    assert!(state.play_text_effect(ask, start).is_some());
    let lifted = hidden_at(&state, start, 2000).len();
    assert!((30..=40).contains(&lifted), "{lifted} letters");
}

#[test]
fn limits_match_desktop() {
    let words = "ab ".repeat(900);
    let state = frame(vec![block(0, words.trim_end(), 60, (100.0, 0.0))]);
    let start = Instant::now();
    let mut ask = request(1, TextEffectMode::Scatter, (400.0, 100.0));
    (ask.radius, ask.duration_ms) = (Some(9_000.0), Some(60_000.0));
    assert_eq!(
        state.play_text_effect(ask.clone(), start),
        Some(Duration::from_secs(6))
    );
    assert!(hidden_at(&state, start, 2200).len() <= 360);
    (ask.mode, ask.id) = (TextEffectMode::Ripple, 2);
    assert_eq!(
        state.play_text_effect(ask.clone(), start),
        Some(Duration::from_secs(2))
    );
    for id in 3..=MAX_LIVE_EFFECTS as u64 {
        ask.id = id;
        assert!(state.play_text_effect(ask.clone(), start).is_some());
    }
    ask.id = 99;
    assert_eq!(state.play_text_effect(ask.clone(), start), None);
    ask.x = f32::NAN;
    ask.id = 1;
    assert_eq!(state.play_text_effect(ask, start), None);
}

#[test]
fn clipped_covered_and_foreign_text_is_left_alone() {
    let mut clipped = block(0, "clipped", 40, (100.0, 100.0));
    clipped.clip_mask = rect(0.0, 200.0, 800.0, 300.0);
    let visible = block(1, "visible", 40, (100.0, 210.0));
    let mut tool = block(2, "tool", 40, (100.0, 230.0));
    tool.is_reply_content = false;
    let mut code = block(3, "code", 40, (100.0, 250.0));
    code.kind = BlockKind::CodeLine;
    let state = frame(vec![clipped, visible, tool, code]);
    let start = Instant::now();
    let ask = request(1, TextEffectMode::Scatter, (130.0, 180.0));
    assert!(state.play_text_effect(ask.clone(), start).is_some());
    assert_eq!(hidden_at(&state, start, 2000), "visible");
    // The pinned prompt now covers that row too, so nothing is left to animate.
    let prompt = block(9, "pinned", 40, (100.0, 220.0));
    state.0.borrow_mut().effects.note_sticky(&prompt);
    assert_eq!(state.play_text_effect(ask, start), None);
    assert!(!state.has_text_effects());
}

#[test]
fn skipped_ranges_split_words_and_stay_put() {
    let mut one = block(0, "see CODE now", 40, (100.0, 100.0));
    let split = |range: Range<usize>, from: &VisualSpan| {
        let mut span = from.clone();
        span.origin.x = px(100.0 + range.start as f32 * GLYPH);
        span.width = px(range.len() as f32 * GLYPH);
        if let SpanMetric::Wrapped {
            local_range,
            start_x,
            ..
        } = &mut span.metric
        {
            *start_x = px(range.start as f32 * GLYPH);
            *local_range = range.clone();
        }
        span.text_range = range;
        span
    };
    let whole = one.spans[0].clone();
    one.spans = vec![
        split(0..4, &whole),
        split(4..8, &whole),
        split(8..12, &whole),
    ];
    let id = one.id;
    let state = frame(vec![one]);
    state.0.borrow_mut().effects.skip_range(id, 4..8);
    let start = Instant::now();
    let ask = request(1, TextEffectMode::Scatter, (160.0, 110.0));
    assert!(state.play_text_effect(ask, start).is_some());
    assert_eq!(hidden_at(&state, start, 2000), "seenow");
}

#[test]
fn hidden_wins_over_a_tint_and_ink_never_overlaps() {
    let state = frame(vec![block(0, "alpha", 40, (100.0, 100.0))]);
    let start = Instant::now();
    let at = (120.0, 110.0);
    let mut still = request(1, TextEffectMode::Ripple, at);
    still.reduced_motion = true;
    assert_eq!(
        state.play_text_effect(still, start),
        Some(Duration::from_millis(500))
    );
    let mut fall = request(2, TextEffectMode::Scatter, at);
    (fall.radius, fall.duration_ms) = (Some(16.0), Some(600.0));
    assert!(state.play_text_effect(fall, start).is_some());
    let inner = state.0.borrow();
    let ink = inner.effects.ink_for(
        inner.blocks[0].id,
        "m-0",
        &(0..5),
        start + Duration::from_millis(250),
    );
    assert!(ink.iter().any(|(_, i)| *i == EffectInk::Hidden));
    assert!(ink.iter().any(|(_, i)| *i == EffectInk::Wake(ACCENT)));
    assert!(ink.is_sorted_by(|a, b| a.0.end <= b.0.start), "{ink:?}");
    assert_eq!(ink.iter().map(|(r, _)| r.len()).sum::<usize>(), 5);
}

#[test]
fn reduced_motion_never_moves_a_letter() {
    let state = frame(vec![block(0, "alpha", 40, (100.0, 100.0))]);
    let start = Instant::now();
    let mut ask = request(1, TextEffectMode::Scatter, (120.0, 110.0));
    ask.reduced_motion = true;
    assert!(state.play_text_effect(ask, start).is_some());
    assert!((0..600).all(|ms| hidden_at(&state, start, ms).is_empty()));
    let mid = start + Duration::from_millis(250);
    assert_eq!(state.debug_tinted_text(mid), ["alpha"]);
    let end = start + Duration::from_millis(500);
    assert!(state.debug_tinted_text(end).is_empty());
}

#[test]
fn effects_wait_for_the_next_frame_and_scatter_cancels_alone() {
    let state = frame(vec![block(0, "alpha", 40, (100.0, 100.0))]);
    let start = Instant::now();
    state.0.borrow_mut().sealed = false;
    let at = (120.0, 110.0);
    assert!(
        state
            .play_text_effect(request(1, TextEffectMode::Scatter, at), start)
            .is_some()
    );
    assert!(state.has_text_effects() && hidden_at(&state, start, 2000).is_empty());
    assert!(state.cancel_scatter_effects() && !state.has_text_effects());
    state.0.borrow_mut().sealed = true;
    for (id, mode) in [(2, TextEffectMode::Scatter), (3, TextEffectMode::Ripple)] {
        assert!(
            state
                .play_text_effect(request(id, mode, at), start)
                .is_some()
        );
    }
    assert!(state.cancel_scatter_effects() && state.has_text_effects());
    assert!(state.clear_text_effects() && !state.has_text_effects());
}

#[test]
fn letters_fly_out_rest_on_the_floor_and_fly_home() {
    assert_eq!(flight_offset(50.0, 200.0, 80.0, 0.0), (0.0, 0.0));
    let (x, y) = flight_offset(50.0, 200.0, 80.0, 1.0);
    assert!((x - 50.0).abs() < 0.001 && (y - 200.0).abs() < 0.001);
    assert!(
        flight_offset(50.0, 200.0, 80.0, 0.08).1 < 0.0,
        "rises first"
    );
    for index in 0..10 {
        assert!(flight_time(0.0, 0.03, index, 10) < 0.0);
        assert!(flight_time(0.5, 0.03, index, 10) > 0.25);
        assert!(flight_time(1.0, 0.03, index, 10) < 0.0);
    }
    assert_eq!(hsla(0.6, 1.0, 0.5, 1.0), ACCENT);
}
