//! Leaves out the blocks of a long message that are far from the screen.
//!
//! One long answer is one row, so without this every streamed word lays out all of it. A run of
//! blocks that were laid out before and are far away is replaced by a space of the same height.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use gpui::{Bounds, Div, ParentElement, Pixels, ScrollHandle, Styled, Window, div};
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use crate::growing::Blocks;
use crate::markdown::parse_cache::with_final_blocks;
use crate::markdown::{Block, Inline};
use crate::markdown_render::{
    BlockRenderCtx, PARAGRAPH_GAP_PX, collapsed_gap, is_empty_code_block, render_sibling_block,
    seq_shell,
};
use crate::model::TranscriptState;
use crate::selection::ext::{block_seq, skip_blocks};
use crate::windowing::{Viewport, WindowMetrics};

/// Shorter messages are always laid out whole.
const MIN_BLOCKS: usize = 12;
/// Blocks this close to the screen are laid out.
const MARGIN_PX: f32 = 400.0;
/// Messages remembered at once.
const MAX_MESSAGES: usize = 32;

/// What the height of a block depends on besides the block.
#[derive(Clone, Copy, PartialEq)]
struct Setting {
    width: f32,
    looks: u64,
    theme: Theme,
}

/// The chat being drawn.
#[derive(Clone)]
struct Frame {
    owner: usize,
    setting: Setting,
    /// Backing scale bits from `WindowMetrics`, when a scale watcher is already attached.
    scale: Option<u32>,
    scroll: ScrollHandle,
    /// The part of the chat that counts as near.
    near: (f32, f32),
}

/// One laid out message.
#[derive(Default)]
struct Laid {
    owner: usize,
    message: String,
    blocks: Blocks,
    setting: Option<Setting>,
    /// Backing scale bits when `spans` were recorded.
    scale: u32,
    /// Top of the message in the chat.
    top: f32,
    /// Top and bottom of each block in the message; nothing for one that is not drawn.
    spans: Vec<Option<(f32, f32)>>,
    /// Outer bottom margin of each block (outside its border box in GPUI `bounds`).
    mb: Vec<f32>,
    /// Blocks that keep their height until the user acts on them.
    still: Vec<bool>,
    /// Selectable texts and code blocks inside each block, which later ones are numbered after.
    counts: Vec<(u32, usize)>,
    /// A space was on screen, so the next frame lays out everything.
    missed: bool,
}

thread_local! {
    static FRAME: RefCell<Option<Frame>> = const { RefCell::new(None) };
    static LAID: RefCell<VecDeque<Rc<Laid>>> = const { RefCell::new(VecDeque::new()) };
}

struct FrameGuard(Option<Frame>);

impl Drop for FrameGuard {
    fn drop(&mut self) {
        let _ = FRAME.try_with(|f| f.replace(self.0.take()));
    }
}

/// While this lives, long messages leave out what is far from `viewport`.
pub(crate) fn in_view(
    state: &TranscriptState,
    metrics: &WindowMetrics,
    viewport: Viewport,
    theme: &Theme,
) -> impl Drop + use<> {
    FrameGuard(FRAME.replace(frame_of(state, metrics, viewport, theme)))
}

fn frame_of(
    state: &TranscriptState,
    metrics: &WindowMetrics,
    viewport: Viewport,
    theme: &Theme,
) -> Option<Frame> {
    let scroll = metrics.scroll()?;
    let height = design(viewport.size.height);
    // Selecting and finding work on the texts that are laid out.
    if state.selection.is_used() || state.find.open || height <= 0.0 {
        return None;
    }
    let end = || design(scroll.max_offset().y);
    let top = viewport
        .anchor
        .map_or_else(end, |a| design(a.offset_in_item));
    Some(Frame {
        owner: metrics.address(),
        setting: Setting {
            width: design(viewport.size.width),
            looks: crate::windowing::state_key(state),
            theme: *theme,
        },
        scale: metrics.scale_bits(),
        near: (top - MARGIN_PX, top + height + MARGIN_PX),
        scroll,
    })
}

fn text_only(inlines: &[Inline]) -> bool {
    inlines.iter().all(|i| match i {
        Inline::Text(_) | Inline::Code(_) | Inline::Link { .. } | Inline::FootnoteRef(_) => true,
        Inline::Bold(inner) | Inline::Italic(inner) | Inline::Strikethrough(inner) => {
            text_only(inner)
        }
        _ => false,
    })
}

/// Whether nothing that arrives later, such as a picture or a diagram, changes the height.
fn is_still(block: &Block) -> bool {
    if crate::raw_html::details_parts(block).is_some()
        || crate::directives::directive_from_block(block).is_some()
    {
        return false;
    }
    match block {
        Block::Heading { inlines, .. } | Block::Footnote { inlines, .. } => text_only(inlines),
        Block::Paragraph(inlines) => {
            text_only(inlines) && crate::url_embed_card::bare_embeds(inlines).is_empty()
        }
        Block::BulletList(items) | Block::OrderedList { items, .. } => (items.iter())
            .all(|item| text_only(&item.inlines) && item.children.iter().all(is_still)),
        Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
            inner.iter().all(is_still)
        }
        Block::CodeBlock { lang, code } => {
            let lang = lang.as_deref();
            crate::mermaid::classify_fence(lang).is_none()
                && crate::artifact::detect(lang.unwrap_or_default(), code).is_none()
        }
        Block::Table { headers, rows } => {
            let cells = |row: &Vec<Vec<Inline>>| row.iter().all(|cell| text_only(cell));
            cells(headers) && rows.iter().all(cells)
        }
        Block::MathBlock(_) => false,
        Block::Rule => true,
    }
}

/// What one element of the message stands for.
enum Child {
    Block(usize),
    Space(std::ops::Range<usize>),
}

/// Draws the blocks of a message, or `None` where all of them are to be drawn as usual.
pub(crate) fn render(
    blocks: &Blocks,
    id_prefix: &str,
    ctx: &mut BlockRenderCtx<'_>,
) -> Option<Div> {
    if blocks.len() < MIN_BLOCKS || ctx.message_id.is_empty() {
        return None;
    }
    let frame = FRAME.with_borrow(Clone::clone)?;
    let is_this = |l: &Rc<Laid>| l.owner == frame.owner && l.message == ctx.message_id;
    let old = LAID.with_borrow(|laid| laid.iter().find(|l| is_this(l)).cloned());
    let old = old.unwrap_or_default();
    let same_scale = frame.scale.is_none_or(|s| old.scale == s);
    let usable = old.setting == Some(frame.setting) && same_scale && !old.missed;
    let same = |i: usize| old.blocks.same(blocks, i);
    let far = |i: usize| {
        let Some((top, bottom)) = old.spans.get(i).copied().flatten() else {
            return false;
        };
        old.top + bottom < frame.near.0 || old.top + top > frame.near.1
    };

    let mut next = Laid {
        owner: frame.owner,
        message: ctx.message_id.to_owned(),
        blocks: blocks.clone(),
        setting: Some(frame.setting),
        ..Laid::default()
    };
    let mut children = Vec::new();
    let mut col = seq_shell(ctx.theme);
    let mut prev: Option<usize> = None;
    // Where the space that is being gathered starts: below the margin of the block before it.
    let mut gap_from = 0.0;
    for (i, block) in blocks.iter().enumerate() {
        let same = same(i);
        let still = if same { old.still[i] } else { is_still(block) };
        next.still.push(still);
        if is_empty_code_block(block) {
            ctx.code_index += 1;
            next.counts.push((0, 1));
            continue;
        }
        // The gap above a block depends on the block before it.
        let known = usable && same && still && prev.is_none_or(|p| old.blocks.same(blocks, p));
        if known && far(i) {
            let (texts, codes) = old.counts[i];
            skip_blocks(texts);
            ctx.code_index += codes;
            next.counts.push((texts, codes));
            match children.last_mut() {
                Some(Child::Space(run)) => run.end = i + 1,
                _ => {
                    gap_from = prev.map_or(0.0, |p| {
                        old.spans[p].map_or(0.0, |(_, end)| end)
                            + old.mb.get(p).copied().unwrap_or(0.0)
                    });
                    children.push(Child::Space(i..i + 1));
                }
            }
        } else {
            col = close_space(col, &children, &old, gap_from);
            let (texts, codes) = (block_seq(), ctx.code_index);
            let key = format!("{id_prefix}-b{i}");
            wings_ui::work::count(|w| w.blocks_built += 1);
            let before = prev.map(|p| &blocks[p]);
            let draw = || render_sibling_block(block, before, &key, ctx);
            col = col.child(with_final_blocks(i + 1 < blocks.len(), draw));
            next.counts
                .push((block_seq() - texts, ctx.code_index - codes));
            children.push(Child::Block(i));
        }
        prev = Some(i);
    }
    col = close_space(col, &children, &old, gap_from);
    let last_mb = prev.map_or(0.0, |p| {
        crate::markdown::list::effective_trailing_margin(&blocks[p])
    });
    let col = col.pb(px(last_mb));
    let next = RefCell::new(next);
    Some(col.on_children_prepainted(move |bounds, window, cx| {
        let mut next = next.take();
        note(&mut next, &old, &children, &bounds, &frame, window);
        if next.missed {
            window.defer(cx, |window, _| window.refresh());
        }
        let next = Rc::new(next);
        LAID.with_borrow_mut(|laid| {
            laid.retain(|l| l.owner != next.owner || l.message != next.message);
            if laid.len() >= MAX_MESSAGES {
                laid.pop_front();
            }
            laid.push_back(next);
        });
    }))
}

/// Adds the space that is last in `children`, once it is complete.
fn close_space(col: Div, children: &[Child], old: &Laid, from: f32) -> Div {
    let Some(Child::Space(run)) = children.last() else {
        return col;
    };
    let last = run.end - 1;
    let end = old.spans[last].map_or(from, |(_, end)| {
        end + old.mb.get(last).copied().unwrap_or(0.0)
    });
    col.child(div().flex_none().w_full().h(px((end - from).max(0.0))))
}

/// Top margin kept on a first-child block (`redesign.css:850-856` keeps `12px` on `.aui-md blockquote`).
pub(crate) fn leading_top(block: &Block) -> f32 {
    if matches!(block, Block::Blockquote(_)) && !crate::file_markdown::is_active() {
        PARAGRAPH_GAP_PX
    } else {
        0.0
    }
}

/// Remembers where everything was laid out.
fn note(
    next: &mut Laid,
    old: &Laid,
    children: &[Child],
    bounds: &[Bounds<Pixels>],
    frame: &Frame,
    window: &Window,
) {
    let Some(first) = bounds.first() else {
        return;
    };
    let lead_mt = match children.first() {
        Some(Child::Block(i)) => leading_top(&next.blocks[*i]),
        _ => 0.0,
    };
    let origin = design(first.origin.y) - lead_mt;
    let view = frame.scroll.bounds();
    let shown = view.intersect(&window.content_mask().bounds);
    next.scale = window.scale_factor().to_bits();
    next.top = origin - design(view.origin.y) - design(frame.scroll.offset().y);
    next.spans = vec![None; next.blocks.len()];
    next.mb = vec![0.0; next.blocks.len()];
    // The window got another width while this frame was under way.
    next.missed = (design(view.size.width) - frame.setting.width).abs() > 0.5;
    for (idx, (child, rect)) in children.iter().zip(bounds).enumerate() {
        let (top, bottom) = (design(rect.top()) - origin, design(rect.bottom()) - origin);
        match child {
            Child::Block(i) => {
                next.spans[*i] = Some((top, bottom));
                if let (Some(after_child), Some(after_rect)) =
                    (children.get(idx + 1), bounds.get(idx + 1))
                {
                    let mt = match after_child {
                        Child::Block(q) => collapsed_gap(&next.blocks[*i], &next.blocks[*q]),
                        Child::Space(_) => 0.0,
                    };
                    let gap = (design(after_rect.top()) - origin) - bottom - mt;
                    if gap.is_finite() && gap > 0.0 {
                        next.mb[*i] = gap;
                    }
                }
            }
            Child::Space(run) => {
                let last = run.end - 1;
                let last_mb = old.mb.get(last).copied().unwrap_or(0.0);
                let was = old.spans[last].map_or(bottom, |(_, end)| end + last_mb);
                for i in run.clone() {
                    next.spans[i] = old.spans[i].map(|(t, b)| (t + bottom - was, b + bottom - was));
                    next.mb[i] = old.mb.get(i).copied().unwrap_or(0.0);
                }
                next.missed |= rect.top() < shown.bottom() && rect.bottom() > shown.top();
            }
        }
    }
}

#[cfg(test)]
#[path = "far_blocks_tests.rs"]
mod tests;
