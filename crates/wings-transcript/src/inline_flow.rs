//! Subpixel inline-flow layout and merged text-run planner for GPUI `0.3.0`.
//!
//! Splitting rich paragraphs into one `div()` per word inside `flex_wrap` causes GPUI's
//! `TextMeasure::measure` (`gpui-0.3.0/src/elements/text.rs:772`) to `.ceil()` every word
//! independently, accumulating `~+0.5 px/word` rightward drift. Pure text/emphasis nodes
//! instead render as a single [`gpui::SharedString`] or [`gpui::StyledText`], and mixed
//! lines containing embedded widgets (inline code, math, links, PR/Linear chips) pack
//! contiguous styled text runs into one [`gpui::ShapedLine`] per line segment with exact
//! subpixel advances while wrapping cleanly at container width.

#[path = "inline_flow_element.rs"]
mod element;

use std::ops::Range;

use wings_ui::tracked_text::{sanitize_limit, sanitize_non_negative};

pub(crate) use super::markdown_table::render_planned_inlines;
pub(crate) use super::markdown_table_align::{
    InlineFlowOpts, line_align_offset, pack_single_line_flow,
};
#[cfg(test)]
pub(crate) use element::clamp_subpixel_advance;
pub(crate) use element::{FlowLink, InlineFlow, render_mixed_row};

use super::{split_inline_code_tokens, split_inline_text_tokens};
use crate::markdown::Inline;
#[cfg(test)]
pub(crate) use crate::user_text::StyledSpan;
pub(crate) use crate::user_text::{InlineStyle, run_with_style};
pub(crate) use crate::view::display_text::InlineTextRun;
#[cfg(test)]
pub(crate) use crate::view::display_text::{
    bounds_intersect, finite_origin, has_finite_non_neg_bounds,
};
use crate::view::display_text::{is_break_ws, trailing_open_punct_split};

/// Maximum recursive nesting depth accepted when flattening inline emphasis trees.
const MAX_FLATTEN_DEPTH: usize = 32;
/// Maximum remaining UTF-8 byte length eligible for the single-shot whole-segment fit check.
const FAST_FIT_MAX_BYTES: usize = 4096;
/// Floating-point slack (in logical pixels) matching `display_text::pack_wrap_lines`.
pub(crate) const FIT_EPSILON_PX: f32 = 0.01;
/// Ellipsis appended when a single-line [`InlineFlow`] overflows its width or line count.
pub(crate) const ELLIPSIS: &str = "…";

/// Flattened item inside a mixed inline flow plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InlinePlanItem<'a> {
    Text(InlineTextRun),
    Widget {
        node: &'a Inline,
        id: String,
        style: InlineStyle,
    },
}

/// Flattened representation of a markdown inline slice before GPUI element construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InlinePlan<'a> {
    Empty,
    Plain(String),
    Styled(InlineTextRun),
    Mixed(Vec<InlinePlanItem<'a>>),
}

/// Flattens `inlines` into the coarsest contiguous text runs separated only by widgets.
pub(crate) fn plan_inlines<'a>(inlines: &'a [Inline], id_prefix: &str) -> InlinePlan<'a> {
    let mut ctx = FlattenCtx::default();
    ctx.visit(inlines, id_prefix, InlineStyle::default(), 0);
    if !ctx.has_widget {
        return if ctx.current.is_empty() {
            InlinePlan::Empty
        } else if ctx.current.spans.is_empty() {
            InlinePlan::Plain(ctx.current.text)
        } else {
            InlinePlan::Styled(ctx.current)
        };
    }
    if !ctx.current.is_empty() {
        ctx.items.push(InlinePlanItem::Text(ctx.current));
    }
    InlinePlan::Mixed(ctx.items)
}

#[derive(Default)]
struct FlattenCtx<'a> {
    current: InlineTextRun,
    items: Vec<InlinePlanItem<'a>>,
    has_widget: bool,
}

impl<'a> FlattenCtx<'a> {
    fn visit(&mut self, inlines: &'a [Inline], prefix: &str, style: InlineStyle, depth: usize) {
        for (idx, inline) in inlines.iter().enumerate() {
            match inline {
                Inline::Text(text) => self.current.push(text, style),
                Inline::Bold(inner) | Inline::Italic(inner) if depth < MAX_FLATTEN_DEPTH => {
                    let bold = style.bold || matches!(inline, Inline::Bold(_));
                    let italic = style.italic || matches!(inline, Inline::Italic(_));
                    let next = InlineStyle { bold, italic };
                    self.visit(inner, &format!("{prefix}-i{idx}"), next, depth + 1);
                }
                Inline::Bold(_) | Inline::Italic(_) => {}
                node => {
                    if !self.current.is_empty() {
                        self.items
                            .push(InlinePlanItem::Text(std::mem::take(&mut self.current)));
                    }
                    self.has_widget = true;
                    let id = format!("{prefix}-i{idx}");
                    self.items.push(InlinePlanItem::Widget { node, id, style });
                }
            }
        }
    }
}

/// Measured input item consumed by [`pack_inline_flow`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FlowEntry {
    Text(usize),
    Widget {
        widget_idx: usize,
        width: f32,
        advance_w: f32,
        height: f32,
    },
    /// Wrappable inline-code span backed by `runs[run_idx]` with outer horizontal padding/margin.
    Code {
        run_idx: usize,
        code_idx: usize,
        lead_x: f32,
        trail_x: f32,
        height: f32,
    },
}

/// Placed fragment inside a single packed inline row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PackedFragment {
    Text {
        run_idx: usize,
        range: Range<usize>,
        x: f32,
    },
    Widget {
        widget_idx: usize,
        x: f32,
        height: f32,
    },
    Code {
        run_idx: usize,
        code_idx: usize,
        range: Range<usize>,
        x: f32,
        width: f32,
        is_first: bool,
        is_last: bool,
    },
}

impl PackedFragment {
    /// Left edge within its line, in reading order from the left.
    pub(crate) fn x(&self) -> f32 {
        match self {
            Self::Text { x, .. } | Self::Widget { x, .. } | Self::Code { x, .. } => *x,
        }
    }
}

/// Trailing ellipsis metadata emitted when a single-line flow is truncated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FlowEllipsis {
    pub(crate) x: f32,
    pub(crate) code_idx: Option<usize>,
    pub(crate) tail_run: Option<(usize, usize)>,
}

/// Single visual row produced by [`pack_inline_flow`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PackedLine {
    pub(crate) y: f32,
    pub(crate) height: f32,
    pub(crate) width: f32,
    pub(crate) fragments: Vec<PackedFragment>,
}

/// Complete line-wrapped inline layout with subpixel horizontal positions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PackedFlow {
    pub(crate) lines: Vec<PackedLine>,
    pub(crate) content_width: f32,
    pub(crate) total_height: f32,
    pub(crate) soft_wrapped: bool,
    pub(crate) ellipsis: Option<FlowEllipsis>,
}

/// Saturating finite addition for non-negative pixel accumulators (`+inf` clamps to `f32::MAX`).
pub(crate) fn add_finite(a: f32, b: f32) -> f32 {
    let sum = a + b;
    if sum.is_finite() { sum } else { f32::MAX }
}

fn trim_end_ws(text: &str, start: usize, end: usize) -> usize {
    start + text[start..end].trim_end_matches(is_break_ws).len()
}

fn atom_start(seg_start: usize, ends: &[usize], atom_idx: usize) -> usize {
    atom_idx.checked_sub(1).map_or(seg_start, |i| ends[i])
}

#[derive(Clone, Copy, Default)]
struct SpanMode {
    code_idx: Option<usize>,
    lead_x: f32,
    trail_x: f32,
    height: f32,
    is_first: bool,
    is_final_line: bool,
}

impl SpanMode {
    fn left(self) -> f32 {
        if self.is_first { self.lead_x } else { 0.0 }
    }
    fn right(self, last: bool) -> f32 {
        if self.is_final_line && last {
            self.trail_x
        } else {
            0.0
        }
    }
    fn extra(self, last: bool) -> f32 {
        add_finite(self.left(), self.right(last))
    }
}

#[derive(Default)]
struct LinePacker<'a> {
    runs: &'a [InlineTextRun],
    limit: Option<f32>,
    base_line_height: f32,
    lines: Vec<PackedLine>,
    fragments: Vec<PackedFragment>,
    y: f32,
    row_height: f32,
    cursor_x: f32,
    visual_x: f32,
    prev_visual_x: f32,
    content_width: f32,
    after_soft_wrap: bool,
    soft_wrapped: bool,
    last_was_ws: bool,
    mode: SpanMode,
}

impl<'a> LinePacker<'a> {
    fn new(runs: &'a [InlineTextRun], limit: Option<f32>, base_line_height: f32) -> Self {
        Self {
            runs,
            limit,
            base_line_height,
            row_height: base_line_height,
            ..Self::default()
        }
    }

    fn has_content(&self) -> bool {
        !self.fragments.is_empty() || self.cursor_x > 0.0
    }

    fn fits(&self, width: f32) -> bool {
        self.limit.is_none_or(|limit| {
            width.is_finite() && self.cursor_x + width.max(0.0) <= limit + FIT_EPSILON_PX
        })
    }

    fn fits_padded(&self, width: f32, extra: f32) -> bool {
        width.is_finite() && self.fits(add_finite(width.max(0.0), extra))
    }

    fn finish_line(&mut self, soft: bool) {
        self.content_width = self.content_width.max(self.visual_x);
        self.lines.push(PackedLine {
            y: self.y,
            height: self.row_height,
            width: self.visual_x,
            fragments: std::mem::take(&mut self.fragments),
        });
        self.y = add_finite(self.y, self.row_height);
        self.row_height = self.base_line_height;
        self.cursor_x = 0.0;
        self.visual_x = 0.0;
        self.prev_visual_x = 0.0;
        self.after_soft_wrap = soft;
        self.soft_wrapped |= soft;
        self.last_was_ws = false;
    }

    fn emit_span(
        &mut self,
        run_idx: usize,
        range: Range<usize>,
        full_w: f32,
        visual_w: f32,
        is_last_in_seg: bool,
    ) {
        let x = self.cursor_x;
        let Some(code_idx) = self.mode.code_idx else {
            if range.start >= range.end {
                return;
            }
            self.prev_visual_x = self.visual_x;
            self.last_was_ws = false;
            self.fragments
                .push(PackedFragment::Text { run_idx, range, x });
            self.cursor_x = add_finite(x, sanitize_non_negative(full_w));
            self.visual_x = self
                .visual_x
                .max(add_finite(x, sanitize_non_negative(visual_w)));
            return;
        };
        let is_first = self.mode.is_first;
        let is_last = self.mode.is_final_line && is_last_in_seg;
        let width = add_finite(
            sanitize_non_negative(full_w),
            self.mode.extra(is_last_in_seg),
        );
        self.prev_visual_x = self.visual_x;
        self.last_was_ws = false;
        self.fragments.push(PackedFragment::Code {
            run_idx,
            code_idx,
            range,
            x,
            width,
            is_first,
            is_last,
        });
        self.mode.is_first = false;
        self.cursor_x = add_finite(x, width);
        self.visual_x = self.visual_x.max(self.cursor_x);
        self.row_height = self.row_height.max(self.mode.height);
    }

    fn push_fitting_tail(
        &mut self,
        run_idx: usize,
        range: Range<usize>,
        trimmed_end: usize,
        trimmed_w: Option<f32>,
        measure: &impl Fn(usize, usize, usize) -> f32,
    ) {
        let (start, end) = (range.start, range.end);
        if trimmed_end == start {
            let m = self.mode;
            if m.code_idx.is_some() {
                if m.is_first || m.is_final_line || self.has_content() || !self.after_soft_wrap {
                    let w = if start < end {
                        measure(run_idx, start, end)
                    } else {
                        0.0
                    };
                    if self.has_content() && !self.fits_padded(w, m.extra(true)) {
                        self.finish_line(true);
                    }
                    self.emit_span(run_idx, start..end, w, w, true);
                }
            } else if self.has_content() || !self.after_soft_wrap {
                let w = sanitize_non_negative(measure(run_idx, start, end));
                self.cursor_x = add_finite(self.cursor_x, w);
                self.last_was_ws |= start < end;
            }
            return;
        }
        let vis_w = trimmed_w.unwrap_or_else(|| measure(run_idx, start, trimmed_end));
        let full_w = if trimmed_end == end {
            vis_w
        } else {
            measure(run_idx, start, end)
        };
        self.emit_span(run_idx, start..end, full_w, vis_w, true);
    }

    fn wrap_with_op_glue(&mut self, next_w: f32, measure: &impl Fn(usize, usize, usize) -> f32) {
        let glued = self
            .limit
            .filter(|_| !self.last_was_ws && next_w.is_finite())
            .and_then(|limit| {
                let PackedFragment::Text { run_idx, range, x } = self.fragments.last()? else {
                    return None;
                };
                let slice = self.runs.get(*run_idx)?.text.get(range.clone())?;
                let (keep, op_rel) = trailing_open_punct_split(slice)?;
                if keep == 0 && self.fragments.len() <= 1 {
                    return None;
                }
                let (keep_end, op_start) = (range.start + keep, range.start + op_rel);
                let op_w = measure(*run_idx, op_start, range.end);
                (op_w.is_finite() && op_w >= 0.0 && op_w + next_w <= limit + FIT_EPSILON_PX)
                    .then_some((
                        *run_idx,
                        *x,
                        range.start,
                        keep,
                        keep_end,
                        op_start..range.end,
                        op_w,
                    ))
            });
        let Some((run_idx, prev_x, prev_start, keep, keep_end, op_range, op_w)) = glued else {
            self.finish_line(true);
            return;
        };
        if keep > 0 {
            if let Some(PackedFragment::Text { range, .. }) = self.fragments.last_mut() {
                range.end = keep_end;
            }
            let kept_w = sanitize_non_negative(measure(run_idx, prev_start, keep_end));
            self.visual_x = self.prev_visual_x.max(add_finite(prev_x, kept_w));
        } else {
            self.fragments.pop();
            self.visual_x = self.prev_visual_x;
        }
        self.finish_line(true);
        self.fragments.push(PackedFragment::Text {
            run_idx,
            range: op_range,
            x: 0.0,
        });
        self.cursor_x = op_w.max(0.0);
        self.visual_x = self.cursor_x;
    }

    fn push_widget(
        &mut self,
        widget_idx: usize,
        advance_w: f32,
        height: f32,
        measure: &impl Fn(usize, usize, usize) -> f32,
    ) {
        let (adv, h) = (
            sanitize_non_negative(advance_w),
            sanitize_non_negative(height),
        );
        if self.has_content() && !self.fits(adv) {
            if adv > 0.0 {
                self.wrap_with_op_glue(adv, measure);
            } else {
                self.finish_line(true);
            }
        }
        let x = self.cursor_x;
        self.prev_visual_x = self.visual_x;
        self.last_was_ws = false;
        self.fragments.push(PackedFragment::Widget {
            widget_idx,
            x,
            height: h,
        });
        self.cursor_x = add_finite(x, adv);
        self.visual_x = self.visual_x.max(self.cursor_x);
        self.row_height = self.row_height.max(h);
    }

    fn pack_run(
        &mut self,
        run_idx: usize,
        mode: SpanMode,
        measure: &impl Fn(usize, usize, usize) -> f32,
    ) {
        let Some(run) = self.runs.get(run_idx) else {
            return;
        };
        let (text, bytes) = (run.text.as_str(), run.text.as_bytes());
        self.mode = mode;
        let mut seg_start = 0usize;
        loop {
            let mut nl = seg_start;
            while nl < bytes.len() && bytes[nl] != b'\n' {
                nl += 1;
            }
            let seg_end = if nl > seg_start && bytes[nl - 1] == b'\r' {
                nl - 1
            } else {
                nl
            };
            self.mode.is_final_line = nl == bytes.len();
            self.pack_segment(run_idx, text, seg_start, seg_end, measure);
            if nl == bytes.len() {
                break;
            }
            self.finish_line(false);
            seg_start = nl + 1;
        }
        self.mode = SpanMode::default();
    }

    fn pack_segment(
        &mut self,
        run_idx: usize,
        text: &str,
        seg_start: usize,
        seg_end: usize,
        measure: &impl Fn(usize, usize, usize) -> f32,
    ) {
        if seg_start >= seg_end {
            if self.mode.code_idx.is_some() && (self.mode.is_first || self.mode.is_final_line) {
                self.push_fitting_tail(run_idx, seg_start..seg_end, seg_start, None, measure);
            }
            return;
        }
        let Some(limit) = self.limit else {
            let trimmed_end = trim_end_ws(text, seg_start, seg_end);
            self.push_fitting_tail(run_idx, seg_start..seg_end, trimmed_end, None, measure);
            return;
        };

        let eff_start =
            if self.mode.code_idx.is_none() && !self.has_content() && self.after_soft_wrap {
                let Some(rel) = text[seg_start..seg_end].find(|ch: char| !is_break_ws(ch)) else {
                    return;
                };
                seg_start + rel
            } else {
                seg_start
            };
        let seg_trimmed = trim_end_ws(text, eff_start, seg_end);
        if seg_trimmed == eff_start {
            self.push_fitting_tail(run_idx, eff_start..seg_end, seg_trimmed, None, measure);
            return;
        }
        if seg_end - eff_start <= FAST_FIT_MAX_BYTES {
            let vis_w = measure(run_idx, eff_start, seg_trimmed);
            let extra = self.mode.extra(true);
            if self.fits_padded(vis_w, extra) {
                self.push_fitting_tail(
                    run_idx,
                    eff_start..seg_end,
                    seg_trimmed,
                    Some(vis_w),
                    measure,
                );
                return;
            }
        }

        let atoms = if self.mode.code_idx.is_some() {
            split_inline_code_tokens(&text[eff_start..seg_end])
        } else {
            split_inline_text_tokens(&text[eff_start..seg_end])
        };
        let mut ends = Vec::with_capacity(atoms.len());
        let mut trimmed_ends = Vec::with_capacity(atoms.len());
        let mut acc = eff_start;
        for atom in &atoms {
            trimmed_ends.push(acc + atom.trim_end_matches(is_break_ws).len());
            acc += atom.len();
            ends.push(acc);
        }

        let mut atom_idx = 0usize;
        let mut partial_start: Option<usize> = None;
        while atom_idx < atoms.len() {
            let mut line_start =
                partial_start.unwrap_or_else(|| atom_start(eff_start, &ends, atom_idx));
            if partial_start.is_none()
                && !self.has_content()
                && self.after_soft_wrap
                && trimmed_ends[atom_idx] <= line_start
                && (self.mode.code_idx.is_none() || !self.mode.is_first)
            {
                atom_idx += 1;
                continue;
            }

            let is_final_atom = atom_idx + 1 == atoms.len();
            let first_trimmed = trimmed_ends[atom_idx].max(line_start);
            let first_extra = self.mode.extra(is_final_atom);
            if first_trimmed > line_start {
                let first_w = measure(run_idx, line_start, first_trimmed);
                if !self.fits_padded(first_w, first_extra) {
                    if self.has_content() {
                        if atom_idx == 0
                            && partial_start.is_none()
                            && self.mode.is_first
                            && first_w.is_finite()
                        {
                            let next_w = add_finite(first_w.max(0.0), first_extra);
                            self.wrap_with_op_glue(next_w, measure);
                        } else {
                            self.finish_line(true);
                        }
                        partial_start = Some(line_start);
                        continue;
                    }
                    line_start = self.break_overlong(
                        run_idx,
                        text,
                        line_start..first_trimmed,
                        limit,
                        is_final_atom,
                        measure,
                    );
                    if line_start >= first_trimmed {
                        atom_idx += 1;
                        partial_start = None;
                        continue;
                    }
                }
            }

            let lo =
                self.longest_fitting_atom(run_idx, line_start, &trimmed_ends, atom_idx, measure);
            let chosen_end = ends[atom_idx + lo];
            let trimmed_end = trimmed_ends[atom_idx + lo].max(line_start);
            if atom_idx + lo + 1 == atoms.len() {
                self.push_fitting_tail(run_idx, line_start..chosen_end, trimmed_end, None, measure);
                break;
            }
            if trimmed_end > line_start {
                let vis_w = measure(run_idx, line_start, trimmed_end);
                self.emit_span(run_idx, line_start..trimmed_end, vis_w, vis_w, false);
            } else if self.mode.code_idx.is_some() && self.mode.is_first {
                self.emit_span(run_idx, line_start..line_start, 0.0, 0.0, false);
            }
            self.finish_line(true);
            atom_idx += lo + 1;
            partial_start = None;
        }
    }

    fn longest_fitting_atom(
        &self,
        run_idx: usize,
        line_start: usize,
        trimmed_ends: &[usize],
        atom_idx: usize,
        measure: &impl Fn(usize, usize, usize) -> f32,
    ) -> usize {
        let fits_through = |offset: usize| {
            let idx = atom_idx + offset;
            let te = trimmed_ends[idx].max(line_start);
            let extra = self.mode.extra(idx + 1 == trimmed_ends.len());
            if te == line_start {
                extra == 0.0 || self.fits(extra)
            } else {
                self.fits_padded(measure(run_idx, line_start, te), extra)
            }
        };
        let rem = trimmed_ends.len() - 1 - atom_idx;
        let (mut lo, mut step) = (0usize, 1usize);
        while step < rem && fits_through(step) {
            lo = step;
            step = step.saturating_mul(2);
        }
        let mut hi = step.min(rem);
        if hi > 0 && hi == rem && fits_through(rem) {
            return rem;
        }
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if fits_through(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn break_overlong(
        &mut self,
        run_idx: usize,
        text: &str,
        span: Range<usize>,
        limit: f32,
        is_final_atom: bool,
        measure: &impl Fn(usize, usize, usize) -> f32,
    ) -> usize {
        let char_ends: Vec<usize> = text[span.start..span.end]
            .char_indices()
            .map(|(i, ch)| span.start + i + ch.len_utf8())
            .collect();
        let (mut pos, mut base) = (0usize, span.start);
        while pos < char_ends.len() {
            let rem = char_ends.len() - pos;
            let (mut one_w, mut lo_w) = (None, None);
            let mode = self.mode;
            let measure_count = |count: usize| {
                let w = measure(run_idx, base, char_ends[pos + count - 1]);
                let extra = mode.extra(is_final_atom && pos + count == char_ends.len());
                (
                    w,
                    w.is_finite() && add_finite(w.max(0.0), extra) <= limit + FIT_EPSILON_PX,
                )
            };
            let (mut lo, mut step) = (0usize, 1usize);
            while step < rem {
                let (w, ok) = measure_count(step);
                if step == 1 {
                    one_w = Some(w);
                }
                if !ok {
                    break;
                }
                lo = step;
                lo_w = Some(w);
                step = step.saturating_mul(2);
            }
            let mut hi = step.min(rem);
            if hi == rem && pos > 0 {
                let (w, ok) = measure_count(rem);
                if rem == 1 {
                    one_w = Some(w);
                }
                if ok {
                    return base;
                }
            }
            while lo + 1 < hi {
                let mid = lo + (hi - lo) / 2;
                let (w, ok) = measure_count(mid);
                if ok {
                    lo = mid;
                    lo_w = Some(w);
                } else {
                    hi = mid;
                }
            }
            let take = lo.max(1);
            let cut = char_ends[pos + take - 1];
            let w =
                if lo > 0 { lo_w } else { one_w }.unwrap_or_else(|| measure(run_idx, base, cut));
            let is_last = is_final_atom && pos + take == char_ends.len();
            self.emit_span(run_idx, base..cut, w, w, is_last);
            pos += take;
            base = cut;
            if pos < char_ends.len() {
                self.finish_line(true);
            }
        }
        base
    }

    fn into_packed(mut self) -> PackedFlow {
        self.finish_line(false);
        PackedFlow {
            lines: self.lines,
            content_width: self.content_width,
            total_height: self.y,
            soft_wrapped: self.soft_wrapped,
            ellipsis: None,
        }
    }
}

/// Packs merged text runs and measured inline widgets into wrapped rows with subpixel positions.
pub(crate) fn pack_inline_flow(
    runs: &[InlineTextRun],
    entries: &[FlowEntry],
    max_width: Option<f32>,
    base_line_height: f32,
    measure: &impl Fn(usize, usize, usize) -> f32,
) -> PackedFlow {
    let limit = max_width.and_then(sanitize_limit);
    let mut packer = LinePacker::new(runs, limit, sanitize_non_negative(base_line_height));
    for &entry in entries {
        match entry {
            FlowEntry::Widget {
                widget_idx: idx,
                advance_w,
                height,
                ..
            } => {
                packer.push_widget(idx, advance_w, height, measure);
            }
            FlowEntry::Text(run_idx) => packer.pack_run(run_idx, SpanMode::default(), measure),
            FlowEntry::Code {
                run_idx,
                code_idx,
                lead_x,
                trail_x,
                height,
            } => {
                let mode = SpanMode {
                    code_idx: Some(code_idx),
                    lead_x: sanitize_non_negative(lead_x),
                    trail_x: sanitize_non_negative(trail_x),
                    height: sanitize_non_negative(height),
                    is_first: true,
                    is_final_line: false,
                };
                packer.pack_run(run_idx, mode, measure);
            }
        }
    }
    packer.into_packed()
}
