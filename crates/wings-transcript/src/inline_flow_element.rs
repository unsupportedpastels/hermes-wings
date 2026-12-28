//! GPUI [`Element`] and markdown/user-bubble builders for [`super`] inline flow.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, LayoutId, PaintQuad, ParentElement, Pixels, ShapedLine, SharedString, Size,
    Style, Styled, TextAlign, TextRun, Window, auto, div, fill, relative, size,
};
use wings_ui::tracked_text::{
    resolve_max_width, sanitize_known_dim, sanitize_non_negative, shape_single,
};

use super::{
    ELLIPSIS, FlowEntry, InlineStyle, InlineTextRun, PackedFlow, PackedFragment, add_finite,
    line_align_offset, pack_inline_flow, pack_single_line_flow, run_with_style,
};
use crate::selection::{SelectionBinding, take_binding};
use crate::selection_overlay::build_flow_selection_meta;
use crate::selection_text::{
    ElementSelectionPrepaint, FlowSelectionBuilder, FlowSelectionMeta, WidgetCopyText,
    measured_flow_size, paint_element_selection,
};
use crate::user_text::{
    InlineCodeSpec, ResolvedCodeStyle, baseline_aligned_widget_y, inline_code_corners,
    line_baseline_offset, probe_line_metrics, resolve_code_styles,
};
use crate::view::display_text::{bounds_intersect, finite_origin, has_finite_non_neg_bounds};

#[path = "inline_flow_order.rs"]
mod inline_flow_order;

fn is_positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

#[derive(Clone, Copy)]
enum FlowSlot {
    Text(usize),
    Widget(usize),
    Code { run_idx: usize, code_idx: usize },
}

struct FlowWidget {
    element: AnyElement,
    /// Optional `(text, style, chrome_w)` for unceiled advance measurement (links & PR/Linear chips).
    subpixel: Option<(String, InlineStyle, f32)>,
    copy_text: WidgetCopyText,
}

/// Custom GPUI [`Element`] that flows merged styled text runs alongside embedded widgets.
#[derive(Default)]
pub(crate) struct InlineFlow {
    runs: Vec<InlineTextRun>,
    slots: Vec<FlowSlot>,
    widgets: Vec<FlowWidget>,
    codes: Vec<InlineCodeSpec>,
    fill_width: bool,
    text_align: TextAlign,
    single_line_ellipsis: bool,
    selection: Option<SelectionBinding>,
}

impl InlineFlow {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Captures the active transcript selection binding, if any.
    pub(crate) fn with_active_selection(mut self) -> Self {
        self.selection = take_binding();
        self
    }

    fn take_selection_inputs(&mut self) -> (Option<SelectionBinding>, Vec<WidgetCopyText>) {
        let b = self.selection.take();
        let ct = b.as_ref().map(|_| {
            self.widgets
                .iter_mut()
                .map(|w| w.copy_text.take())
                .collect()
        });
        (b, ct.unwrap_or_default())
    }

    /// Sets `width: 100%` so full-width rows do not shrink-wrap inside `flex_wrap` containers.
    pub(crate) fn with_fill_width(mut self, fill_width: bool) -> Self {
        self.fill_width = fill_width;
        self
    }

    /// Sets horizontal alignment applied per packed line during `prepaint`.
    pub(crate) fn with_text_align(mut self, text_align: TextAlign) -> Self {
        self.text_align = text_align;
        self
    }

    /// Truncates overflowing content to one line ending in `…` while keeping full selection text.
    pub(crate) fn with_single_line_ellipsis(mut self, single_line_ellipsis: bool) -> Self {
        self.single_line_ellipsis = single_line_ellipsis;
        self
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.selection.is_some()
    }

    pub(crate) fn widget_len(&self) -> usize {
        self.widgets.len()
    }

    pub(crate) fn set_link_copy_texts(
        &mut self,
        start: usize,
        link_url: Option<std::sync::Arc<str>>,
    ) {
        for w in &mut self.widgets[start..] {
            let seg = w
                .subpixel
                .as_ref()
                .map(|(t, _, _)| t.clone())
                .unwrap_or_default();
            w.copy_text = Some((seg, link_url.clone()));
        }
    }

    pub(crate) fn set_last_copy_text(&mut self, copy_text: WidgetCopyText) {
        if let Some(last) = self.widgets.last_mut() {
            last.copy_text = copy_text;
        }
    }

    pub(crate) fn push_text(&mut self, run: InlineTextRun) {
        for run in inline_flow_order::by_direction(run) {
            self.slots.push(FlowSlot::Text(self.runs.len()));
            self.runs.push(run);
        }
    }

    /// Appends a wrappable, baseline-aligned inline-code span using exact subpixel mono advances.
    pub(crate) fn push_code(&mut self, text: &str, spec: InlineCodeSpec) {
        let run_idx = self.runs.len();
        let mut run = InlineTextRun::default();
        run.push(text, InlineStyle::default());
        self.runs.push(run);
        let code_idx = self.codes.len();
        self.codes.push(spec);
        self.slots.push(FlowSlot::Code { run_idx, code_idx });
    }

    pub(crate) fn push_widget(&mut self, element: AnyElement) {
        let idx = self.widgets.len();
        self.widgets.push(FlowWidget {
            element,
            subpixel: None,
            copy_text: None,
        });
        self.slots.push(FlowSlot::Widget(idx));
    }

    pub(crate) fn push_subpixel_widget(
        &mut self,
        element: AnyElement,
        text: String,
        style: InlineStyle,
        chrome_w: f32,
    ) {
        self.slots.push(FlowSlot::Widget(self.widgets.len()));
        self.widgets.push(FlowWidget {
            element,
            subpixel: Some((text, style, chrome_w)),
            copy_text: None,
        });
    }

    #[cfg(test)]
    pub(crate) fn widget_chrome_widths(&self) -> Vec<Option<f32>> {
        self.widgets
            .iter()
            .map(|w| w.subpixel.as_ref().map(|(_, _, cw)| *cw))
            .collect()
    }
}

struct CachedFlow {
    max_width: Option<f32>,
    packed: PackedFlow,
}

impl CachedFlow {
    fn needs_reflow(&self, bounds_width: f32) -> bool {
        if !self.packed.content_width.is_finite() || !bounds_width.is_finite() {
            return true;
        }
        if self.packed.lines.len() <= 1
            && !self.packed.soft_wrapped
            && self.packed.ellipsis.is_none()
            && self.packed.content_width <= bounds_width + 0.25
        {
            return false;
        }
        self.max_width
            .is_none_or(|mw| !mw.is_finite() || (mw - bounds_width).abs() > 0.25)
    }
}

struct FlowShared {
    runs: Vec<InlineTextRun>,
    run_code: Vec<Option<usize>>,
    codes: Vec<ResolvedCodeStyle>,
    entries: Vec<FlowEntry>,
    font_size: Pixels,
    line_height: Pixels,
    body_baseline: f32,
    base_run: TextRun,
    text_align: TextAlign,
    /// Pieces run from the right edge of each line (see [`wings_ui::direction`]).
    rtl: bool,
    single_line_ellipsis: bool,
    cache: RefCell<Option<CachedFlow>>,
}

impl FlowShared {
    fn shape_ellipsis(&self, code_idx: Option<usize>, window: &Window) -> Option<ShapedLine> {
        let (fs, run) = match code_idx.and_then(|i| self.codes.get(i)) {
            Some(c) => (c.font_size, &c.text_run),
            None => (self.font_size, &self.base_run),
        };
        is_positive_finite(design(fs)).then(|| shape_single(ELLIPSIS.to_owned(), fs, run, window))
    }

    fn pack(&self, max_w: Option<f32>, window: &Window) -> PackedFlow {
        let lh = sanitize_non_negative(design(self.line_height));
        let measure = |r, s, e| self.measure_slice(r, s, e, window);
        if self.single_line_ellipsis {
            let ell_w = |ci| {
                self.shape_ellipsis(ci, window)
                    .map_or(0.0, |s| sanitize_non_negative(design(s.width())))
            };
            pack_single_line_flow(&self.runs, &self.entries, max_w, lh, &measure, &ell_w)
        } else {
            pack_inline_flow(&self.runs, &self.entries, max_w, lh, &measure)
        }
    }
    fn code_for_run(&self, run_idx: usize) -> Option<&ResolvedCodeStyle> {
        self.run_code
            .get(run_idx)
            .copied()
            .flatten()
            .and_then(|idx| self.codes.get(idx))
    }

    fn measure_slice(&self, run_idx: usize, start: usize, end: usize, window: &Window) -> f32 {
        shape_fragment(self, run_idx, &(start..end), window)
            .map_or(0.0, |shaped| sanitize_non_negative(design(shaped.width())))
    }

    fn measure_min_content(&self, window: &Window) -> Size<Pixels> {
        let (mut widest, mut total_h) = (0.0f32, 0.0f32);
        let lh = sanitize_non_negative(design(self.line_height));
        let mut char_widths: HashMap<(u8, char), f32> = HashMap::new();
        let mut buf = [0u8; 4];
        let mut shape_ch = |key: u8, ch: char, fs: Pixels, base: &TextRun| -> f32 {
            if !is_positive_finite(design(fs)) {
                return 0.0;
            }
            *char_widths.entry((key, ch)).or_insert_with(|| {
                let s = shape_single(ch.encode_utf8(&mut buf).to_owned(), fs, base, window);
                sanitize_non_negative(design(s.width()))
            })
        };
        for entry in &self.entries {
            let (text, key, fs, base, h, pad) = match *entry {
                FlowEntry::Text(idx) => {
                    let Some(run) = self.runs.get(idx) else {
                        continue;
                    };
                    (
                        run.text.as_str(),
                        0u8,
                        self.font_size,
                        &self.base_run,
                        lh,
                        (0.0, 0.0),
                    )
                }
                FlowEntry::Code {
                    run_idx,
                    code_idx,
                    lead_x,
                    trail_x,
                    height,
                } => {
                    let (Some(run), Some(c)) = (self.runs.get(run_idx), self.codes.get(code_idx))
                    else {
                        continue;
                    };
                    let key = 1 + u8::from(c.spec.italic);
                    let h = sanitize_non_negative(height).max(lh);
                    (
                        run.text.as_str(),
                        key,
                        c.font_size,
                        &c.text_run,
                        h,
                        (lead_x, trail_x),
                    )
                }
                FlowEntry::Widget { width, height, .. } => {
                    widest = widest.max(sanitize_non_negative(width));
                    total_h = add_finite(total_h, sanitize_non_negative(height).max(lh));
                    continue;
                }
            };
            let mut chars = text.chars().filter(|&c| c != '\n' && c != '\r').peekable();
            if chars.peek().is_none() && (pad.0 > 0.0 || pad.1 > 0.0) {
                widest = widest.max(add_finite(pad.0, pad.1));
                total_h = add_finite(total_h, h);
            }
            let mut first = true;
            while let Some(ch) = chars.next() {
                let l = if first { pad.0 } else { 0.0 };
                let r = if chars.peek().is_none() { pad.1 } else { 0.0 };
                widest = widest.max(add_finite(shape_ch(key, ch, fs, base), add_finite(l, r)));
                total_h = add_finite(total_h, h);
                first = false;
            }
        }
        size(
            px(sanitize_non_negative(widest.ceil())),
            px(sanitize_non_negative(total_h.max(lh))),
        )
    }
}

pub(crate) struct InlineFlowLayout {
    shared: Rc<FlowShared>,
    widgets: Vec<AnyElement>,
    selection: Option<FlowSelectionMeta>,
}

struct PaintedText {
    x: f32,
    y: f32,
    line_height: Pixels,
    line: ShapedLine,
    /// Selection span that text effects may repaint.
    span: Option<usize>,
}

#[derive(Default)]
pub(crate) struct InlineFlowPrepaint {
    texts: Vec<PaintedText>,
    code_quads: Vec<PaintQuad>,
    painted_widgets: Vec<usize>,
    selection: ElementSelectionPrepaint,
}

impl Element for InlineFlow {
    type RequestLayoutState = InlineFlowLayout;
    type PrepaintState = InlineFlowPrepaint;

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
        cx: &mut App,
    ) -> (LayoutId, InlineFlowLayout) {
        let ts = window.text_style();
        let rem = window.rem_size();
        let font_size = px(sanitize_non_negative(design(ts.font_size.to_pixels(rem))));
        let line_height = px(sanitize_non_negative(design(
            window.pixel_snap(ts.line_height.to_pixels(font_size.into(), rem)),
        )));
        let base_run = ts.to_run(1);
        let lh_f = sanitize_non_negative(design(line_height));
        let (body_ascent, body_descent) = if self.codes.is_empty() {
            (0.0, 0.0)
        } else {
            probe_line_metrics(font_size, &base_run, window)
        };
        let body_baseline = line_baseline_offset(lh_f, body_ascent, body_descent);
        let codes = resolve_code_styles(std::mem::take(&mut self.codes), &base_run, window);
        let runs = std::mem::take(&mut self.runs);
        let mut run_code = vec![None; runs.len()];

        let (sel_binding, copy_texts) = self.take_selection_inputs();
        let (widgets, metrics) = measure_flow_widgets(
            std::mem::take(&mut self.widgets),
            font_size,
            &base_run,
            window,
            cx,
        );
        let entries: Vec<FlowEntry> = self
            .slots
            .iter()
            .map(|&slot| match slot {
                FlowSlot::Text(idx) => FlowEntry::Text(idx),
                FlowSlot::Code { run_idx, code_idx } => {
                    if let Some(slot_code) = run_code.get_mut(run_idx) {
                        *slot_code = Some(code_idx);
                    }
                    let c = &codes[code_idx].spec;
                    let pad = add_finite(c.margin_x, c.pad_x);
                    FlowEntry::Code {
                        run_idx,
                        code_idx,
                        lead_x: pad,
                        trail_x: pad,
                        height: c.pill_height(),
                    }
                }
                FlowSlot::Widget(idx) => {
                    let (width, advance_w, height) = metrics[idx];
                    FlowEntry::Widget {
                        widget_idx: idx,
                        width,
                        advance_w,
                        height,
                    }
                }
            })
            .collect();

        let selection =
            sel_binding.map(|b| build_flow_selection_meta(b, &entries, &runs, &copy_texts));
        let prose = runs
            .iter()
            .zip(&run_code)
            .filter(|(_, code)| code.is_none());
        let rtl = wings_ui::direction::is_rtl(prose.map(|(run, _)| run.text.as_str()));
        let text_align = match self.text_align {
            TextAlign::Left if rtl => TextAlign::Right,
            align => align,
        };
        let shared = Rc::new(FlowShared {
            runs,
            run_code,
            codes,
            entries,
            font_size,
            line_height,
            body_baseline,
            base_run,
            text_align,
            rtl,
            single_line_ellipsis: self.single_line_ellipsis,
            cache: RefCell::new(None),
        });
        let shared_ref = Rc::clone(&shared);
        let mut style = Style {
            min_size: size(px(0.0).into(), auto()),
            ..Style::default()
        };
        if self.fill_width {
            style.size.width = relative(1.0).into();
        }
        let layout_id = window.request_measured_layout(style, move |known, avail, window, _cx| {
            let known_w = sanitize_known_dim(known.width);
            let known_h = sanitize_known_dim(known.height);
            let lh = sanitize_non_negative(design(shared_ref.line_height));
            let max_w = resolve_max_width(known, avail);
            if max_w == Some(0.0) && !shared_ref.single_line_ellipsis {
                let min_sz = shared_ref.measure_min_content(window);
                return size(
                    known_w.unwrap_or(min_sz.width),
                    known_h.unwrap_or(min_sz.height),
                );
            }
            if let Some(cached) = shared_ref.cache.borrow().as_ref()
                && cached.max_width == max_w
            {
                return measured_flow_size(&cached.packed, max_w, lh, known_w, known_h);
            }
            let packed = shared_ref.pack(max_w, window);
            let out = measured_flow_size(&packed, max_w, lh, known_w, known_h);
            *shared_ref.cache.borrow_mut() = Some(CachedFlow {
                max_width: max_w,
                packed,
            });
            out
        });
        (
            layout_id,
            InlineFlowLayout {
                shared,
                widgets,
                selection,
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut InlineFlowLayout,
        window: &mut Window,
        cx: &mut App,
    ) -> InlineFlowPrepaint {
        let mut out = InlineFlowPrepaint::default();
        if !has_finite_non_neg_bounds(bounds) {
            return out;
        }
        let bw = sanitize_non_negative(design(bounds.size.width));
        let lh = sanitize_non_negative(design(state.shared.line_height));
        let needs_reflow = bw > 0.0
            && state
                .shared
                .cache
                .borrow()
                .as_ref()
                .is_none_or(|c| c.needs_reflow(bw));
        if needs_reflow {
            let packed = state.shared.pack(Some(bw), window);
            *state.shared.cache.borrow_mut() = Some(CachedFlow {
                max_width: Some(bw),
                packed,
            });
        }

        let guard = state.shared.cache.borrow();
        let Some(cached) = guard.as_ref() else {
            return out;
        };
        let (lh_px, body_base) = (state.shared.line_height, state.shared.body_baseline);
        let mut sel = FlowSelectionBuilder::begin(state.selection.as_ref(), bounds, window);
        let (packed, shared) = (&cached.packed, &state.shared);
        let lefts = (packed.ellipsis.is_none())
            .then(|| inline_flow_order::lefts(&packed.lines, &shared.runs, shared.rtl))
            .flatten();
        for (line_idx, line) in cached.packed.lines.iter().enumerate() {
            let text_y = line.y + (line.height - lh) * 0.5;
            let dx = line_align_offset(state.shared.text_align, bw, line.width);
            for (at, frag) in line.fragments.iter().enumerate() {
                let left = dx + lefts.as_ref().map_or(frag.x(), |lefts| lefts[line_idx][at]);
                match frag {
                    PackedFragment::Text { run_idx, range, .. } => {
                        let fx = left;
                        if let Some(origin) = finite_origin(bounds.origin, fx, text_y)
                            && let Some(line) =
                                shape_fragment(&state.shared, *run_idx, range, window)
                        {
                            let span = sel.push_shaped(*run_idx, range, origin, lh_px, &line);
                            out.texts.push(PaintedText {
                                x: fx,
                                y: text_y,
                                line_height: lh_px,
                                line,
                                span,
                            });
                        }
                    }
                    PackedFragment::Code {
                        run_idx,
                        code_idx,
                        range,
                        width,
                        is_first,
                        is_last,
                        ..
                    } => {
                        let Some(code) = state.shared.codes.get(*code_idx) else {
                            continue;
                        };
                        let s = code.spec;
                        let py =
                            baseline_aligned_widget_y(text_y, body_base, s.pad_y, code.baseline);
                        let (li, ri) = (
                            if *is_first { s.margin_x } else { 0.0 },
                            if *is_last { s.margin_x } else { 0.0 },
                        );
                        let qx = left + li;
                        let Some(origin) = finite_origin(bounds.origin, qx, py) else {
                            continue;
                        };
                        let rect = Bounds::new(
                            origin,
                            size(px((*width - li - ri).max(0.0)), px(s.pill_height())),
                        );
                        if has_finite_non_neg_bounds(rect) {
                            let corners = inline_code_corners(s.radius, *is_first, *is_last);
                            out.code_quads.push(fill(rect, s.bg).corner_radii(corners));
                        }
                        let (tx, ty) = (qx + if *is_first { s.pad_x } else { 0.0 }, py + s.pad_y);
                        if let Some(t_origin) = finite_origin(bounds.origin, tx, ty)
                            && let Some(line) =
                                shape_fragment(&state.shared, *run_idx, range, window)
                        {
                            sel.push_shaped(*run_idx, range, t_origin, code.line_height, &line);
                            sel.skip_effects();
                            out.texts.push(PaintedText {
                                x: tx,
                                y: ty,
                                line_height: code.line_height,
                                line,
                                span: None,
                            });
                        }
                    }
                    PackedFragment::Widget {
                        widget_idx, height, ..
                    } => {
                        let wy = line.y + (line.height - *height) * 0.5;
                        if let Some(origin) = finite_origin(bounds.origin, left, wy)
                            && let Some(widget) = state.widgets.get_mut(*widget_idx)
                        {
                            widget.prepaint_at(origin, window, cx);
                            sel.push_widget(*widget_idx, origin, *height);
                            out.painted_widgets.push(*widget_idx);
                        }
                    }
                }
            }
            if line_idx == 0
                && let Some(ell) = cached.packed.ellipsis
                && let Some(line) = state.shared.shape_ellipsis(ell.code_idx, window)
            {
                let ex = ell.x + dx;
                let (ey, ell_lh) = match ell.code_idx.and_then(|i| state.shared.codes.get(i)) {
                    Some(c) => (
                        baseline_aligned_widget_y(text_y, body_base, c.spec.pad_y, c.baseline)
                            + c.spec.pad_y,
                        c.line_height,
                    ),
                    None => (text_y, lh_px),
                };
                if let Some(origin) = finite_origin(bounds.origin, ex, ey) {
                    if let Some((r_idx, start)) = ell.tail_run
                        && let Some(meta) = state.selection.as_ref()
                        && let Some(&base) = meta.run_bases.get(r_idx)
                    {
                        let end = meta.text.len().saturating_sub(base).max(start);
                        sel.push_shaped(r_idx, &(start..end), origin, ell_lh, &line);
                        sel.skip_effects();
                    }
                    out.texts.push(PaintedText {
                        x: ex,
                        y: ey,
                        line_height: ell_lh,
                        line,
                        span: None,
                    });
                }
            }
        }
        out.selection = sel.finish();
        out
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut InlineFlowLayout,
        prepaint: &mut InlineFlowPrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !has_finite_non_neg_bounds(bounds)
            || !bounds_intersect(bounds, window.content_mask().bounds)
        {
            return;
        }
        for pt in &prepaint.texts {
            if let Some(origin) = finite_origin(bounds.origin, pt.x, pt.y) {
                let _ = pt.line.paint_background(
                    origin,
                    pt.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
        for quad in &prepaint.code_quads {
            window.paint_quad(quad.clone());
        }
        if let Some(ref meta) = state.selection {
            paint_element_selection(&meta.binding, &prepaint.selection, window);
        }
        for pt in &prepaint.texts {
            let color = state.shared.base_run.color;
            if let Some(meta) = &state.selection
                && let Some(span) = pt.span.and_then(|i| prepaint.selection.spans.get(i))
                && crate::text_effect::paint_effect_line(&meta.binding, span, color, window, cx)
            {
                continue;
            }
            if let Some(origin) = finite_origin(bounds.origin, pt.x, pt.y) {
                let _ = pt
                    .line
                    .paint(origin, pt.line_height, TextAlign::Left, None, window, cx);
            }
        }
        for &idx in &prepaint.painted_widgets {
            if let Some(widget) = state.widgets.get_mut(idx) {
                widget.paint(window, cx);
            }
        }
    }
}

pub(crate) fn clamp_subpixel_advance(layout_w: f32, chrome_w: f32, shaped_w: f32) -> f32 {
    let lw = sanitize_non_negative(layout_w);
    if !chrome_w.is_finite() || !shaped_w.is_finite() {
        return lw;
    }
    add_finite(chrome_w.max(0.0), shaped_w.max(0.0)).min(lw)
}

fn measure_flow_widgets(
    raw: Vec<FlowWidget>,
    font_size: Pixels,
    base_run: &TextRun,
    window: &mut Window,
    cx: &mut App,
) -> (Vec<AnyElement>, Vec<(f32, f32, f32)>) {
    let (mut elements, mut metrics) =
        (Vec::with_capacity(raw.len()), Vec::with_capacity(raw.len()));
    let avail = size(AvailableSpace::MaxContent, AvailableSpace::MinContent);
    for mut widget in raw {
        let sz = widget.element.layout_as_root(avail, window, cx);
        let (lw, lh) = (
            sanitize_non_negative(design(sz.width)),
            sanitize_non_negative(design(sz.height)),
        );
        let adv = match widget.subpixel {
            Some((ref text, style, chrome_w))
                if !text.is_empty()
                    && !text.contains(['\n', '\r'])
                    && is_positive_finite(design(font_size)) =>
            {
                let tr = run_with_style(base_run, text.len(), style);
                let shaped = design(shape_single(text.clone(), font_size, &tr, window).width());
                clamp_subpixel_advance(lw, chrome_w, shaped)
            }
            _ => lw,
        };
        elements.push(widget.element);
        metrics.push((lw, adv, lh));
    }
    (elements, metrics)
}

fn shape_fragment(
    shared: &FlowShared,
    run_idx: usize,
    range: &std::ops::Range<usize>,
    window: &Window,
) -> Option<ShapedLine> {
    let slice =
        (range.start < range.end).then(|| shared.runs.get(run_idx)?.text.get(range.clone()))??;
    if let Some(code) = shared.code_for_run(run_idx) {
        return is_positive_finite(design(code.font_size))
            .then(|| shape_single(slice.to_owned(), code.font_size, &code.text_run, window));
    }
    let runs = is_positive_finite(design(shared.font_size))
        .then(|| shared.runs[run_idx].build_text_runs(range.clone(), &shared.base_run))?;
    if runs.is_empty() {
        return None;
    }
    let text = SharedString::from(slice.to_owned());
    wings_ui::work::count_transcript_shape();
    Some(
        window
            .text_system()
            .shape_line(text, shared.font_size, &runs, None),
    )
}

/// Wraps an [`InlineFlow`] inside a zero-vertical-gap `flex_wrap` container matching the
/// existing transcript paragraph and user-bubble wrapper contract.
pub(crate) fn render_mixed_row(flow: InlineFlow) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .min_w_0()
        .child(flow)
}
