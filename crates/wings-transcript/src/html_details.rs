//! Disclosure (`<details>`) blocks: encoding helpers and the collapsible native row.
//!
//! A disclosure is a quote block whose first child is a marked note holding the summary, so
//! selection, caching, and table alignment treat its content like any other nested block.

use gpui::{
    Div, ElementId, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::markdown::{Block, Inline};
use crate::markdown_render::{BlockRenderCtx, render_blocks_seq, render_inlines};
use crate::model::{TranscriptAction, on_click_action};

/// Disclosure marker. Parsed footnote ids can never contain `]`, so authored text cannot forge it.
pub(super) const DETAILS_MARK: &str = "]details";

/// Splits a disclosure block into its summary and body; `None` for every other block.
pub(crate) fn details_parts(block: &Block) -> Option<(&[Inline], &[Block])> {
    let Block::Blockquote(parts) = block else {
        return None;
    };
    match parts.split_first()? {
        (Block::Footnote { id, inlines }, body) if id == DETAILS_MARK => Some((inlines, body)),
        _ => None,
    }
}

/// Expansion key; the `:code:` infix lets the bounded expansion set prune it with its message.
pub(crate) fn details_key(message_id: &str, id_prefix: &str) -> String {
    format!("{message_id}:code:details-{id_prefix}")
}

/// Counts fenced blocks so hidden bodies keep later code blocks' expansion keys stable.
pub(crate) fn count_code_blocks(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .map(|block| match block {
            Block::CodeBlock { .. } => 1,
            Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                count_code_blocks(inner)
            }
            Block::BulletList(items) | Block::OrderedList { items, .. } => {
                items.iter().map(|i| count_code_blocks(&i.children)).sum()
            }
            _ => 0,
        })
        .sum()
}

/// Renders a disclosure row (collapsed by default) and, when expanded, its body.
pub(crate) fn render_details(
    summary: &[Inline],
    body: &[Block],
    id_prefix: &str,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let key = details_key(ctx.message_id, id_prefix);
    let expanded = ctx.state.is_code_block_expanded(&key);
    let (theme, handler) = (ctx.theme, ctx.handler);
    let label = if summary.is_empty() {
        div().child(strings::NOTIFICATIONS_DETAILS)
    } else {
        let id = format!("{id_prefix}-summary");
        render_inlines(summary, &id, ctx.state, theme, handler, ctx.bounds_sink)
    };
    let chevron = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let row = div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id_prefix}-details"
        ))))
        .flex()
        .items_start()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .cursor_pointer()
        .debug_selector(|| "transcript-details-summary".to_owned())
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::ToggleCodeBlock(key),
        ))
        .child(
            div()
                .flex_none()
                .pt(px(4.0))
                .child(icon(chevron, 14.0, theme.text_tertiary())),
        )
        .child(label.flex_1().min_w_0().font_weight(Theme::weight_medium()));
    let body_el = if expanded {
        Some(render_blocks_seq(body, id_prefix, ctx))
    } else {
        ctx.code_index += count_code_blocks(body);
        None
    };
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .child(row)
        .when_some(body_el, |el, body| el.child(body.pl(px(20.0)).pt(px(8.0))))
}

fn append_copy_line(out: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(text);
}

/// Appends mounted-equivalent selectable copy text for a synthetic `<details>` or `::preview`
/// block, returning `true` when `block` was handled.
///
/// Collapsed disclosures write only their summary (matching [`render_details`]); expanded
/// disclosures also invoke `push_blocks` on their body; `::preview` directives write only their
/// `file` label (matching `preview_widget_card`). Callers without expansion state (such as
/// `selection_cache::eligible_message_text`) should pass `false`.
pub(crate) fn push_synthetic_block_copy(
    out: &mut String,
    block: &Block,
    expanded: bool,
    inlines_plain: fn(&[Inline]) -> String,
    mut push_blocks: impl FnMut(&mut String, &[Block]),
) -> bool {
    if let Some((summary, body)) = details_parts(block) {
        append_copy_line(out, &inlines_plain(summary));
        if expanded {
            push_blocks(out, body);
        }
        return true;
    }
    if let Some(directive) = crate::directives::directive_from_block(block) {
        if let Some(file) = crate::directives::preview_file(&directive) {
            append_copy_line(out, file);
        }
        return true;
    }
    false
}
