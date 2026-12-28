//! Scoped helpers for rendering static Markdown files with the transcript's own renderer.
//!
//! Reuses [`crate::markdown::parse_room_message`] and [`crate::markdown_render::render_block`]
//! while matching `preview-file.tsx` typography, skipping chat-only cards (directives, bare URL
//! embeds, artifact fences), admitting in-note `#fragment` and local file links, and allowing
//! relative `..` image paths whose workspace containment is enforced by the caller.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use wings_ui::scale::{self, px};

use gpui::{App, Div, FontWeight, ParentElement, Styled, Window, div};
use wings_tokens::generated::font_size;
use wings_ui::Theme;

use crate::markdown::{Block, parse_room_message};
use crate::markdown_render::{
    BODY_LINE_HEIGHT_PX, BlockRenderCtx, is_empty_code_block, media, render_block as draw_block,
};
use crate::model::{ActionHandler, TranscriptAction, TranscriptState};
use crate::selection::without_selection;
use crate::selection_overlay::flatten_inline_plain;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

struct Scope(bool, u16);

impl Scope {
    fn enter() -> Self {
        // `preview-file.tsx` has fixed text sizes: the chat text size is for chats only.
        let chat = scale::chat_text_percent();
        scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
        Self(ACTIVE.with(|flag| flag.replace(true)), chat)
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.with(|flag| flag.set(self.0));
        scale::set_chat_text_percent(self.1);
    }
}

/// Returns `true` while parsing or rendering a static Markdown file preview.
pub(crate) fn is_active() -> bool {
    ACTIVE.with(Cell::get)
}

/// Parses a static Markdown document using the transcript parser (footnotes numbered at the end,
/// unsafe HTML stripped, no chat quotation marks added to blockquotes).
pub fn parse(input: &str) -> Vec<Block> {
    let _scope = Scope::enter();
    parse_room_message(input)
}

/// Returns `true` for a valid `http://` or `https://` URL without control characters or whitespace.
pub fn is_http_url(url: &str) -> bool {
    crate::link_card_parts::is_http_url(url)
}

fn has_url_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_windows_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn is_local_file_url(s: &str) -> bool {
    let Some(head) = s.get(..8) else {
        return false;
    };
    let tail = &s.as_bytes()[8..];
    head.eq_ignore_ascii_case("file:///") && !tail.starts_with(b"/") && !tail.starts_with(b"\\")
}

/// Returns `true` when `href` names a file rather than a web resource or in-note anchor
/// (`preview-markdown-links.ts:97-105`), rejecting remote `file://host/` and UNC paths.
pub fn is_file_href(href: &str) -> bool {
    let raw = href.trim();
    if raw.is_empty()
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || raw.starts_with('#')
        || raw.starts_with("//")
        || raw.starts_with("\\\\")
        || raw.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("www."))
    {
        return false;
    }
    if raw
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return is_local_file_url(raw);
    }
    !has_url_scheme(raw) || is_windows_drive(raw)
}

/// Returns `true` when a non-HTTP link should be clickable inside a file preview.
pub(crate) fn admits_link(url: &str) -> bool {
    if !is_active() {
        return false;
    }
    let raw = url.trim();
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    (raw.starts_with('#') && raw.len() > 1) || is_file_href(raw)
}

/// Heading `(font_size_px, line_height_px, weight)` matching `MD_TAG_CLASSES` (`preview-file.tsx`).
pub(crate) fn heading_style(level: u8) -> (f32, f32, FontWeight) {
    match level {
        1 => (30.0, 37.5, FontWeight::BOLD),
        2 => (24.0, 33.0, Theme::weight_semibold()),
        3 => (20.0, 27.5, Theme::weight_semibold()),
        4 => (16.0, 22.0, Theme::weight_semibold()),
        _ => (
            font_size::PORTAL_TYPE_BODY_SIZE,
            19.6,
            Theme::weight_semibold(),
        ),
    }
}

fn block_margins(block: &Block) -> (f32, f32) {
    match block {
        Block::Heading { level: 1, .. } => (24.0, 12.0),
        Block::Heading { level: 2, .. } => (20.0, 10.0),
        Block::Heading { level: 3, .. } => (16.0, 8.0),
        Block::Heading { .. } => (12.0, 8.0),
        Block::Rule => (24.0, 24.0),
        _ => (0.0, 16.0),
    }
}

/// Renders one top-level block `blocks[index]` for a virtualized Markdown file preview.
pub fn render_block(
    blocks: &[Block],
    index: usize,
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    on_action: impl Fn(TranscriptAction, &mut Window, &mut App) + 'static,
) -> Div {
    let Some(block) = blocks.get(index) else {
        return div();
    };
    if is_empty_code_block(block) {
        return div();
    }
    let _scope = Scope::enter();
    let _media = media::enter_attachment_index(state);
    let handler: ActionHandler = Rc::new(on_action);
    let mut ctx = BlockRenderCtx {
        message_id: id_prefix,
        code_index: index,
        state,
        theme,
        handler: &handler,
        bounds_sink: None,
    };
    let prev = blocks[..index]
        .iter()
        .rev()
        .find(|b| !is_empty_code_block(b));
    let mt = prev.map_or(0.0, |p| block_margins(p).1.max(block_margins(block).0));
    let key = format!("{id_prefix}-b{index}");
    let body = without_selection(|| draw_block(block, &key, &mut ctx));
    let mut wrap = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(BODY_LINE_HEIGHT_PX))
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary());
    if mt > 0.0 {
        wrap = wrap.mt(px(mt));
    }
    wrap.child(body)
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE20..=0xFE2F
    )
}

/// Computes the anchor slug for heading text (`preview-markdown-links.ts:25-34`).
pub fn heading_slug(text: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in text.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || is_combining_mark(ch) || ch == '_' {
            out.push(ch);
            dash = false;
        } else if (ch == '-' || ch == ' ') && !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Collects `(slug, block_index)` pairs for top-level headings, numbering duplicates `slug-1`, …
pub fn heading_slugs(blocks: &[Block]) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        let Block::Heading { inlines, .. } = block else {
            continue;
        };
        let base = heading_slug(&flatten_inline_plain(inlines));
        if base.is_empty() {
            continue;
        }
        let seen = counts.entry(base.clone()).or_insert(0);
        let slug = if *seen == 0 {
            base
        } else {
            format!("{base}-{seen}")
        };
        *seen += 1;
        out.push((slug, idx));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::Inline;
    use crate::markdown_render::shared_link_click;

    #[test]
    fn file_href_and_admit_rules_match_preview_markdown_links() {
        for good in [
            "other.md",
            "./sub/note.md",
            "../sibling.md",
            "/vault/a.md",
            "C:\\notes\\a.md",
            "file:///vault/a.md",
            "sub/my%20note.md#sec",
        ] {
            assert!(is_file_href(good), "expected file href: {good}");
        }
        for bad in [
            "",
            "   ",
            "#section",
            "//example.com/a.md",
            "\\\\server\\share\\a.md",
            "www.example.com",
            "https://example.com/a.md",
            "javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:text/html,<script>",
            "mailto:a@example.test",
            "file://evil.example/a.md",
            "file:////unc/a.md",
            "a\nb.md",
        ] {
            assert!(!is_file_href(bad), "expected non-file href: {bad}");
        }
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        assert!(shared_link_click("../other.md", &handler).is_none());
        assert!(shared_link_click("#intro", &handler).is_none());
        {
            let _scope = Scope::enter();
            assert!(shared_link_click("../other.md", &handler).is_some());
            assert!(shared_link_click("#intro", &handler).is_some());
            assert!(shared_link_click("javascript:alert(1)", &handler).is_none());
            assert!(shared_link_click("file://evil.example/a.md", &handler).is_none());
            assert!(shared_link_click("mailto:a@example.test", &handler).is_none());
            assert!(shared_link_click("#", &handler).is_none());
        }
    }

    #[test]
    fn parse_allows_parent_images_only_in_document_scope_and_strips_scripts() {
        let md = "![up](../img/chart.png)\n\n<script>alert(1)</script>\n\n> Quoted";
        let chat = crate::markdown::parse_markdown(md);
        assert!(matches!(
            &chat[0],
            Block::Paragraph(inlines) if matches!(inlines.as_slice(), [Inline::Text(_)])
        ));
        let doc = parse(md);
        assert!(matches!(
            &doc[0],
            Block::Paragraph(inlines) if matches!(
                inlines.as_slice(),
                [Inline::Image { url, .. }] if url == "../img/chart.png"
            )
        ));
        assert!(!format!("{doc:?}").contains("alert(1)"));
        assert!(!format!("{doc:?}").contains('“'));
    }

    #[test]
    fn heading_slugs_match_toc_rules_and_deduplicate() {
        let blocks =
            parse("## Managed Tiered KV Cache\n\n## Intro\n\n### Intro!\n\n## foo_bar -- b");
        assert_eq!(
            heading_slugs(&blocks),
            vec![
                ("managed-tiered-kv-cache".to_owned(), 0),
                ("intro".to_owned(), 1),
                ("intro-1".to_owned(), 2),
                ("foo_bar-b".to_owned(), 3),
            ]
        );
    }

    struct Doc(Vec<Block>, Rc<Cell<f32>>);

    impl gpui::Render for Doc {
        fn render(
            &mut self,
            _: &mut Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let (state, theme) = (TranscriptState::default(), Theme::dark());
            let parts = (0..self.0.len()).map(|i| {
                let act = |_, _: &mut Window, _: &mut App| {};
                render_block(&self.0, i, "doc", &state, &theme, act)
            });
            let tall = self.1.clone();
            div()
                .on_children_prepainted(move |b, _, _| tall.set(f32::from(b[0].size.height)))
                .child(div().w(gpui::px(500.0)).children(parts))
        }
    }

    /// `preview-file.tsx` draws a file at fixed sizes and plays nothing in it.
    #[gpui::test]
    fn a_file_ignores_the_chat_text_size_and_has_no_player(cx: &mut gpui::TestAppContext) {
        let mut height = |percent: u16, available: bool, text: &str| {
            let tall = Rc::new(Cell::new(0.0));
            let (blocks, seen) = (parse(text), tall.clone());
            let (_, vcx) = cx.add_window_view(|_, _| Doc(blocks, seen));
            let view = crate::media_player::MediaView {
                available,
                ..Default::default()
            };
            vcx.update(|window, cx| {
                scale::set_chat_text_percent(percent);
                crate::media_player::set_media_view(view);
                window.refresh();
                let _ = window.draw(cx);
                assert_eq!(scale::chat_text_percent(), percent, "chats keep their size");
            });
            tall.get()
        };
        let text = "# Title\n\nSome words with `code`.\n\n- one\n- two\n\n```rust\nlet a = 1;\n```\n\n\
                    | a | b |\n|---|---|\n| 1 | 2 |\n";
        let normal = height(110, false, text);
        assert!(normal > 100.0, "{normal}");
        assert!((height(175, false, text) - normal).abs() < 0.5);
        let song = "[song](file:///tmp/song.mp3)";
        let line = height(110, false, song);
        assert!((height(110, true, song) - line).abs() < 0.5);
    }
}
