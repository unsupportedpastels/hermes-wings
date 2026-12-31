//! The diff of an edited file (`components/chat/diff-lines.tsx`): file headers, `@@` lines and the
//! `+`/`-` column are left out, so a change reads by its tint and a 2px edge.

use gpui::{
    Div, ElementId, Hsla, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, StyledText, div, prelude::FluentBuilder,
};
use wings_protocol::tool_title::tool_arg_text;
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::scale::px;

use super::tool_drawer_rich::tool_styled_text;
use crate::model::ToolCallItem;
use crate::syntax::code_ink;
use crate::syntax::markdown::{file_language, highlight_file_lines};

/// Tallest the diff grows before it scrolls (`max-h-[12rem]`).
const DIFF_MAX_HEIGHT_PX: f32 = 192.0;
/// Syntax-highlighting budget matching Hermes Desktop (`shiki-highlighter.tsx:50-51`).
/// Diffs beyond this still render every line in color-only tint fallback (no line cutoff).
const MAX_HIGHLIGHT_CHARS: usize = 150_000;
const MAX_HIGHLIGHT_LINES: usize = 3_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineKind {
    Added,
    Removed,
    Context,
}

fn line_kind(line: &str) -> LineKind {
    if line.starts_with('+') && !line.starts_with("+++") {
        LineKind::Added
    } else if line.starts_with('-') && !line.starts_with("---") {
        LineKind::Removed
    } else {
        LineKind::Context
    }
}

/// The line without its `+`, `-` or space marker.
fn unmarked(line: &str) -> &str {
    if line_kind(line) != LineKind::Context || line.starts_with(' ') {
        &line[1..]
    } else {
        line
    }
}

fn is_header(line: &str) -> bool {
    let prefixes = [
        "diff --git",
        "index ",
        "--- ",
        "+++ ",
        "similarity ",
        "rename ",
        "new file",
        "deleted file",
    ];
    let text = line.trim();
    let arrow = text.contains('\u{2192}') && !text.starts_with(['+', '-', '@']);
    text.is_empty() || arrow || prefixes.iter().any(|p| line.starts_with(p))
}

/// The lines drawn for `diff`: hunks joined by one blank line, or every line of a payload without
/// hunks.
fn diff_rows(diff: &str) -> Vec<(LineKind, &str)> {
    let body = diff.lines().skip_while(|l| is_header(l));
    let has_hunks = diff.lines().any(|l| l.starts_with("@@"));
    let mut rows = Vec::new();
    let mut in_hunk = !has_hunks;
    for line in body {
        if has_hunks && line.starts_with("@@") {
            in_hunk = true;
            if !rows.is_empty() {
                rows.push((LineKind::Context, ""));
            }
        } else if in_hunk && !(has_hunks && line.starts_with('\\')) {
            rows.push((line_kind(line), unmarked(line)));
        }
    }
    rows
}

pub(super) fn visit_diff_text(item: &ToolCallItem, mut emit: impl FnMut(&str)) {
    for (_, line) in diff_rows(item.inline_diff.as_deref().unwrap_or_default()) {
        emit(if line.is_empty() { " " } else { line });
    }
}

/// Edge, tint and plain text ink of one kind of line.
fn line_colors(kind: LineKind, theme: &Theme) -> (Hsla, Option<Hsla>, Hsla) {
    match kind {
        LineKind::Added => (
            theme.token_color("ui-diff-add-border", colors::UI_DIFF_ADD_BORDER),
            Some(theme.diff_add_bg()),
            theme.diff_add_fg(),
        ),
        LineKind::Removed => (
            theme.token_color("ui-diff-remove-border", colors::UI_DIFF_REMOVE_BORDER),
            Some(theme.diff_remove_bg()),
            theme.diff_remove_fg(),
        ),
        LineKind::Context => (theme.transparent(), None, theme.text_secondary()),
    }
}

/// True when `raw` exceeds Desktop's inline diff syntax-highlighting budget (`exceedsHighlightBudget`).
fn exceeds_highlight_budget(raw: &str, line_count: usize) -> bool {
    raw.len() > MAX_HIGHLIGHT_CHARS || line_count > MAX_HIGHLIGHT_LINES
}

/// The file `item` edited: named by its arguments, its result (`fallback-model/index.ts:71`) or
/// the diff's own header.
pub(crate) fn edited_path(item: &ToolCallItem) -> Option<String> {
    const KEYS: [&str; 4] = ["path", "file", "filepath", "resolved_path"];
    tool_arg_text(item.args_json.as_deref(), &KEYS[..3])
        .or_else(|| tool_arg_text(item.result_json.as_deref(), &KEYS))
        .or_else(|| header_path(item.inline_diff.as_deref()?).map(str::to_owned))
}

fn header_path(diff: &str) -> Option<&str> {
    let path = diff
        .lines()
        .take_while(|l| !l.starts_with("@@"))
        .find_map(|l| {
            l.strip_prefix("+++ ")
                .or_else(|| l.split_once(" \u{2192} ").map(|(_, to)| to))
        })?
        .trim();
    let path = path.strip_prefix("b/").unwrap_or(path);
    (!path.is_empty() && path != "?").then_some(path)
}

/// Builds the scrolling diff of `item`, in the file's own syntax colors when they are known
/// and within Desktop's highlight budget (`diff-lines.tsx:590-661`).
pub(super) fn build_diff(id: ElementId, item: &ToolCallItem, theme: &Theme) -> Stateful<Div> {
    let raw = item.inline_diff.as_deref().unwrap_or_default();
    let rows = diff_rows(raw);

    let lang = (!exceeds_highlight_budget(raw, rows.len()))
        .then(|| edited_path(item))
        .flatten()
        .and_then(|path| file_language(&path));
    let code = if let Some(lang) = lang {
        let joined: Vec<&str> = rows.iter().map(|(_, text)| *text).collect();
        highlight_file_lines(&joined.join("\n"), lang, theme)
    } else {
        rows.iter()
            .map(|(_, text)| (SharedString::from((*text).to_owned()), Vec::new()))
            .collect()
    };

    let mut list = div().flex_none().min_w_full();
    for ((kind, _), (text, spans)) in rows.iter().zip(code) {
        let (edge, tint, ink) = line_colors(*kind, theme);
        let ink = if lang.is_some() { code_ink(theme) } else { ink };
        let text = if text.is_empty() {
            SharedString::new_static(" ")
        } else {
            text
        };
        list = list.child(
            div()
                .border_l_2()
                .border_color(edge)
                .px(px(10.0))
                .py(px(1.0))
                .whitespace_nowrap()
                .text_color(ink)
                .when_some(tint, Styled::bg)
                .child(tool_styled_text(
                    StyledText::new(text.clone()).with_highlights(spans),
                    text,
                )),
        );
    }
    let key = format!("diff-{}", item.id);
    crate::find::marks::track_sub_scroll(
        &key,
        div()
            .id(id)
            .flex()
            // The list keeps its own height; stretched to the box it could not scroll.
            .items_start()
            .w_full()
            .min_w_0()
            .max_h(px(DIFF_MAX_HEIGHT_PX))
            .overflow_scroll()
            .restrict_scroll_to_axis()
            .debug_selector(|| "transcript-tool-diff".to_owned())
            .child(list),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Overflow;

    #[test]
    fn a_diff_reads_without_headers_or_markers() {
        use LineKind::{Added, Context, Removed};
        let diff = "a/x.rs \u{2192} b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,2 @@\n fn a() {}\n-old\n+new\n\\ No newline at end of file\n@@ -9 +9 @@\n-  x\n";
        let want = [
            (Context, "fn a() {}"),
            (Removed, "old"),
            (Added, "new"),
            (Context, ""),
            (Removed, "  x"),
        ];
        assert_eq!(diff_rows(diff), want);
        assert_eq!(diff_rows("+a\nb"), [(Added, "a"), (Context, "b")]);
        assert!(diff_rows("").is_empty());
    }

    #[test]
    fn a_change_is_tinted_and_edged_and_the_box_scrolls() {
        for theme in [Theme::dark(), Theme::light()] {
            let (edge, tint, ink) = line_colors(LineKind::Added, &theme);
            assert_eq!(
                (tint, ink),
                (Some(theme.diff_add_bg()), theme.diff_add_fg())
            );
            assert_ne!(edge, line_colors(LineKind::Removed, &theme).0);
            assert_eq!(line_colors(LineKind::Context, &theme).1, None);
            let item = ToolCallItem {
                inline_diff: Some("@@ -1 +1 @@\n-a\n+b".into()),
                ..ToolCallItem::default()
            };
            let mut el = build_diff("d".into(), &item, &theme);
            assert_eq!(el.style().max_size.height, Some(px(192.0).into()));
            assert_eq!(el.style().overflow.y, Some(Overflow::Scroll));
            assert!(el.style().border_color.is_none() && el.style().background.is_none());
        }
    }

    #[test]
    fn the_edited_file_is_known_without_arguments() {
        let mut item = ToolCallItem {
            inline_diff: Some("a//srv/a.md \u{2192} b//srv/a.md\n@@ -1 +1 @@\n+# a".into()),
            ..ToolCallItem::default()
        };
        assert_eq!(edited_path(&item).as_deref(), Some("/srv/a.md"));
        assert_eq!(
            header_path("--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@"),
            Some("x.rs")
        );
        assert_eq!(header_path("a/? \u{2192} b/?\n@@ -1 +1 @@"), None);
        assert_eq!(header_path("@@ -1 +1 @@\n a \u{2192} b.rs"), None);
        item.result_json = Some(r#"{"resolved_path":"/srv/b.rs"}"#.into());
        assert_eq!(edited_path(&item).as_deref(), Some("/srv/b.rs"));
        item.args_json = Some(r#"{"path":"c.py"}"#.into());
        assert_eq!(edited_path(&item).as_deref(), Some("c.py"));
    }

    #[test]
    fn diff_keeps_all_lines_past_240_and_enforces_highlight_budget() {
        let mut big = String::from("@@ -1,350 +1,350 @@\n");
        for i in 1..=350 {
            big.push_str(&format!("+let v{i} = {i};\n"));
        }
        let rows = diff_rows(&big);
        assert_eq!(rows.len(), 350);
        assert_eq!(rows.last(), Some(&(LineKind::Added, "let v350 = 350;")));
        assert!(!exceeds_highlight_budget(&big, rows.len()));
        assert!(exceeds_highlight_budget("a", MAX_HIGHLIGHT_LINES + 1));
        assert!(exceeds_highlight_budget(
            &"a".repeat(MAX_HIGHLIGHT_CHARS + 1),
            1
        ));
    }
}
