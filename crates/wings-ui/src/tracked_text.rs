//! Kerning-preserving `letter-spacing` display text element and shared line-measurement
//! helpers for GPUI `0.3.0`.
//!
//! GPUI `0.3.0`'s `TextStyle` omits `letter-spacing`, and splitting a heading into one
//! `div()` per character breaks font kerning and accumulates per-element `.ceil()` drift.
//! [`TrackedDisplayText`] shapes each line as a single [`ShapedLine`] and shifts each
//! glyph by its cluster step times `tracking_px`, matching Portal display wordmarks and
//! headings (`28e866ada7` `tokens/type.css:42,88,100`, `tokens/sidebar.css:25`,
//! `portal-sidebar.css:77-87`, `portal-shell.css:411-425`, `discovery/discovery.css:156-163`).

use crate::scale::{design, px};
use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    LayoutId, Pixels, Point, ShapedLine, ShapedRun, SharedString, Size, Style, TextAlign,
    TextOverflow, TextRun, WhiteSpace, Window, auto, point, size,
};

/// Cached shaped lines and layout constraint metadata for a measured text element.
#[derive(Default)]
pub struct MeasuredLines {
    /// Width limit used during the last shaping pass (`None` when unconstrained).
    pub max_width: Option<f32>,
    /// Widest line width in logical pixels.
    pub content_width: f32,
    /// Shaped lines ready to paint.
    pub lines: Vec<ShapedLine>,
}

/// Clamps non-finite or negative pixel values to `0.0`.
pub fn sanitize_non_negative(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn sanitize_finite(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

/// Converts a candidate wrapping width into an optional finite non-negative limit.
pub fn sanitize_limit(width: f32) -> Option<f32> {
    (!(width.is_nan() || width == f32::INFINITY)).then(|| width.max(0.0))
}

/// Drops non-finite known layout dimensions and clamps finite negatives to `0.0`.
pub fn sanitize_known_dim(dim: Option<Pixels>) -> Option<Pixels> {
    dim.and_then(|v| design(v).is_finite().then(|| px(design(v).max(0.0))))
}

/// Returns `true` when all four fields of `bounds` are finite.
pub fn is_finite_bounds(b: Bounds<Pixels>) -> bool {
    [b.origin.x, b.origin.y, b.size.width, b.size.height]
        .into_iter()
        .all(|v| design(v).is_finite())
}

fn is_positive_finite(v: f32) -> bool {
    v.is_finite() && v > 0.0
}

fn add_finite(a: f32, b: f32) -> f32 {
    let sum = a + b;
    if sum.is_finite() { sum } else { f32::MAX }
}

fn mul_finite(a: f32, b: f32) -> f32 {
    let prod = a * b;
    if prod.is_finite() { prod } else { f32::MAX }
}

fn has_finite_non_neg_bounds(b: Bounds<Pixels>) -> bool {
    if !is_finite_bounds(b) {
        return false;
    }
    let f = design;
    let (x, y) = (f(b.origin.x), f(b.origin.y));
    let (w, h) = (f(b.size.width), f(b.size.height));
    w >= 0.0 && h >= 0.0 && (x + w).is_finite() && (y + h).is_finite()
}

/// Checks overlap with `f32` comparisons instead of GPUI `0.3.0`'s `Pixels::cmp`,
/// which falls back to `total_cmp` (where `NaN > 0.0` is `true`).
fn bounds_intersect(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let f = design;
    let (ax, ay) = (f(a.origin.x), f(a.origin.y));
    let (aw, ah) = (f(a.size.width), f(a.size.height));
    let (bx, by) = (f(b.origin.x), f(b.origin.y));
    let (bw, bh) = (f(b.size.width), f(b.size.height));
    aw >= 0.0
        && ah >= 0.0
        && bw >= 0.0
        && bh >= 0.0
        && ax < bx + bw
        && ax + aw > bx
        && ay < by + bh
        && ay + ah > by
}

fn finite_origin(origin: Point<Pixels>, dx: f32, dy: f32) -> Option<Point<Pixels>> {
    let x = design(origin.x) + dx;
    let y = design(origin.y) + dy;
    (x.is_finite() && y.is_finite()).then(|| point(px(x), px(y)))
}

fn first_line(text: &str) -> &str {
    text.split('\n').next().unwrap_or("").trim_end_matches('\r')
}

/// Resolves an optional finite wrapping width from GPUI's `known` and `avail` constraints.
pub fn resolve_max_width(known: Size<Option<Pixels>>, avail: Size<AvailableSpace>) -> Option<f32> {
    if let Some(w) = known.width.map(design).filter(|w| !w.is_nan()) {
        return sanitize_limit(w);
    }
    match avail.width {
        AvailableSpace::Definite(w) => sanitize_limit(design(w)),
        AvailableSpace::MaxContent => None,
        AvailableSpace::MinContent => Some(0.0),
    }
}

fn resolve_tracked_max_width(
    k: Size<Option<Pixels>>,
    a: Size<AvailableSpace>,
    nowrap: bool,
) -> Option<f32> {
    (!nowrap).then(|| resolve_max_width(k, a)).flatten()
}

fn resolve_truncate_max_width(k: Size<Option<Pixels>>, a: Size<AvailableSpace>) -> Option<f32> {
    match a.width {
        AvailableSpace::MinContent => k.width.and_then(|w| sanitize_limit(design(w))),
        _ => resolve_max_width(k, a),
    }
}

fn truncate_cache_needs_reflow(cached: Option<&MeasuredLines>, bounds_width: f32) -> bool {
    match cached {
        None => true,
        Some(c) if !c.content_width.is_finite() || !bounds_width.is_finite() => true,
        Some(c)
            if c.max_width
                .is_some_and(|mw| mw.is_finite() && (mw - bounds_width).abs() <= 0.01) =>
        {
            false
        }
        Some(c) if c.content_width > bounds_width + 0.01 => true,
        Some(c) => c
            .max_width
            .is_some_and(|mw| !mw.is_finite() || bounds_width > mw + 0.25),
    }
}

/// Returns `true` when cached shaped lines must be reflowed for `bounds_width`.
pub fn cache_needs_reflow(cached: Option<&MeasuredLines>, bounds_width: f32) -> bool {
    match cached {
        None => true,
        Some(c) if !c.content_width.is_finite() || !bounds_width.is_finite() => true,
        Some(c) if c.lines.len() <= 1 && c.content_width <= bounds_width + 0.25 => false,
        Some(c) => c
            .max_width
            .is_none_or(|mw| !mw.is_finite() || (mw - bounds_width).abs() > 0.25),
    }
}

/// Shapes `text` as a single [`ShapedLine`] using `base_run` styled to cover its full byte length.
pub fn shape_single(
    mut text: String,
    font_size: Pixels,
    base_run: &TextRun,
    window: &Window,
) -> ShapedLine {
    if let Some(nl) = text.find('\n') {
        text.truncate(nl);
        while text.ends_with('\r') {
            text.pop();
        }
    }
    let mut run = base_run.clone();
    run.len = text.len();
    crate::work::count(|w| w.lines_shaped += 1);
    window
        .text_system()
        .shape_line(SharedString::from(text), font_size, &[run], None)
}

/// Computes the tracked width of a line with `cluster_count` characters and `tracking_px`
/// applied to the `cluster_count - 1` inter-character gaps.
pub fn tracked_line_width(raw_width: f32, cluster_count: usize, tracking_px: f32) -> f32 {
    let raw = sanitize_non_negative(raw_width);
    let tracking = sanitize_finite(tracking_px);
    let gaps = cluster_count.saturating_sub(1) as f32;
    let width = raw + tracking * gaps;
    if width.is_finite() {
        width.max(0.0)
    } else if width.is_sign_negative() {
        0.0
    } else {
        raw
    }
}

/// Computes the horizontal origin for a line of `line_width` inside `bounds_width`.
pub fn aligned_line_x(bounds_x: f32, bounds_width: f32, line_width: f32, align: TextAlign) -> f32 {
    if !bounds_x.is_finite() || !bounds_width.is_finite() || !line_width.is_finite() {
        return sanitize_finite(bounds_x);
    }
    let slack = (bounds_width - line_width.max(0.0)).max(0.0);
    let offset = match align {
        TextAlign::Left => return bounds_x,
        TextAlign::Center => slack * 0.5,
        TextAlign::Right => slack,
    };
    let aligned = bounds_x + offset;
    if aligned.is_finite() {
        aligned
    } else {
        bounds_x
    }
}

/// Advances a cluster step counter for a glyph at byte offset `raw_index` in `text`.
///
/// Glyphs sharing the same shaper cluster index (e.g. base + combining mark) receive the
/// same step, while omitted whitespace glyphs between clusters still increment the step so
/// spaces absorb `letter-spacing` identically to CSS Text Level 3.
pub fn advance_cluster_step(
    text: &str,
    raw_index: usize,
    prev_index: &mut Option<usize>,
    step: &mut usize,
) -> usize {
    let idx = raw_index.min(text.len());
    if *prev_index != Some(idx) {
        if let Some(prev) = *prev_index {
            let (lo, hi) = if idx < prev { (idx, prev) } else { (prev, idx) };
            let between = text.get(lo..hi).unwrap_or("");
            let extra_spaces = between
                .chars()
                .skip(1)
                .filter(|c| c.is_whitespace())
                .count();
            *step = step.saturating_add(1 + extra_spaces);
        } else if let Some(prefix) = text.get(..idx)
            && prefix.chars().all(char::is_whitespace)
        {
            *step = step.saturating_add(prefix.chars().count());
        }
        *prev_index = Some(idx);
    }
    *step
}

/// Greedily wraps `text` on ASCII `' '` spaces and `'\n'`/`"\r\n"` using `measure`,
/// keeping each emitted line whole so `shape_line` preserves kerning pairs.
pub fn wrap_words_greedy(
    text: &str,
    max_width: Option<f32>,
    measure: &impl Fn(&str) -> f32,
) -> Vec<String> {
    let max_width = max_width.and_then(sanitize_limit);
    let mut out = Vec::new();
    for raw_para in text.split('\n') {
        let para = raw_para.strip_suffix('\r').unwrap_or(raw_para);
        let Some(limit) = max_width else {
            out.push(para.to_owned());
            continue;
        };
        if para.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut spans = Vec::new();
        let mut start = 0usize;
        for word in para.split(' ') {
            let end = start + word.len();
            spans.push((start, end));
            start = end + 1;
        }
        let mut i = 0usize;
        let mut pushed_empty_tail = false;
        while i < spans.len() {
            if spans[i].0 == spans[i].1 {
                i += 1;
                pushed_empty_tail = true;
                continue;
            }
            pushed_empty_tail = false;
            let line_start = spans[i].0;
            let rem = spans.len() - 1 - i;
            let fits = |d: usize| width_fits(measure(&para[line_start..spans[i + d].1]), limit);
            let (mut lo, mut step) = (0usize, 1usize);
            while step < rem && fits(step) {
                lo = step;
                step = step.saturating_mul(2);
            }
            let mut hi = step.min(rem);
            if hi > 0 && hi == rem && fits(rem) {
                lo = rem;
            } else {
                while lo + 1 < hi {
                    let mid = lo + (hi - lo) / 2;
                    if fits(mid) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
            }
            out.push(para[line_start..spans[i + lo].1].to_owned());
            i += lo + 1;
        }
        if pushed_empty_tail {
            out.push(String::new());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn width_fits(width: f32, limit: f32) -> bool {
    width.is_finite() && width <= limit + 0.01
}

/// Truncates a single line of `text` at a UTF-8 char boundary with `ellipsis` so its width
/// measured by `measure` fits within `max_width` (`O(log N)` measurements).
///
/// Returns `(text, false)` unchanged when `max_width` is `NaN`/`+inf`, `text` is empty, or
/// `text` already fits. Returns `(String::new(), true)` when `max_width <= 0.0` (including
/// `-inf`) or when `ellipsis` alone exceeds `max_width`.
pub fn truncate_tracked_text(
    text: &str,
    max_width: f32,
    ellipsis: &str,
    measure: &impl Fn(&str) -> f32,
) -> (String, bool) {
    let Some(limit) = sanitize_limit(max_width) else {
        return (text.to_owned(), false);
    };
    if text.is_empty() {
        return (String::new(), false);
    }
    if limit <= 0.0 {
        return (String::new(), true);
    }
    if width_fits(measure(text), limit) {
        return (text.to_owned(), false);
    }
    if !width_fits(measure(ellipsis), limit) {
        return (String::new(), true);
    }
    let boundaries: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
    let (mut lo, mut hi) = (0usize, boundaries.len() - 1);
    let mut buf = String::with_capacity(text.len().saturating_add(ellipsis.len()));
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        buf.clear();
        buf.push_str(&text[..boundaries[mid]]);
        buf.push_str(ellipsis);
        if width_fits(measure(&buf), limit) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    buf.clear();
    buf.push_str(&text[..boundaries[lo]]);
    buf.push_str(ellipsis);
    (buf, true)
}

#[derive(Clone)]
struct TrackedTail(SharedString, SharedString, f32, f32);

type CachedTracked = (MeasuredLines, Option<[f32; 3]>);
type ShapeSpec<'a> = (Pixels, &'a TextRun, f32);

/// Computes `(total_width, [lead_x, sep_x, tail_x])` for a single-line `[lead, sep, tail]` row
/// in continuous float pixels, keeping `tail` right-aligned inside `tail_min_w`.
pub fn layout_inline_tail(
    lead_w: f32,
    sep_w: f32,
    tail_w: f32,
    gap_px: f32,
    tail_min_w: f32,
) -> (f32, [f32; 3]) {
    let s = sanitize_non_negative;
    let (lw, sw, tw, gap) = (s(lead_w), s(sep_w), s(tail_w), s(gap_px));
    let sep_x = add_finite(lw, gap);
    let tail_slot_x = add_finite(add_finite(sep_x, sw), gap);
    let total = add_finite(tail_slot_x, tw.max(s(tail_min_w)));
    let tail_x = if total == f32::MAX {
        (total - tw).max(tail_slot_x)
    } else {
        s(total - tw)
    };
    (total, [0.0, sep_x, tail_x])
}

fn tail_lead_budget(limit: f32, sep_w: f32, val_w: f32, gap_px: f32, min_w: f32) -> f32 {
    let fixed = layout_inline_tail(0.0, sep_w, val_w, gap_px, min_w).0;
    (sanitize_non_negative(limit) - fixed).max(0.0)
}

fn tail_cached_max_width(limit: Option<f32>, cut: bool, content_width: f32) -> Option<f32> {
    limit.filter(|&l| cut || content_width > l + 0.01)
}

/// Single-style display text element with explicit `letter-spacing` in logical pixels.
///
/// Shapes each line as one [`ShapedLine`] so kerning stays intact without GPUI `Text`'s
/// per-element `.ceil()` drift (`text.rs:772`). Honors inherited `white-space: nowrap`,
/// single-line `TextOverflow::Truncate`, and `text-align`. Multi-codepoint clusters sharing
/// a single `ShapedGlyph::index` stay paired.
pub struct TrackedDisplayText {
    text: SharedString,
    tracking_px: f32,
    tail: Option<TrackedTail>,
}

impl TrackedDisplayText {
    /// Builds a [`TrackedDisplayText`] inheriting styling from the enclosing GPUI text style.
    pub fn new(text: impl Into<SharedString>, tracking_px: f32) -> Self {
        Self {
            text: text.into(),
            tracking_px: sanitize_finite(tracking_px),
            tail: None,
        }
    }

    /// Attaches a non-shrinking `sep` + `value` suffix (`gap_px` apart, `value` right-aligned
    /// in `min_width_px`) so the triple shares one subpixel width and only `text` truncates.
    pub fn with_trailing(
        mut self,
        sep: impl Into<SharedString>,
        value: impl Into<SharedString>,
        gap_px: f32,
        min_width_px: f32,
    ) -> Self {
        let s = sanitize_non_negative;
        self.tail = Some(TrackedTail(
            sep.into(),
            value.into(),
            s(gap_px),
            s(min_width_px),
        ));
        self
    }

    /// Returns the sanitized `letter-spacing` in logical pixels (`0.0` for non-finite inputs).
    pub fn tracking_px(&self) -> f32 {
        self.tracking_px
    }
}

/// Builds a [`TrackedDisplayText`] inheriting styling from the enclosing GPUI text style.
pub fn render_tracked_display_text(
    text: impl Into<SharedString>,
    tracking_px: f32,
) -> TrackedDisplayText {
    TrackedDisplayText::new(text, tracking_px)
}

fn shaped_cluster_count(text: &str, runs: &[ShapedRun]) -> usize {
    let (mut prev, mut step) = (None, 0usize);
    for run in runs {
        for g in &run.glyphs {
            advance_cluster_step(text, g.index, &mut prev, &mut step);
        }
    }
    prev.map_or(0, |_| step.saturating_add(1))
}

fn shape_tracked(
    text: &str,
    tail: Option<&TrackedTail>,
    max_width: Option<f32>,
    ellipsis: Option<&str>,
    (font_size, run, tracking): ShapeSpec<'_>,
    window: &Window,
) -> CachedTracked {
    let shape_w = |s: String| {
        let line = shape_single(s, font_size, run, window);
        let n = shaped_cluster_count(&line.text, &line.runs);
        let w = tracked_line_width(design(line.width()), n, tracking);
        (line, w)
    };
    let measure = |s: &str| {
        if s.is_empty() {
            0.0
        } else {
            shape_w(s.into()).1
        }
    };
    let first = first_line(text);
    let ellipsis = ellipsis.map(first_line);
    let limit = max_width.and_then(sanitize_limit);
    if let Some(TrackedTail(sep, val, gap, min_w)) = tail {
        let (sl, sw) = shape_w(first_line(sep).to_owned());
        let (vl, vw) = shape_w(first_line(val).to_owned());
        let (lead, cut) = match (ellipsis, limit) {
            (Some(a), Some(l)) => {
                let budget = tail_lead_budget(l, sw, vw, *gap, *min_w);
                truncate_tracked_text(first, budget, a, &measure)
            }
            _ => (first.to_owned(), false),
        };
        let (ll, lw) = shape_w(lead);
        let (cw, off) = layout_inline_tail(lw, sw, vw, *gap, *min_w);
        let max_width = tail_cached_max_width(limit, cut, cw);
        let m = MeasuredLines {
            max_width,
            content_width: cw,
            lines: vec![ll, sl, vl],
        };
        return (m, Some(off));
    }
    let (wrapped, cached_max) = match (ellipsis, limit) {
        (Some(a), Some(l)) => {
            let (d, cut) = truncate_tracked_text(first, l, a, &measure);
            (vec![d], cut.then_some(l))
        }
        (Some(_), None) => (vec![first.to_owned()], None),
        (None, _) => (wrap_words_greedy(text, limit, &measure), limit),
    };
    let (mut lines, mut widest) = (Vec::with_capacity(wrapped.len()), 0.0f32);
    for line in wrapped {
        let (shaped, w) = shape_w(line);
        widest = widest.max(w);
        lines.push(shaped);
    }
    (
        MeasuredLines {
            max_width: cached_max,
            content_width: widest,
            lines,
        },
        None,
    )
}

fn baseline_y(origin_y: f32, lh: f32, ascent: f32, descent: f32) -> Option<f32> {
    if !origin_y.is_finite() || !lh.is_finite() || !ascent.is_finite() || !descent.is_finite() {
        return None;
    }
    let y = origin_y + (lh - ascent - descent) * 0.5 + ascent;
    y.is_finite().then_some(y)
}

fn glyph_origin(
    origin_x: f32,
    base_y: f32,
    gx: f32,
    gy: f32,
    tracking: f32,
    step: usize,
) -> Option<Point<Pixels>> {
    let tx = tracking * step as f32;
    let x = origin_x + gx + tx;
    let y = base_y + gy;
    (tx.is_finite() && x.is_finite() && y.is_finite()).then(|| point(px(x), px(y)))
}

fn paint_tracked_line(
    shaped: &ShapedLine,
    origin: Point<Pixels>,
    lh: Pixels,
    tracking: f32,
    color: Hsla,
    window: &mut Window,
) {
    let f = design;
    let ox = f(origin.x);
    if !ox.is_finite() || !is_positive_finite(f(shaped.font_size)) {
        return;
    }
    let Some(base_y) = baseline_y(f(origin.y), f(lh), f(shaped.ascent), f(shaped.descent)) else {
        return;
    };
    let (mut prev, mut step) = (None, 0usize);
    for run in &shaped.runs {
        for g in &run.glyphs {
            let s = advance_cluster_step(&shaped.text, g.index, &mut prev, &mut step);
            let Some(pos) = glyph_origin(ox, base_y, f(g.position.x), f(g.position.y), tracking, s)
            else {
                continue;
            };
            let _ = if g.is_emoji {
                window.paint_emoji(pos, run.font_id, g.id, shaped.font_size)
            } else {
                window.paint_glyph(pos, run.font_id, g.id, shaped.font_size, color)
            };
        }
    }
}

/// Opaque layout state retained between [`Element::request_layout`], `prepaint`, and `paint`.
pub struct TextElementState {
    base_run: TextRun,
    font_size: Pixels,
    line_height: Pixels,
    nowrap: bool,
    ellipsis: Option<SharedString>,
    text_align: TextAlign,
    cache: Rc<RefCell<Option<CachedTracked>>>,
}

fn clear_degenerate_cache(
    font_size: Pixels,
    bounds: Bounds<Pixels>,
    has_ellipsis: bool,
    cache: &RefCell<Option<CachedTracked>>,
) -> bool {
    let (fs, bw) = (design(font_size), design(bounds.size.width));
    if is_positive_finite(fs) && has_finite_non_neg_bounds(bounds) && bw > 0.0 {
        return false;
    }
    *cache.borrow_mut() = has_ellipsis.then(|| {
        let m = MeasuredLines {
            max_width: Some(0.0),
            ..Default::default()
        };
        (m, None)
    });
    true
}

impl Element for TrackedDisplayText {
    type RequestLayoutState = TextElementState;
    type PrepaintState = ();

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
        _: &mut App,
    ) -> (LayoutId, TextElementState) {
        let (ts, rem, s) = (
            window.text_style(),
            window.rem_size(),
            sanitize_non_negative,
        );
        let font_size = px(s(design(ts.font_size.to_pixels(rem))));
        let line_height = px(s(design(ts.line_height_in_pixels(rem))));
        let nowrap = ts.white_space == WhiteSpace::Nowrap;
        let (text_align, base_run) = (ts.text_align, ts.to_run(1));
        let ellipsis = match (nowrap, ts.text_overflow) {
            (true, Some(TextOverflow::Truncate(affix))) => Some(affix),
            _ => None,
        };
        let cache = Rc::new(RefCell::new(None));
        let (cr, text, trk) = (Rc::clone(&cache), self.text.clone(), self.tracking_px);
        let (rr, er, tail) = (base_run.clone(), ellipsis.clone(), self.tail.clone());
        let style = Style {
            min_size: size(px(0.0).into(), auto()),
            ..Style::default()
        };
        let layout_id = window.request_measured_layout(style, move |known, avail, window, _| {
            let (kw, kh) = (
                sanitize_known_dim(known.width),
                sanitize_known_dim(known.height),
            );
            if design(font_size) <= 0.0 {
                *cr.borrow_mut() = Some(CachedTracked::default());
                return size(kw.unwrap_or(px(0.0)), kh.unwrap_or(line_height));
            }
            let affix = er.as_deref();
            let max_w = if affix.is_some() {
                resolve_truncate_max_width(known, avail)
            } else {
                resolve_tracked_max_width(known, avail, nowrap || tail.is_some())
            };
            let spec = (font_size, &rr, trk);
            let (m, inline_x) = shape_tracked(&text, tail.as_ref(), max_w, affix, spec, window);
            // GPUI's `snap_measured_size_to_device_pixels` (`taffy.rs:740`) applies device-pixel
            // `.ceil()`; keep logical width unceiled so 2x displays do not over-round.
            let raw_w = s(m.content_width);
            let out_w = affix.map_or(raw_w, |_| max_w.map_or(raw_w, |l| raw_w.min(l)));
            let rows = if inline_x.is_some() {
                1
            } else {
                m.lines.len().max(1)
            };
            let out_h = px(mul_finite(design(line_height), rows as f32));
            *cr.borrow_mut() = Some((m, inline_x));
            size(kw.unwrap_or_else(|| px(out_w)), kh.unwrap_or(out_h))
        });
        let st = TextElementState {
            base_run,
            font_size,
            line_height,
            nowrap,
            ellipsis,
            text_align,
            cache,
        };
        (layout_id, st)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut TextElementState,
        window: &mut Window,
        _: &mut App,
    ) {
        let (fs, ell, cache) = (state.font_size, state.ellipsis.is_some(), &state.cache);
        if clear_degenerate_cache(fs, bounds, ell, cache) {
            return;
        }
        let bw = design(bounds.size.width);
        let affix = state.ellipsis.as_deref();
        let (needs_reflow, max_w) = {
            let guard = state.cache.borrow();
            let prev = guard.as_ref().map(|(m, _)| m);
            if affix.is_some() {
                (truncate_cache_needs_reflow(prev, bw), Some(bw))
            } else if state.nowrap || self.tail.is_some() {
                (prev.is_none(), None)
            } else {
                (cache_needs_reflow(prev, bw), Some(bw))
            }
        };
        if needs_reflow {
            let spec = (state.font_size, &state.base_run, self.tracking_px);
            let next = shape_tracked(&self.text, self.tail.as_ref(), max_w, affix, spec, window);
            *state.cache.borrow_mut() = Some(next);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut TextElementState,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        if !has_finite_non_neg_bounds(bounds)
            || !bounds_intersect(bounds, window.content_mask().bounds)
        {
            return;
        }
        let guard = state.cache.borrow();
        let Some((m, inline_x)) = guard.as_ref() else {
            return;
        };
        let (color, lh) = (state.base_run.color, state.line_height);
        let (trk, align) = (self.tracking_px, state.text_align);
        let (bx, bw) = (design(bounds.origin.x), design(bounds.size.width));
        window.paint_layer(|window| {
            if let Some(offsets) = *inline_x {
                let sx = aligned_line_x(bx, bw, m.content_width, align);
                let base = point(px(sx), bounds.origin.y);
                for (shaped, dx) in m.lines.iter().zip(offsets) {
                    if let Some(o) = finite_origin(base, dx, 0.0) {
                        paint_tracked_line(shaped, o, lh, trk, color, window);
                    }
                }
                return;
            }
            for (i, shaped) in m.lines.iter().enumerate() {
                let row_y = design(lh) * i as f32;
                let Some(row_origin) = finite_origin(bounds.origin, 0.0, row_y) else {
                    break;
                };
                let lx = if align == TextAlign::Left {
                    row_origin.x
                } else {
                    let n = shaped_cluster_count(&shaped.text, &shaped.runs);
                    let lw = tracked_line_width(design(shaped.width()), n, trk);
                    px(aligned_line_x(bx, bw, lw, align))
                };
                paint_tracked_line(shaped, point(lx, row_origin.y), lh, trk, color, window);
            }
        });
    }
}

#[cfg(test)]
#[path = "tracked_text_tests.rs"]
mod tests;
