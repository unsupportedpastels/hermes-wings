//! Intrinsic-width markdown table layout and GPUI renderer.
//!
//! Parity target: Hermes Desktop `6ecdb1f` (`markdown-table.tsx:157-209`,
//! `markdown-text.tsx:793-808`, `thread/redesign.css:888-902`).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledText, TextAlign, div,
};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::direction::has_rtl;
use wings_ui::scale::{chat, chat_px, px};

use super::inline_flow::{
    InlineFlow, InlineFlowOpts, InlinePlan, InlinePlanItem, InlineTextRun, plan_inlines,
    render_mixed_row,
};
use super::link_brand::{BRAND_LINK_CHROME_W_PX, brand_icon_for_url};
pub use super::markdown_table_align::{TableAlign, parse_table_alignments, table_alignments_for};
pub(crate) use super::markdown_table_align::{
    is_table_delimiter, parse_for_message, record_alignments,
};
use super::{
    LINK_CHIP_CHROME_W_PX, WidgetCtx, chip_subpixel_label, push_inline_widget,
    split_inline_link_tokens,
};
use crate::hover::ChipBoundsMap;
use crate::markdown::{Inline, notes::note_text};
use crate::model::{ActionHandler, TranscriptState};
use crate::selection::{BlockKind, with_block_kind};
use crate::selection_text::{selectable_plain, selectable_prose};
use crate::user_text::{InlineStyle, aligned_text};

/// Minimum inner table width (`min-w-[18rem]` / `288px`, `markdown-table.tsx:160`).
pub(crate) const TABLE_MIN_WIDTH_PX: f32 = 288.0;
/// Vertical outer margin (`my-2` / `8px` top and bottom, `markdown-table.tsx:157`).
pub(crate) const TABLE_MARGIN_Y_PX: f32 = 8.0;
pub(crate) const TABLE_MARGINS: (f32, f32) = (TABLE_MARGIN_Y_PX, TABLE_MARGIN_Y_PX);
/// Horizontal cell padding (`px-2.5` / `10px`, `markdown-table.tsx:185`, `markdown-text.tsx:801`).
pub(crate) const TABLE_CELL_PAD_X_PX: f32 = 10.0;
/// Vertical cell padding (`py-1.5` / `6px`, `markdown-table.tsx:185`, `markdown-text.tsx:801`).
pub(crate) const TABLE_CELL_PAD_Y_PX: f32 = 6.0;
/// Hairline outer border and horizontal row divider thickness (`1px`).
const TABLE_BORDER_PX: f32 = 1.0;
/// Total header band height including outer top border and first-row divider (`68px @ 2x`).
pub(crate) const TABLE_HEADER_TOTAL_HEIGHT_PX: f32 = 34.0;
/// Header row inner height (`34dp - 2 * 1px = 32px`).
pub(crate) const TABLE_HEADER_ROW_HEIGHT_PX: f32 =
    TABLE_HEADER_TOTAL_HEIGHT_PX - 2.0 * TABLE_BORDER_PX;
/// Header single-line caption line height (`leading-4` / `16px`).
pub(crate) const TABLE_HEADER_LINE_HEIGHT_PX: f32 = 16.0;
/// Maximum inner content height inside a padded header cell (`32 - 2 * 6 = 20px`).
pub(crate) const TABLE_HEADER_CONTENT_MAX_H_PX: f32 =
    TABLE_HEADER_ROW_HEIGHT_PX - 2.0 * TABLE_CELL_PAD_Y_PX;
/// Table body line height (`14px * 1.375 = 19.25px`, `leading-snug`, `markdown-text.tsx:801`).
pub(crate) const TABLE_BODY_LINE_HEIGHT_PX: f32 = 19.25;
/// Table header tint opacity (`bg-muted/35`, `markdown-text.tsx:795`).
pub(crate) const TABLE_HEADER_MUTED_OPACITY: f32 = 0.35;

/// Minimum outer column width (`10 + 8 + 10 = 28px`, keeping single-char `#` compact).
pub(crate) const TABLE_MIN_COL_WIDTH_PX: f32 = 28.0;
/// Uniform fallback column width for degenerate wide tables exceeding [`MAX_MEASURED_COLS`].
pub(crate) const TABLE_UNIFORM_COL_MIN_WIDTH_PX: f32 = 64.0;
/// Maximum inner word/token width contributing to a body cell's `min_content_w`.
const TABLE_MAX_TOKEN_MIN_WIDTH_PX: f32 = 160.0;
/// Safety cap on an unsplittable atomic widget (link token or chip) contributing to `min_content_w`.
const TABLE_MAX_ATOMIC_MIN_WIDTH_PX: f32 = 400.0;
/// Maximum inner header width contributing to a header cell's `min_content_w`.
const TABLE_MAX_HEADER_MIN_WIDTH_PX: f32 = 120.0;
/// Upper clamp on a single column's `max_content_w` so huge cells never starve siblings.
const TABLE_MAX_COL_MAX_WIDTH_PX: f32 = 8192.0;
/// Total `max_content_w` threshold above which free space scales by `(max - min)` excess.
const TABLE_AUTO_GROW_MIN_W_PX: f32 = 480.0;
/// Normalized `flex_grow` sum per column so total `flex_grow` always exceeds `1.0`.
const FLEX_GROW_SCALE_PER_COL: f32 = 100.0;

/// Maximum column count eligible for per-column intrinsic width measurement.
pub(crate) const MAX_MEASURED_COLS: usize = 64;
/// Maximum body row count sampled during intrinsic width measurement.
pub(crate) const MAX_MEASURED_ROWS: usize = 200;
/// Maximum UTF-8 bytes scanned per cell during intrinsic measurement.
const MAX_CELL_SCAN_BYTES: usize = 1024;
/// Maximum inline recursion depth during intrinsic measurement.
const MAX_INLINE_MEASURE_DEPTH: usize = 16;

/// Conservative proportional-sans width scale matching `WingsSans` weight-500 metrics.
const SANS_ADVANCE_SCALE: f32 = 1.12;
/// Weight bump for medium/semibold runs (`weight 600` vs `weight 500`).
const BOLD_ADVANCE_SCALE: f32 = 1.04;
/// Monospace glyph advance ratio (`JetBrains Mono` at `12.6px` -> `~7.8px/char`).
const MONO_ADVANCE_RATIO: f32 = 0.62;
/// Inline code font size (`14px * 0.9 = 12.6px`, `user_text.rs:39`).
const INLINE_CODE_FONT_SIZE_PX: f32 = 12.6;
/// Horizontal padding on one side of an inline-code pill (`user_text.rs:41`).
const INLINE_CODE_PAD_X_PX: f32 = 4.0;
/// Horizontal padding on one side of an inline-math pill (`markdown_render.rs:745`).
const INLINE_MATH_PAD_X_PX: f32 = 3.0;

/// Shared rendering context passed to markdown table builders.
#[derive(Clone, Copy)]
pub(crate) struct TableRenderCtx<'a> {
    pub(crate) state: &'a TranscriptState,
    pub(crate) theme: &'a Theme,
    pub(crate) handler: &'a ActionHandler,
    pub(crate) bounds_sink: Option<&'a ChipBoundsMap>,
}

impl<'a> TableRenderCtx<'a> {
    pub(crate) fn new(
        state: &'a TranscriptState,
        theme: &'a Theme,
        handler: &'a ActionHandler,
        bounds_sink: Option<&'a ChipBoundsMap>,
    ) -> Self {
        Self {
            state,
            theme,
            handler,
            bounds_sink,
        }
    }
}

/// Computed flex track specification for one table column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ColTrack {
    pub(crate) min_w: f32,
    pub(crate) max_w: f32,
    pub(crate) grow: f32,
}

/// Intrinsic or uniform column tracks for a table.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TableTracks {
    Uniform { cols: usize, col_min_w: f32 },
    Intrinsic(Vec<ColTrack>),
}

impl TableTracks {
    /// Returns the number of columns represented by these tracks.
    pub(crate) fn cols(&self) -> usize {
        match self {
            Self::Uniform { cols, .. } => *cols,
            Self::Intrinsic(tracks) => tracks.len(),
        }
    }

    /// Returns the track for column `col`, defaulting to a minimal track if out of range.
    pub(crate) fn get(&self, col: usize) -> ColTrack {
        match self {
            Self::Uniform { col_min_w, .. } => ColTrack {
                min_w: *col_min_w,
                max_w: *col_min_w,
                grow: 1.0,
            },
            Self::Intrinsic(tracks) => tracks.get(col).copied().unwrap_or(ColTrack {
                min_w: TABLE_MIN_COL_WIDTH_PX,
                max_w: TABLE_MIN_COL_WIDTH_PX,
                grow: 1.0,
            }),
        }
    }

    /// Returns the minimum table width in logical pixels (at least [`TABLE_MIN_WIDTH_PX`]).
    pub(crate) fn min_table_width(&self) -> f32 {
        let sum_min = match self {
            Self::Uniform { cols, col_min_w } => (*cols as f32) * *col_min_w,
            Self::Intrinsic(tracks) => tracks.iter().map(|t| t.min_w).sum(),
        };
        if sum_min.is_finite() {
            sum_min.max(TABLE_MIN_WIDTH_PX)
        } else {
            TABLE_MIN_WIDTH_PX
        }
    }

    /// Returns the aggregate `(min_w, grow)` covering ragged trailing columns `start..cols`.
    pub(crate) fn trailing_filler(&self, start: usize) -> (f32, f32) {
        let missing = self.cols().saturating_sub(start);
        if missing == 0 {
            return (0.0, 0.0);
        }
        match self {
            Self::Uniform { col_min_w, .. } => ((missing as f32) * *col_min_w, missing as f32),
            Self::Intrinsic(tracks) => (
                tracks[start..].iter().map(|t| t.min_w).sum(),
                tracks[start..].iter().map(|t| t.grow).sum(),
            ),
        }
    }
}

fn estimate_char_width(ch: char, font_size: f32, bold: bool, mono: bool) -> f32 {
    if crate::markdown_render::markdown_table_resize::is_wide_glyph(ch) {
        return font_size;
    }
    if mono {
        return font_size * MONO_ADVANCE_RATIO;
    }
    let ratio = match ch {
        ' ' | 'i' | 'l' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 0.28,
        'j' | 'r' | 'f' | 't' | 'I' | '(' | ')' | '[' | ']' | '{' | '}' | '/' | '\\' | '-' => 0.38,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.86,
        'G' | 'O' | 'Q' => 0.72,
        'A'..='Z' | '&' => 0.68,
        '#' => 0.66,
        _ => 0.54,
    };
    let weight = if bold { BOLD_ADVANCE_SCALE } else { 1.0 };
    font_size * ratio * SANS_ADVANCE_SCALE * weight
}

#[derive(Default)]
struct CellMeasure {
    cur_line: f32,
    max_line: f32,
    cur_word: f32,
    max_word: f32,
    max_atomic: f32,
    scanned: usize,
}

impl CellMeasure {
    fn flush_word(&mut self) {
        self.max_word = self.max_word.max(self.cur_word);
        self.cur_word = 0.0;
    }

    fn flush_line(&mut self) {
        self.flush_word();
        self.max_line = self.max_line.max(self.cur_line);
        self.cur_line = 0.0;
    }

    fn push_text(&mut self, text: &str, font_size: f32, bold: bool, mono: bool, split_punct: bool) {
        let mut iter = text.chars();
        for ch in iter.by_ref() {
            if self.scanned >= MAX_CELL_SCAN_BYTES {
                break;
            }
            self.scanned += ch.len_utf8();
            if ch == '\n' {
                self.flush_line();
                continue;
            }
            if ch == '\r' {
                continue;
            }
            let w = estimate_char_width(ch, font_size, bold, mono);
            if ch.is_whitespace() && ch != '\u{00a0}' {
                self.flush_word();
                self.cur_line += w;
                continue;
            }
            self.cur_word += w;
            self.cur_line += w;
            if split_punct && matches!(ch, '-' | '/') {
                self.flush_word();
            }
        }
        let rem = iter.as_str().len();
        if rem > 0 {
            let avg = estimate_char_width('n', font_size, bold, mono);
            self.cur_line = (self.cur_line + (rem as f32) * avg).min(TABLE_MAX_COL_MAX_WIDTH_PX);
        }
    }

    fn push_chip(&mut self, label: &str, font_size: f32, bold: bool, chrome_w: f32) {
        self.flush_word();
        let w = chrome_w
            + label
                .chars()
                .take(MAX_CELL_SCAN_BYTES)
                .map(|c| estimate_char_width(c, font_size, bold, false))
                .sum::<f32>();
        self.max_word = self.max_word.max(w);
        self.max_atomic = self.max_atomic.max(w);
        self.cur_line = (self.cur_line + w).min(TABLE_MAX_COL_MAX_WIDTH_PX);
    }

    fn push_link(&mut self, shown: &str, font_size: f32, bold: bool, has_brand: bool) {
        self.flush_word();
        let mut pending_brand = has_brand;
        let avg = estimate_char_width('n', font_size, bold, false);
        for part in split_inline_link_tokens(shown) {
            if self.scanned >= MAX_CELL_SCAN_BYTES {
                self.cur_line =
                    (self.cur_line + (part.len() as f32) * avg).min(TABLE_MAX_COL_MAX_WIDTH_PX);
                continue;
            }
            let mut w = if pending_brand && !part.trim().is_empty() {
                pending_brand = false;
                BRAND_LINK_CHROME_W_PX
            } else {
                0.0
            };
            let mut iter = part.chars();
            for ch in iter.by_ref() {
                if self.scanned >= MAX_CELL_SCAN_BYTES {
                    break;
                }
                self.scanned += ch.len_utf8();
                if !matches!(ch, '\n' | '\r') {
                    w += estimate_char_width(ch, font_size, bold, false);
                }
            }
            let rem = iter.as_str().len();
            if rem > 0 {
                w = (w + (rem as f32) * avg).min(TABLE_MAX_COL_MAX_WIDTH_PX);
            }
            self.max_word = self.max_word.max(w);
            self.max_atomic = self.max_atomic.max(w);
            self.cur_line = (self.cur_line + w).min(TABLE_MAX_COL_MAX_WIDTH_PX);
        }
    }

    fn push_padded(
        &mut self,
        text: &str,
        font_size: f32,
        bold: bool,
        mono: bool,
        split_punct: bool,
        pad_x: f32,
    ) {
        self.cur_word += pad_x;
        self.cur_line += pad_x;
        self.push_text(text, font_size, bold, mono, split_punct);
        self.cur_word += pad_x;
        self.cur_line += pad_x;
    }

    fn visit(&mut self, inlines: &[Inline], font_size: f32, bold: bool, depth: usize) {
        if depth >= MAX_INLINE_MEASURE_DEPTH {
            return;
        }
        for inline in inlines {
            match inline {
                Inline::Text(t) => self.push_text(t, font_size, bold, false, false),
                Inline::Bold(xs) => self.visit(xs, font_size, true, depth + 1),
                Inline::Italic(xs) | Inline::Strikethrough(xs) => {
                    self.visit(xs, font_size, bold, depth + 1);
                }
                Inline::Code(code) => self.push_padded(
                    code,
                    chat(INLINE_CODE_FONT_SIZE_PX),
                    bold,
                    true,
                    true,
                    INLINE_CODE_PAD_X_PX,
                ),
                Inline::Math(expr) => {
                    self.push_padded(expr, font_size, bold, false, false, INLINE_MATH_PAD_X_PX);
                }
                Inline::FootnoteRef(id) => {
                    self.push_text(&note_text(id), font_size, bold, false, false);
                }
                Inline::Image { alt, .. } if alt.is_empty() => {
                    self.push_chip("", font_size, false, 24.0);
                }
                Inline::Image { alt, .. } | Inline::Mention { text: alt, .. } => {
                    self.push_text(alt, font_size, bold, false, false)
                }
                Inline::Link { label, url } => {
                    if let Some(chip) = chip_subpixel_label(inline) {
                        self.push_chip(&chip, font_size, bold, LINK_CHIP_CHROME_W_PX + 8.0);
                    } else {
                        let shown = if label.is_empty() { url } else { label };
                        let has_brand = brand_icon_for_url(url).is_some();
                        self.push_link(shown, font_size, bold, has_brand);
                    }
                }
                Inline::GitHubPr { .. } | Inline::LinearIssue { .. } => {
                    if let Some(chip) = chip_subpixel_label(inline) {
                        self.push_chip(&chip, font_size, bold, LINK_CHIP_CHROME_W_PX + 8.0);
                    }
                }
            }
        }
    }

    fn finish(mut self, is_header: bool) -> (f32, f32) {
        self.flush_line();
        let min_word = self.max_word.min(TABLE_MAX_TOKEN_MIN_WIDTH_PX);
        let max_line = self.max_line.min(TABLE_MAX_COL_MAX_WIDTH_PX);
        let min_w = if is_header {
            max_line.min(TABLE_MAX_HEADER_MIN_WIDTH_PX).max(min_word)
        } else {
            min_word.max(self.max_atomic.min(TABLE_MAX_ATOMIC_MIN_WIDTH_PX))
        };
        (min_w, max_line)
    }
}

/// Estimates `(min_content_w, max_content_w)` of inner cell content (excluding cell padding).
pub(crate) fn measure_cell_inlines(inlines: &[Inline], is_header: bool) -> (f32, f32) {
    let (fs, bold) = if is_header {
        (font_size::PORTAL_TYPE_META_SIZE, true)
    } else {
        (font_size::PORTAL_TYPE_BODY_SIZE, false)
    };
    let mut m = CellMeasure::default();
    m.visit(inlines, chat(fs), bold, 0);
    m.finish(is_header)
}

/// Computes content-aware column tracks with an `O(1)` fallback for huge tables.
pub(crate) fn compute_table_tracks(
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
) -> TableTracks {
    let cols = headers.len().max(1);
    if cols > MAX_MEASURED_COLS {
        return TableTracks::Uniform {
            cols,
            col_min_w: TABLE_UNIFORM_COL_MIN_WIDTH_PX,
        };
    }
    let pad = 2.0 * TABLE_CELL_PAD_X_PX;
    let mut mins = vec![0.0f32; cols];
    let mut maxs = vec![0.0f32; cols];
    for (c, cell) in headers.iter().take(cols).enumerate() {
        let (mn, mx) = measure_cell_inlines(cell, true);
        mins[c] = mins[c].max(mn);
        maxs[c] = maxs[c].max(mx);
    }
    for row in rows.iter().take(MAX_MEASURED_ROWS) {
        for (c, cell) in row.iter().take(cols).enumerate() {
            let (mn, mx) = measure_cell_inlines(cell, false);
            mins[c] = mins[c].max(mn);
            maxs[c] = maxs[c].max(mx);
        }
    }
    let (mut sum_excess, mut sum_max) = (0.0f32, 0.0f32);
    let mut tracks = Vec::with_capacity(cols);
    for c in 0..cols {
        let min_w = (mins[c] + pad).ceil().max(TABLE_MIN_COL_WIDTH_PX);
        let max_w = (maxs[c] + pad)
            .ceil()
            .max(min_w)
            .min(TABLE_MAX_COL_MAX_WIDTH_PX);
        sum_excess += (max_w - min_w).max(0.0);
        sum_max += max_w;
        tracks.push(ColTrack {
            min_w,
            max_w,
            grow: 0.0,
        });
    }
    let use_excess = sum_excess > 0.0 && sum_max > TABLE_AUTO_GROW_MIN_W_PX;
    let raw_sum = if use_excess {
        sum_excess
    } else if sum_max > 0.0 {
        sum_max
    } else {
        cols as f32
    };
    let target_sum = (cols as f32) * FLEX_GROW_SCALE_PER_COL;
    for t in &mut tracks {
        let w = if use_excess {
            (t.max_w - t.min_w).max(0.0)
        } else if sum_max > 0.0 {
            t.max_w
        } else {
            1.0
        };
        t.grow = (w / raw_sum) * target_sum;
    }
    TableTracks::Intrinsic(tracks)
}

fn table_text_align(align: TableAlign) -> TextAlign {
    match align {
        TableAlign::None | TableAlign::Left => TextAlign::Left,
        TableAlign::Center => TextAlign::Center,
        TableAlign::Right => TextAlign::Right,
    }
}

fn apply_alignment(el: Div, align: TableAlign) -> Div {
    match align {
        TableAlign::None | TableAlign::Left => el.text_left().justify_start(),
        TableAlign::Center => el.text_center().justify_center(),
        TableAlign::Right => el.text_right().justify_end(),
    }
}

fn render_cell_inlines(
    content: &[Inline],
    cell_id: &str,
    align: TableAlign,
    single_line_ellipsis: bool,
    ctx: TableRenderCtx<'_>,
) -> Div {
    let wctx = WidgetCtx {
        state: ctx.state,
        theme: ctx.theme,
        handler: ctx.handler,
        bounds_sink: ctx.bounds_sink,
    };
    let opts = InlineFlowOpts {
        text_align: table_text_align(align),
        single_line_ellipsis,
    };
    // Keep a zero-height selection slot for an explicitly empty cell. Without
    // it the text on either side copies into neighboring columns.
    if content.is_empty() {
        return div().w_full().h_0().child(selectable_plain(""));
    }
    render_planned_inlines_with(content, cell_id, wctx, opts)
}

/// Wraps a table cell's builder in its `BlockKind::TableCell` transcript selection scope.
pub(crate) fn with_table_cell_kind<R>(row: usize, col: usize, f: impl FnOnce() -> R) -> R {
    with_block_kind(BlockKind::TableCell { row, col }, f)
}

/// Builds the single-line, ellipsis-truncating label wrapper used inside `<th>` cells.
pub(crate) fn build_header_label(
    content: &[Inline],
    cell_id: &str,
    align: TableAlign,
    ctx: TableRenderCtx<'_>,
) -> Div {
    render_cell_inlines(content, cell_id, align, true, ctx)
        .truncate()
        .max_h(px(super::header_row_height(TABLE_HEADER_CONTENT_MAX_H_PX)))
}

/// Builds one header (`is_header = true`) or body (`is_header = false`) table cell.
pub(crate) fn render_table_cell(
    cell_id: &str,
    content: &[Inline],
    track: ColTrack,
    align: TableAlign,
    is_header: bool,
    ctx: TableRenderCtx<'_>,
) -> Div {
    let mut cell = div()
        .flex()
        .flex_basis(px(track.min_w))
        .flex_grow(track.grow)
        .flex_shrink_0()
        .min_w(px(track.min_w))
        .overflow_hidden()
        .px(px(TABLE_CELL_PAD_X_PX))
        .py(px(TABLE_CELL_PAD_Y_PX));
    let inner = if is_header {
        cell = cell.items_center().h_full();
        build_header_label(content, cell_id, align, ctx)
    } else {
        cell = cell.items_start();
        render_cell_inlines(content, cell_id, align, false, ctx)
    };
    apply_alignment(cell, align).child(inner)
}

/// Builds the styled table header row (`items_center`, `32px` inner / `34dp` total height).
pub(crate) fn build_header_row(
    id_prefix: &str,
    headers: &[Vec<Inline>],
    tracks: &TableTracks,
    alignments: &[TableAlign],
    ctx: TableRenderCtx<'_>,
) -> Div {
    let header_bg = ctx
        .theme
        .token_color("color-muted", colors::COLOR_MUTED)
        .opacity(TABLE_HEADER_MUTED_OPACITY);
    let mut row = div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .h(px(super::header_row_height(TABLE_HEADER_ROW_HEIGHT_PX)))
        .bg(header_bg)
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(TABLE_HEADER_LINE_HEIGHT_PX))
        .text_color(ctx.theme.text_secondary())
        .font_weight(Theme::weight_medium());
    for (c, content) in headers.iter().enumerate() {
        let track = tracks.get(c);
        let align = alignments.get(c).copied().unwrap_or(TableAlign::None);
        row = row.child(with_table_cell_kind(0, c, || {
            render_table_cell(
                &format!("{id_prefix}-th{c}"),
                content,
                track,
                align,
                true,
                ctx,
            )
        }));
    }
    row
}

/// Builds the trailing filler element matching missing ragged-row columns `start..cols`.
pub(crate) fn build_ragged_filler(min_w: f32, grow: f32) -> Div {
    div()
        .flex_basis(px(min_w))
        .flex_grow(grow)
        .flex_shrink_0()
        .min_w(px(min_w))
        .py(px(TABLE_CELL_PAD_Y_PX))
}

/// Builds one horizontally divided body row with ragged trailing filler if `row.len() < cols`.
pub(crate) fn build_body_row(
    id_prefix: &str,
    row_idx: usize,
    row: &[Vec<Inline>],
    tracks: &TableTracks,
    alignments: &[TableAlign],
    ctx: TableRenderCtx<'_>,
) -> Div {
    let cols = tracks.cols();
    let mut tr = div()
        .flex()
        .w_full()
        .min_w_0()
        // Only the header is set off by a line (`redesign.css`).
        .when(row_idx == 0, |el| {
            el.border_t_1().border_color(ctx.theme.border_hairline())
        })
        .text_size(chat_px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(chat_px(TABLE_BODY_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular());
    for (c, content) in row.iter().take(cols).enumerate() {
        let track = tracks.get(c);
        let align = alignments.get(c).copied().unwrap_or(TableAlign::None);
        tr = tr.child(with_table_cell_kind(row_idx + 1, c, || {
            render_table_cell(
                &format!("{id_prefix}-td{row_idx}-{c}"),
                content,
                track,
                align,
                false,
                ctx,
            )
        }));
    }
    let (filler_min, filler_grow) = tracks.trailing_filler(row.len());
    if filler_min > 0.0 || filler_grow > 0.0 {
        tr = tr.child(build_ragged_filler(filler_min, filler_grow));
    }
    tr
}

/// Builds the inner `<table>` flex-column box with minimum width `>= 288px`.
pub(crate) fn build_table_inner(
    id_prefix: &str,
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    alignments: &[TableAlign],
    ctx: TableRenderCtx<'_>,
) -> Div {
    let tracks = compute_table_tracks(headers, rows);
    let mut table = div()
        .flex()
        .flex_col()
        .flex_1()
        .flex_shrink_0()
        .min_w(px(tracks.min_table_width()))
        .child(build_header_row(
            id_prefix, headers, &tracks, alignments, ctx,
        ));
    for (r, row) in rows.iter().enumerate() {
        table = table.child(build_body_row(id_prefix, r, row, &tracks, alignments, ctx));
    }
    table
}

/// Builds the horizontal scroll wrapper (`overflow_x_scroll` + `restrict_scroll_to_axis`).
pub(crate) fn build_table_scroll_wrapper(id_prefix: &str, table: Div) -> Stateful<Div> {
    let scroll_id = ElementId::Name(SharedString::from(format!("{id_prefix}-table-scroll")));
    // Row-flex + `items_start` over a `flex_shrink_0` table keeps overflowing width visible
    // to GPUI 0.3.0's `scroll_max`, while `flex_1` lets narrower tables fill 100% width.
    crate::find::marks::track_sub_scroll(
        id_prefix,
        div()
            .id(scroll_id)
            .flex()
            .items_start()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(table),
    )
}

/// Renders a markdown table using any recorded sibling GFM column alignments.
pub(crate) fn render_table(
    id_prefix: &str,
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    ctx: TableRenderCtx<'_>,
) -> Div {
    let alignments = table_alignments_for(headers, rows);
    render_table_with_alignments(id_prefix, headers, rows, &alignments, ctx)
}

/// Renders a markdown table with explicit column alignments.
pub(crate) fn render_table_with_alignments(
    id_prefix: &str,
    headers: &[Vec<Inline>],
    rows: &[Vec<Vec<Inline>>],
    alignments: &[TableAlign],
    ctx: TableRenderCtx<'_>,
) -> Div {
    let inner = build_table_inner(id_prefix, headers, rows, alignments, ctx);
    let scroller = build_table_scroll_wrapper(id_prefix, inner);
    div()
        .w_full()
        .min_w_0()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(ctx.theme.border_hairline())
        .overflow_hidden()
        .child(scroller)
}

/// Renders flattened markdown inlines as plain text, single `StyledText`, or [`InlineFlow`].
pub(crate) fn render_planned_inlines(
    inlines: &[Inline],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    let ctx = WidgetCtx {
        state,
        theme,
        handler,
        bounds_sink,
    };
    render_planned_inlines_with(inlines, id_prefix, ctx, InlineFlowOpts::default())
}

/// Renders flattened markdown inlines with optional alignment and single-line ellipsis truncation.
pub(crate) fn render_planned_inlines_with(
    inlines: &[Inline],
    id_prefix: &str,
    ctx: WidgetCtx<'_>,
    opts: InlineFlowOpts,
) -> Div {
    // Text with right-to-left letters is broken and aligned by the flow, not by GPUI's wrapping.
    let plan = match plan_inlines(inlines, id_prefix) {
        InlinePlan::Plain(text) if has_rtl(&text) => {
            let mut run = InlineTextRun::default();
            run.push(&text, InlineStyle::default());
            InlinePlan::Mixed(vec![InlinePlanItem::Text(run)])
        }
        InlinePlan::Styled(run) if has_rtl(&run.text) => {
            InlinePlan::Mixed(vec![InlinePlanItem::Text(run)])
        }
        plan => plan,
    };
    match plan {
        InlinePlan::Empty => div().w_full().min_w_0(),
        InlinePlan::Plain(text) => aligned_text(&text).child(selectable_plain(text)),
        InlinePlan::Styled(run) => {
            let highlights = run.to_highlights();
            let raw = SharedString::from(run.text);
            let styled = StyledText::new(raw.clone()).with_highlights(highlights);
            aligned_text(&raw).child(selectable_prose(styled, raw))
        }
        InlinePlan::Mixed(items) => {
            let mut flow = InlineFlow::new()
                .with_fill_width(true)
                .with_text_align(opts.text_align)
                .with_single_line_ellipsis(opts.single_line_ellipsis)
                .with_active_selection();
            for item in items {
                match item {
                    InlinePlanItem::Text(run) => flow.push_text(run),
                    InlinePlanItem::Widget { node, id, style } => {
                        push_inline_widget(&mut flow, node, &id, style, ctx);
                    }
                }
            }
            render_mixed_row(flow)
        }
    }
}

#[cfg(test)]
#[path = "markdown_table_tests.rs"]
mod tests;
