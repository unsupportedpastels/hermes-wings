//! Single-line editable draft state for `wings-sidebar` inline rename and name-creation fields
//! (`project_menu` and `agent_menu`), avoiding a lateral dependency on `wings-composer`.

use std::cell::RefCell;
use std::ops::Range;

use gpui::{
    Div, InteractiveElement, KeyDownEvent, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder,
};
use wings_tokens::generated::{font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::scale::px;

const CARET_W_PX: f32 = 1.5;
const CARET_H_PX: f32 = 14.0;
const MAX_KILL_BYTES: usize = 64 * 1024;

thread_local! {
    static RENAME_KILL_BUFFER: RefCell<String> = const { RefCell::new(String::new()) };
}

fn record_kill(text: &str) {
    if !text.is_empty() && text.len() <= MAX_KILL_BYTES {
        RENAME_KILL_BUFFER.with(|buf| {
            let mut b = buf.borrow_mut();
            b.clear();
            b.push_str(text);
        });
    }
}

fn killed_text() -> String {
    RENAME_KILL_BUFFER.with(|buf| buf.borrow().clone())
}

/// Editable single-line text with byte-offset caret and anchor (always on char boundaries).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RenameDraft {
    pub(crate) text: String,
    caret: usize,
    anchor: usize,
}

impl RenameDraft {
    pub(crate) fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let end = text.len();
        Self {
            text,
            caret: end,
            anchor: end,
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    pub(crate) fn select_all(&mut self) -> bool {
        let end = self.text.len();
        let changed = self.anchor != 0 || self.caret != end;
        (self.anchor, self.caret) = (0, end);
        changed
    }

    fn before(&self, at: usize) -> usize {
        self.text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn after(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map_or(at, |c| at + c.len_utf8())
    }

    fn word_left(&self, at: usize) -> usize {
        let mut cur = at;
        while cur > 0 {
            let prev = self.before(cur);
            if self.text[prev..cur].chars().all(is_word_sep) {
                cur = prev;
            } else {
                break;
            }
        }
        while cur > 0 {
            let prev = self.before(cur);
            if !self.text[prev..cur].chars().all(is_word_sep) {
                cur = prev;
            } else {
                break;
            }
        }
        cur
    }

    fn word_right(&self, at: usize) -> usize {
        let end = self.text.len();
        let mut cur = at;
        while cur < end {
            let next = self.after(cur);
            if self.text[cur..next].chars().all(is_word_sep) {
                cur = next;
            } else {
                break;
            }
        }
        while cur < end {
            let next = self.after(cur);
            if !self.text[cur..next].chars().all(is_word_sep) {
                cur = next;
            } else {
                break;
            }
        }
        cur
    }

    fn move_to(&mut self, at: usize, select: bool) -> bool {
        let next_anchor = if select { self.anchor } else { at };
        let changed = self.caret != at || self.anchor != next_anchor;
        self.caret = at;
        self.anchor = next_anchor;
        changed
    }

    fn replace_range(&mut self, range: Range<usize>, insert: &str, max_chars: usize) -> bool {
        let removed_chars = self.text[range.clone()].chars().count();
        let kept_chars = self.text.chars().count().saturating_sub(removed_chars);
        let room = max_chars.saturating_sub(kept_chars);
        let mut clean = String::new();
        for ch in insert.chars() {
            if ch.is_control() {
                continue;
            }
            if clean.chars().count() >= room {
                break;
            }
            clean.push(ch);
        }
        if range.is_empty() && clean.is_empty() {
            return false;
        }
        let start = range.start;
        self.text.replace_range(range, &clean);
        let next = start + clean.len();
        (self.anchor, self.caret) = (next, next);
        true
    }

    fn delete_or(&mut self, fallback: Range<usize>, kill: bool) -> bool {
        let sel = self.selection();
        let range = if sel.is_empty() { fallback } else { sel };
        if range.is_empty() {
            return false;
        }
        if kill {
            record_kill(&self.text[range.clone()]);
        }
        self.text.replace_range(range.clone(), "");
        (self.anchor, self.caret) = (range.start, range.start);
        true
    }

    fn transpose(&mut self) -> bool {
        if !self.selection().is_empty() {
            return false;
        }
        let starts: Vec<usize> = self
            .text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(self.text.len()))
            .collect();
        if starts.len() < 3 {
            return false;
        }
        let idx = starts.partition_point(|&b| b < self.caret);
        let pivot = if idx == 0 {
            1
        } else if idx >= starts.len() - 1 {
            starts.len() - 2
        } else {
            idx
        };
        let (a, mid, b) = (starts[pivot - 1], starts[pivot], starts[pivot + 1]);
        let swapped = format!("{}{}", &self.text[mid..b], &self.text[a..mid]);
        self.text.replace_range(a..b, &swapped);
        (self.anchor, self.caret) = (b, b);
        true
    }

    /// Applies one editing or navigation keystroke. Returns `true` when text, caret, or
    /// selection changed (caller should refresh).
    pub(crate) fn apply_key_for(
        &mut self,
        event: &KeyDownEvent,
        mac: bool,
        max_chars: usize,
        read_clip: impl FnOnce() -> Option<String>,
        write_clip: impl FnOnce(String),
    ) -> bool {
        let m = event.keystroke.modifiers;
        let (cmd, word) = if mac {
            (m.platform && !m.control, m.alt)
        } else {
            (m.control && !m.platform && !m.alt, m.control)
        };
        let mac_ctrl = mac && m.control && !m.platform && !m.alt && !m.function;
        let end = self.text.len();
        let sel = self.selection();
        match event.keystroke.key.as_str() {
            "backspace" => {
                let fallback = if mac && cmd {
                    0..self.caret
                } else if word {
                    self.word_left(self.caret)..self.caret
                } else {
                    self.before(self.caret)..self.caret
                };
                self.delete_or(fallback, false)
            }
            "delete" => {
                let fallback = if mac && cmd {
                    self.caret..end
                } else if word {
                    self.caret..self.word_right(self.caret)
                } else {
                    self.caret..self.after(self.caret)
                };
                self.delete_or(fallback, false)
            }
            "left" if mac && cmd => self.move_to(0, m.shift),
            "right" if mac && cmd => self.move_to(end, m.shift),
            "left" if word => self.move_to(self.word_left(self.caret), m.shift),
            "right" if word => self.move_to(self.word_right(self.caret), m.shift),
            "left" if !sel.is_empty() && !m.shift => self.move_to(sel.start, false),
            "right" if !sel.is_empty() && !m.shift => self.move_to(sel.end, false),
            "left" => self.move_to(self.before(self.caret), m.shift),
            "right" => self.move_to(self.after(self.caret), m.shift),
            "home" => self.move_to(0, m.shift),
            "end" => self.move_to(end, m.shift),
            "a" if cmd => self.select_all(),
            "c" if cmd => {
                if !sel.is_empty() {
                    write_clip(self.text[sel].to_owned());
                }
                false
            }
            "x" if cmd => {
                if sel.is_empty() {
                    false
                } else {
                    write_clip(self.text[sel.clone()].to_owned());
                    self.delete_or(sel, false)
                }
            }
            "v" if cmd => read_clip().is_some_and(|clip| self.replace_range(sel, &clip, max_chars)),
            "a" if mac_ctrl => self.move_to(0, m.shift),
            "e" if mac_ctrl => self.move_to(end, m.shift),
            "b" if mac_ctrl => self.move_to(self.before(self.caret), m.shift),
            "f" if mac_ctrl => self.move_to(self.after(self.caret), m.shift),
            "d" if mac_ctrl => self.delete_or(self.caret..self.after(self.caret), false),
            "h" if mac_ctrl => self.delete_or(self.before(self.caret)..self.caret, false),
            "k" if mac_ctrl => self.delete_or(self.caret..end, true),
            "u" if mac_ctrl => self.delete_or(0..self.caret, true),
            "w" if mac_ctrl => self.delete_or(self.word_left(self.caret)..self.caret, true),
            "t" if mac_ctrl => self.transpose(),
            "y" if mac_ctrl => {
                let text = killed_text();
                !text.is_empty() && self.replace_range(sel, &text, max_chars)
            }
            _ => {
                if m.control || m.platform || m.alt || m.function {
                    return false;
                }
                event
                    .keystroke
                    .key_char
                    .as_deref()
                    .is_some_and(|text| self.replace_range(sel, text, max_chars))
            }
        }
    }
}

fn is_word_sep(ch: char) -> bool {
    !ch.is_alphanumeric() && ch != '_'
}

/// Renders the shared single-line rename box with caret and selection highlight.
pub(crate) fn render_rename_field(
    draft: &RenameDraft,
    placeholder: &'static str,
    min_h_px: f32,
    theme: &Theme,
) -> Div {
    let text = draft.as_str();
    let has_text = !text.is_empty();
    let sel = draft.selection();
    let caret = || {
        div()
            .flex_none()
            .w(px(CARET_W_PX))
            .h(px(CARET_H_PX))
            .bg(theme.text_primary())
    };
    let field = div()
        .key_context(wings_ui::text_focus::CONTEXT)
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .min_h(px(min_h_px))
        .px(px(spacing::PORTAL_SPACE_COMPACT))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.sidebar_hover())
        .border_1()
        .border_color(theme.focus_ring())
        .overflow_hidden()
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .text_color(if has_text {
            theme.text_primary()
        } else {
            theme.sidebar_label()
        });
    if !has_text {
        return field.child(caret()).child(
            div()
                .min_w_0()
                .truncate()
                .child(SharedString::new_static(placeholder)),
        );
    }
    let before = &text[..sel.start];
    let selected = &text[sel.clone()];
    let after = &text[sel.end..];
    field
        .when(!before.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .child(SharedString::from(before.to_owned())),
            )
        })
        .when(!selected.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .bg(theme.text_selection())
                    .child(SharedString::from(selected.to_owned())),
            )
        })
        .when(selected.is_empty(), |el| el.child(caret()))
        .when(!after.is_empty(), |el| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(after.to_owned())),
            )
        })
}

#[cfg(test)]
mod tests {
    use gpui::Keystroke;

    use super::*;

    fn ev(spec: &'static str, ch: Option<&str>) -> KeyDownEvent {
        let mut ks = Keystroke::parse(spec).unwrap();
        ks.key_char = ch.map(str::to_owned);
        KeyDownEvent {
            keystroke: ks,
            is_held: false,
            prefer_character_input: false,
        }
    }

    #[test]
    fn non_mac_select_all_clipboard_and_word_edits() {
        let mut d = RenameDraft::new("hello world");
        let mut clip = String::new();
        assert!(d.apply_key_for(&ev("ctrl-a", None), false, 25, || None, |_| {}));
        assert_eq!(d.selection(), 0..11);
        d.apply_key_for(&ev("ctrl-c", None), false, 25, || None, |s| clip = s);
        assert_eq!(clip, "hello world");
        assert!(d.apply_key_for(&ev("backspace", None), false, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "");
        assert!(d.apply_key_for(
            &ev("ctrl-v", None),
            false,
            10,
            || Some("alpha\nbeta gamma".into()),
            |_| {}
        ));
        assert_eq!(d.as_str(), "alphabeta ");
        assert!(d.apply_key_for(&ev("home", None), false, 25, || None, |_| {}));
        assert!(d.apply_key_for(&ev("delete", None), false, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "lphabeta ");
        assert!(d.apply_key_for(&ev("ctrl-a", None), false, 25, || None, |_| {}));
        assert!(d.apply_key_for(&ev("ctrl-x", None), false, 25, || None, |s| clip = s));
        assert_eq!(clip, "lphabeta ");
        assert_eq!(d.as_str(), "");
    }

    #[test]
    fn mac_cmd_and_ctrl_editing_keys() {
        let mut d = RenameDraft::new("foo bar baz");
        // Cmd+A selects all; Ctrl+A moves to line start.
        assert!(d.apply_key_for(&ev("cmd-a", None), true, 25, || None, |_| {}));
        assert_eq!(d.selection(), 0..11);
        assert!(d.apply_key_for(&ev("ctrl-a", None), true, 25, || None, |_| {}));
        assert_eq!(d.selection(), 0..0);
        // Ctrl+F moves right, Ctrl+D deletes forward.
        assert!(d.apply_key_for(&ev("ctrl-f", None), true, 25, || None, |_| {}));
        assert!(d.apply_key_for(&ev("ctrl-d", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "fo bar baz");
        // Ctrl+H deletes backward.
        assert!(d.apply_key_for(&ev("ctrl-h", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "o bar baz");
        // Ctrl+E -> end, Ctrl+B -> left, Ctrl+T -> transpose 'a' and 'z'.
        assert!(d.apply_key_for(&ev("ctrl-e", None), true, 25, || None, |_| {}));
        assert!(d.apply_key_for(&ev("ctrl-b", None), true, 25, || None, |_| {}));
        assert!(d.apply_key_for(&ev("ctrl-t", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "o bar bza");
        // Ctrl+W kills previous word, Ctrl+A + Ctrl+Y yanks it back at start.
        assert!(d.apply_key_for(&ev("ctrl-w", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "o bar ");
        assert!(d.apply_key_for(&ev("ctrl-a", None), true, 25, || None, |_| {}));
        assert!(d.apply_key_for(&ev("ctrl-y", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "bzao bar ");
        // Ctrl+K kills to end.
        assert!(d.apply_key_for(&ev("ctrl-k", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "bza");
        // Ctrl+U kills to start.
        assert!(d.apply_key_for(&ev("ctrl-u", None), true, 25, || None, |_| {}));
        assert_eq!(d.as_str(), "");
    }
}
