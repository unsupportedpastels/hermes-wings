//! Reuses [`TranscriptSelection`] and [`SelectionHost`] for virtualized line panels
//! (Review diffs, Artifact source) without maintaining a second selection engine.

use gpui::{AnyElement, IntoElement, SharedString, StyledText};
use wings_tokens::generated::colors;
use wings_ui::Theme;

use crate::file_colors::HighlightSpan;
use crate::model::{ActionHandler, ReplyToAuthor};
use crate::selection::{
    BlockKind, TranscriptSelection, with_block_kind, with_message_scope, with_transcript_selection,
};
use crate::selection_text::{SelectionHost, selectable_styled};

/// Wraps a virtualized panel list in the shared transcript selection host.
pub fn host(
    child: impl IntoElement,
    state: TranscriptSelection,
    theme: Theme,
    handler: ActionHandler,
) -> AnyElement {
    SelectionHost::new(child, state, theme, handler).into_any_element()
}

fn with_line_scope<R>(
    state: &TranscriptSelection,
    line_idx: usize,
    theme: &Theme,
    f: impl FnOnce() -> R,
) -> R {
    let sel_bg = theme.token_color("ui-selection-background", colors::UI_SELECTION_BACKGROUND);
    let mut id_buf = [0u8; 20];
    let id = fmt_usize(line_idx, &mut id_buf);
    with_transcript_selection(state, sel_bg, || {
        with_message_scope(line_idx, id, ReplyToAuthor::Assistant, false, true, || {
            with_block_kind(BlockKind::CodeLine, f)
        })
    })
}

/// Wraps one rendered panel line in the shared selectable-text element.
///
/// Each line is indexed by `line_idx` (`msg_idx = line_idx`) with `can_reply = false`
/// and `is_reply_content = true` so drag, word double-click, line triple-click,
/// Shift-click, `Cmd/Ctrl+A` highlight painting, and right-click Copy work while
/// transcript-only Reply/Heart actions never appear.
pub fn line(
    state: &TranscriptSelection,
    line_idx: usize,
    text: SharedString,
    highlights: Vec<HighlightSpan>,
    theme: &Theme,
) -> AnyElement {
    with_line_scope(state, line_idx, theme, || {
        let styled = if highlights.is_empty() {
            StyledText::new(text.clone())
        } else {
            StyledText::new(text.clone()).with_highlights(highlights)
        };
        selectable_styled(styled, text)
    })
}

fn fmt_usize(mut n: usize, buf: &mut [u8; 20]) -> &str {
    if n == 0 {
        return "0";
    }
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}

/// Marks the full buffer selected for `Cmd/Ctrl+A`; returns `true` when state changed.
pub fn select_all(state: &TranscriptSelection, text: String) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut inner = state.0.borrow_mut();
    let changed = !inner.select_all || inner.cached_text != text || inner.context_menu.is_some();
    inner.clear_semantic();
    inner.select_all = true;
    inner.cached_text = text;
    changed
}

/// Extracts the currently selected text across `count` indexed lines, including unmounted
/// rows scrolled out of a virtualized viewport.
pub fn selected_text<'a>(
    state: &TranscriptSelection,
    count: usize,
    line_at: impl Fn(usize) -> &'a str,
) -> String {
    let inner = state.0.borrow();
    if inner.select_all {
        return inner.cached_text.clone();
    }
    let Some((lo, hi)) = inner.ordered_range() else {
        return String::new();
    };
    if inner.is_stale() || count == 0 {
        return String::new();
    }
    let start_row = lo.id.msg_idx.min(count - 1);
    let end_row = hi.id.msg_idx.min(count - 1);
    if start_row == end_row {
        let s = line_at(start_row);
        let a = s.floor_char_boundary(lo.byte.min(s.len()));
        let b = s.floor_char_boundary(hi.byte.min(s.len()));
        return s.get(a..b).unwrap_or_default().to_owned();
    }
    let mut out = String::new();
    for row in start_row..=end_row {
        let s = line_at(row);
        if row > start_row {
            out.push('\n');
        }
        if row == start_row {
            let a = s.floor_char_boundary(lo.byte.min(s.len()));
            out.push_str(&s[a..]);
        } else if row == end_row {
            let b = s.floor_char_boundary(hi.byte.min(s.len()));
            out.push_str(&s[..b]);
        } else {
            out.push_str(s);
        }
    }
    out
}

/// Dismisses an open selection context menu first, or clears an active selection/drag.
pub fn dismiss(state: &TranscriptSelection) -> bool {
    state.dismiss_context_menu()
        || ((state.is_dragging() || state.has_selection()) && state.clear())
}

#[doc(hidden)]
pub fn debug_block_count(state: &TranscriptSelection) -> usize {
    state.0.borrow().blocks.len()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::selection::{SelectionBlockId, SelectionPoint};

    use super::*;

    fn pt(row: usize, byte: usize) -> SelectionPoint {
        let mut buf = [0u8; 20];
        SelectionPoint {
            id: SelectionBlockId {
                msg_idx: row,
                block_seq: 0,
            },
            msg_id: Arc::from(fmt_usize(row, &mut buf)),
            byte,
        }
    }

    #[test]
    fn selected_text_spans_unmounted_lines_and_clamps_utf8() {
        let lines = ["alpha é", "middle", "", "omega"];
        let sel = TranscriptSelection::default();
        assert_eq!(selected_text(&sel, lines.len(), |i| lines[i]), "");

        {
            let mut inner = sel.0.borrow_mut();
            inner.anchor = Some(pt(0, 7)); // inside 2-byte 'é' (6..8)
            inner.head = Some(pt(3, 3));
        }
        assert_eq!(
            selected_text(&sel, lines.len(), |i| lines[i]),
            "é\nmiddle\n\nome"
        );

        assert!(select_all(&sel, lines.join("\n")));
        assert!(!select_all(&sel, lines.join("\n")));
        assert_eq!(
            selected_text(&sel, lines.len(), |i| lines[i]),
            "alpha é\nmiddle\n\nomega"
        );
        assert!(dismiss(&sel));
        assert!(!sel.has_selection());
        assert!(!dismiss(&sel));
    }

    #[test]
    fn select_all_paints_range_with_can_reply_false() {
        let sel = TranscriptSelection::default();
        let theme = Theme::dark();
        assert!(select_all(&sel, "let x = 1;\nlet y = 2;".into()));
        let binding =
            with_line_scope(&sel, 0, &theme, crate::selection::take_binding).expect("line binding");
        assert!(!binding.can_reply);
        assert!(binding.is_reply_content);
        assert_eq!(binding.range_for("let x = 1;"), Some(0..10));
    }

    #[test]
    fn fmt_usize_formats_zero_and_large() {
        let mut buf = [0u8; 20];
        assert_eq!(fmt_usize(0, &mut buf), "0");
        assert_eq!(fmt_usize(19_999, &mut buf), "19999");
        assert_eq!(fmt_usize(usize::MAX, &mut buf), usize::MAX.to_string());
    }
}
