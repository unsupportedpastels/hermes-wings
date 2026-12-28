//! Nested markdown list parsing, bullet-disc markers, and GPUI list rendering.
//!
//! Geometry and spacing match Hermes Desktop `6ecdb1f`
//! `components/assistant-ui/thread/redesign.css:797-816`:
//! - `ul, ol`: `margin-block: 0.25rem` (`4px`), `padding-inline-start: 1.125rem` (`18px`)
//! - `li`: `margin-block: 0.125rem` (`2px`), `padding-inline-start: 0.125rem` (`2px`)
//! - `li::marker`: `color: var(--ui-text-secondary)`, `font-size: 0.85em` (`11.9px` at `14px` body)
//! - Nested unordered levels keep filled discs (`4.5px` logical = `9x9` px at 2x, centered at
//!   `8.0px` inside the `18px` gutter), never hollow circles.

use std::borrow::Cow;
use wings_ui::direction::{self, TextDirection};
use wings_ui::scale::{chat_px, px};

use gpui::{Div, ParentElement, SharedString, Styled, div, prelude::FluentBuilder};
use wings_ui::Theme;
use wings_ui::icon::dot;

use super::{Block, Inline, ext};
use crate::markdown_render::{
    BODY_LINE_HEIGHT_PX, BlockRenderCtx, PARAGRAPH_GAP_PX, block_vertical_margins,
    is_empty_code_block, render_block, render_inlines, render_sibling_block,
};

#[path = "markdown_list_numbers.rs"]
mod numbers;

pub use numbers::ordered_list_numbers;
pub(crate) use numbers::parse_for_message;

/// Maximum recursive list nesting depth before deeper descendants flatten to a paragraph.
pub(crate) const MAX_LIST_DEPTH: usize = 8;
/// Horizontal width of the list marker gutter (`1.125rem` / `18px`, `redesign.css:802`).
pub(crate) const LIST_MARKER_GUTTER_PX: f32 = 18.0;
/// Start inset between the marker gutter and item body (`0.125rem` / `2px`, `redesign.css:807`).
pub(crate) const LIST_ITEM_INSET_PX: f32 = 2.0;
/// Room after a list number, which with the item's own inset makes the space a browser puts there.
pub(crate) const LIST_NUMBER_GAP_PX: f32 = 2.0;
/// Vertical gap between sibling list items (`0.125rem` / `2px`, `redesign.css:806`).
pub(crate) const LIST_ITEM_GAP_PX: f32 = 2.0;
/// Ordered marker text size (`14px * 0.85 = 11.9px`, `redesign.css:815`).
pub(crate) const LIST_MARKER_FONT_SIZE_PX: f32 = 11.9;
/// Filled unordered bullet disc diameter (`4.5px` logical = `9x9` px at 2x scale).
pub(crate) const BULLET_DOT_SIZE_PX: f32 = 4.5;
/// Left padding centering the `4.5px` disc at `8.0px` inside the `18px` gutter (`8.0 - 2.25`).
pub(crate) const BULLET_DOT_OFFSET_X_PX: f32 = 8.0 - BULLET_DOT_SIZE_PX * 0.5;
/// Standard CommonMark tab stop width used when measuring list indentation columns.
const TAB_STOP: usize = 4;

/// Single item inside a bullet or ordered markdown list, retaining nested child blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub inlines: Vec<Inline>,
    pub children: Vec<Block>,
}

impl ListItem {
    /// Creates a leaf list item with inline content and no nested child blocks.
    pub fn inline(inlines: Vec<Inline>) -> Self {
        Self {
            inlines,
            children: Vec::new(),
        }
    }
    /// Turns the item into one of a list with blank lines between its items, whose text is a
    /// paragraph with the distance of one.
    fn loosen(&mut self) {
        if !self.inlines.is_empty() {
            let lead = Block::Paragraph(std::mem::take(&mut self.inlines));
            self.children.insert(0, lead);
        }
    }
    /// The text beside the marker, what follows below it, and whether the text is a paragraph.
    pub(crate) fn lead(&self) -> (&[Inline], &[Block], bool) {
        match self.children.split_first() {
            Some((Block::Paragraph(lead), rest)) if self.inlines.is_empty() => (lead, rest, true),
            _ => (&self.inlines, &self.children, false),
        }
    }
}

fn leading_indent_cols(line: &str) -> usize {
    let mut col = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => col += 1,
            b'\t' => col += TAB_STOP - (col % TAB_STOP),
            _ => break,
        }
    }
    col
}

fn strip_indent_cols(line: &str, target: usize) -> Cow<'_, str> {
    let (mut col, mut idx) = (0usize, 0usize);
    let bytes = line.as_bytes();
    while idx < bytes.len() && col < target {
        match bytes[idx] {
            b' ' => {
                col += 1;
                idx += 1;
            }
            b'\t' => {
                let next = col + (TAB_STOP - (col % TAB_STOP));
                idx += 1;
                if next > target {
                    let mut out = " ".repeat(next - target);
                    out.push_str(&line[idx..]);
                    return Cow::Owned(out);
                }
                col = next;
            }
            _ => break,
        }
    }
    Cow::Borrowed(&line[idx..])
}

fn after_marker(line: &str, marker_end: usize) -> Option<(usize, &str)> {
    let rest = &line[marker_end..];
    let first = *rest.as_bytes().first()?;
    if !matches!(first, b' ' | b'\t') {
        return None;
    }
    let (mut col, mut idx) = (marker_end, 0usize);
    let bytes = rest.as_bytes();
    while idx < bytes.len() {
        match bytes[idx] {
            b' ' => col += 1,
            b'\t' => col += TAB_STOP - (col % TAB_STOP),
            _ => break,
        }
        idx += 1;
    }
    let body = rest[idx..].trim_end();
    // CommonMark §5.2: blank item or >=5 columns of padding keeps content_col at marker_end + 1.
    let content_col = if body.is_empty() || col - marker_end > 4 {
        marker_end + 1
    } else {
        col
    };
    Some((content_col, body))
}

/// Parses an unordered list marker (`-`, `*`, `+` with 0..=3 leading spaces), returning
/// `(content_column, trimmed_first_line_text)`.
pub(super) fn parse_bullet_marker(line: &str) -> Option<(usize, &str)> {
    let trimmed = super::strip_indent3(line)?;
    let marker_col = line.len() - trimmed.len();
    matches!(trimmed.as_bytes().first(), Some(b'-' | b'*' | b'+'))
        .then(|| after_marker(line, marker_col + 1))
        .flatten()
}

/// Parses an ordered list marker (`1.` or `1)` with 0..=3 leading spaces), returning
/// `(start_number, content_column, trimmed_first_line_text)`.
pub(super) fn parse_ordered_marker(line: &str) -> Option<(usize, usize, &str)> {
    let trimmed = super::strip_indent3(line)?;
    let marker_col = line.len() - trimmed.len();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let rest = (1..=9).contains(&digits).then_some(&trimmed[digits..])?;
    if !matches!(rest.as_bytes().first(), Some(b'.' | b')')) {
        return None;
    }
    let start = trimmed[..digits].parse().ok()?;
    let (content_col, text) = after_marker(line, marker_col + digits + 1)?;
    Some((start, content_col, text))
}

fn starts_child_block(deindented: &str, next_raw: Option<&str>, content_col: usize) -> bool {
    let next_deindented = next_raw.and_then(|next| {
        (!next.trim().is_empty() && leading_indent_cols(next) >= content_col)
            .then(|| strip_indent_cols(next, content_col))
    });
    match next_deindented {
        Some(ref next) => super::starts_block(&[deindented, next.as_ref()], 0),
        None => super::starts_block(&[deindented], 0),
    }
}

fn parse_child_lines(
    child_lines: &[Cow<'_, str>],
    bq_depth: usize,
    list_depth: usize,
) -> Vec<Block> {
    if child_lines.is_empty() {
        return Vec::new();
    }
    if list_depth < MAX_LIST_DEPTH {
        let refs: Vec<&str> = child_lines.iter().map(Cow::as_ref).collect();
        return super::parse_lines_depth(&refs, bq_depth, list_depth + 1);
    }
    let joined: Vec<&str> = child_lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    if joined.is_empty() {
        Vec::new()
    } else {
        vec![Block::Paragraph(super::parse_inlines(&joined.join("\n")))]
    }
}

/// The character that tells lists of one kind apart: `-`, `*` or `+`, and `.` or `)`.
fn marker_sign(line: &str) -> Option<char> {
    let mut chars = line.trim_start().chars();
    chars.find(|c| !c.is_ascii_digit())
}

/// Collects contiguous bullet or ordered list items, grouping lines indented to or past each
/// item's content column into recursively parsed nested child blocks.
pub(super) fn collect_list_items(
    lines: &[&str],
    i: &mut usize,
    ordered: bool,
    bq_depth: usize,
    list_depth: usize,
) -> Vec<ListItem> {
    let mut items = Vec::new();
    let mut written = Vec::new();
    let mut loose = false;
    let mut sign = None;
    while *i < lines.len() {
        let next = (*i..lines.len()).find(|at| !lines[*at].trim().is_empty());
        let Some(at) = next.filter(|at| *at == *i || !items.is_empty()) else {
            break;
        };
        let line = lines[at];
        if at > *i {
            // Blank lines end a list only if no item of the same kind follows.
            let is_item = if ordered {
                parse_ordered_marker(line).is_some()
            } else {
                parse_bullet_marker(line).is_some() && !super::is_rule(line)
            };
            if !is_item || marker_sign(line) != sign {
                break;
            }
            loose = true;
            *i = at;
        }
        sign = marker_sign(line);
        if !ordered && super::is_rule(line) {
            break;
        }
        let parsed = if ordered {
            parse_ordered_marker(line).map(|(num, col, text)| {
                written.push(num);
                (col, text)
            })
        } else {
            parse_bullet_marker(line)
        };
        let Some((content_col, first)) = parsed else {
            break;
        };
        let mut buf = first.trim().to_owned();
        *i += 1;

        let mut child_lines: Vec<Cow<'_, str>> = Vec::new();
        while *i < lines.len() {
            let cur = lines[*i];
            if cur.trim().is_empty() {
                break;
            }
            let col = leading_indent_cols(cur);
            if col >= content_col {
                let deindented = strip_indent_cols(cur, content_col);
                if starts_child_block(&deindented, lines.get(*i + 1).copied(), content_col) {
                    child_lines.push(deindented);
                    *i += 1;
                    break;
                }
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(deindented.trim());
                *i += 1;
            } else if cur.starts_with("  ") && !super::starts_block(lines, *i) {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(cur.trim());
                *i += 1;
            } else if !buf.is_empty() && super::starts_table(lines, *i) {
                // remark-gfm does not let an unindented table interrupt a list item without a blank line.
                while *i < lines.len()
                    && lines[*i].contains('|')
                    && !super::starts_non_table_block(lines, *i)
                {
                    buf.push('\n');
                    buf.push_str(lines[*i].trim());
                    *i += 1;
                }
                break;
            } else {
                break;
            }
        }

        while *i < lines.len() {
            let cur = lines[*i];
            if cur.trim().is_empty() {
                let mut look = *i + 1;
                while look < lines.len() && lines[look].trim().is_empty() {
                    look += 1;
                }
                let continues = lines
                    .get(look)
                    .is_some_and(|next| leading_indent_cols(next) >= content_col);
                if !continues {
                    break;
                }
                while *i < look {
                    child_lines.push(Cow::Borrowed(""));
                    *i += 1;
                }
                continue;
            }
            if leading_indent_cols(cur) < content_col {
                break;
            }
            child_lines.push(strip_indent_cols(cur, content_col));
            *i += 1;
        }

        let inlines = if buf.is_empty() {
            Vec::new()
        } else {
            super::parse_inlines(&buf)
        };
        loose |= !buf.is_empty() && child_lines.first().is_some_and(|line| line.is_empty());
        let children = parse_child_lines(&child_lines, bq_depth, list_depth);
        items.push(ListItem { inlines, children });
    }
    if loose {
        items.iter_mut().for_each(ListItem::loosen);
    }
    if ordered && let Some(&start) = written.first() {
        numbers::record_written_numbers(start, &items, &written);
    }
    items
}

/// Returns the effective trailing block margin after collapsing through nested trailing lists.
pub(crate) fn effective_trailing_margin(block: &Block) -> f32 {
    let base = block_vertical_margins(block).1;
    match block {
        Block::BulletList(items) | Block::OrderedList { items, .. } => items
            .last()
            .and_then(|item| {
                item.children
                    .iter()
                    .rev()
                    .find(|child| !is_empty_code_block(child))
                    .map(effective_trailing_margin)
            })
            .map_or(base, |inner| base.max(inner)),
        _ => base,
    }
}

/// Builds the filled unordered bullet disc (`4.5px` diameter, secondary ink, no border).
pub(crate) fn build_bullet_dot(theme: &Theme) -> Div {
    dot(BULLET_DOT_SIZE_PX, theme.text_secondary())
}

pub(crate) fn build_marker(ordered_number: Option<usize>, theme: &Theme) -> Div {
    if let Some(number) = ordered_number {
        return div()
            .flex()
            .flex_none()
            .justify_end()
            .min_w(px(LIST_MARKER_GUTTER_PX))
            .pr(px(LIST_NUMBER_GAP_PX))
            .text_size(chat_px(LIST_MARKER_FONT_SIZE_PX))
            // What browsers use for list numbers.
            .font_features(crate::wait_status::tabular_nums())
            .text_color(theme.text_secondary())
            .child(SharedString::from(format!("{number}.")));
    }
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_start()
        .pl(px(BULLET_DOT_OFFSET_X_PX))
        .w(px(LIST_MARKER_GUTTER_PX))
        .min_w(px(LIST_MARKER_GUTTER_PX))
        .h(chat_px(BODY_LINE_HEIGHT_PX))
        .child(build_bullet_dot(theme))
}

/// Builds the `18px` marker gutter for an ordered (`1.`) or unordered (filled disc) list item.
#[cfg(test)]
pub(crate) fn build_list_marker(ordered_start: Option<usize>, idx: usize, theme: &Theme) -> Div {
    build_marker(ordered_start.map(|s| s.saturating_add(idx)), theme)
}

/// Renders a list item's nested child blocks with CSS-collapsed vertical margins, returning the
/// container and its collapsed trailing margin (`None` when all children are suppressed).
pub(crate) fn render_list_item_children(
    children: &[Block],
    item_id: &str,
    has_lead: bool,
    ctx: &mut BlockRenderCtx<'_>,
) -> Option<(Div, f32)> {
    let mut col = div().flex().flex_col().w_full().min_w_0();
    let mut prev: Option<&Block> = None;
    let mut first_mt = 0.0f32;
    for (idx, block) in children.iter().enumerate() {
        if is_empty_code_block(block) {
            ctx.code_index += 1;
            continue;
        }
        let key = format!("{item_id}-c{idx}");
        let child = match prev {
            None => {
                if has_lead {
                    first_mt = block_vertical_margins(block).0;
                }
                render_block(block, &key, ctx)
            }
            Some(_) => render_sibling_block(block, prev, &key, ctx),
        };
        col = col.child(child);
        prev = Some(block);
    }
    let last = prev?;
    let trailing = effective_trailing_margin(last);
    Some((col.when(first_mt > 0.0, |el| el.mt(px(first_mt))), trailing))
}

/// Renders one ordered, unordered, or task-list row with nested children inside its flexible
/// body column so each nesting level indents by `20px` (`18px` gutter + `2px` start inset).
#[cfg(test)]
pub(crate) fn render_list_item(
    item_id: &str,
    ordered_start: Option<usize>,
    idx: usize,
    item: &ListItem,
    has_next_sibling: bool,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let number = ordered_start.map(|s| s.saturating_add(idx));
    render_list_item_numbered(item_id, number, item, has_next_sibling, ctx)
}

fn render_list_item_numbered(
    item_id: &str,
    ordered_number: Option<usize>,
    item: &ListItem,
    has_next_sibling: bool,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let (text, below, loose) = item.lead();
    let task = ordered_number
        .is_none()
        .then(|| ext::split_task_item(text))
        .flatten();
    // A task keeps its bullet; the box stands before its text.
    let marker = build_marker(ordered_number, ctx.theme);
    let (check, lead_inlines) = match &task {
        Some((checked, rest)) => {
            let check = ext::build_task_checkbox(*checked, ctx.theme);
            (Some(check), rest.as_slice())
        }
        None => (None, text),
    };
    let has_lead = !lead_inlines.is_empty();
    let lead = has_lead.then(|| {
        render_inlines(
            lead_inlines,
            item_id,
            ctx.state,
            ctx.theme,
            ctx.handler,
            ctx.bounds_sink,
        )
    });
    // The next item starts with the distance of a paragraph.
    let next_mt = if loose { PARAGRAPH_GAP_PX } else { 0.0 };
    let extra = |trailing_mb: f32| {
        if has_next_sibling {
            (trailing_mb.max(next_mt) - LIST_ITEM_GAP_PX).max(0.0)
        } else {
            0.0
        }
    };
    let (body, extra_mb) = match render_list_item_children(below, item_id, has_lead, ctx) {
        Some((children_el, trailing_mb)) => {
            let extra = extra(trailing_mb);
            let col = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .when_some(lead, ParentElement::child)
                .child(children_el);
            (col, extra)
        }
        None => (
            lead.unwrap_or_else(|| div().w_full().min_w_0())
                .flex_1()
                .min_w_0(),
            extra(0.0),
        ),
    };
    // Auto leaves the marker at the left; only an explicit choice turns the whole item around.
    let flip = direction::chosen() == TextDirection::Rtl;
    div()
        .flex()
        .when(flip, Styled::flex_row_reverse)
        .items_start()
        .gap(px(LIST_ITEM_INSET_PX))
        .w_full()
        .min_w_0()
        .when(extra_mb > 0.0, |el| el.mb(px(extra_mb)))
        .child(marker)
        .children(check)
        .child(body)
}

/// Renders an ordered or unordered list recursively using the shared [`BlockRenderCtx`].
pub(crate) fn render_list(
    id_prefix: &str,
    ordered_start: Option<usize>,
    items: &[ListItem],
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let tag = if ordered_start.is_some() { "ol" } else { "li" };
    // redesign.css:797-816: 4px block margin is collapsed in `render_blocks_seq` /
    // `render_list_item_children`; 18px marker gutter + 2px item start inset = 20px per level.
    let mut list = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .pl(px(0.0))
        .gap(px(LIST_ITEM_GAP_PX))
        .font_weight(Theme::weight_regular());
    let written = ordered_start.and_then(|start| numbers::written_numbers_for(start, items));
    for (idx, item) in items.iter().enumerate() {
        let item_id = format!("{id_prefix}-{tag}{idx}");
        let has_next = idx + 1 < items.len();
        let number = ordered_start.map(|start| {
            written
                .as_deref()
                .and_then(|nums| nums.get(idx).copied())
                .unwrap_or_else(|| start.saturating_add(idx))
        });
        list = list.child(render_list_item_numbered(
            &item_id, number, item, has_next, ctx,
        ));
    }
    list
}
