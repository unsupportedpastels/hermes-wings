//! Extended markdown parsing/rendering (strikethrough, task lists, callouts, footnotes,
//! visible horizontal rules) and rich non-image attachment card helpers.

use std::rc::Rc;
use wings_ui::scale::{chat_px, px};

use gpui::{
    Div, ElementId, Hsla, InteractiveElement, MouseButton, ParentElement, Pixels, Point,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{BadgeStyle, BadgeTone, badge};
use wings_ui::icon::icon;

use crate::hover::ChipBoundsMap;
use crate::link_card_parts::is_http_url;
use crate::markdown::notes::{Note, note, note_text};
use crate::markdown::{Block, Inline};
use crate::markdown_render::{BlockRenderCtx, render_blocks_seq, render_inlines};
use crate::model::{
    ActionHandler, MessageAttachment, TranscriptAction, TranscriptState, on_click_action,
};

/// Maximum byte length accepted for an inline footnote identifier (`[^id]`).
const MAX_FOOTNOTE_ID_BYTES: usize = 64;
/// Tinted callout card background opacity applied over the semantic accent color.
const CALLOUT_BG_OPACITY: f32 = 0.08;
/// Square task-list checkbox indicator dimension (`14px`).
const TASK_BOX_SIZE_PX: f32 = 13.0;
const TASK_BOX_RADIUS_PX: f32 = 2.5;
/// Space from the box to its text; the list adds its own 2px.
const TASK_BOX_GAP_PX: f32 = 1.0;
/// Top inset aligning a `14px` checkbox with the `22.4px` body line height.
const TASK_BOX_TOP_OFFSET_PX: f32 = 3.0;
/// Maximum width of a rich non-image file attachment card.
const FILE_CARD_MAX_WIDTH_PX: f32 = 280.0;

/// Supported alert/callout blockquote variants (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`,
/// `[!WARNING]`, `[!CAUTION]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalloutKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

/// Shared rendering context passed into list and inline extension builders.
#[derive(Clone, Copy)]
pub(crate) struct InlineRenderCtx<'a> {
    pub(crate) state: &'a TranscriptState,
    pub(crate) theme: &'a Theme,
    pub(crate) handler: &'a ActionHandler,
    pub(crate) bounds_sink: Option<&'a ChipBoundsMap>,
}

/// Finds the closing offset of `delim` starting at `base` in `input`, skipping escapes
/// and matching backtick code spans.
pub(super) fn find_delim_close(
    input: &str,
    base: usize,
    delim: &str,
    require_word_boundary: bool,
    ticks: &mut Option<Vec<usize>>,
) -> Option<usize> {
    let (rest, dbytes) = (&input[base..], delim.as_bytes());
    let (bytes, dch, dlen) = (rest.as_bytes(), dbytes[0], dbytes.len());
    let (mut open_single, mut pos) = (false, 0);
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos += 2;
            continue;
        }
        if bytes[pos] == b'`' {
            let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            pos = super::find_backtick_close(input.as_bytes(), base + pos, ticks)
                .map_or(pos + run, |e| e - base + run);
            continue;
        }
        if bytes[pos..].starts_with(dbytes) {
            if dch == b'~' {
                let run = bytes[pos..].iter().take_while(|&&b| b == b'~').count();
                if run != dlen {
                    pos += run;
                    continue;
                }
            }
            let after_pos = pos + dlen;
            // Inside `***hi***` or `**a *b***`, leave the leading char to close the inner run.
            if dlen == 2
                && dch != b'~'
                && open_single
                && bytes.get(after_pos) == Some(&dch)
                && bytes.get(after_pos + 1) != Some(&dch)
            {
                pos += 1;
                continue;
            }
            let inner = &rest[..pos];
            let after = &rest[after_pos..];
            let boundary_ok =
                !require_word_boundary || !after.chars().next().is_some_and(char::is_alphanumeric);
            if !inner.is_empty() && !inner.ends_with(char::is_whitespace) && boundary_ok {
                return Some(pos);
            }
            pos = after_pos;
            continue;
        }
        if dlen == 2 && dch != b'~' && bytes[pos] == dch {
            open_single = !open_single;
        }
        pos += 1;
    }
    None
}

/// Parses a `~~...~~` strikethrough span starting at `pos`, returning `(node, consumed_bytes)`.
/// Rejects single `~`, runs of 3+ `~`, whitespace-padded spans, and unclosed runs.
pub(super) fn try_parse_strike(
    input: &str,
    pos: usize,
    depth: usize,
    no_strike: &mut bool,
    ticks: &mut Option<Vec<usize>>,
) -> Option<(Inline, usize)> {
    let run = input.as_bytes()[pos..]
        .iter()
        .take_while(|&&b| b == b'~')
        .count();
    if run != 2 || *no_strike || depth >= super::MAX_INLINE_DEPTH {
        return None;
    }
    let inner_rest = &input[pos + 2..];
    if inner_rest.starts_with(char::is_whitespace) {
        return None;
    }
    if let Some(end) = find_delim_close(input, pos + 2, "~~", false, ticks) {
        let nodes = super::parse_inlines_depth(&inner_rest[..end], depth + 1);
        return Some((Inline::Strikethrough(nodes), 2 + end + 2));
    }
    *no_strike = true;
    None
}

/// Parses an inline footnote reference `[^id]` at `pos`, returning `(id, consumed_bytes)`.
pub(crate) fn parse_footnote_ref(input: &str, pos: usize) -> Option<(&str, usize)> {
    let rest = input.get(pos..)?.strip_prefix("[^")?;
    for (idx, ch) in rest.char_indices() {
        if idx > MAX_FOOTNOTE_ID_BYTES {
            return None;
        }
        if ch == ']' {
            return (!rest[..idx].is_empty()).then_some((&rest[..idx], 2 + idx + 1));
        }
        if ch.is_whitespace() || ch == '[' || ch.is_control() {
            return None;
        }
    }
    None
}

/// Parses a footnote definition header `[^id]: body` with at most 3 leading spaces.
pub(crate) fn parse_footnote_def(line: &str) -> Option<(&str, &str)> {
    let trimmed = super::strip_indent3(line)?;
    let (id, consumed) = parse_footnote_ref(trimmed, 0)?;
    let after_colon = trimmed.get(consumed..)?.strip_prefix(':')?;
    if !after_colon.is_empty() && !after_colon.starts_with([' ', '\t']) {
        return None;
    }
    Some((id, after_colon.trim()))
}

/// Collects a footnote definition block (including 2-space indented continuation lines).
pub(super) fn parse_footnote_block(lines: &[&str], i: &mut usize) -> Option<Block> {
    let (id, first) = parse_footnote_def(lines[*i])?;
    let mut buf = first.to_owned();
    *i += 1;
    while *i < lines.len() && lines[*i].starts_with("  ") && !super::starts_block(lines, *i) {
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(lines[*i].trim());
        *i += 1;
    }
    Some(Block::Footnote {
        id: id.to_owned(),
        inlines: super::parse_inlines(&buf),
    })
}

/// Parses a leading `[!NOTE]` / `[!TIP]` / `[!IMPORTANT]` / `[!WARNING]` / `[!CAUTION]`
/// callout tag (ASCII case-insensitive), returning `(kind, optional_inline_tail)`.
pub(crate) fn parse_callout_marker(line: &str) -> Option<(CalloutKind, &str)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("[!")?;
    let close = rest.find(']')?;
    let after = &rest[close + 1..];
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return None;
    }
    let tag = &rest[..close];
    let kind = if tag.eq_ignore_ascii_case("NOTE") {
        CalloutKind::Note
    } else if tag.eq_ignore_ascii_case("TIP") {
        CalloutKind::Tip
    } else if tag.eq_ignore_ascii_case("IMPORTANT") {
        CalloutKind::Important
    } else if tag.eq_ignore_ascii_case("WARNING") {
        CalloutKind::Warning
    } else if tag.eq_ignore_ascii_case("CAUTION") {
        CalloutKind::Caution
    } else {
        return None;
    };
    Some((kind, after.trim()))
}

/// Builds either [`Block::Callout`] (when the first quoted line carries a recognized tag)
/// or a standard [`Block::Blockquote`], preserving `MAX_BLOCKQUOTE_DEPTH`.
pub(super) fn build_blockquote(
    quoted: &[&str],
    depth: usize,
    parse_lines: impl FnOnce(&[&str], usize) -> Vec<Block>,
) -> Block {
    let parse_body = |body: &[&str]| {
        if body.is_empty() {
            Vec::new()
        } else if depth < super::MAX_BLOCKQUOTE_DEPTH {
            parse_lines(body, depth + 1)
        } else {
            vec![Block::Paragraph(super::parse_inlines(&body.join("\n")))]
        }
    };
    if let Some((&first, tail)) = quoted.split_first()
        && let Some((kind, inline_tail)) = parse_callout_marker(first)
    {
        let mut body = Vec::with_capacity(tail.len() + usize::from(!inline_tail.is_empty()));
        if !inline_tail.is_empty() {
            body.push(inline_tail);
        }
        body.extend_from_slice(tail);
        return Block::Callout {
            kind,
            blocks: parse_body(&body),
        };
    }
    Block::Blockquote(parse_body(quoted))
}

/// Strips a leading `[ ] `, `[x] `, or `[X] ` task-list prefix from a bullet item's inlines.
/// Returns `Some((checked, remaining_inlines))` for task items and `None` for normal bullets.
pub(crate) fn split_task_item(item: &[Inline]) -> Option<(bool, Vec<Inline>)> {
    let (first, tail) = item.split_first()?;
    let Inline::Text(text) = first else {
        return None;
    };
    let (checked, rest) = if let Some(r) = text.strip_prefix("[ ] ") {
        (false, r)
    } else if let Some(r) = text
        .strip_prefix("[x] ")
        .or_else(|| text.strip_prefix("[X] "))
    {
        (true, r)
    } else if tail.is_empty() && text == "[ ]" {
        (false, "")
    } else if tail.is_empty() && (text == "[x]" || text == "[X]") {
        (true, "")
    } else {
        return None;
    };
    let mut out = Vec::with_capacity(item.len());
    if !rest.is_empty() {
        out.push(Inline::Text(rest.to_owned()));
    }
    out.extend_from_slice(tail);
    Some((checked, out))
}

/// A horizontal rule: a pause between blocks with no line, as Desktop shows it
/// (`markdown-text.tsx:750`). Its margins collapse into those of the blocks around it.
pub(crate) fn render_rule() -> Div {
    div().flex_none().w_full()
}

/// Renders an inline strikethrough span with line-through text decoration.
pub(crate) fn render_strikethrough(
    inner: &[Inline],
    id_prefix: &str,
    ctx: InlineRenderCtx<'_>,
) -> Div {
    render_inlines(
        inner,
        id_prefix,
        ctx.state,
        ctx.theme,
        ctx.handler,
        ctx.bounds_sink,
    )
    .w_auto()
    .line_through()
}

/// How far a footnote number stands above its line (`top: -0.5em`).
const NOTE_RAISE_PX: f32 = 7.0;
/// Size of the arrow, about that of the character `↩`.
const NOTE_BACK_PX: f32 = 15.0;
/// About one space, before each way back.
const NOTE_BACK_GAP_PX: f32 = 2.0;

/// Renders a footnote number in the text, or the way back after a note.
pub(crate) fn render_footnote_ref(id: &str, theme: &Theme) -> Div {
    let raised = |text: &str| {
        div()
            .relative()
            .top(px(-NOTE_RAISE_PX))
            .child(SharedString::from(text.to_owned()))
    };
    let mark = div()
        .flex_none()
        .flex()
        .line_height(chat_px(20.0))
        .text_color(theme.text_brand());
    match note(id) {
        Note::Number(number) => mark.child(raised(number)),
        Note::Back(nth) => mark
            .pl(px(NOTE_BACK_GAP_PX))
            .items_center()
            .child(icon(Icon::ArrowBackUp, NOTE_BACK_PX, theme.text_brand()))
            .children(nth.map(raised)),
        Note::Unknown(_) => div().flex_none().child(SharedString::from(note_text(id))),
    }
}

/// Renders a footnote as a numbered item under the reply.
pub(crate) fn render_footnote_def(
    id: &str,
    inlines: &[Inline],
    id_prefix: &str,
    ctx: &BlockRenderCtx<'_>,
) -> Div {
    let body = render_inlines(
        inlines,
        id_prefix,
        ctx.state,
        ctx.theme,
        ctx.handler,
        ctx.bounds_sink,
    );
    div()
        .flex()
        .items_start()
        .gap(px(super::list::LIST_ITEM_INSET_PX))
        .w_full()
        .min_w_0()
        .debug_selector(|| "transcript-footnote".to_owned())
        .child(super::list::build_marker(
            note_text(id).parse().ok(),
            ctx.theme,
        ))
        .child(body.flex_1().min_w_0())
}

/// Returns `(label, icon, accent_color)` for a [`CalloutKind`] using only theme tokens.
pub(crate) fn callout_style(kind: CalloutKind, theme: &Theme) -> (&'static str, Icon, Hsla) {
    match kind {
        CalloutKind::Note => ("NOTE", Icon::Info, theme.text_brand()),
        CalloutKind::Tip => ("TIP", Icon::Lightbulb, theme.status_success()),
        CalloutKind::Important => ("IMPORTANT", Icon::Error, theme.pr_merged()),
        CalloutKind::Warning => ("WARNING", Icon::Warning, theme.status_warning()),
        CalloutKind::Caution => ("CAUTION", Icon::Error, theme.text_danger()),
    }
}

/// Renders a tinted callout card with a colored left accent bar, header label, and body.
pub(crate) fn render_callout(
    kind: CalloutKind,
    blocks: &[Block],
    id_prefix: &str,
    ctx: &mut BlockRenderCtx<'_>,
) -> Div {
    let (label, glyph, accent) = callout_style(kind, ctx.theme);
    let header = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
        .line_height(chat_px(16.0))
        .font_weight(Theme::weight_semibold())
        .text_color(accent)
        .child(icon(glyph, 13.0, accent))
        .child(SharedString::new_static(label));
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .w_full()
        .min_w_0()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(accent.opacity(CALLOUT_BG_OPACITY))
        .border_l_2()
        .border_color(accent)
        .debug_selector(|| "transcript-callout".to_owned())
        .child(header)
        .when(!blocks.is_empty(), |el| {
            el.child(render_blocks_seq(blocks, id_prefix, ctx))
        })
}

/// The box of a task, as a browser draws one that cannot be changed.
pub(crate) fn build_task_checkbox(checked: bool, theme: &Theme) -> Div {
    let gray = theme.text_primary();
    let box_el = div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(TASK_BOX_SIZE_PX))
        .rounded(px(TASK_BOX_RADIUS_PX))
        .border_1()
        .border_color(gray.opacity(0.4))
        .bg(gray.opacity(if checked { 0.45 } else { 0.2 }))
        .when(checked, |el| {
            el.child(icon(Icon::Check, 10.0, theme.page_background()))
        });
    div()
        .flex_none()
        .pt(px(TASK_BOX_TOP_OFFSET_PX))
        .mr(px(TASK_BOX_GAP_PX))
        .child(box_el)
}

/// Resolved presentation metadata for a non-image file attachment card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileAttachmentMeta {
    pub(crate) name: String,
    pub(crate) ext_pill: Option<String>,
    pub(crate) size_label: Option<String>,
    pub(crate) icon: Icon,
}

fn is_size_badge(raw: &str) -> bool {
    raw.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

fn extract_extension(label: &str) -> Option<String> {
    let clean = label.split(['?', '#']).next().unwrap_or(label).trim();
    let base = clean.rsplit(['/', '\\']).next().unwrap_or(clean);
    let (stem, ext) = base.rsplit_once('.')?;
    let ok = !stem.is_empty()
        && (1..=8).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then(|| ext.to_ascii_uppercase())
}

fn display_filename(label: &str) -> String {
    let trimmed = label.trim();
    let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let base = clean
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    if base.is_empty() {
        "file".to_owned()
    } else {
        base.to_owned()
    }
}

fn icon_for_file(ext: Option<&str>, badge_raw: Option<&str>) -> Icon {
    let is_audio_ext = matches!(
        ext,
        Some("MP3" | "WAV" | "OGG" | "OPUS" | "FLAC" | "M4A" | "AAC" | "WEBA")
    );
    let is_video_ext = matches!(ext, Some("MP4" | "MOV" | "WEBM" | "MKV" | "AVI" | "M4V"));
    let is_doc_ext = matches!(
        ext,
        Some(
            "PDF"
                | "TXT"
                | "MD"
                | "DOC"
                | "DOCX"
                | "RTF"
                | "CSV"
                | "TSV"
                | "JSON"
                | "YAML"
                | "YML"
                | "TOML"
                | "XML"
                | "HTML"
                | "LOG"
                | "XLS"
                | "XLSX"
                | "PPT"
                | "PPTX"
        )
    );
    let is_archive_ext = matches!(
        ext,
        Some("ZIP" | "TAR" | "GZ" | "TGZ" | "BZ2" | "XZ" | "ZST" | "7Z" | "RAR")
    );
    if is_audio_ext || badge_raw.is_some_and(|b| b.eq_ignore_ascii_case("audio")) {
        Icon::AudioWaveform
    } else if is_video_ext || badge_raw.is_some_and(|b| b.eq_ignore_ascii_case("video")) {
        Icon::Play
    } else if is_doc_ext {
        Icon::FileText
    } else if is_archive_ext {
        Icon::Archive
    } else {
        Icon::Paperclip
    }
}

/// Derives truncated display name, uppercase extension pill, optional size label, and
/// kind-appropriate icon from a non-image [`MessageAttachment`].
pub(crate) fn classify_file_attachment(att: &MessageAttachment) -> FileAttachmentMeta {
    let badge_raw = att
        .badge
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let size_label = badge_raw.filter(|b| is_size_badge(b)).map(str::to_owned);
    let ext = extract_extension(&att.label);
    let ext_pill = ext.clone().or_else(|| {
        badge_raw
            .filter(|b| !is_size_badge(b))
            .map(str::to_ascii_uppercase)
    });
    let glyph = icon_for_file(ext.as_deref(), badge_raw);
    FileAttachmentMeta {
        name: display_filename(&att.label),
        ext_pill,
        size_label,
        icon: glyph,
    }
}

/// Builds a clickable rich non-image attachment card with icon tile, truncated filename,
/// optional formatted size subtitle, and uppercase extension pill.
pub(crate) fn build_file_attachment_card(
    id_prefix: &str,
    idx: usize,
    att: &MessageAttachment,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let meta = classify_file_attachment(att);
    let hover_bg = theme.control_hover();
    let card_id = ElementId::Name(SharedString::from(format!("{id_prefix}-att{idx}")));
    let icon_tile = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(px(24.0))
        .h(px(24.0))
        .rounded(px(radius::PORTAL_RADIUS_CHIP))
        .bg(theme.badge_neutral_fill())
        .child(icon(meta.icon, 13.0, theme.text_secondary()));
    let text_col = div()
        .flex()
        .flex_col()
        .min_w_0()
        .flex_shrink(1.0)
        .gap(px(1.0))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(chat_px(font_size::PORTAL_TYPE_META_SIZE))
                .line_height(chat_px(16.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(SharedString::from(meta.name)),
        )
        .when_some(meta.size_label, |el, size| {
            el.child(
                div()
                    .text_size(chat_px(10.5))
                    .line_height(chat_px(13.0))
                    .text_color(theme.text_tertiary())
                    .child(SharedString::from(size)),
            )
        });
    div()
        .id(card_id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.0))
        .max_w(px(FILE_CARD_MAX_WIDTH_PX))
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .bg(theme.card_inline())
        .border_1()
        .border_color(theme.border_hairline())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(
            handler,
            TranscriptAction::OpenAttachment(att.id.clone()),
        ))
        .debug_selector(|| "transcript-file-attachment-card".to_owned())
        .child(icon_tile)
        .child(text_col)
        .when_some(meta.ext_pill, |el, ext| {
            el.child(badge(ext, BadgeTone::Neutral, BadgeStyle::FormatTag, theme))
        })
}

/// Returns `true` for `http(s)://` URLs, strictly bounded raster `data:image/*;base64,` URLs,
/// or relative/local paths without `..` traversal, protocol-relative prefixes, backslashes,
/// alternate schemes, whitespace, or control chars.
pub(crate) fn is_safe_image_url(url: &str) -> bool {
    let bad_ch = |c: char| c.is_control() || c.is_whitespace();
    if url.is_empty() || url.chars().any(bad_ch) {
        return false;
    }
    if is_http_url(url) || crate::markdown_render::media::is_safe_data_image_url(url) {
        return true;
    }
    let doc = crate::file_markdown::is_active();
    let path = url.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if doc && lower.starts_with("file:///") && !lower[8..].starts_with(['/', '\\']) {
        return true;
    }
    let bad = |s: &str| !doc && matches!(s, ".." | "%2e%2e" | "%2e." | ".%2e");
    let mut segs = lower.split('/');
    let first = segs.next().unwrap_or("");
    let enc_sep = !doc && (lower.contains("..%2f") || lower.contains("..%5c"));
    let ok = !url.starts_with("//") && !url.contains('\\') && !path.is_empty() && !enc_sep;
    ok && !first.contains(':') && !bad(first) && !segs.any(bad)
}

/// Resolves `(display_label, muted_badge, is_http)` for an inline markdown image chip.
pub(crate) fn image_chip_meta(alt: &str, url: &str) -> (String, Option<String>, bool) {
    if let Some((_, badge, _)) = crate::markdown_render::media::parse_data_image_header(url) {
        let lbl = match alt.trim() {
            "" => "image".to_owned(),
            s => s.to_owned(),
        };
        return (lbl, Some(badge.to_owned()), false);
    }
    let rest = is_http_url(url)
        .then_some(url)
        .and_then(|u| u.split_once("://"));
    let clean = |s: &str| match display_filename(s) {
        n if n == "file" || n == "/" => "image".to_owned(),
        n => n,
    };
    let (fallback, meta) = if let Some((_, r)) = rest {
        let p = r.split(['?', '#']).next().unwrap_or("");
        let (auth, tail) = p.split_once('/').unwrap_or((p, ""));
        let hp = auth.rsplit_once('@').map_or(auth, |(_, x)| x);
        let host = match hp.strip_prefix('[') {
            Some(a) => a.split(']').next(),
            None => hp.split(':').next(),
        };
        let leaf = tail.trim_end_matches('/');
        let fb = match leaf {
            "" => "image".into(),
            s => clean(s),
        };
        (fb, host.filter(|h| !h.is_empty()).map(str::to_owned))
    } else {
        let ext = extract_extension(url).unwrap_or_else(|| "IMG".into());
        (clean(url), Some(ext))
    };
    let lbl = match alt.trim() {
        "" => fallback,
        s => s.to_owned(),
    };
    (lbl, meta, rest.is_some())
}

/// Returns the click action for an inline image chip (`OpenUrlExternal` for HTTP(S) only).
pub(crate) fn image_chip_action(url: &str) -> Option<TranscriptAction> {
    is_http_url(url).then(|| TranscriptAction::OpenUrlExternal(url.to_owned()))
}

/// Builds the action for a right-click on an image from its URL, alt text, and position.
pub(crate) type ImageMenuAction = fn(String, String, Point<Pixels>) -> TranscriptAction;

/// Right-click action for markdown images; `None` leaves them without an image menu.
pub(crate) const IMAGE_MENU_ACTION: Option<ImageMenuAction> = Some(TranscriptAction::OpenImageMenu);

pub(crate) fn is_served_image(url: &str) -> bool {
    is_http_url(url)
        || url.starts_with("/api/")
        || crate::markdown_render::media::is_safe_data_image_url(url)
}

/// Adds the image right-click menu to `el` when `make` is set and `url` is one the host can
/// open, copy, or save: `http(s)://`, a gateway `/api/` path, or a raster `data:` URL.
pub(crate) fn with_image_menu(
    el: Stateful<Div>,
    url: &str,
    alt: &str,
    h: &ActionHandler,
    make: Option<ImageMenuAction>,
) -> Stateful<Div> {
    let Some(make) = make.filter(|_| is_served_image(url)) else {
        return el;
    };
    attach_image_menu(el, url, alt, h, make)
}

/// Adds the image right-click menu to `el` for any non-empty cached image target (such as an
/// attachment id or tool-drawer preview key). The host omits rows that have no bytes or address.
pub(crate) fn with_cached_image_menu(
    el: Stateful<Div>,
    target: &str,
    label: &str,
    h: &ActionHandler,
) -> Stateful<Div> {
    if target.trim().is_empty() {
        return el;
    }
    attach_image_menu(el, target, label, h, TranscriptAction::OpenImageMenu)
}

fn attach_image_menu(
    el: Stateful<Div>,
    target: &str,
    label: &str,
    h: &ActionHandler,
    make: ImageMenuAction,
) -> Stateful<Div> {
    let (h, target, label) = (Rc::clone(h), target.to_owned(), label.to_owned());
    el.on_mouse_down(MouseButton::Right, move |ev, window, cx| {
        cx.stop_propagation();
        h(make(target.clone(), label.clone(), ev.position), window, cx);
    })
}

/// Renders a compact inline markdown image chip (`Icon::Image`, alt/filename, muted host/badge).
pub(crate) fn render_image_chip(
    id: &str,
    alt: &str,
    url: &str,
    t: &Theme,
    h: &ActionHandler,
) -> Stateful<Div> {
    let (label, meta, _) = image_chip_meta(alt, url);
    let (hover, ink) = (t.control_hover(), t.text_tertiary());
    let (r, fs) = (radius::PORTAL_RADIUS_CHIP, font_size::PORTAL_TYPE_META_SIZE);
    let mut el = div().id(ElementId::Name(format!("{id}-img").into()));
    el = el.flex_none().flex().items_center().gap(px(6.0));
    el = el.max_w(px(260.0)).px(px(8.0)).py(px(2.0));
    el = el.rounded(px(r)).bg(t.card_inline());
    el = el.border_1().border_color(t.border_hairline());
    el = el.text_size(chat_px(fs)).line_height(chat_px(18.0));
    el = el
        .text_color(t.text_primary())
        .on_mouse_down(MouseButton::Left, crate::model::stop_selection_press);
    if let Some(a) = image_chip_action(url) {
        let on_clk = on_click_action(h, a);
        el = el
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(on_clk);
    }
    let glyph = icon(Icon::Image, 13.0, t.text_secondary());
    let mut text = div().min_w_0().flex_shrink(1.0).truncate();
    text = text.child(SharedString::from(label));
    el = el.child(div().flex_none().child(glyph)).child(text);
    if let Some(b) = meta {
        let mut tag = div().flex_none().text_size(chat_px(10.5));
        tag = tag.text_color(ink).child(b);
        el = el.child(tag);
    }
    el = with_image_menu(el, url, alt, h, IMAGE_MENU_ACTION);
    el.debug_selector(|| "transcript-inline-image-chip".into())
}

#[path = "markdown_html.rs"]
mod html;

#[cfg(test)]
#[path = "markdown_ext_menu_tests.rs"]
pub(crate) mod menu_tests;

pub(super) use html::parse_raw_html_token;
