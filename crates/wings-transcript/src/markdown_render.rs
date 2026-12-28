//! GPUI renderer for parsed markdown blocks produced by [`crate::markdown`].
//!
//! Spacing, radii, and fills match `519585b` `thread/redesign.css`.

use std::rc::Rc;
use wings_ui::scale::{chat, chat_px, px};

use gpui::{
    App, ClickEvent, Div, ElementId, InteractiveElement, IntoElement, ParentElement, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::link_previews::{parse_github_pr_url, parse_linear_issue_url};
use wings_tokens::generated::{colors, font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::theme::FONT_MONO;

use crate::growing::Blocks;
use crate::hover::{ChipBoundsMap, conversation_fill};
use crate::link_card_parts::is_http_url;
use crate::link_cards::{
    ChipRenderCtx, link_click_action, render_linear_chip_with_handler, render_pr_chip_with_handler,
};
#[cfg(test)]
use crate::markdown::ListItem;
use crate::markdown::parse_cache::with_final_blocks;
use crate::markdown::{Block, Inline, ext, list};
#[cfg(test)]
use crate::math::render_latex_math;
use crate::model::{ActionHandler, TranscriptAction, TranscriptState, on_click_action};
use crate::syntax::build_selectable_code_lines;
use crate::{directives, preview_widget_card, raw_html, url_embed_card};

/// Paragraph spacing (`--paragraph-gap: 0.75rem` / `12px`, `redesign.css:20`).
pub(crate) const PARAGRAPH_GAP_PX: f32 = 12.0;
/// Body line height (`14px * 1.6 = 22.4px`, `redesign.css:7,19`).
pub(crate) const BODY_LINE_HEIGHT_PX: f32 = 22.4;

/// Builds the deterministic expansion key for a fenced code block inside a message.
pub(crate) fn code_block_key(message_id: &str, index: usize) -> String {
    format!("{message_id}:code:{index}")
}

pub(crate) struct BlockRenderCtx<'a> {
    pub(crate) message_id: &'a str,
    pub(crate) code_index: usize,
    pub(crate) state: &'a TranscriptState,
    pub(crate) theme: &'a Theme,
    pub(crate) handler: &'a ActionHandler,
    pub(crate) bounds_sink: Option<&'a ChipBoundsMap>,
}

/// Renders parsed markdown [`Block`] slices into a styled GPUI container.
pub fn render_blocks(
    blocks: &[Block],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let handler: ActionHandler = Rc::new(on_action);
    render_blocks_with_handler(blocks, id_prefix, state, theme, &handler, None)
}

pub(crate) fn render_blocks_with_handler(
    blocks: &[Block],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    let _media = media::enter_attachment_index(state);
    let mut ctx = BlockRenderCtx {
        message_id: id_prefix,
        code_index: 0,
        state,
        theme,
        handler,
        bounds_sink,
    };
    render_blocks_seq(blocks, id_prefix, &mut ctx)
}

pub(crate) fn render_blocks_for_message(
    blocks: &Blocks,
    id_prefix: &str,
    message_id: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    let _media = media::enter_attachment_index(state);
    let mut ctx = BlockRenderCtx {
        message_id,
        code_index: 0,
        state,
        theme,
        handler,
        bounds_sink,
    };
    crate::far_blocks::render(blocks, id_prefix, &mut ctx)
        .unwrap_or_else(|| render_seq(blocks.iter(), id_prefix, &mut ctx))
}

/// The empty column that the blocks of a message go into.
pub(crate) fn seq_shell(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .text_size(chat_px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(chat_px(BODY_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
}

/// Returns `(margin_top, margin_bottom)` in px for a markdown block matching `28e866a`
/// `thread/redesign.css:797-825` and `styles.css:1891-1893`.
pub(crate) fn block_vertical_margins(block: &Block) -> (f32, f32) {
    match block {
        Block::BulletList(items) | Block::OrderedList { items, .. } => {
            let loose = items.first().is_some_and(|item| item.lead().2);
            (if loose { PARAGRAPH_GAP_PX } else { 4.0 }, 4.0)
        }
        Block::Heading { level: 1..=4, .. } => (20.0, 8.0),
        Block::MathBlock(_) => crate::math::MATH_BLOCK_MARGINS,
        Block::Table { .. } => markdown_table::TABLE_MARGINS,
        Block::CodeBlock { lang, code } => crate::artifact::margins(lang.as_deref(), code),
        _ => (PARAGRAPH_GAP_PX, 0.0),
    }
}

/// Returns the CSS-collapsed vertical gap (`prev_mb.max(curr_mt)`) between sibling blocks.
pub(crate) fn collapsed_gap(prev: &Block, curr: &Block) -> f32 {
    if matches!(curr, Block::Rule) {
        return 0.0;
    }
    list::effective_trailing_margin(prev).max(block_vertical_margins(curr).0)
}

/// Returns `true` for empty streaming fenced code blocks suppressed during rendering.
pub(crate) fn is_empty_code_block(block: &Block) -> bool {
    matches!(block, Block::CodeBlock { code, .. } if code.trim().is_empty())
}

pub(crate) fn render_sibling_block(
    block: &Block,
    prev: Option<&Block>,
    key: &str,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let mt = prev.map_or_else(
        || crate::far_blocks::leading_top(block),
        |p| collapsed_gap(p, block),
    );
    render_block(block, key, ctx).when(mt > 0.0, |el| el.mt(px(mt)))
}

pub(crate) fn render_blocks_seq(
    blocks: &[Block],
    id_prefix: &str,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    render_seq(blocks.iter(), id_prefix, ctx)
}

fn render_seq<'b>(
    blocks: impl Iterator<Item = &'b Block>,
    id_prefix: &str,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let mut col = seq_shell(ctx.theme);
    let mut prev_block: Option<&Block> = None;
    let mut blocks = blocks.enumerate().peekable();
    while let Some((idx, block)) = blocks.next() {
        // shiki-highlighter.tsx:232-234: suppress transient empty streaming fences.
        if is_empty_code_block(block) {
            ctx.code_index += 1;
            continue;
        }
        let key = format!("{id_prefix}-b{idx}");
        let draw = || render_sibling_block(block, prev_block, &key, ctx);
        col = col.child(with_final_blocks(blocks.peek().is_some(), draw));
        prev_block = Some(block);
    }
    let last_mb = prev_block.map_or(0.0, list::effective_trailing_margin);
    col.when(last_mb > 0.0, |el| el.pb(px(last_mb)))
}

pub(crate) fn render_block(block: &Block, id_prefix: &str, ctx: &mut BlockRenderCtx<'_>) -> Div {
    let (s, t, h, b) = (ctx.state, ctx.theme, ctx.handler, ctx.bounds_sink);
    let doc = crate::file_markdown::is_active();
    let inl = |xs| render_inlines(xs, id_prefix, s, t, h, b);
    if let Some((summary, body)) = raw_html::details_parts(block) {
        return raw_html::render_details(summary, body, id_prefix, ctx);
    }
    if !doc && let Some(directive) = directives::directive_from_block(block) {
        return preview_widget_card::render_preview_card(&directive, ctx.message_id, id_prefix, t);
    }
    match block {
        Block::Heading { level, inlines } => {
            // redesign.css:818-840: h1/h2 1.15em (16.1px), h3/h4 1em (14px), line-height 1.3.
            let (size_px, line_px, weight) = if doc {
                crate::file_markdown::heading_style(*level)
            } else {
                let (sz, lh) = match level {
                    1 | 2 => (16.1, 21.0),
                    3 | 4 => (font_size::PORTAL_TYPE_BODY_SIZE, 18.2),
                    _ => (font_size::PORTAL_TYPE_META_SIZE, 16.0),
                };
                (sz, lh, Theme::weight_semibold())
            };
            inl(inlines)
                .text_size(chat_px(size_px))
                .line_height(chat_px(line_px))
                .font_weight(weight)
                .text_color(t.text_primary())
        }
        Block::Paragraph(inlines) => {
            let image_or = |prose: &dyn Fn() -> Div| {
                media::render_standalone_image_or(inlines, id_prefix, s, t, h, prose)
            };
            let plain = || inl(inlines);
            if doc {
                return image_or(&plain);
            }
            crate::media_player::render_paragraph(inlines, ctx.message_id, id_prefix, t, h, || {
                image_or(&|| url_embed_card::render_paragraph(inlines, id_prefix, t, h, plain))
            })
        }
        Block::BulletList(items) => list::render_list(id_prefix, None, items, ctx),
        Block::OrderedList { start, items } => {
            list::render_list(id_prefix, Some(*start), items, ctx)
        }
        Block::Blockquote(inner) => render_blocks_seq(inner, id_prefix, ctx)
            .pl(px(12.0))
            .border_l_2()
            .border_color(t.token_color("ui-stroke-secondary", colors::UI_STROKE_SECONDARY))
            .text_color(t.text_secondary())
            .when(doc, Styled::italic),
        Block::Callout { kind, blocks } => ext::render_callout(*kind, blocks, id_prefix, ctx),
        Block::CodeBlock { lang, code } => {
            let key = code_block_key(ctx.message_id, ctx.code_index);
            ctx.code_index += 1;
            if !doc
                && let Some(card) =
                    crate::artifact::render_fence(id_prefix, lang.as_deref(), code, ctx)
            {
                return card;
            }
            let exp = s.is_code_block_expanded(&key);
            let fb =
                || render_code_block_with_state(id_prefix, &key, lang.as_deref(), code, exp, t, h);
            crate::mermaid::render_fence(id_prefix, &key, lang.as_deref(), code, t, h, fb)
        }
        Block::MathBlock(expr) => crate::math::render_math_block(id_prefix, expr, t),
        Block::Table { headers, rows } => markdown_table_resize::render_resizable_table(
            id_prefix,
            headers,
            rows,
            markdown_table::TableRenderCtx::new(s, t, h, b),
        ),
        Block::Footnote { id, inlines } => ext::render_footnote_def(id, inlines, id_prefix, ctx),
        Block::Rule => ext::render_rule(),
    }
}

#[cfg(test)]
pub(crate) use list::build_list_marker;

#[cfg(test)]
fn render_list(
    id_prefix: &str,
    ordered_start: Option<usize>,
    items: &[ListItem],
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    let mut ctx = BlockRenderCtx {
        message_id: id_prefix,
        code_index: 0,
        state,
        theme,
        handler,
        bounds_sink,
    };
    list::render_list(id_prefix, ordered_start, items, &mut ctx)
}

/// Fenced code font size (`0.7rem` / `11.2px`, `code-card.tsx:38`).
const CODE_FONT_SIZE_PX: f32 = 11.2;
/// Fenced code line height (`11.2 * 1.625 = 18.2px`, `leading-relaxed`).
pub(crate) const CODE_LINE_HEIGHT_PX: f32 = 18.2;
/// Fenced code horizontal padding (`px-3` / `12px`, `shiki-highlighter.tsx:252`).
pub(crate) const CODE_PAD_X_PX: f32 = 12.0;
/// Fenced code vertical padding (`py-2.5` / `10px`, `shiki-highlighter.tsx:252`).
pub(crate) const CODE_PAD_Y_PX: f32 = 10.0;
/// Keep the whole Copy target clear of the timeline, even when the reading column
/// fills the pane. The gutter and inset already separate the block from the edge.
const CODE_COPY_RIGHT_PX: f32 = crate::timeline::TIMELINE_RIGHT_OFFSET_PX
    + crate::timeline_data::TIMELINE_RAIL_WIDTH_PX
    - spacing::PORTAL_COLUMN_CONVERSATION_GUTTER
    - spacing::PORTAL_COMPOSER_INSET;
/// Collapsed fenced code preview height (`max-h-[7.5rem]` / `120px`, `expandable-block.tsx:68`).
pub(crate) const CODE_COLLAPSED_MAX_HEIGHT_PX: f32 = 120.0;
/// Overflow threshold before showing the bottom fade (`scrollHeight > 121`, `expandable-block.tsx:29`).
pub(crate) const CODE_OVERFLOW_THRESHOLD_PX: f32 = 121.0;
/// Bottom overflow fade height (`h-7` / `28px`, `expandable-block.tsx:97`).
pub(crate) const CODE_FADE_HEIGHT_PX: f32 = 28.0;
/// Inline code line height (`17px` + `2px` `py(1)` = `19px`, so chips never inflate `22.4px` lines).
pub(crate) const INLINE_CODE_LINE_HEIGHT_PX: f32 = 17.0;

pub(crate) fn code_block_natural_height(code: &str) -> f32 {
    (code.split('\n').count() as f32) * chat(CODE_LINE_HEIGHT_PX) + 2.0 * CODE_PAD_Y_PX
}

pub(crate) fn code_block_overflows(code: &str) -> bool {
    code_block_natural_height(code) > CODE_OVERFLOW_THRESHOLD_PX
}

/// Draws the icon-only Copy plate (`shiki-highlighter.tsx:244-251`, `copy-button.tsx:174-187`):
/// `size-3` glyph, `h-5`, `px-1`, `rounded-md`.
pub(crate) fn code_copy_plate(_id_prefix: &str, theme: &Theme) -> Div {
    let btn_group = SharedString::new_static("transcript-code-copy-btn");
    let (rest_ink, hover_bg) = (theme.text_tertiary(), theme.control_hover());
    let hover_ink = theme.text_primary();
    div()
        .debug_selector(|| "transcript-code-copy".to_owned())
        .group(btn_group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(20.0))
        .px(px(4.0))
        .rounded(px(radius::RADIUS_MD))
        .text_color(rest_ink)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink))
        .child(
            icon(Icon::Copy, 12.0, rest_ink)
                .group_hover(btn_group, move |s| s.text_color(hover_ink)),
        )
}

/// The Copy button of a code block, shown while the block is hovered or it has keyboard focus.
pub(crate) fn build_code_copy_button(
    id_prefix: &str,
    group_name: SharedString,
    code: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealBar {
    let id = ElementId::Name(SharedString::from(format!("{id_prefix}-copy")));
    let label = strings::ASSISTANT_TOOL_COPY_CODE;
    let copy = on_click_action(handler, TranscriptAction::CopyCode(code.to_owned()));
    let button = RevealButton::new(id.clone(), label, code_copy_plate(id_prefix, theme), copy)
        .tooltip(label)
        .radius(radius::RADIUS_MD);
    RevealBar::new((id, "bar"), group_name, div().flex_none().flex(), theme).button(button)
}

pub(crate) fn build_code_toggle_button(
    id_prefix: &str,
    block_key: &str,
    expanded: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let toggle_id = ElementId::Name(SharedString::from(format!("{id_prefix}-toggle")));
    let btn_group = SharedString::new_static("transcript-code-toggle-btn");
    let hover_ink = theme.text_primary();
    let chevron = if expanded {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    div()
        .id(toggle_id)
        .group(btn_group.clone())
        .flex_none()
        .flex()
        .when(expanded, Styled::items_center)
        .when(!expanded, |el| el.items_end().pb(px(4.0)))
        .justify_center()
        .w(px(36.0))
        .h(px(CODE_FADE_HEIGHT_PX))
        .cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::ToggleCodeBlock(block_key.to_owned()),
        ))
        // expandable-block.tsx:104: `text-muted-foreground/70 hover:text-foreground`.
        .child(
            icon(chevron, 14.0, theme.text_tertiary().opacity(0.7))
                .group_hover(btn_group, move |s| s.text_color(hover_ink)),
        )
}

#[cfg(test)]
pub(crate) fn render_code_block(id: &str, code: &str, t: &Theme, h: &ActionHandler) -> Div {
    render_code_block_with_state(id, &code_block_key(id, 0), None, code, false, t, h)
}

fn build_code_lines(lang: Option<&str>, code: &str, t: &Theme) -> Div {
    build_selectable_code_lines(lang, code, t)
}

pub(crate) fn build_code_body(
    id: &str,
    lang: Option<&str>,
    code: &str,
    collapsed: bool,
    t: &Theme,
) -> Stateful<Div> {
    let scroll_id = ElementId::Name(SharedString::from(format!("{id}-code")));
    // Row-flex + `items_start` over a `flex_none` block wrapper keeps unwrapped bounds
    // visible to GPUI 0.3.0's `scroll_max` (block children stretch to container width).
    let b = div().id(scroll_id).flex().items_start().flex_1().min_w_0();
    let b = b.px(px(CODE_PAD_X_PX)).py(px(CODE_PAD_Y_PX));
    let b = b.overflow_x_scroll().restrict_scroll_to_axis();
    let b = crate::find::marks::track_sub_scroll(id, b);
    let b = b.when(collapsed, |el| {
        el.h(px(CODE_COLLAPSED_MAX_HEIGHT_PX)).overflow_scroll()
    });
    let b = b
        .font_family(FONT_MONO)
        .font_weight(Theme::weight_display());
    let b = b
        .text_size(chat_px(CODE_FONT_SIZE_PX))
        .line_height(chat_px(CODE_LINE_HEIGHT_PX));
    b.text_color(t.text_primary().opacity(0.9))
        .debug_selector(|| "transcript-code-body".to_owned())
        .child(build_code_lines(lang, code, t))
}

pub(crate) fn render_code_block_with_state(
    id_prefix: &str,
    block_key: &str,
    lang: Option<&str>,
    code: &str,
    expanded: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    if code.trim().is_empty() {
        return div();
    }
    let group_name = SharedString::new_static("transcript-code-group");
    let overflows = code_block_overflows(code);
    let collapsed = overflows && !expanded;
    let copy_btn = build_code_copy_button(id_prefix, group_name.clone(), code, theme, handler);

    // shiki-highlighter.tsx:243-268, code-card.tsx:12-46, expandable-block.tsx:29-110,
    // thread/redesign.css:882-886, portal-typography.css:20-27: borderless, headerless slab
    // (`conversation_fill`, 6px radius, 10px/12px pre padding, mono weight 400) capped at
    // 120px with a 28px bottom stage fade when overflowing.
    let body = build_code_body(id_prefix, lang, code, collapsed, theme);

    let row = div()
        .flex()
        .items_start()
        .w_full()
        .min_w_0()
        .when(collapsed, |el| {
            el.flex_none()
                .h(px(CODE_COLLAPSED_MAX_HEIGHT_PX))
                .overflow_hidden()
        })
        .child(body)
        .child(
            div()
                .flex_none()
                .pt(px(6.0))
                .pr(px(CODE_COPY_RIGHT_PX))
                .child(copy_btn),
        );

    let fade_from = theme.fade_over(theme.stage());
    div()
        .group(group_name)
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .when(collapsed, |el| el.max_h(px(CODE_COLLAPSED_MAX_HEIGHT_PX)))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(conversation_fill(theme))
        .overflow_hidden()
        .debug_selector(|| "transcript-code-block".to_owned())
        .child(row)
        .when(overflows, |el| {
            el.child(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .w_full()
                    .h(px(CODE_FADE_HEIGHT_PX))
                    .when(collapsed, |fade| {
                        fade.mt(px(-CODE_FADE_HEIGHT_PX)).bg(linear_gradient(
                            0.0,
                            linear_color_stop(fade_from, 0.0),
                            linear_color_stop(fade_from.opacity(0.0), 1.0),
                        ))
                    })
                    .child(build_code_toggle_button(
                        id_prefix, block_key, expanded, theme, handler,
                    )),
            )
        })
}

#[path = "markdown_tokens.rs"]
mod tokens;
pub(crate) use tokens::{
    split_inline_code_tokens, split_inline_link_tokens, split_inline_text_tokens,
};
#[path = "inline_flow.rs"]
pub(crate) mod inline_flow;
#[path = "link_brand.rs"]
pub(crate) mod link_brand;
#[path = "markdown_table.rs"]
pub(crate) mod markdown_table;
#[path = "markdown_table_align.rs"]
pub(crate) mod markdown_table_align;
#[path = "markdown_table_resize.rs"]
pub(crate) mod markdown_table_resize;
pub(crate) use markdown_table_resize::header_height as header_row_height;
#[path = "markdown_media.rs"]
pub(crate) mod media;

pub(crate) fn render_inlines(
    inlines: &[Inline],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    inline_flow::render_planned_inlines(inlines, id_prefix, state, theme, handler, bounds_sink)
}

/// Shared click handler for all split tokens of one validated HTTP(S) link.
pub(crate) type LinkClick = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Validates `url` once and builds a shared click closure (`String` allocated only on click).
pub(crate) fn shared_link_click(url: &str, handler: &ActionHandler) -> Option<LinkClick> {
    let http = is_http_url(url);
    (http || crate::file_markdown::admits_link(url)).then(|| {
        let (h, u) = (Rc::clone(handler), Box::<str>::from(url));
        Rc::new(move |ev: &ClickEvent, w: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            let raw = u.as_ref().to_owned();
            let act = if http {
                link_click_action(raw, ev, cx)
            } else {
                TranscriptAction::OpenUrl(raw)
            };
            h(act, w, cx);
        }) as LinkClick
    })
}

#[cfg(test)]
pub(crate) fn link_el(id: &str, lbl: &str, ck: Option<&LinkClick>, t: &Theme) -> Stateful<Div> {
    link_brand::link_el_with_brand(id, lbl, ck, None, t)
}

pub(crate) fn build_inline_link(
    id: &str,
    label: &str,
    url: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let click = link_brand::inline_link_click(url, handler);
    let brand = (!label.trim().is_empty())
        .then(|| link_brand::brand_icon_for_url(url))
        .flatten();
    let el = link_brand::link_el_with_brand(id, label, click.as_ref(), brand, theme);
    if click.is_some() || crate::selection_overlay::link_menu::is_mailto_url(url) {
        link_brand::attach_url_tooltip(el, url, theme)
    } else {
        el
    }
}

/// Constant horizontal chrome width (`13px` icon + `4px` gap; zero border/padding/margin;
/// `bounds_recorder` is out-of-flow `inset_0`) matching `link_cards.rs:236,261,323,348`.
pub(crate) const LINK_CHIP_CHROME_W_PX: f32 = 13.0 + 4.0;

/// Returns the rendered label text for an inline GitHub PR or Linear chip, matching the
/// trimmed-custom / fallback-ref selection in `link_cards.rs:216-220,305-307`.
pub(crate) fn chip_subpixel_label(inline: &Inline) -> Option<String> {
    let custom = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
    match inline {
        Inline::GitHubPr { number, .. } => Some(format!("PR #{number}")),
        Inline::LinearIssue { identifier, .. } => Some(identifier.clone()),
        Inline::Link { label, url } => parse_github_pr_url(url)
            .map(|pr| custom(label).unwrap_or_else(|| format!("PR #{}", pr.number)))
            .or_else(|| parse_linear_issue_url(url).map(|i| custom(label).unwrap_or(i.identifier))),
        _ => None,
    }
}

fn render_inline_node(
    inline: &Inline,
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds_sink: Option<&ChipBoundsMap>,
) -> Div {
    let chip_ctx = ChipRenderCtx {
        theme,
        handler,
        bounds_sink,
    };
    let id = ElementId::Name(SharedString::from(id_prefix.to_owned()));
    let pr_chip = |n, url: &str, lbl: Option<&str>| {
        let p = state.lookup_pr_preview(url);
        div().flex_none().child(render_pr_chip_with_handler(
            id.clone(),
            n,
            url,
            lbl,
            p,
            chip_ctx,
        ))
    };
    let lin_chip = |ident: &str, url: &str, lbl: Option<&str>| {
        let p = state.lookup_linear_preview(url);
        div().flex_none().child(render_linear_chip_with_handler(
            id.clone(),
            ident,
            url,
            lbl,
            p,
            chip_ctx,
        ))
    };
    match inline {
        Inline::Text(text) => div().min_w_0().child(SharedString::from(text.clone())),
        Inline::Bold(inner) => render_inlines(inner, id_prefix, state, theme, handler, bounds_sink)
            .w_auto()
            .font_weight(Theme::weight_semibold()),
        Inline::Italic(inner) => {
            render_inlines(inner, id_prefix, state, theme, handler, bounds_sink)
                .w_auto()
                .italic()
        }
        Inline::Strikethrough(inner) => {
            let ctx = ext::InlineRenderCtx {
                state,
                theme,
                handler,
                bounds_sink,
            };
            ext::render_strikethrough(inner, id_prefix, ctx)
        }
        Inline::Code(code) => crate::user_text::build_inline_code_div(
            code,
            &crate::user_text::InlineCodeSpec::portal(theme, false),
        ),
        Inline::Math(expr) => crate::math::render_inline_math(expr, theme),
        Inline::FootnoteRef(id) => ext::render_footnote_ref(id, theme),
        Inline::Image { alt, url } => {
            media::render_inline_image(id_prefix, alt, url, state, theme, handler)
        }
        Inline::Link { label, url } => {
            if let Some(pr) = parse_github_pr_url(url) {
                return pr_chip(pr.number, url, Some(label));
            }
            if let Some(issue) = parse_linear_issue_url(url) {
                return lin_chip(&issue.identifier, url, Some(label));
            }
            div()
                .min_w_0()
                .child(build_inline_link(id_prefix, label, url, theme, handler))
        }
        Inline::GitHubPr { number, url, .. } => pr_chip(*number, url, None),
        Inline::LinearIssue {
            identifier, url, ..
        } => lin_chip(identifier, url, None),
        Inline::Mention { text, kind } => crate::mention::render_div(id_prefix, text, *kind, theme),
    }
}

/// Shared context for appending flattened markdown inline widgets into an [`inline_flow::InlineFlow`].
#[derive(Clone, Copy)]
pub(crate) struct WidgetCtx<'a> {
    pub(crate) state: &'a TranscriptState,
    pub(crate) theme: &'a Theme,
    pub(crate) handler: &'a ActionHandler,
    pub(crate) bounds_sink: Option<&'a ChipBoundsMap>,
}

pub(crate) fn push_inline_widget(
    flow: &mut inline_flow::InlineFlow,
    inline: &Inline,
    node_id: &str,
    style: inline_flow::InlineStyle,
    ctx: WidgetCtx<'_>,
) {
    let apply_style = |el: Div| {
        el.when(style.bold, |d| d.font_weight(Theme::weight_semibold()))
            .when(style.italic, Styled::italic)
    };
    if let Inline::Code(code) = inline {
        flow.push_code(
            code,
            crate::user_text::InlineCodeSpec::portal(ctx.theme, style.italic),
        );
        return;
    }
    if let Inline::Mention { text, kind } = inline {
        let node = crate::mention::render_div(node_id, text, *kind, ctx.theme);
        flow.push_subpixel_widget(
            apply_style(node).into_any_element(),
            text.clone(),
            style,
            0.0,
        );
        flow.set_last_copy_text(flow.has_selection().then(|| (text.clone(), None)));
        return;
    }
    let track = flow.has_selection();
    let chip_label = chip_subpixel_label(inline);
    if let Inline::Link { label, url } = inline
        && chip_label.is_none()
    {
        let start = flow.widget_len();
        crate::selection::without_selection(|| {
            link_brand::push_inline_link(flow, node_id, label, url, style, ctx.theme, ctx.handler)
        });
        if track {
            let link_url = crate::selection_overlay::link_menu::is_context_menu_link_url(url)
                .then(|| std::sync::Arc::<str>::from(url.as_str()));
            flow.set_link_copy_texts(start, link_url);
        }
        return;
    }
    let node = crate::selection::without_selection(|| {
        render_inline_node(
            inline,
            node_id,
            ctx.state,
            ctx.theme,
            ctx.handler,
            ctx.bounds_sink,
        )
    });
    let el = apply_style(node).into_any_element();
    let copy_text = track
        .then(|| crate::selection_overlay::inline_widget_copy_text(inline, chip_label.as_deref()))
        .flatten();
    if let Some(label) = chip_label {
        flow.push_subpixel_widget(el, label, style, LINK_CHIP_CHROME_W_PX);
    } else {
        flow.push_widget(el);
    }
    flow.set_last_copy_text(copy_text);
}

pub(crate) use crate::user_text::render_user_text;
#[cfg(test)]
pub(crate) use crate::user_text::{
    UserInlineSpan, UserTextSegment, split_user_inline_code, split_user_segments,
};

#[cfg(test)]
#[path = "markdown_ext_tests.rs"]
mod ext_tests;
#[cfg(test)]
#[path = "inline_flow_parity_tests.rs"]
mod inline_flow_parity_tests;
#[cfg(test)]
#[path = "inline_flow_tests.rs"]
mod inline_flow_tests;
#[cfg(test)]
#[path = "markdown_list_tests.rs"]
mod list_tests;
#[cfg(test)]
#[path = "markdown_parity_tests.rs"]
mod parity_tests;
#[cfg(test)]
#[path = "markdown_render_tests.rs"]
mod tests;
