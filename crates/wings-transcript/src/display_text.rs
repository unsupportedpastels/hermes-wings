//! Text-layout parity elements for GPUI `0.3.0`:
//! - Re-exports [`wings_ui::tracked_text`] for Portal display headings (`28e866ada7`
//!   `tokens/type.css:42,88,100`, `discovery/discovery.css:156-163,988-992`).
//! - [`build_user_plain_text`]: Blink-parity `word-break: normal` + `overflow-wrap: anywhere`
//!   wrapping for user-bubble plain text (`user-message-text.tsx:158`), avoiding GPUI's
//!   UAX #14 `SY` slash breaks and trailing-space inclusion at wrap boundaries
//!   (`line_layout.rs:448-451`) while keeping single-token/unwrapped text on the fast path.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, FontStyle, GlobalElementId, HighlightStyle,
    InspectorElementId, IntoElement, LayoutId, Pixels, Point, SharedString, Style, TextAlign,
    TextRun, Window, auto, point, size,
};
use wings_ui::Theme;
use wings_ui::tracked_text::{
    MeasuredLines, cache_needs_reflow, is_finite_bounds, sanitize_known_dim, sanitize_limit,
    sanitize_non_negative, shape_single,
};
#[cfg(test)]
pub(crate) use wings_ui::tracked_text::{
    advance_cluster_step, tracked_line_width, wrap_words_greedy,
};
pub(crate) use wings_ui::tracked_text::{render_tracked_display_text, resolve_max_width};

use crate::selection::{SelectionBinding, take_binding};
use crate::selection_text::{
    ElementSelectionPrepaint, paint_element_selection, prepaint_user_wrapped_selection,
    selectable_plain, user_row_shift,
};
use crate::user_text::{InlineStyle, StyledSpan, run_with_style};

/// Returns `true` when `bounds` is finite, non-negative in size, and does not overflow its edges.
pub(crate) fn has_finite_non_neg_bounds(b: Bounds<Pixels>) -> bool {
    if !is_finite_bounds(b) {
        return false;
    }
    let f = design;
    let (x, y, w, h) = (
        f(b.origin.x),
        f(b.origin.y),
        f(b.size.width),
        f(b.size.height),
    );
    w >= 0.0 && h >= 0.0 && (x + w).is_finite() && (y + h).is_finite()
}

/// Checks bounding-box overlap using `f32` comparisons instead of GPUI `0.3.0`'s
/// `Pixels::cmp`, which falls back to `total_cmp` (where `NaN > 0.0` is `true`).
pub(crate) fn bounds_intersect(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let f = design;
    let (ax, ay, aw, ah) = (
        f(a.origin.x),
        f(a.origin.y),
        f(a.size.width),
        f(a.size.height),
    );
    let (bx, by, bw, bh) = (
        f(b.origin.x),
        f(b.origin.y),
        f(b.size.width),
        f(b.size.height),
    );
    aw >= 0.0
        && ah >= 0.0
        && bw >= 0.0
        && bh >= 0.0
        && ax < bx + bw
        && ax + aw > bx
        && ay < by + bh
        && ay + ah > by
}

/// Adds `(dx, dy)` to `origin`, returning `None` if either coordinate is non-finite or overflows.
pub(crate) fn finite_origin(origin: Point<Pixels>, dx: f32, dy: f32) -> Option<Point<Pixels>> {
    let x = design(origin.x) + dx;
    let y = design(origin.y) + dy;
    (x.is_finite() && y.is_finite()).then(|| point(px(x), px(y)))
}

/// Contiguous run of text and nested bold/italic spans merged across adjacent inline nodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InlineTextRun {
    pub(crate) text: String,
    pub(crate) spans: Vec<StyledSpan>,
}

impl InlineTextRun {
    /// Appends `text` with `style`, merging adjacent spans that share identical emphasis.
    pub(crate) fn push(&mut self, text: &str, style: InlineStyle) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        if style.is_plain() {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.range.end == start
            && last.style == style
        {
            last.range.end = end;
        } else {
            self.spans.push(StyledSpan {
                range: start..end,
                style,
            });
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Converts styled spans into [`HighlightStyle`] overlays for [`gpui::StyledText`].
    pub(crate) fn to_highlights(&self) -> Vec<(Range<usize>, HighlightStyle)> {
        self.spans
            .iter()
            .map(|s| {
                let hl = HighlightStyle {
                    font_weight: s.style.bold.then_some(Theme::weight_semibold()),
                    font_style: s.style.italic.then_some(FontStyle::Italic),
                    ..HighlightStyle::default()
                };
                (s.range.clone(), hl)
            })
            .collect()
    }

    /// Builds [`TextRun`] entries covering `slice` on top of the inherited `base` run.
    pub(crate) fn build_text_runs(&self, slice: Range<usize>, base: &TextRun) -> Vec<TextRun> {
        if slice.end <= slice.start
            || slice.end > self.text.len()
            || !self.text.is_char_boundary(slice.start)
            || !self.text.is_char_boundary(slice.end)
        {
            return Vec::new();
        }
        let (mut runs, mut cursor) = (Vec::new(), slice.start);
        let plain = InlineStyle::default();
        let start_idx = self.spans.partition_point(|span| span.range.end <= cursor);
        for span in &self.spans[start_idx..] {
            if span.range.start >= slice.end {
                break;
            }
            let (seg_start, seg_end) =
                (span.range.start.max(cursor), span.range.end.min(slice.end));
            if seg_start > cursor {
                runs.push(run_with_style(base, seg_start - cursor, plain));
            }
            if seg_end > seg_start {
                runs.push(run_with_style(base, seg_end - seg_start, span.style));
            }
            cursor = seg_end;
        }
        if cursor < slice.end {
            runs.push(run_with_style(base, slice.end - cursor, plain));
        }
        runs
    }
}

/// Returns `(keep_end, op_start)` when `text` ends with opening-punctuation characters
/// (UAX #14 `OP`/`QU`) immediately preceded by breakable whitespace (`keep_end` trims that gap).
pub(crate) fn trailing_open_punct_split(text: &str) -> Option<(usize, usize)> {
    let mut op_start = text.len();
    for (idx, ch) in text.char_indices().rev() {
        if matches!(ch, '(' | '[' | '{' | '\'' | '"' | '\u{2018}' | '\u{201c}') {
            op_start = idx;
        } else if op_start == text.len() || !is_break_ws(ch) {
            return None;
        } else {
            return Some((text[..idx].trim_end_matches(is_break_ws).len(), op_start));
        }
    }
    None
}

/// Upper byte bound for custom Blink-parity slash-aware wrapping before falling back to
/// GPUI's native `SharedString` wrapper on huge pastes.
const USER_WRAP_MAX_BYTES: usize = 4096;

pub(crate) struct TextElementState {
    base_run: TextRun,
    font_size: Pixels,
    line_height: Pixels,
    cache: Rc<RefCell<Option<MeasuredLines>>>,
}

pub(crate) fn is_break_ws(ch: char) -> bool {
    ch.is_whitespace() && ch != '\u{00a0}'
}

/// Returns `true` when `text` contains `'/'` followed by non-whitespace.
pub(crate) fn has_inline_slash(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '/' && chars.peek().is_some_and(|next| !is_break_ws(*next)) {
            return true;
        }
    }
    false
}

/// Returns `true` when any explicit line contains breakable whitespace between two
/// non-whitespace characters (so soft-wrapping can trim a trailing space, excluding
/// single-word or trailing-space-only tokens emitted alongside inline code spans).
pub(crate) fn has_inline_break_ws(text: &str) -> bool {
    text.split('\n').any(|raw_para| {
        let para = raw_para.strip_suffix('\r').unwrap_or(raw_para);
        let mut saw_non_ws = false;
        let mut saw_break_ws = false;
        for ch in para.chars() {
            if is_break_ws(ch) {
                saw_break_ws |= saw_non_ws;
            } else {
                if saw_break_ws {
                    return true;
                }
                saw_non_ws = true;
            }
        }
        false
    })
}

/// Returns `true` when [`build_user_plain_text`] routes `text` through [`UserWrappedText`].
pub(crate) fn needs_user_wrapped_text(text: &str) -> bool {
    text.len() <= USER_WRAP_MAX_BYTES && (has_inline_slash(text) || has_inline_break_ws(text))
}

/// Splits a single line into lossless Blink-style soft-wrap atoms: breaks after breakable
/// whitespace, after single `'-'` before non-whitespace/non-`'-'`, and between `]`/`)` and
/// `(`/ `[`, while keeping `'/'` runs attached to neighbors (`user-message-text.tsx:158`).
pub(crate) fn split_blink_wrap_atoms(line: &str) -> Vec<&str> {
    let mut atoms = Vec::new();
    let mut start = 0;
    let mut prev: Option<char> = None;
    let mut iter = line.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        let end = idx + ch.len_utf8();
        if is_break_ws(ch) {
            while iter.next_if(|&(_, c)| is_break_ws(c)).is_some() {}
            let next_start = iter.peek().map_or(line.len(), |&(i, _)| i);
            atoms.push(&line[start..next_start]);
            start = next_start;
            prev = Some(ch);
            continue;
        }
        let next = iter.peek().map(|&(_, c)| c);
        let break_after = match (ch, next) {
            ('-', Some(n)) => prev != Some('-') && !is_break_ws(n) && n != '-',
            (']' | ')', Some('(' | '[')) => true,
            _ => false,
        };
        if break_after {
            atoms.push(&line[start..end]);
            start = end;
        }
        prev = Some(ch);
    }
    if start < line.len() {
        atoms.push(&line[start..]);
    }
    atoms
}

fn push_anywhere_breaks(
    atom: &str,
    limit: f32,
    measure: &impl Fn(&str) -> f32,
    out: &mut Vec<String>,
    current: &mut String,
) {
    let trimmed = atom.trim_end_matches(is_break_ws);
    if trimmed.is_empty() || measure(trimmed) <= limit + 0.01 {
        current.push_str(atom);
        return;
    }
    let tail_ws = &atom[trimmed.len()..];
    let ends: Vec<usize> = trimmed
        .char_indices()
        .map(|(i, c)| i + c.len_utf8())
        .collect();
    let (mut pos, mut base) = (0usize, 0usize);
    while pos < ends.len() {
        let rem = ends.len() - pos;
        let fits = |count: usize| measure(&trimmed[base..ends[pos + count - 1]]) <= limit + 0.01;
        let mut lo = 0usize;
        let mut step = 1usize;
        while step < rem && fits(step) {
            lo = step;
            step = step.saturating_mul(2);
        }
        let mut hi = step.min(rem);
        if hi == rem && pos > 0 && fits(rem) {
            current.push_str(&trimmed[base..]);
            break;
        }
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let take = lo.max(1);
        let cut = ends[pos + take - 1];
        out.push(trimmed[base..cut].to_owned());
        pos += take;
        base = cut;
    }
    current.push_str(tail_ws);
}

/// Result of packing text into wrapped lines along with whether any single explicit
/// paragraph split into two or more visual lines under `max_width`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PackedWrapLines {
    pub(crate) lines: Vec<String>,
    pub(crate) soft_wrapped: bool,
}

/// Packs `text` into wrapped lines honoring `'\n'`/`"\r\n"`, blank lines, Blink soft-wrap
/// boundaries (no breaks after `'/'`), and `overflow-wrap: anywhere` char-level fallback.
#[cfg(test)]
pub(crate) fn pack_wrap_lines(
    text: &str,
    max_width: Option<f32>,
    measure: &impl Fn(&str) -> f32,
) -> Vec<String> {
    pack_wrap_lines_tracked(text, max_width, measure).lines
}

/// Packs `text` into wrapped lines and reports whether any explicit paragraph soft-wrapped.
pub(crate) fn pack_wrap_lines_tracked(
    text: &str,
    max_width: Option<f32>,
    measure: &impl Fn(&str) -> f32,
) -> PackedWrapLines {
    let limit = max_width.and_then(sanitize_limit);
    let mut out = Vec::new();
    let mut soft_wrapped = false;
    for raw_para in text.split('\n') {
        let para = raw_para.strip_suffix('\r').unwrap_or(raw_para);
        let Some(limit) = limit else {
            out.push(para.to_owned());
            continue;
        };
        let fits_limit = |w: f32| w <= limit + 0.01;
        let trimmed_para = para.trim_end_matches(is_break_ws);
        if trimmed_para.is_empty() || fits_limit(measure(trimmed_para)) {
            out.push(trimmed_para.to_owned());
            continue;
        }
        let para_start = out.len();
        let atoms = split_blink_wrap_atoms(para);
        let mut ends = Vec::with_capacity(atoms.len());
        let mut acc = 0usize;
        for atom in &atoms {
            acc += atom.len();
            ends.push(acc);
        }
        let mut current = String::new();
        let mut i = 0usize;
        while i < atoms.len() {
            let mut line_start = if i == 0 { 0 } else { ends[i - 1] };
            let first = &para[line_start..ends[i]];
            let first_trimmed = first.trim_end_matches(is_break_ws);
            if !first_trimmed.is_empty() && !fits_limit(measure(first_trimmed)) {
                current.clear();
                push_anywhere_breaks(first, limit, measure, &mut out, &mut current);
                if current.trim_end_matches(is_break_ws).is_empty() {
                    i += 1;
                    continue;
                }
                line_start = ends[i] - current.len();
            }
            let fits = |end_idx: usize| {
                let s = para[line_start..ends[end_idx]].trim_end_matches(is_break_ws);
                s.is_empty() || fits_limit(measure(s))
            };
            let rem = atoms.len() - 1 - i;
            let mut lo = 0usize;
            let mut step = 1usize;
            while step < rem && fits(i + step) {
                lo = step;
                step = step.saturating_mul(2);
            }
            let mut hi = step.min(rem);
            if hi > 0 && hi == rem && line_start > 0 && fits(i + rem) {
                lo = rem;
            } else {
                while lo + 1 < hi {
                    let mid = lo + (hi - lo) / 2;
                    if fits(i + mid) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
            }
            out.push(
                para[line_start..ends[i + lo]]
                    .trim_end_matches(is_break_ws)
                    .to_owned(),
            );
            i += lo + 1;
        }
        if out.len() > para_start + 1 {
            soft_wrapped = true;
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    PackedWrapLines {
        lines: out,
        soft_wrapped,
    }
}

/// Computes CSS 2.1 §10.3.7 shrink-to-fit layout width for [`UserWrappedText`]:
/// returns `max_width` (clamped finite and `>= content_width`) when any explicit
/// paragraph soft-wrapped, and hugs the widest line (`.ceil()`) otherwise.
pub(crate) fn user_wrapped_layout_width(
    content_width: f32,
    max_width: Option<f32>,
    soft_wrapped: bool,
) -> f32 {
    let raw = sanitize_non_negative(content_width);
    let line_w = sanitize_non_negative(raw.ceil());
    if soft_wrapped && let Some(limit) = max_width.and_then(sanitize_limit).filter(|&w| w > 0.0) {
        if raw > limit + 0.01 {
            line_w
        } else {
            limit.max(raw)
        }
    } else {
        line_w
    }
}

fn shape_user_wrapped(
    text: &str,
    max_width: Option<f32>,
    font_size: Pixels,
    base_run: &TextRun,
    window: &Window,
) -> (MeasuredLines, bool) {
    let measure = |candidate: &str| {
        if candidate.is_empty() {
            0.0
        } else {
            sanitize_non_negative(design(
                shape_single(candidate.to_owned(), font_size, base_run, window).width(),
            ))
        }
    };
    let packed = pack_wrap_lines_tracked(text, max_width, &measure);
    let mut lines = Vec::with_capacity(packed.lines.len());
    let mut widest = 0.0f32;
    for line in packed.lines {
        let shaped = shape_single(line, font_size, base_run, window);
        widest = widest.max(sanitize_non_negative(design(shaped.width())));
        lines.push(shaped);
    }
    (
        MeasuredLines {
            max_width,
            content_width: widest,
            lines,
        },
        packed.soft_wrapped,
    )
}

struct UserWrappedText {
    text: SharedString,
    binding: Option<SelectionBinding>,
}

impl Element for UserWrappedText {
    type RequestLayoutState = TextElementState;
    type PrepaintState = ElementSelectionPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, TextElementState) {
        let ts = window.text_style();
        let rem = window.rem_size();
        let font_size = px(sanitize_non_negative(design(ts.font_size.to_pixels(rem))));
        let line_height = px(sanitize_non_negative(design(ts.line_height_in_pixels(rem))));
        let base_run = ts.to_run(1);
        let cache = Rc::new(RefCell::new(None));
        let (cache_ref, text, run_ref) = (Rc::clone(&cache), self.text.clone(), base_run.clone());
        let style = Style {
            min_size: size(px(0.0).into(), auto()),
            ..Style::default()
        };
        let layout_id = window.request_measured_layout(style, move |known, avail, window, _cx| {
            let known_w = sanitize_known_dim(known.width);
            let known_h = sanitize_known_dim(known.height);
            if design(font_size) <= 0.0 {
                *cache_ref.borrow_mut() = Some(MeasuredLines::default());
                return size(known_w.unwrap_or(px(0.0)), known_h.unwrap_or(line_height));
            }
            let max_w = resolve_max_width(known, avail);
            if max_w == Some(0.0) {
                let (mut widest, mut chars, mut buf) = (0.0f32, 0usize, [0u8; 4]);
                for ch in text.chars().filter(|&c| c != '\n' && c != '\r') {
                    chars += 1;
                    let s = ch.encode_utf8(&mut buf).to_owned();
                    widest = widest.max(sanitize_non_negative(design(
                        shape_single(s, font_size, &run_ref, window).width(),
                    )));
                }
                return size(
                    known_w.unwrap_or_else(|| px(sanitize_non_negative(widest.ceil()))),
                    known_h.unwrap_or_else(|| {
                        px(sanitize_non_negative(
                            design(line_height) * chars.max(1) as f32,
                        ))
                    }),
                );
            }
            let (measured, soft_wrapped) =
                shape_user_wrapped(&text, max_w, font_size, &run_ref, window);
            let width = user_wrapped_layout_width(measured.content_width, max_w, soft_wrapped);
            let out = size(
                known_w.unwrap_or_else(|| px(width)),
                known_h.unwrap_or_else(|| {
                    px(sanitize_non_negative(
                        design(line_height) * measured.lines.len().max(1) as f32,
                    ))
                }),
            );
            *cache_ref.borrow_mut() = Some(measured);
            out
        });
        (
            layout_id,
            TextElementState {
                base_run,
                font_size,
                line_height,
                cache,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut TextElementState,
        window: &mut Window,
        _cx: &mut App,
    ) -> ElementSelectionPrepaint {
        let bw = design(bounds.size.width);
        if design(state.font_size) > 0.0
            && bw.is_finite()
            && bw > 0.0
            && cache_needs_reflow(state.cache.borrow().as_ref(), bw)
        {
            *state.cache.borrow_mut() = Some(
                shape_user_wrapped(
                    &self.text,
                    Some(bw),
                    state.font_size,
                    &state.base_run,
                    window,
                )
                .0,
            );
        }
        let guard = state.cache.borrow();
        let lines = guard.as_ref().map(|c| c.lines.as_slice());
        prepaint_user_wrapped_selection(
            &self.binding,
            &self.text,
            lines,
            bounds,
            state.line_height,
            window,
        )
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut TextElementState,
        prepaint: &mut ElementSelectionPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !should_paint_bounds(bounds, window.content_mask().bounds) {
            return;
        }
        if let Some(ref binding) = self.binding {
            paint_element_selection(binding, prepaint, window);
            let color = state.base_run.color;
            if crate::text_effect::paint_effect_spans(binding, &prepaint.spans, color, window, cx) {
                return;
            }
        }
        let guard = state.cache.borrow();
        let Some(cached) = guard.as_ref() else {
            return;
        };
        for (idx, line) in cached.lines.iter().enumerate() {
            if line.text.is_empty() {
                continue;
            }
            let Some(row) = user_wrapped_row_origin(bounds.origin, state.line_height, idx) else {
                break;
            };
            let shift = user_row_shift(&self.text, bounds, line);
            let origin = point(row.x + px(shift), row.y);
            let _ = line.paint(origin, state.line_height, TextAlign::Left, None, window, cx);
        }
    }
}

fn should_paint_bounds(bounds: Bounds<Pixels>, mask: Bounds<Pixels>) -> bool {
    has_finite_non_neg_bounds(bounds) && bounds_intersect(bounds, mask)
}

fn user_wrapped_row_origin(
    origin: Point<Pixels>,
    line_height: Pixels,
    idx: usize,
) -> Option<Point<Pixels>> {
    finite_origin(origin, 0.0, design(line_height) * idx as f32)
}

/// Computes the measured GPUI box size for a packed `InlineFlow`.
pub(crate) fn measured_flow_size(
    packed: &crate::markdown_render::inline_flow::PackedFlow,
    max_w: Option<f32>,
    base_line_height: f32,
    known_w: Option<Pixels>,
    known_h: Option<Pixels>,
) -> gpui::Size<Pixels> {
    let w = known_w.unwrap_or_else(|| {
        let content = sanitize_non_negative(packed.content_width.ceil());
        let lim = max_w
            .filter(|_| packed.soft_wrapped)
            .map_or(0.0, sanitize_non_negative);
        px(content.max(lim))
    });
    let h = known_h.unwrap_or_else(|| {
        px(sanitize_non_negative(
            packed.total_height.max(base_line_height),
        ))
    });
    size(w, h)
}

/// Returns a [`UserWrappedText`] when `text` stays within the size cap and contains an
/// inline `'/'` or inline breakable whitespace (so Blink-parity slash handling and
/// trailing-space trimming apply), or a plain [`SharedString`] on the fast path.
pub(crate) fn build_user_plain_text(text: String) -> AnyElement {
    if needs_user_wrapped_text(&text) {
        UserWrappedText {
            text: SharedString::from(text),
            binding: take_binding(),
        }
        .into_any_element()
    } else {
        selectable_plain(text)
    }
}

#[cfg(test)]
mod bounds_tests {
    use gpui::{Bounds, Pixels, point, px, size};

    use super::{should_paint_bounds, user_wrapped_row_origin};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn user_wrapped_text_paint_guard_rejects_nan_mask_negative_and_overflow() {
        let valid = rect(10.0, 10.0, 100.0, 20.0);
        let mask = rect(0.0, 0.0, 1280.0, 720.0);
        let nan_mask_w = rect(0.0, 0.0, f32::NAN, 720.0);
        let nan_mask_x = rect(f32::NAN, 0.0, 1280.0, 720.0);
        let neg_bounds = rect(50.0, 10.0, -20.0, 20.0);

        // GPUI 0.3.0's Pixels::cmp uses total_cmp, so Bounds::intersects accepts NaN/negative.
        assert!(valid.intersects(&nan_mask_w));
        assert!(neg_bounds.intersects(&mask));

        assert!(should_paint_bounds(valid, mask));
        assert!(!should_paint_bounds(valid, nan_mask_w));
        assert!(!should_paint_bounds(valid, nan_mask_x));
        assert!(!should_paint_bounds(
            valid,
            rect(0.0, 0.0, 1280.0, f32::NAN)
        ));
        assert!(!should_paint_bounds(valid, rect(0.0, 0.0, -10.0, 720.0)));
        assert!(!should_paint_bounds(valid, rect(200.0, 10.0, 100.0, 20.0)));
        assert!(!should_paint_bounds(neg_bounds, mask));
        assert!(!should_paint_bounds(rect(f32::NAN, 0.0, 10.0, 10.0), mask));
        assert!(!should_paint_bounds(
            rect(0.0, f32::INFINITY, 10.0, 10.0),
            mask
        ));
        assert!(!should_paint_bounds(
            rect(f32::MAX, 0.0, f32::MAX, 10.0),
            mask
        ));
        assert!(!should_paint_bounds(
            rect(0.0, f32::MAX, 10.0, f32::MAX),
            mask
        ));
    }

    #[test]
    fn user_wrapped_text_row_origin_guards_non_finite_and_y_overflow() {
        assert_eq!(
            user_wrapped_row_origin(point(px(10.0), px(20.0)), px(22.0), 3),
            Some(point(px(10.0), px(86.0)))
        );
        assert_eq!(
            user_wrapped_row_origin(point(px(10.0), px(f32::MAX)), px(1e38), 0),
            Some(point(px(10.0), px(f32::MAX)))
        );
        assert_eq!(
            user_wrapped_row_origin(point(px(10.0), px(20.0)), px(0.0), usize::MAX),
            Some(point(px(10.0), px(20.0)))
        );

        // Finite bounds, mask, and row_offset still pass should_paint_bounds yet overflow y + dy.
        let high_bounds = rect(10.0, 2.5e38, 100.0, 20.0);
        let high_mask = rect(0.0, 2.0e38, 1280.0, 1.0e38);
        assert!(should_paint_bounds(high_bounds, high_mask));
        assert_eq!(
            user_wrapped_row_origin(high_bounds.origin, px(1.0e38), 1),
            None
        );

        for (x, y, lh, idx) in [
            (0.0, f32::MAX, 1e38, 1),
            (0.0, f32::MIN, -1e38, 1),
            (0.0, 0.0, f32::MAX, 2),
            (0.0, 0.0, f32::INFINITY, 0),
            (0.0, 0.0, f32::INFINITY, 1),
            (0.0, 0.0, f32::NEG_INFINITY, 1),
            (0.0, 0.0, f32::NAN, 0),
            (f32::NAN, 0.0, 20.0, 0),
            (f32::INFINITY, 0.0, 20.0, 0),
            (0.0, f32::NAN, 20.0, 0),
            (0.0, f32::INFINITY, 20.0, 0),
            (0.0, f32::NEG_INFINITY, 20.0, 0),
        ] {
            assert_eq!(
                user_wrapped_row_origin(point(px(x), px(y)), px(lh), idx),
                None,
                "origin=({x}, {y}) lh={lh} idx={idx}"
            );
        }
    }
}
