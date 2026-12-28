//! Short display labels and atomic chip-span mapping for inline composer references
//! (`directive-text.tsx` `refChipLabel`, `session-refs.ts`, `rich-editor.ts`).
//!
//! Raw wire text (`@file:path`, `@url:https://...`, `/help`, etc.) always stays untouched inside
//! [`crate::draft::Draft`]; this module computes only the displayed label and source<->display
//! byte mapping stored in [`crate::session_titles::Shown`].

use std::ops::Range;

use gpui::{
    App, Bounds, Div, Font, Hsla, ParentElement, Pixels, SharedString, Styled, TextRun,
    TransformationMatrix, Window, div, font, point, size, svg,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::font_size;
use wings_ui::Theme;
use wings_ui::scale::{chat_px, design, px};
use wings_ui::theme::FONT_BODY;

use crate::input_element::{ShapeOptions, TextLayout};
use crate::refs::{ChipSpan, ChipTone, chip_spans};
use crate::session_titles::{self, ChipIcon, Shown};
use crate::view::chip_tone_colors;

/// Desktop `.ref > svg`: `0.875em` square glyph, `0.25em` `margin-inline-end` (`1.125em` slot),
/// `vertical-align: -0.1em`, `opacity: 0.8` (`styles.css:1016-1026`).
const ICON_SIZE_EM: f32 = 0.875;
const ICON_GAP_EM: f32 = 0.25;
const ICON_SLOT_EM: f32 = ICON_SIZE_EM + ICON_GAP_EM;
/// `baseline + 0.1em - 0.875em = baseline - 0.775em`.
const ICON_TOP_ABOVE_BASELINE_EM: f32 = ICON_SIZE_EM - 0.1;
const ICON_OPACITY: f32 = 0.8;
const NBSP: char = '\u{00A0}';
/// Five `U+00A0` glyphs in `WingsSans-Medium` (`5 * 0.224em = 1.120em` vs `1.125em`, `0.075 px` Δ at 15 px).
const DEFAULT_SPACER_COUNT: usize = 5;
const DEFAULT_SPACER: &str = "\u{00A0}\u{00A0}\u{00A0}\u{00A0}\u{00A0}";

/// Strips one layer of matching `` ` ``, `"`, or `'` wire-format quotes (`unquoteReferenceValue`).
pub(crate) fn unwrap_ref_value(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'`' | b'"' | b'\'')
        && bytes[0] == bytes[bytes.len() - 1]
    {
        raw.get(1..raw.len() - 1).unwrap_or(raw)
    } else {
        raw
    }
}

/// Full unquoted identifier for a `@kind:` tooltip (`rich-editor.ts:144-154`).
/// Slash commands (`slashChipElement`, `162-171`) and empty values carry no title.
pub(crate) fn chip_title(token: &str) -> Option<&str> {
    let rest = token.strip_prefix('@')?;
    let (_, raw) = rest.split_once(':')?;
    let id = unwrap_ref_value(raw);
    (!id.is_empty()).then_some(id)
}

/// Splits a `@session:` value into `(profile, session_id)` (`session-refs.ts:48-61`).
/// Session ids never contain `/`, so `<profile>/<id>` splits unambiguously; a trailing slash
/// leaves the whole trimmed string as `session_id` so callers reject it as malformed.
pub fn parse_session_ref(value: &str) -> (Option<&str>, &str) {
    let trimmed = value.trim();
    let Some((raw_profile, raw_id)) = trimmed.split_once('/') else {
        return (None, trimmed);
    };
    let profile = raw_profile.trim();
    let session_id = raw_id.trim();
    if session_id.is_empty() {
        (None, trimmed)
    } else {
        ((!profile.is_empty()).then_some(profile), session_id)
    }
}

/// Fallback label for `@session:<profile>/<id>` when no chat title is cached (`session-refs.ts:69`).
pub(crate) fn session_fallback_label(value: &str) -> String {
    let (_, session_id) = parse_session_ref(value);
    if session_id.is_empty() {
        return value.to_owned();
    }
    if session_id.chars().count() > 10 {
        let mut out: String = session_id.chars().take(8).collect();
        out.push('…');
        out
    } else {
        session_id.to_owned()
    }
}

/// Shortens an `http(s)` URL to `hostname[/path][?query]` without leading `www.`, port, fragment,
/// or a single trailing `/` (`directive-text.tsx:312-321`). Non-HTTP values pass through verbatim.
pub(crate) fn url_label(id: &str) -> String {
    let bytes = id.as_bytes();
    let rest = if bytes
        .get(..8)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"))
    {
        id.get(8..).unwrap_or_default()
    } else if bytes
        .get(..7)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
    {
        id.get(7..).unwrap_or_default()
    } else {
        return id.to_owned();
    };
    let (before_hash, _) = rest.split_once('#').unwrap_or((rest, ""));
    let (before_query, query) = before_hash
        .split_once('?')
        .map_or((before_hash, ""), |(a, b)| (a, b));
    let has_query = before_hash.contains('?');
    let (authority, path) = before_query.find('/').map_or((before_query, ""), |i| {
        (
            before_query.get(..i).unwrap_or(before_query),
            before_query.get(i..).unwrap_or_default(),
        )
    });
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(end) = host_port.strip_prefix('[').and_then(|s| s.find(']')) {
        host_port.get(..=end.saturating_add(1)).unwrap_or(host_port)
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    if host.is_empty() {
        return id.to_owned();
    }
    let host_lower = host.to_ascii_lowercase();
    let host_short = host_lower.strip_prefix("www.").unwrap_or(&host_lower);
    let mut tail = String::with_capacity(path.len() + query.len() + 2);
    if path.is_empty() {
        tail.push('/');
    } else {
        tail.push_str(path);
    }
    if has_query {
        tail.push('?');
        tail.push_str(query);
    }
    if tail.ends_with('/') {
        tail.pop();
    }
    let out = format!("{host_short}{tail}");
    if out.is_empty() { id.to_owned() } else { out }
}

/// Returns the visible short label for a hydrated chip token (`directive-text.tsx:303-326`).
pub fn chip_label(tone: ChipTone, token: &str) -> String {
    let val = || token.split_once(':').map(|(_, raw)| unwrap_ref_value(raw));
    match tone {
        ChipTone::Command | ChipTone::Skill | ChipTone::Theme => token.to_owned(),
        ChipTone::Terminal => match val() {
            Some("") => "terminal".to_owned(),
            Some(id) => id.to_owned(),
            None => token.to_owned(),
        },
        ChipTone::Session => match val() {
            Some(id) => {
                session_titles::known_title(token).unwrap_or_else(|| session_fallback_label(id))
            }
            None => token.to_owned(),
        },
        ChipTone::Url => val().map_or_else(|| token.to_owned(), url_label),
        ChipTone::File
        | ChipTone::Folder
        | ChipTone::Image
        | ChipTone::Tool
        | ChipTone::Line
        | ChipTone::Git => val().map_or_else(
            || token.to_owned(),
            |id| {
                id.strip_prefix("./")
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_owned()
            },
        ),
    }
}

fn overlaps_mark(range: &Range<usize>, marked: Option<&Range<usize>>) -> bool {
    marked.is_some_and(|m| m.start < range.end && range.start < m.end)
}

/// Computes the displayed string (if any chip changed length or bytes), the source<->display
/// [`Shown`] mapping for all hydrated atomic chips, and the mapped [`ChipSpan`] list in one scan.
///
/// Chips overlapping `marked` (active IME composition) stay raw and non-atomic so composition
/// ranges never jump under the input method.
pub(crate) fn build_display(
    text: &str,
    marked: Option<&Range<usize>>,
    spacer: &str,
) -> (Option<String>, Shown, Vec<ChipSpan>) {
    let mut shown = Shown::empty_current();
    let raw_chips = chip_spans(text);
    if raw_chips.is_empty() {
        return (None, shown, Vec::new());
    }
    let mut spans = Vec::with_capacity(raw_chips.len());
    let mut icons = Vec::with_capacity(raw_chips.len());
    let mut mapped_chips = Vec::with_capacity(raw_chips.len());
    let mut out: Option<String> = None;
    let mut from = 0usize;
    let mut out_len = 0usize;

    for chip in &raw_chips {
        if overlaps_mark(&chip.range, marked) || chip.range.start < from {
            continue;
        }
        let Some(token) = text.get(chip.range.clone()) else {
            continue;
        };
        let Some(prefix_gap) = text.get(from..chip.range.start) else {
            continue;
        };
        let label = chip_label(chip.tone, token);
        let unchanged = spacer.is_empty() && label == token;
        let gap = chip.range.start - from;
        if unchanged && out.is_none() {
            let start = out_len + gap;
            let end = start + token.len();
            spans.push((chip.range.clone(), start..end));
            mapped_chips.push(ChipSpan {
                range: start..end,
                tone: chip.tone,
            });
            from = chip.range.end;
            out_len = end;
            continue;
        }
        let buf = out.get_or_insert_with(|| {
            let cap = text
                .len()
                .saturating_add(raw_chips.len().saturating_mul(spacer.len()));
            let mut s = String::with_capacity(cap);
            s.push_str(text.get(..from).unwrap_or_default());
            s
        });
        buf.push_str(prefix_gap);
        let start = buf.len();
        buf.push_str(spacer);
        buf.push_str(&label);
        let end = buf.len();
        if !spacer.is_empty() {
            icons.push(ChipIcon {
                display_start: start,
                spacer_len: spacer.len(),
                src_start: chip.range.start,
                src_end: chip.range.end,
                tone: chip.tone,
            });
        }
        spans.push((chip.range.clone(), start..end));
        mapped_chips.push(ChipSpan {
            range: start..end,
            tone: chip.tone,
        });
        from = chip.range.end;
        out_len = end;
    }
    if let Some(buf) = out.as_mut() {
        buf.push_str(text.get(from..).unwrap_or_default());
    }
    shown.set_spans(spans, icons);
    (out, shown, mapped_chips)
}

/// Fast-path wrapper returning `(display_text, display_marked, shown, chips)` for `TextLayout::shape`.
pub(crate) fn build_display_for(
    text: &SharedString,
    marked: Option<&Range<usize>>,
    opts: &ShapeOptions,
    window: &Window,
) -> (SharedString, Option<Range<usize>>, Shown, Vec<ChipSpan>) {
    let raw = text.as_ref();
    let clamped_mark = marked.map(|r| {
        let s = raw.floor_char_boundary(r.start);
        let e = raw.floor_char_boundary(r.end).max(s);
        s..e
    });
    if opts.single_line || (!raw.contains('@') && !raw.contains('/')) {
        return (
            text.clone(),
            clamped_mark,
            Shown::empty_current(),
            Vec::new(),
        );
    }
    let spacer = spacer_for(&opts.font, opts.font_size, window);
    let (drawn, shown, chips) = build_display(raw, clamped_mark.as_ref(), &spacer);
    let out_text = drawn.map_or_else(|| text.clone(), SharedString::from);
    let out_mark = clamped_mark.map(|r| {
        let s = shown.to_display(r.start).min(out_text.len());
        let e = shown.to_display(r.end).min(out_text.len()).max(s);
        s..e
    });
    (out_text, out_mark, shown, chips)
}

/// Returns the display string with default icon spacers for `grown.rs` single-row width checks.
pub(crate) fn display_for_measure(text: &str) -> Option<String> {
    build_display(text, None, DEFAULT_SPACER).0
}

fn spacer_font() -> Font {
    let mut f = font(FONT_BODY);
    f.weight = Theme::weight_regular();
    f
}

/// Returns a non-breaking `U+00A0` spacer string whose advance matches `1.125em` in the spacer font.
pub(crate) fn spacer_for(body_font: &Font, fs: Pixels, window: &Window) -> String {
    let target = design(fs) * ICON_SLOT_EM;
    let count = if target.is_finite() && target > 0.0 {
        let probe = if body_font.family.as_ref() == FONT_BODY {
            body_font.clone()
        } else {
            spacer_font()
        };
        let ts = window.text_system();
        let fid = ts.resolve_font(&probe);
        ts.advance(fid, fs, NBSP)
            .ok()
            .map(|sz| design(sz.width))
            .filter(|&w| w.is_finite() && w > 0.5)
            .map_or(DEFAULT_SPACER_COUNT, |w| {
                (target / w).round().clamp(1.0, 16.0) as usize
            })
    } else {
        DEFAULT_SPACER_COUNT
    };
    if count == DEFAULT_SPACER_COUNT {
        DEFAULT_SPACER.to_owned()
    } else {
        NBSP.to_string().repeat(count)
    }
}

/// Switches spacer byte slices to `Wings Sans` Medium when a custom chat font is active, so every
/// icon slot keeps the exact `0.224em` NBSP width without tofu. No-op for the default body font.
pub(crate) fn apply_spacer_font(
    runs: Vec<TextRun>,
    body_font: &Font,
    icons: &[ChipIcon],
) -> Vec<TextRun> {
    if icons.is_empty() || body_font.family.as_ref() == FONT_BODY {
        return runs;
    }
    let sf = spacer_font();
    let mut out = Vec::with_capacity(runs.len() + icons.len());
    let mut icon_idx = 0usize;
    let mut pos = 0usize;
    for run in runs {
        let end = pos.saturating_add(run.len);
        let mut cur = pos;
        while let Some(ic) = icons.get(icon_idx)
            && ic.display_start.saturating_add(ic.spacer_len) <= cur
        {
            icon_idx += 1;
        }
        let mut k = icon_idx;
        while cur < end {
            if let Some(ic) = icons.get(k) {
                let s0 = ic.display_start;
                let s1 = s0.saturating_add(ic.spacer_len);
                if s0 >= end {
                    let mut tail = run.clone();
                    tail.len = end - cur;
                    out.push(tail);
                    break;
                }
                if cur < s0 {
                    let mut pre = run.clone();
                    pre.len = s0 - cur;
                    out.push(pre);
                    cur = s0;
                }
                let mid_end = end.min(s1);
                if mid_end > cur {
                    let mut sp = run.clone();
                    sp.len = mid_end - cur;
                    sp.font = sf.clone();
                    out.push(sp);
                    cur = mid_end;
                }
                if cur >= s1 {
                    k += 1;
                }
            } else {
                let mut tail = run.clone();
                tail.len = end - cur;
                out.push(tail);
                break;
            }
        }
        pos = end;
    }
    out
}

/// Returns `(atlas_cache_key, svg_bytes)` for `tone` matching Desktop `reference-kinds.ts`.
pub(crate) fn icon_asset(tone: ChipTone) -> (&'static str, &'static [u8]) {
    match tone {
        ChipTone::File => ("wings-ref-icon:file", wings_icons::REF_FILE_SVG),
        ChipTone::Folder => ("wings-ref-icon:folder", Icon::FolderOpen.svg_bytes()),
        ChipTone::Url => ("wings-ref-icon:url", Icon::LinkChain.svg_bytes()),
        ChipTone::Image => ("wings-ref-icon:image", wings_icons::REF_IMAGE_SVG),
        ChipTone::Tool => ("wings-ref-icon:tool", wings_icons::REF_TOOL_SVG),
        ChipTone::Line => ("wings-ref-icon:line", wings_icons::REF_LINE_SVG),
        ChipTone::Terminal | ChipTone::Command => {
            ("wings-ref-icon:terminal", wings_icons::REF_TERMINAL_SVG)
        }
        ChipTone::Session => ("wings-ref-icon:session", wings_icons::REF_SESSION_SVG),
        ChipTone::Git => ("wings-ref-icon:git", wings_icons::REF_GIT_SVG),
        ChipTone::Skill => ("wings-ref-icon:skill", Icon::Bolt.svg_bytes()),
        ChipTone::Theme => ("wings-ref-icon:theme", wings_icons::REF_THEME_SVG),
    }
}

/// Paints the `0.875em` monochrome outline SVG into each visible chip's reserved NBSP spacer slot.
pub(crate) fn paint_icons(
    layout: &TextLayout,
    bounds: Bounds<Pixels>,
    scroll_x: Pixels,
    metrics: Option<(f32, f32)>,
    theme: &Theme,
    window: &mut Window,
    cx: &App,
) {
    let icons = layout.shown.icons();
    if icons.is_empty() || layout.rows.is_empty() {
        return;
    }
    let fs_d = design(layout.font_size);
    let lh_d = design(layout.line_height);
    if !fs_d.is_finite() || fs_d <= 0.0 || !lh_d.is_finite() || lh_d <= 0.0 {
        return;
    }
    let side_d = fs_d * ICON_SIZE_EM;
    let side = px(side_d);
    let clip = window.content_mask().bounds;
    let clip_top = design(clip.top().max(bounds.top()));
    let clip_bottom = design(clip.bottom().min(bounds.bottom()));
    let top_d = design(bounds.top());
    let left_d = design(bounds.left());
    let sx_d = design(scroll_x);

    for ic in icons {
        let row = layout.row_at_display(ic.display_start);
        if row >= layout.rows.len() {
            continue;
        }
        let row_top_d = top_d + lh_d * row as f32;
        if row_top_d + lh_d < clip_top {
            continue;
        }
        if row_top_d > clip_bottom {
            break;
        }
        let x0 = design(layout.x_for_display(row, ic.display_start));
        let x1 = design(layout.x_for_display(row, ic.display_start.saturating_add(ic.spacer_len)));
        let icon_x_d = if x1 < x0 {
            // RTL slot: keep the 0.25em gap facing the label to the left.
            left_d + x0.max(x1) - side_d - sx_d
        } else {
            left_d + x0.min(x1) - sx_d
        };
        let baseline_d = crate::caret_blink::desktop_baseline_d(row_top_d, lh_d, metrics);
        let icon_y_d = baseline_d - fs_d * ICON_TOP_ABOVE_BASELINE_EM;
        let rect = Bounds::new(point(px(icon_x_d), px(icon_y_d)), size(side, side));
        let selected = layout
            .selected_ink
            .as_ref()
            .is_some_and(|sel| sel.start < ic.src_end && ic.src_start < sel.end);
        let fg = if selected {
            theme.input_selection().1
        } else {
            chip_tone_colors(ic.tone, theme).0
        };
        let (path, bytes) = icon_asset(ic.tone);
        let _ = window.paint_svg(
            rect,
            SharedString::new_static(path),
            Some(bytes),
            TransformationMatrix::unit(),
            fg.opacity(ICON_OPACITY),
            cx,
        );
    }
}

/// Renders one inline reference chip in the static non-editable composer fallback (`view.rs`).
pub(crate) fn render_static_chip(tone: ChipTone, token: &str, fg: Hsla) -> Div {
    let (_, bytes) = icon_asset(tone);
    let em = font_size::PORTAL_TYPE_COMPOSER_SIZE;
    div()
        .flex()
        .items_center()
        .min_w_0()
        .text_color(fg)
        .child(
            svg()
                .data(bytes)
                .size(chat_px(em * ICON_SIZE_EM))
                .mr(chat_px(em * ICON_GAP_EM))
                .text_color(fg.opacity(ICON_OPACITY))
                .flex_none(),
        )
        .child(chip_label(tone, token))
}

/// Returns the hydrated atomic chip strictly containing `offset` (`src.start < offset < src.end`),
/// reusing `cached` in `O(log chips)` when current and falling back to a label-free scan.
pub(crate) fn around_chip(
    text: &str,
    marked: Option<&Range<usize>>,
    cached: Option<&Shown>,
    offset: usize,
) -> Option<Range<usize>> {
    if let Some(shown) = cached.filter(|s| s.is_current(text)) {
        return shown.source_around(offset);
    }
    if !text.contains('@') && !text.contains('/') {
        return None;
    }
    chip_spans(text)
        .into_iter()
        .find(|c| {
            !overlaps_mark(&c.range, marked) && c.range.start < offset && offset < c.range.end
        })
        .map(|c| c.range)
}

/// Returns the hydrated atomic chip beginning exactly at `offset`.
pub(crate) fn chip_starting_at(
    text: &str,
    marked: Option<&Range<usize>>,
    cached: Option<&Shown>,
    offset: usize,
) -> Option<Range<usize>> {
    if let Some(shown) = cached.filter(|s| s.is_current(text)) {
        return shown.source_starting_at(offset);
    }
    if !text.contains('@') && !text.contains('/') {
        return None;
    }
    chip_spans(text)
        .into_iter()
        .find(|c| !overlaps_mark(&c.range, marked) && c.range.start == offset)
        .map(|c| c.range)
}

#[cfg(test)]
#[path = "ref_display_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ref_display_fuzz_tests.rs"]
mod fuzz_tests;
