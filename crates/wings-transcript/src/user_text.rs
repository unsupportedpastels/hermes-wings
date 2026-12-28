//! Minimal user-bubble text pipeline matching `519585b` `thread/user-message-text.tsx`.
use gpui::{
    Corners, Div, FontStyle, Hsla, ParentElement, Pixels, SharedString, Styled, TextRun, Window,
    div, prelude::FluentBuilder,
};
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;
use wings_ui::direction::{has_rtl, is_rtl};
use wings_ui::scale::{chat, chat_px, design, px};
use wings_ui::theme::FONT_MONO;
use wings_ui::tracked_text::sanitize_non_negative;

use crate::hover::conversation_fill;
use crate::markdown_render::inline_flow::{InlineFlow, InlineTextRun, render_mixed_row};
use crate::markdown_render::{BODY_LINE_HEIGHT_PX, INLINE_CODE_LINE_HEIGHT_PX};
use crate::view::display_text::build_user_plain_text;

/// Outer horizontal margin on user-bubble inline code pills (`mx-px`, `user-message-text.tsx:162`).
const USER_INLINE_CODE_MARGIN_X_PX: f32 = 1.0;

/// Resolved Portal styling for an inline `<code>` span shared by [`InlineFlow`] and `Div` helpers
/// (`28e866ada7` `thread/redesign.css:872-879`, `portal-typography.css:20-27`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InlineCodeSpec {
    pub(crate) font_size: f32,
    pub(crate) line_height: f32,
    pub(crate) pad_x: f32,
    pub(crate) pad_y: f32,
    pub(crate) margin_x: f32,
    pub(crate) radius: f32,
    pub(crate) bg: Hsla,
    pub(crate) fg: Option<Hsla>,
    pub(crate) italic: bool,
}

impl InlineCodeSpec {
    /// Returns the default Portal markdown inline-code spec (`1px 4px` pad, `3px` radius, `0.9em`).
    pub(crate) fn portal(theme: &Theme, italic: bool) -> Self {
        Self {
            font_size: chat(12.6),
            line_height: chat(INLINE_CODE_LINE_HEIGHT_PX),
            pad_x: 4.0,
            pad_y: 1.0,
            margin_x: 0.0,
            radius: radius::PORTAL_RADIUS_CONTROL,
            bg: conversation_fill(theme),
            fg: Some(theme.inline_code_fg()),
            italic,
        }
    }

    /// Returns the user-bubble inline-code spec (inherits bubble foreground and adds `mx(1px)`).
    pub(crate) fn user_bubble(theme: &Theme) -> Self {
        Self {
            font_size: chat(font_size::PORTAL_TYPE_BODY_SIZE * 0.9),
            fg: None,
            margin_x: USER_INLINE_CODE_MARGIN_X_PX,
            ..Self::portal(theme, false)
        }
    }

    pub(crate) fn pill_height(self) -> f32 {
        self.line_height + 2.0 * self.pad_y
    }
}

/// Emphasis flags carried while flattening nested `Inline::Bold` / `Inline::Italic` nodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InlineStyle {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
}

impl InlineStyle {
    pub(crate) const fn is_plain(self) -> bool {
        !self.bold && !self.italic
    }
}

/// Non-empty, non-overlapping styled byte range inside an [`InlineTextRun`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StyledSpan {
    pub(crate) range: std::ops::Range<usize>,
    pub(crate) style: InlineStyle,
}

pub(crate) fn run_with_style(base: &TextRun, len: usize, style: InlineStyle) -> TextRun {
    let mut run = base.clone();
    run.len = len;
    if style.bold {
        run.font.weight = Theme::weight_semibold();
    }
    if style.italic {
        run.font.style = FontStyle::Italic;
    }
    run
}

/// Resolved mono style and probed baseline offset for one [`InlineCodeSpec`] inside [`InlineFlow`].
pub(crate) struct ResolvedCodeStyle {
    pub(crate) spec: InlineCodeSpec,
    pub(crate) font_size: Pixels,
    pub(crate) line_height: Pixels,
    pub(crate) text_run: TextRun,
    pub(crate) baseline: f32,
}

/// Matches GPUI `0.3.0`'s `paint_line` baseline offset (`gpui/src/text_system/line.rs:540-541`).
pub(crate) fn line_baseline_offset(line_height: f32, ascent: f32, descent: f32) -> f32 {
    let lh = sanitize_non_negative(line_height);
    let a = sanitize_non_negative(ascent);
    let d = sanitize_non_negative(descent);
    (lh - a - d) * 0.5 + a
}

/// Computes the top `y` offset of a baseline-aligned inline-code pill inside a row.
pub(crate) fn baseline_aligned_widget_y(
    text_y: f32,
    line_baseline: f32,
    pad_top: f32,
    code_baseline: f32,
) -> f32 {
    text_y + line_baseline - sanitize_non_negative(pad_top) - code_baseline
}

/// Returns per-corner radii for a single or wrapped inline-code pill fragment.
pub(crate) fn inline_code_corners(radius: f32, is_first: bool, is_last: bool) -> Corners<Pixels> {
    let r = px(sanitize_non_negative(radius));
    let (l, rt) = (
        if is_first { r } else { px(0.0) },
        if is_last { r } else { px(0.0) },
    );
    Corners {
        top_left: l,
        top_right: rt,
        bottom_right: rt,
        bottom_left: l,
    }
}

/// Probes font-wide `(ascent, descent)` via [`Window::text_system`] matching `ShapedLine::paint`.
pub(crate) fn probe_line_metrics(
    font_size: Pixels,
    base_run: &TextRun,
    window: &Window,
) -> (f32, f32) {
    let fs = design(font_size);
    if !fs.is_finite() || fs <= 0.0 {
        return (0.0, 0.0);
    }
    let mut probe = base_run.clone();
    probe.len = 2;
    let s =
        window
            .text_system()
            .shape_line(SharedString::new_static("Ag"), font_size, &[probe], None);
    (
        sanitize_non_negative(design(s.ascent)),
        sanitize_non_negative(design(s.descent)),
    )
}

/// Resolves mono [`TextRun`]s and cached baseline offsets for queued inline-code specs.
pub(crate) fn resolve_code_styles(
    specs: Vec<InlineCodeSpec>,
    base_run: &TextRun,
    window: &Window,
) -> Vec<ResolvedCodeStyle> {
    let mut cached: [Option<(f32, f32)>; 2] = [None, None];
    specs
        .into_iter()
        .map(|raw| {
            let spec = InlineCodeSpec {
                pad_x: sanitize_non_negative(raw.pad_x),
                pad_y: sanitize_non_negative(raw.pad_y),
                margin_x: sanitize_non_negative(raw.margin_x),
                radius: sanitize_non_negative(raw.radius),
                line_height: sanitize_non_negative(raw.line_height),
                font_size: sanitize_non_negative(raw.font_size),
                ..raw
            };
            let font_size = px(spec.font_size);
            let line_height = px(sanitize_non_negative(design(
                window.pixel_snap(px(spec.line_height)),
            )));
            let mut tr = base_run.clone();
            tr.font.family = SharedString::new_static(FONT_MONO);
            tr.font.weight = Theme::weight_display();
            tr.font.style = if spec.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
            if let Some(fg) = spec.fg {
                tr.color = fg;
            }
            let (a, d) = *cached[usize::from(spec.italic)]
                .get_or_insert_with(|| probe_line_metrics(font_size, &tr, window));
            let baseline = line_baseline_offset(sanitize_non_negative(design(line_height)), a, d);
            ResolvedCodeStyle {
                spec,
                font_size,
                line_height,
                text_run: tr,
                baseline,
            }
        })
        .collect()
}

/// Builds a standalone inline-code `Div` directly from `spec` (used by `render_inline_node`).
pub(crate) fn build_inline_code_div(code: &str, spec: &InlineCodeSpec) -> Div {
    div()
        .flex_none()
        .when(spec.margin_x > 0.0, |d| {
            d.min_w_0().max_w_full().mx(px(spec.margin_x))
        })
        .px(px(spec.pad_x))
        .py(px(spec.pad_y))
        .rounded(px(spec.radius))
        .bg(spec.bg)
        .when_some(spec.fg, Styled::text_color)
        .font_family(FONT_MONO)
        // portal-typography.css:20-27: mono stays at 400 (never inherits 500 body / 600 bold).
        .font_weight(Theme::weight_display())
        .text_size(px(spec.font_size))
        .line_height(px(spec.line_height))
        .child(SharedString::from(code.to_owned()))
}

/// Top-level segment produced by splitting user text on fenced code blocks.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UserTextSegment<'a> {
    Inline(&'a str),
    Fence(&'a str),
}

/// Inline span inside a non-fenced user text segment.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UserInlineSpan<'a> {
    Text(&'a str),
    Code(&'a str),
}

/// Splits user message text into plain-inline runs and fenced ```` ``` ```` blocks,
/// matching `519585b` `thread/user-message-text.tsx:42, 69-93`.
pub(crate) fn split_user_segments(text: &str) -> Vec<UserTextSegment<'_>> {
    let (mut out, mut cursor, mut search) = (Vec::new(), 0, 0);
    let (mut nl, mut last_tick_end) = (0, 0);
    while let Some(rel_open) = text[search..].find("```") {
        let open = search + rel_open;
        let after_ticks = open + 3;
        if after_ticks > nl {
            let Some(rel_nl) = text[after_ticks..].find('\n') else {
                break;
            };
            nl = after_ticks + rel_nl;
            last_tick_end = text[after_ticks..nl]
                .rfind('`')
                .map_or(0, |r| after_ticks + r + 1);
        }
        if after_ticks < last_tick_end {
            search = after_ticks;
            continue;
        }
        let code_start = nl + 1;
        let Some(rel_close) = text[code_start..].find("```") else {
            break;
        };
        if open > cursor {
            out.push(UserTextSegment::Inline(&text[cursor..open]));
        }
        out.push(UserTextSegment::Fence(
            &text[code_start..code_start + rel_close],
        ));
        cursor = code_start + rel_close + 3;
        search = cursor;
    }
    if cursor < text.len() {
        out.push(UserTextSegment::Inline(&text[cursor..]));
    }
    out
}

/// Splits a non-fenced user text segment into literal text and backtick inline code
/// spans (`519585b` `thread/user-message-text.tsx:45, 95-115`). Markdown links stay
/// literal text and are never converted into inline PR/Linear chips.
pub(crate) fn split_user_inline_code(text: &str) -> Vec<UserInlineSpan<'_>> {
    let bytes = text.as_bytes();
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut i = 0;
    while let Some(rel) = text[i..].find('`') {
        let start = i + rel;
        i = start + 1;
        while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
        }
        runs.push((start, i, 0));
    }
    if runs.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![UserInlineSpan::Text(text)]
        };
    }
    let mut max_len = 0;
    for r in runs.iter_mut().rev() {
        max_len = max_len.max(r.1 - r.0);
        r.2 = max_len;
    }
    let (mut out, mut cursor, mut idx, mut pos) = (Vec::new(), 0, 0, 0);
    while idx < runs.len() {
        if runs[idx].1 <= pos {
            idx += 1;
            continue;
        }
        let (r_start, r_end, _) = runs[idx];
        let run_start = pos.max(r_start);
        let ticks = r_end - run_start;
        idx += 1;
        pos = r_end;
        if pos >= bytes.len() || bytes[pos] == b'\n' || runs.get(idx).is_none_or(|r| r.2 < ticks) {
            continue;
        }
        let Some(rel) = runs[idx..].iter().position(|r| r.1 - r.0 >= ticks) else {
            continue;
        };
        idx += rel;
        let close_start = runs[idx].0;
        if run_start > cursor {
            out.push(UserInlineSpan::Text(&text[cursor..run_start]));
        }
        out.push(UserInlineSpan::Code(&text[pos..close_start]));
        pos = close_start + ticks;
        cursor = pos;
    }
    if cursor < text.len() {
        out.push(UserInlineSpan::Text(&text[cursor..]));
    }
    out
}

/// Builds an inline backtick code span `Div` inside a user bubble from [`InlineCodeSpec`].
#[cfg(test)]
pub(crate) fn build_user_inline_code(code: &str, theme: &Theme) -> Div {
    build_inline_code_div(code, &InlineCodeSpec::user_bubble(theme))
}

/// Builds a fenced code block inside a user bubble (`user-message-text.tsx:125`,
/// `portal-typography.css:20-27`, `bridge.css:22`).
pub(crate) fn build_user_code_fence(code: &str, theme: &Theme) -> Div {
    div()
        .w_full()
        .min_w_0()
        .my(px(6.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .border_1()
        .border_color(theme.border_hairline())
        .bg(theme.text_primary().opacity(0.05))
        .overflow_x_hidden()
        .font_family(FONT_MONO)
        .font_weight(Theme::weight_display())
        .text_size(chat_px(font_size::PORTAL_TYPE_BODY_SIZE * 0.86))
        .line_height(chat_px(16.5))
        .child(crate::selection_text::selectable_inert(code.to_owned()))
}

/// Splits inline user spans on `'\n'` (stripping an immediately preceding `'\r'`)
/// while preserving blank lines so each line wraps independently instead of folding
/// line breaks into a single `items_center()` flex row.
fn split_user_inline_lines<'a>(spans: &[UserInlineSpan<'a>]) -> Vec<Vec<UserInlineSpan<'a>>> {
    if spans.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = Vec::new();
    for span in spans {
        match span {
            UserInlineSpan::Code(code) => current.push(UserInlineSpan::Code(code)),
            UserInlineSpan::Text(plain) => {
                let mut rest = *plain;
                while let Some(nl) = rest.find('\n') {
                    let before = rest[..nl].strip_suffix('\r').unwrap_or(&rest[..nl]);
                    if !before.is_empty() {
                        current.push(UserInlineSpan::Text(before));
                    }
                    lines.push(std::mem::take(&mut current));
                    rest = &rest[nl + 1..];
                }
                if !rest.is_empty() {
                    current.push(UserInlineSpan::Text(rest));
                }
            }
        }
    }
    lines.push(current);
    lines
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum UserFlowItem<'a> {
    Text(String),
    Code(&'a str),
}

fn merge_user_inline_line<'a>(line: &[UserInlineSpan<'a>]) -> Vec<UserFlowItem<'a>> {
    let mut out: Vec<UserFlowItem<'a>> = Vec::with_capacity(line.len());
    for span in line {
        match *span {
            UserInlineSpan::Text("") => {}
            UserInlineSpan::Text(plain) => match out.last_mut() {
                Some(UserFlowItem::Text(prev)) => prev.push_str(plain),
                _ => out.push(UserFlowItem::Text(plain.to_owned())),
            },
            UserInlineSpan::Code(code) => out.push(UserFlowItem::Code(code)),
        }
    }
    out
}

fn render_user_inline_line(line: &[UserInlineSpan<'_>], theme: &Theme) -> Div {
    if line.is_empty() {
        return div()
            .flex_none()
            .w_full()
            .min_w_0()
            .min_h(chat_px(BODY_LINE_HEIGHT_PX));
    }
    let merged = merge_user_inline_line(line);
    if let [UserFlowItem::Text(plain)] = merged.as_slice()
        && !has_rtl(plain)
    {
        return aligned_text(plain).child(build_user_plain_text(plain.clone()));
    }
    let mut flow = InlineFlow::new().with_active_selection();
    for item in merged {
        match item {
            UserFlowItem::Text(plain) => {
                let mut run = InlineTextRun::default();
                run.push(&plain, InlineStyle::default());
                flow.push_text(run);
            }
            UserFlowItem::Code(code) => flow.push_code(code, InlineCodeSpec::user_bubble(theme)),
        }
    }
    render_mixed_row(flow)
}

/// Full-width box for text without right-to-left letters, which GPUI wraps itself.
pub(crate) fn aligned_text(text: &str) -> Div {
    let el = div().w_full().min_w_0();
    if is_rtl([text]) { el.text_right() } else { el }
}

fn render_user_inline_segment(segment: &str, theme: &Theme) -> Div {
    let spans = split_user_inline_code(segment);
    if spans.is_empty() {
        return div().w_full().min_w_0();
    }
    if let [UserInlineSpan::Text(plain)] = spans.as_slice()
        && !has_rtl(plain)
    {
        let text = if plain.contains("\r\n") {
            plain.replace("\r\n", "\n")
        } else {
            (*plain).to_owned()
        };
        return aligned_text(&text).child(build_user_plain_text(text));
    }
    let lines = split_user_inline_lines(&spans);
    if let [single] = lines.as_slice() {
        return render_user_inline_line(single, theme);
    }
    let mut col = div().flex().flex_col().w_full().min_w_0();
    for line in &lines {
        col = col.child(render_user_inline_line(line, theme));
    }
    col
}

/// User bubble text: inline code, fences and references (`user-message-text.tsx:9-178`).
pub(crate) fn render_user_text(text: &str, theme: &Theme, h: &crate::model::ActionHandler) -> Div {
    let inline = |seg: &str| match crate::user_refs::has_reference(seg) {
        true => crate::user_refs::render(seg, theme, h),
        false => render_user_inline_segment(seg, theme),
    };
    let segments = split_user_segments(text);
    if let [UserTextSegment::Inline(seg)] = segments.as_slice() {
        return inline(seg);
    }
    let mut col = div().flex().flex_col().w_full().min_w_0();
    for segment in segments {
        col = match segment {
            UserTextSegment::Inline(seg) => col.child(inline(seg)),
            UserTextSegment::Fence(code) => col.child(build_user_code_fence(code, theme)),
        };
    }
    col
}

#[cfg(test)]
mod tests {
    use gpui::{AlignItems, FlexDirection, FlexWrap, IntoElement, Styled, px};
    use wings_tokens::generated::radius;
    use wings_ui::Theme;
    use wings_ui::theme::FONT_MONO;

    use super::{
        UserFlowItem, UserInlineSpan, UserTextSegment, build_user_code_fence,
        build_user_inline_code, merge_user_inline_line, render_user_inline_line,
        render_user_inline_segment, render_user_text, split_user_inline_code,
        split_user_inline_lines, split_user_segments,
    };
    use crate::hover::conversation_fill;
    use crate::markdown_render::{
        BODY_LINE_HEIGHT_PX, INLINE_CODE_LINE_HEIGHT_PX, split_inline_text_tokens,
    };

    #[test]
    fn user_inline_code_and_fence_use_display_mono_weight_and_portal_rules() {
        fn lp<T: From<gpui::Pixels>>(v: f32) -> Option<T> {
            Some(px(v).into())
        }
        for theme in [Theme::dark(), Theme::light()] {
            let mut inline = build_user_inline_code("cargo test", &theme);
            let s = inline.style();
            assert_eq!(s.text.font_family, Some(FONT_MONO.into()));
            assert_eq!(s.text.font_weight, Some(Theme::weight_display()));
            let (p, m, t) = (&s.padding, &s.margin, &s.text);
            assert_eq!(
                (t.font_size, t.line_height),
                (lp(14.0 * 0.9), lp(INLINE_CODE_LINE_HEIGHT_PX))
            );
            assert_eq!(s.background, Some(conversation_fill(&theme).into()));
            assert_eq!(
                (p.left, p.right, p.top, p.bottom),
                (lp(4.0), lp(4.0), lp(1.0), lp(1.0))
            );
            assert_eq!((m.left, m.right), (lp(1.0), lp(1.0)));
            assert_eq!(s.corner_radii.top_left, lp(radius::PORTAL_RADIUS_CONTROL));
            let mut fence = build_user_code_fence("fn main() {}", &theme);
            let fs = fence.style();
            assert_eq!(fs.text.font_family, Some(FONT_MONO.into()));
            assert_eq!(fs.text.font_weight, Some(Theme::weight_display()));
            assert_eq!(
                (fs.text.font_size, fs.text.line_height),
                (lp(14.0 * 0.86), lp(16.5))
            );
            let fbg = theme.text_primary().opacity(0.05);
            assert_eq!(fs.background, Some(fbg.into()));
            assert_eq!(fs.border_color, Some(theme.border_hairline()));
            assert_eq!(fs.corner_radii.top_left, lp(radius::PORTAL_RADIUS_SURFACE));
        }
        let msg = "see @image:/tmp/shot.png";
        assert_eq!(split_user_inline_code(msg), vec![UserInlineSpan::Text(msg)]);
    }

    #[test]
    fn split_user_inline_lines_handles_lf_crlf_blank_lines_and_code_spans() {
        use UserInlineSpan::{Code as C, Text as T};
        assert!(split_user_inline_lines(&[]).is_empty());
        let chk = |input: &str, want: &[&[UserInlineSpan<'_>]]| {
            let got = split_user_inline_lines(&split_user_inline_code(input));
            assert_eq!(got.len(), want.len(), "input={input:?}");
            for (g, w) in got.iter().zip(want) {
                assert_eq!(g.as_slice(), *w, "input={input:?}");
            }
            assert!(
                got.iter()
                    .flatten()
                    .all(|s| !matches!(s, T(t) if t.contains('\n')))
            );
        };
        chk(
            "Run `cargo test` now",
            &[&[T("Run "), C("cargo test"), T(" now")]],
        );
        chk(
            "Run `cargo test`\nnext line",
            &[&[T("Run "), C("cargo test")], &[T("next line")]],
        );
        chk(
            "a `b`\r\n\r\nc\r\n",
            &[&[T("a "), C("b")], &[], &[T("c")], &[]],
        );
        chk("a\r`b`", &[&[T("a\r"), C("b")]]);
        chk("\n`a`\n\n`b`\n", &[&[], &[C("a")], &[], &[C("b")], &[]]);
        chk("`a`\n   \n`b`", &[&[C("a")], &[T("   ")], &[C("b")]]);
        chk("see `x\ny` here", &[&[T("see "), C("x\ny"), T(" here")]]);
        chk(
            "Run `cargo test` then\n",
            &[&[T("Run "), C("cargo test"), T(" then")], &[]],
        );
    }

    #[test]
    fn mixed_mentions_urls_prose_utf8_and_nbsp_tokenize_losslessly() {
        fn tok<'a>(line: &[UserInlineSpan<'a>]) -> Vec<&'a str> {
            line.iter()
                .flat_map(|s| match *s {
                    UserInlineSpan::Text(p) => {
                        let t = split_inline_text_tokens(p);
                        assert_eq!(t.concat(), p);
                        t
                    }
                    UserInlineSpan::Code(c) => vec![c],
                })
                .collect()
        }
        let prompt = "Check @src/user_text.rs and https://example.com/docs with `cargo test` before pushing the change";
        let spans = split_user_inline_code(prompt);
        let lines = split_user_inline_lines(&spans);
        assert_eq!(lines.len(), 1);
        let want: Vec<_> = "Check |@src/user_text.rs |and |https://example.com/docs |with |cargo test| |before |pushing |the |change"
            .split('|')
            .collect();
        assert_eq!(tok(&lines[0]), want);
        let utf8 = "café 10\u{00a0}px `🚀` 日本語\u{00a0}ok\r\nsecond\u{00a0}line `end`";
        let u_spans = split_user_inline_code(utf8);
        let u_lines: Vec<_> = split_user_inline_lines(&u_spans)
            .iter()
            .map(|l| tok(l))
            .collect();
        let u_want = vec![
            vec!["café ", "10\u{00a0}px ", "🚀", " ", "日本語\u{00a0}ok"],
            vec!["second\u{00a0}line ", "end"],
        ];
        assert_eq!(u_lines, u_want);
    }

    #[test]
    fn render_user_inline_preserves_fast_paths_no_gap_y_and_blank_line_height() {
        let th = Theme::dark();
        let mut empty = render_user_inline_segment("", &th);
        let es = empty.style();
        assert_eq!(
            (es.flex_wrap, es.flex_direction, es.min_size.height),
            (None, None, None)
        );
        for inp in ["plain text", "line 1\n\nline 2", "line 1\r\n\r\nline 2"] {
            let mut d = render_user_inline_segment(inp, &th);
            let s = d.style();
            assert_eq!(
                (s.flex_wrap, s.flex_direction, s.gap.height),
                (None, None, None),
                "{inp:?}"
            );
        }
        let mut sm = render_user_inline_segment("Run `cargo test` now", &th);
        let ss = sm.style();
        assert_eq!(
            (ss.flex_wrap, ss.flex_direction),
            (Some(FlexWrap::Wrap), None)
        );
        assert_eq!(
            (ss.align_items, ss.gap.height),
            (Some(AlignItems::Center), None)
        );
        let mut mm = render_user_inline_segment("Run `cargo test`\r\n\r\nnext", &th);
        let ms = mm.style();
        assert_eq!(
            (ms.flex_direction, ms.flex_wrap),
            (Some(FlexDirection::Column), None)
        );
        assert_eq!(ms.gap.height, None);
        let mut bl = render_user_inline_line(&[], &th);
        let bs = bl.style();
        assert_eq!(bs.min_size.height, Some(px(BODY_LINE_HEIGHT_PX).into()));
        assert_eq!((bs.flex_shrink, bs.flex_wrap), (Some(0.0), None));
        let mut pl = render_user_inline_line(&[UserInlineSpan::Text("plain")], &th);
        assert_eq!(
            (pl.style().flex_wrap, pl.style().flex_direction),
            (None, None)
        );
        let mut cl = render_user_inline_line(&[UserInlineSpan::Code("only")], &th);
        assert_eq!(
            (cl.style().flex_wrap, cl.style().gap.height),
            (Some(FlexWrap::Wrap), None)
        );
        let no_op: crate::model::ActionHandler = std::rc::Rc::new(|_, _, _| {});
        let mut fenced = render_user_text("Run `x`\n```rs\nfn f() {}\n```\ndone", &th, &no_op);
        assert_eq!(fenced.style().flex_direction, Some(FlexDirection::Column));
        let _ = fenced.into_any_element();
    }

    #[test]
    fn mixed_user_line_merges_contiguous_words_instead_of_splitting_per_word() {
        let prompt = "Check all five words before `cargo test` and four words after";
        let spans = split_user_inline_code(prompt);
        let lines = split_user_inline_lines(&spans);
        assert_eq!(lines.len(), 1);
        assert_eq!(
            merge_user_inline_line(&lines[0]),
            vec![
                UserFlowItem::Text("Check all five words before ".into()),
                UserFlowItem::Code("cargo test"),
                UserFlowItem::Text(" and four words after".into()),
            ]
        );
        assert_eq!(
            merge_user_inline_line(&[
                UserInlineSpan::Text("a "),
                UserInlineSpan::Text(""),
                UserInlineSpan::Text("b"),
            ]),
            vec![UserFlowItem::Text("a b".into())]
        );
        let mut adj_plain = render_user_inline_line(
            &[UserInlineSpan::Text("a "), UserInlineSpan::Text("b")],
            &Theme::dark(),
        );
        assert_eq!(adj_plain.style().flex_wrap, None);
        let _ = adj_plain.into_any_element();
    }

    #[test]
    fn split_user_helpers_handle_large_runs_and_match_naive_reference() {
        use {UserInlineSpan as I, UserTextSegment as S};
        fn ref_seg(t: &str) -> Vec<UserTextSegment<'_>> {
            use UserTextSegment as S;
            let (mut out, mut c, mut s) = (Vec::new(), 0, 0);
            while let Some(ro) = t[s..].find("```") {
                let (o, a) = (s + ro, s + ro + 3);
                let Some(rn) = t[a..].find('\n') else { break };
                if t[a..a + rn].contains('`') {
                    s = a;
                    continue;
                }
                let cs = a + rn + 1;
                let Some(rc) = t[cs..].find("```") else { break };
                (o > c).then(|| out.push(S::Inline(&t[c..o])));
                out.push(S::Fence(&t[cs..cs + rc]));
                (c, s) = (cs + rc + 3, cs + rc + 3);
            }
            (c < t.len()).then(|| out.push(S::Inline(&t[c..])));
            out
        }
        fn ref_inl(t: &str) -> Vec<UserInlineSpan<'_>> {
            use UserInlineSpan as I;
            let (b, mut out, mut c, mut i) = (t.as_bytes(), Vec::new(), 0, 0);
            while i < b.len() {
                if b[i] != b'`' {
                    i += 1;
                    continue;
                }
                let rs = i;
                while i < b.len() && b[i] == b'`' {
                    i += 1;
                }
                if i >= b.len() || b[i] == b'\n' {
                    continue;
                }
                let Some(rc) = t[i..].find(&t[rs..i]) else {
                    continue;
                };
                (rs > c).then(|| out.push(I::Text(&t[c..rs])));
                out.push(I::Code(&t[i..i + rc]));
                (i, c) = (i + rc + (i - rs), i + rc + (i - rs));
            }
            (c < t.len()).then(|| out.push(I::Text(&t[c..])));
            out
        }
        let fences = format!("{}\n", "```".repeat(100_000));
        assert_eq!(split_user_segments(&fences), [S::Inline(&fences)]);
        let closed = format!("{fences}x\n```");
        assert_eq!(
            split_user_segments(&closed),
            [S::Inline(&closed[..299_997]), S::Fence("x\n")]
        );
        let parts: Vec<_> = (1..=400).rev().map(|n| "`".repeat(n)).collect();
        let dec = parts.join("a");
        assert_eq!(split_user_inline_code(&dec), [I::Text(&dec)]);
        let (mut seed, mut buf) = (0x9e37_79b9_7f4a_7c15u64, String::new());
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize
        };
        for _ in 0..2_000 {
            let n = next() % 41;
            buf.clear();
            buf.extend((0..n).map(|_| ['`', 'a', '\n'][next() % 3]));
            assert_eq!(split_user_segments(&buf), ref_seg(&buf), "seg {buf:?}");
            assert_eq!(split_user_inline_code(&buf), ref_inl(&buf), "inl {buf:?}");
        }
        let e1 = ["", "``a```b`", "``a````b``", "``a```\nb`"];
        let e2 = [
            "``a`````b`",
            "café `🚀`\n```",
            "```a`b```c\nx\n```",
            "````\nx\n```",
        ];
        for e in e1.into_iter().chain(e2) {
            assert_eq!(split_user_segments(e), ref_seg(e), "seg {e:?}");
            assert_eq!(split_user_inline_code(e), ref_inl(e), "inl {e:?}");
        }
    }
}
