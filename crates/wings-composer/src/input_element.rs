//! Custom GPUI element and wrapped-text layout engine for [`crate::input::ComposerInput`].

use std::{cell::RefCell, ops::Range, rc::Rc};
use wings_ui::scale::{design, px};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Element, ElementId, ElementInputHandler,
    Entity, Font, GlobalElementId, Hsla, InspectorElementId, LayoutId, Pixels, Point, SharedString,
    Size, Style, TextAlign, TextRun, UnderlineStyle, Window, WrappedLine, fill, point, relative,
    size,
};
use unicode_segmentation::UnicodeSegmentation;
use wings_ui::Theme;

use crate::hint_cycle::{self, Hint};
use crate::history_ghost as hg;
use crate::input::ComposerInput;
use crate::refs::ChipSpan;
#[cfg(test)]
use crate::refs::chip_spans;
use crate::session_titles::Shown;
use crate::view::chip_tone_colors;

#[path = "input_rtl.rs"]
mod input_rtl;
#[path = "input_wrap.rs"]
mod input_wrap;
#[path = "placeholder_ellipsis.rs"]
pub(crate) mod placeholder_ellipsis;
pub(crate) use input_wrap::remap_crlf_u16;

/// Width of the focused vertical text caret in logical pixels (matches Hermes Desktop's 1 px caret).
pub(crate) const CARET_WIDTH_PX: f32 = 1.0;
/// Full blink cycle for the focused caret (`1060ms`: `530ms` on, `530ms` off).
pub(crate) const CARET_BLINK_PERIOD_MS: u64 = 1_060;
/// Opacity fallback width used when layout offers no definite constraint.
const FALLBACK_MEASURE_WIDTH_PX: f32 = 768.0;
/// Bullet glyph rendered for each scalar value when a [`ComposerInput`] is masked.
const MASK_BULLET: &str = "•";
/// UTF-8 byte length of [`MASK_BULLET`].
pub(crate) const MASK_BULLET_LEN: usize = MASK_BULLET.len();

#[cfg(test)]
pub(crate) use self::input_wrap::recolor_selection;
#[cfg(test)]
pub(crate) use crate::caret_blink::{caret_blink_animation, caret_visible_for_delta};
pub(crate) use crate::caret_blink::{should_blink_caret, should_paint_caret};

fn finite_px(v: Pixels, fallback: f32) -> Pixels {
    if v.as_f32().is_finite() {
        v
    } else {
        px(fallback)
    }
}

pub(crate) fn positive_px(v: Pixels, fallback: f32) -> Pixels {
    finite_px(v, fallback).max(px(1.0))
}

pub(crate) use self::input_wrap::{
    display_to_masked_byte, masked_byte_to_display, sanitize_placeholder,
};

#[derive(Clone, Debug)]
pub(crate) struct VisualRow {
    pub(crate) range: Range<usize>,
    paragraph: usize,
    base: usize,
    left: Pixels,
}

/// Cached shaped paragraphs and derived visual rows for hit-testing and painting.
#[derive(Clone)]
pub(crate) struct TextLayout {
    pub(crate) text: SharedString,
    pub(crate) marked_range: Option<Range<usize>>,
    pub(crate) single_line: bool,
    pub(crate) masked: bool,
    pub(crate) wrap_width: Option<Pixels>,
    pub(crate) font_size: Pixels,
    pub(crate) line_height: Pixels,
    pub(crate) font: Font,
    pub(crate) theme: Theme,
    pub(crate) selected_ink: Option<Range<usize>>,
    pub(crate) lines: Rc<[WrappedLine]>,
    pub(crate) side: input_rtl::Side,
    pub(crate) rows: Rc<[VisualRow]>,
    /// Where the drawn text differs from `text`.
    pub(crate) shown: Shown,
}

/// Layout options passed to [`TextLayout::shape`].
#[derive(Clone)]
pub(crate) struct ShapeOptions {
    pub(crate) single_line: bool,
    pub(crate) masked: bool,
    pub(crate) wrap_width: Option<Pixels>,
    pub(crate) font_size: Pixels,
    pub(crate) line_height: Pixels,
    pub(crate) font: Font,
    pub(crate) theme: Theme,
    pub(crate) selected_ink: Option<Range<usize>>,
}

impl TextLayout {
    pub(crate) fn matches_ignoring_wrap(
        &self,
        text: &str,
        marked_range: &Option<Range<usize>>,
        opts: &ShapeOptions,
    ) -> bool {
        self.text.as_ref() == text
            && self.marked_range == *marked_range
            && (opts.single_line || opts.masked || self.shown.is_current(text))
            && self.single_line == opts.single_line
            && self.masked == opts.masked
            && self.side.is_current()
            && self.font_size == opts.font_size
            && self.line_height == opts.line_height
            && self.font == opts.font
            && self.theme == opts.theme
            && self.selected_ink == opts.selected_ink
    }

    pub(crate) fn matches(
        &self,
        text: &str,
        marked_range: &Option<Range<usize>>,
        opts: &ShapeOptions,
    ) -> bool {
        self.wrap_width == opts.wrap_width && self.matches_ignoring_wrap(text, marked_range, opts)
    }

    pub(crate) fn shape(
        text: SharedString,
        marked_range: Option<Range<usize>>,
        opts: ShapeOptions,
        window: &Window,
        theme: &Theme,
    ) -> Self {
        let (display_text, display_marked, shown, chips) = if opts.masked {
            let masked = MASK_BULLET.repeat(text.chars().count());
            let mark = marked_range.as_ref().map(|r| {
                masked_byte_to_display(text.as_ref(), r.start)
                    ..masked_byte_to_display(text.as_ref(), r.end)
            });
            (
                SharedString::from(masked),
                mark,
                Shown::empty_current(),
                Vec::new(),
            )
        } else {
            let m = marked_range.as_ref();
            crate::ref_display::build_display_for(&text, m, &opts, window)
        };
        let base_runs = text_runs(
            display_text.as_ref(),
            opts.font.clone(),
            theme.text_primary(),
            display_marked.as_ref(),
            &chips,
            theme,
        );
        let base_runs = crate::ref_display::apply_spacer_font(base_runs, &opts.font, shown.icons());
        let ink = (opts.selected_ink.as_ref(), theme.input_selection().1);
        let runs =
            input_wrap::recolor_selection(base_runs, ink.0, &text, opts.masked, &shown, ink.1);
        let rtl = input_rtl::applies(&display_text).then(|| {
            let (size, width) = (opts.font_size, opts.wrap_width);
            input_rtl::shape(&display_text, size, &runs, width, window)
        });
        let mut lines: Vec<WrappedLine> = if rtl.is_some() || display_text.is_empty() {
            Vec::new()
        } else {
            window
                .text_system()
                .shape_text(display_text, opts.font_size, &runs, opts.wrap_width, None)
                .unwrap_or_default()
                .into_iter()
                .collect()
        };
        if lines.is_empty() {
            lines.push(WrappedLine::default());
        }
        let shaped = rtl.unwrap_or_else(|| input_rtl::Shaped::unmoved(lines));
        let rows = collect_visual_rows(&shaped);
        Self {
            text,
            marked_range,
            single_line: opts.single_line,
            masked: opts.masked,
            wrap_width: opts.wrap_width,
            font_size: opts.font_size,
            line_height: opts.line_height,
            font: opts.font,
            theme: opts.theme,
            selected_ink: opts.selected_ink,
            side: input_rtl::Side::new(shaped.shifts),
            lines: shaped.lines.into(),
            rows: rows.into(),
            shown,
        }
    }

    pub(crate) fn to_display(&self, offset: usize) -> usize {
        if self.masked {
            masked_byte_to_display(self.text.as_ref(), offset)
        } else {
            self.shown.to_display(self.text.floor_char_boundary(offset))
        }
    }

    fn to_source(&self, display_offset: usize) -> usize {
        if self.masked {
            display_to_masked_byte(self.text.as_ref(), display_offset)
        } else {
            let offset = self.shown.to_source(display_offset);
            self.text.floor_char_boundary(offset)
        }
    }

    pub(crate) fn row_source_range(&self, row: usize) -> Range<usize> {
        let r = &self.rows[row].range;
        self.to_source(r.start)..self.to_source(r.end)
    }

    pub(crate) fn row_count(&self) -> usize {
        self.rows.len().max(1)
    }

    pub(crate) fn row_at_display(&self, display_offset: usize) -> usize {
        self.rows
            .partition_point(|r| r.range.start <= display_offset)
            .saturating_sub(1)
    }

    pub(crate) fn caret_row(&self, offset: usize, upstream: bool) -> usize {
        let display = self.to_display(offset);
        let row = self.row_at_display(display);
        let prev_end = upstream
            && row > 0
            && self
                .rows
                .get(row - 1)
                .is_some_and(|r| r.range.end == display);
        row - usize::from(prev_end)
    }

    pub(crate) fn x_for_display(&self, row: usize, display_offset: usize) -> Pixels {
        let Some(r) = self.rows.get(row) else {
            return px(0.0);
        };
        self.lines.get(r.paragraph).map_or(px(0.0), |l| {
            let local = display_offset
                .clamp(r.range.start, r.range.end.max(r.range.start))
                .saturating_sub(r.base);
            finite_px(l.unwrapped_layout.x_for_index(local) - r.left, 0.0)
        })
    }

    pub(crate) fn x_for_offset(&self, row: usize, offset: usize) -> Pixels {
        self.x_for_display(row, self.to_display(offset))
    }

    pub(crate) fn offset_for_x(&self, row: usize, x: Pixels) -> usize {
        let r = &self.rows[row];
        let line = &self.lines[r.paragraph];
        let x = finite_px(x, 0.0);
        let at = (line.unwrapped_layout.closest_index_for_x(x + r.left) + r.base)
            .clamp(r.range.start, r.range.end);
        let lo = line
            .text
            .floor_char_boundary(r.range.start.saturating_sub(r.base));
        let hi = line
            .text
            .floor_char_boundary(r.range.end.saturating_sub(r.base))
            .max(lo);
        let slice = &line.text[lo..hi];
        let Some((rel, cluster)) = slice
            .grapheme_indices(true)
            .take_while(|(idx, _)| *idx <= at - r.range.start)
            .last()
        else {
            return self.to_source(r.range.start);
        };
        let start = r.range.start + rel;
        let end = start + cluster.len();
        let chosen = if x > (self.x_for_display(row, start) + self.x_for_display(row, end)) / 2.0 {
            end
        } else {
            start
        };
        self.to_source(chosen)
    }

    pub(crate) fn hit_test(
        &self,
        bounds: Bounds<Pixels>,
        scroll_x: Pixels,
        position: Point<Pixels>,
    ) -> (usize, bool) {
        if self.text.is_empty() || self.rows.is_empty() {
            return (0, false);
        }
        let py = design(position.y);
        let top = design(bounds.top());
        let bottom = design(bounds.bottom());
        if !py.is_finite() || !top.is_finite() || py < top {
            return (0, false);
        }
        if bottom.is_finite() && py > bottom {
            return (self.text.len(), false);
        }
        let lh = design(self.line_height);
        let row = if !lh.is_finite() || lh <= 0.0 {
            0
        } else {
            let raw_row = ((py - top) / lh).floor();
            (raw_row.max(0.0) as usize).min(self.rows.len() - 1)
        };
        let local_x =
            finite_px(position.x, 0.0) - finite_px(bounds.left(), 0.0) + finite_px(scroll_x, 0.0);
        let offset = self.offset_for_x(row, local_x);
        (offset, self.to_display(offset) == self.rows[row].range.end)
    }

    pub(crate) fn row_rect(
        &self,
        bounds: Bounds<Pixels>,
        scroll_x: Pixels,
        row: usize,
        range: &Range<usize>,
    ) -> Bounds<Pixels> {
        let (d_start, d_end) = (self.to_display(range.start), self.to_display(range.end));
        let (sx, lh) = (finite_px(scroll_x, 0.0), positive_px(self.line_height, 1.0));
        let from = finite_px(self.x_for_display(row, d_start) - sx, 0.0);
        let to = finite_px(self.x_for_display(row, d_end) - sx, design(from));
        // Later text sits further left in a right-to-left row.
        let (left, mut right) = (from.min(to), from.max(to));
        if d_end > self.rows[row].range.end {
            right = finite_px(right + px(4.0), design(right));
        }
        let ox = finite_px(finite_px(bounds.left(), 0.0) + left, 0.0);
        let oy = finite_px(finite_px(bounds.top(), 0.0) + lh * row, 0.0);
        Bounds::new(point(ox, oy), size(positive_px(right - left, 1.0), lh))
    }

    pub(crate) fn range_rects(
        &self,
        bounds: Bounds<Pixels>,
        scroll_x: Pixels,
        range: &Range<usize>,
    ) -> Vec<Bounds<Pixels>> {
        if range.is_empty() || self.rows.is_empty() {
            return Vec::new();
        }
        let (d_start, d_end) = (self.to_display(range.start), self.to_display(range.end));
        let start = self.row_at_display(d_start);
        let end = self.row_at_display(d_end.saturating_sub(1).max(d_start));
        (start..=end)
            .map(|row| self.row_rect(bounds, scroll_x, row, range))
            .collect()
    }
}

fn collect_visual_rows(shaped: &input_rtl::Shaped) -> Vec<VisualRow> {
    let mut rows = Vec::with_capacity(shaped.lines.len());
    for (paragraph, line) in shaped.lines.iter().enumerate() {
        let (base, shift) = (shaped.bases[paragraph], shaped.shifts[paragraph]);
        let text_len = line.text.len();
        let mut start = 0usize;
        let mut left = -shift;
        for wrap in line.wrap_boundaries() {
            let Some(glyph) = line
                .runs()
                .get(wrap.run_ix)
                .and_then(|run| run.glyphs.get(wrap.glyph_ix))
            else {
                continue;
            };
            let end = line.text.floor_char_boundary(glyph.index).max(start);
            rows.push(VisualRow {
                range: base + start..base + end,
                paragraph,
                base,
                left,
            });
            start = end;
            left = finite_px(glyph.position.x, 0.0);
        }
        let line_end = line
            .text
            .floor_char_boundary(line.len().min(text_len))
            .max(start);
        rows.push(VisualRow {
            range: base + start..base + line_end,
            paragraph,
            base,
            left,
        });
    }
    rows
}

fn text_runs(
    text: &str,
    font: gpui::Font,
    base_color: Hsla,
    marked: Option<&Range<usize>>,
    chips: &[ChipSpan],
    theme: &Theme,
) -> Vec<TextRun> {
    if text.is_empty() {
        return Vec::new();
    }
    let clamped_mark = marked.map(|mark| {
        let start = text.floor_char_boundary(mark.start);
        let end = text.floor_char_boundary(mark.end.max(start));
        start..end
    });
    let mut stops = Vec::with_capacity(2 + chips.len() * 2 + usize::from(marked.is_some()) * 2);
    stops.extend([0, text.len()]);
    for span in chips {
        stops.push(text.floor_char_boundary(span.range.start));
        stops.push(text.floor_char_boundary(span.range.end));
    }
    if let Some(mark) = clamped_mark.as_ref() {
        stops.extend([mark.start, mark.end]);
    }
    stops.sort_unstable();
    stops.dedup();

    let mut runs = Vec::with_capacity(stops.len().saturating_sub(1));
    let mut chip_idx = 0usize;
    for pair in stops.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        while chip_idx < chips.len() && chips[chip_idx].range.end <= start {
            chip_idx += 1;
        }
        let mut color = base_color;
        let mut background_color = None;
        if let Some(span) = chips
            .get(chip_idx)
            .filter(|s| start >= s.range.start && end <= s.range.end)
        {
            let (fg, bg) = chip_tone_colors(span.tone, theme);
            color = fg;
            background_color = (bg.a > 0.0).then_some(bg);
        }
        let underline = clamped_mark
            .as_ref()
            .filter(|m| start >= m.start && end <= m.end)
            .map(|_| UnderlineStyle {
                color: Some(color),
                thickness: px(1.0),
                wavy: false,
            });
        runs.push(TextRun {
            len: end - start,
            font: font.clone(),
            color,
            background_color,
            underline,
            strikethrough: None,
        });
    }
    runs
}

/// Custom element that registers [`ElementInputHandler`] and paints wrapped text,
/// selection quads, IME underlines, and the focused caret.
pub(crate) struct ComposerInputElement {
    input: Entity<ComposerInput>,
    theme: Theme,
    caret_blink: bool,
}

impl ComposerInputElement {
    pub(crate) fn new(input: Entity<ComposerInput>, theme: Theme) -> Self {
        Self {
            input,
            theme,
            caret_blink: false,
        }
    }

    pub(crate) fn with_caret_blink(mut self, blink: bool) -> Self {
        self.caret_blink = blink;
        self
    }
}

pub(crate) struct PrepaintState {
    pub(crate) layout: TextLayout,
    pub(crate) scroll_x: Pixels,
    pub(crate) selection: Range<usize>,
    pub(crate) caret_offset: usize,
    pub(crate) caret_row: usize,
    upstream: bool,
    blink_epoch: usize,
    last_scroll_epoch: usize,
    placeholder: Hint,
    prompt_suggestion: bool,
    caret_sprite: Option<AnyElement>,
}

pub(crate) fn compute_scroll_x(
    single_line: bool,
    prev_scroll_x: Pixels,
    caret_x: Pixels,
    viewport_width: Pixels,
) -> Pixels {
    let vw = design(viewport_width);
    let cx = design(caret_x);
    if !single_line || !vw.is_finite() || vw <= 2.0 || !cx.is_finite() {
        return px(0.0);
    }
    let prev = finite_px(prev_scroll_x, 0.0).max(px(0.0));
    let margin = px(CARET_WIDTH_PX + 2.0);
    let max_visible = (viewport_width - margin).max(px(0.0));
    prev.min(caret_x).max(caret_x - max_visible).max(px(0.0))
}

impl Element for ComposerInputElement {
    type RequestLayoutState = input_wrap::MeasuredLayouts;
    type PrepaintState = PrepaintState;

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
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        let input = self.input.clone();
        let theme = self.theme;
        let line_height = positive_px(window.line_height(), 1.0);
        let text_style = window.text_style();
        let font_size = positive_px(text_style.font_size.to_pixels(window.rem_size()), 1.0);
        let font = text_style.font();
        let measured = Rc::new(RefCell::new(Vec::new()));
        let measured_ref = Rc::clone(&measured);
        let layout_id = window.request_measured_layout(
            style,
            move |known, available, window, cx| -> Size<Pixels> {
                let state = input.read(cx);
                let raw_width = known.width.unwrap_or(match available.width {
                    AvailableSpace::Definite(w) => w,
                    AvailableSpace::MinContent => px(1.0),
                    AvailableSpace::MaxContent => px(FALLBACK_MEASURE_WIDTH_PX),
                });
                let width = finite_px(raw_width, FALLBACK_MEASURE_WIDTH_PX).max(px(0.0));
                if state.single_line {
                    let h = finite_px(known.height.unwrap_or(line_height), design(line_height));
                    return size(width, h.max(px(0.0)));
                }
                let wrap_width = Some(input_wrap::snap_wrap_width(width, window.scale_factor()));
                let opts = ShapeOptions {
                    single_line: false,
                    masked: state.masked,
                    wrap_width,
                    font_size,
                    line_height,
                    font: font.clone(),
                    theme,
                    selected_ink: None,
                };
                let rows = input_wrap::measure_wrapped_rows(state, opts, &measured_ref, window);
                let h = known.height.unwrap_or(line_height * rows);
                size(width, finite_px(h, design(line_height)).max(line_height))
            },
        );
        (layout_id, measured)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        measured: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let state = self.input.read(cx);
        let style = window.text_style();
        let font_size = positive_px(style.font_size.to_pixels(window.rem_size()), 1.0);
        let line_height = positive_px(window.line_height(), 1.0);
        let wrap_width = (!state.single_line).then(|| {
            let w = finite_px(bounds.size.width, FALLBACK_MEASURE_WIDTH_PX);
            input_wrap::snap_wrap_width(w, window.scale_factor())
        });
        let (selection, focused) = (
            state.draft.selection(),
            state.focus_handle_clone().is_focused(window),
        );
        let selected_ink = (state.primary_selection && focused && !selection.is_empty())
            .then(|| selection.clone());
        let opts = ShapeOptions {
            single_line: state.single_line,
            masked: state.masked,
            wrap_width,
            font_size,
            line_height,
            font: style.font(),
            theme: self.theme,
            selected_ink,
        };
        let layout =
            input_wrap::resolve_prepaint_layout(state, opts, measured, bounds.size.width, window);

        let caret_offset = state.draft.state.head;
        let row = layout.caret_row(caret_offset, state.upstream);
        let caret_x = layout.x_for_offset(row, caret_offset);
        let scroll_x = compute_scroll_x(
            state.single_line,
            state.scroll_x,
            caret_x,
            bounds.size.width,
        );
        let (upstream, blink_epoch, last_scroll_epoch, placeholder, prompt_suggestion) = (
            state.upstream,
            state.blink_epoch,
            state.last_scroll_epoch,
            state.hint(),
            state.prompt_suggestion,
        );
        let rect = crate::caret_blink::caret_rect(bounds, caret_x, scroll_x, &layout, row, window);
        let on = self.caret_blink && should_paint_caret(focused, &selection, true);
        let ink = self.theme.text_primary();
        let caret_sprite = crate::caret_blink::maybe_prepaint_caret(on, rect, ink, window, cx);

        PrepaintState {
            layout,
            scroll_x,
            selection,
            caret_offset,
            caret_row: row,
            upstream,
            blink_epoch,
            last_scroll_epoch,
            placeholder,
            prompt_suggestion,
            caret_sprite,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, primary_sel) = {
            let s = self.input.read(cx);
            (s.focus_handle_clone(), s.primary_selection)
        };
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let focused = focus_handle.is_focused(window);
        let mut caret_sprite = prepaint.caret_sprite.take();
        let layout = &prepaint.layout;
        let scroll_x = prepaint.scroll_x;
        let selection = &prepaint.selection;
        let theme = self.theme;
        let text_style = window.text_style();

        let ghost = window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if !selection.is_empty() && (focused || (!layout.single_line && !primary_sel)) {
                let fill_color = if primary_sel {
                    theme.input_selection().0
                } else {
                    theme.text_selection()
                };
                for rect in layout.range_rects(bounds, scroll_x, selection) {
                    window.paint_quad(fill(rect, fill_color));
                }
            }

            if layout.text.is_empty() && !prepaint.placeholder.text.is_empty() {
                let run = TextRun {
                    len: 0,
                    font: text_style.font(),
                    color: prepaint.placeholder.ink(&theme),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                hint_cycle::paint(
                    &prepaint.placeholder,
                    bounds,
                    prepaint.prompt_suggestion,
                    layout,
                    run,
                    window,
                    cx,
                );
            } else if !layout.text.is_empty() {
                let metrics = crate::caret_blink::caret_font_metrics(layout, window);
                let mut y = bounds.top();
                for (line, shift) in layout
                    .lines
                    .iter()
                    .zip(layout.side.shifts(layout.lines.len()))
                {
                    let origin = point(bounds.left() + shift - scroll_x, y);
                    let _ = line.paint_background(
                        origin,
                        layout.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                    let dy =
                        crate::caret_blink::line_baseline_shift(y, layout, line, metrics, window);
                    let _ = line.paint(
                        point(origin.x, y + dy),
                        layout.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                    y += line.size(layout.line_height).height;
                }
                crate::ref_display::paint_icons(
                    layout, bounds, scroll_x, metrics, &theme, window, cx,
                );
            }

            let g = hg::paint(&self.input, focused, prepaint, bounds, window, cx);
            if should_paint_caret(focused, selection, true) {
                let row = layout.caret_row(prepaint.caret_offset, prepaint.upstream);
                let x = layout.x_for_offset(row, prepaint.caret_offset);
                let rect = crate::caret_blink::caret_rect(bounds, x, scroll_x, layout, row, window);
                crate::caret_blink::paint_caret(
                    caret_sprite.take(),
                    rect,
                    theme.text_primary(),
                    window,
                    cx,
                );
            }
            g
        });

        let scrolled_epoch =
            if focused && !layout.single_line && prepaint.blink_epoch != prepaint.last_scroll_epoch
            {
                let top = bounds.top() + layout.line_height * prepaint.caret_row;
                crate::view::sync_active_editor_scroll(top, top + layout.line_height).map(|moved| {
                    if moved {
                        window.defer(cx, |w, _| w.refresh());
                    }
                    prepaint.blink_epoch
                })
            } else {
                None
            };

        self.input.update(cx, |input, _| {
            input.last_layout = Some(prepaint.layout.clone());
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
            input.history_ghost.set_painted_with_hint(ghost.0, ghost.1);
            input.painted_prompt_suggestion = prepaint.prompt_suggestion && layout.text.is_empty();
            if let Some(ep) = scrolled_epoch {
                input.last_scroll_epoch = ep;
            }
        });
    }
}

#[cfg(test)]
#[path = "input_element_tests.rs"]
pub(crate) mod tests;
