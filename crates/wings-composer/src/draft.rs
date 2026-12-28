//! GPUI shapes UTF-8, but platform text services use UTF-16. Keep byte offsets
//! internally, including the direction of a selection, and convert only at the boundary.
use std::{
    collections::VecDeque,
    ops::Range,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

const MAX_HISTORY_ENTRIES: usize = 200;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct Snapshot {
    pub text: String,
    pub anchor: usize,
    pub head: usize,
}

#[derive(Default)]
pub struct Draft {
    pub state: Snapshot,
    pub mark: Option<Range<usize>>,
    past: VecDeque<Snapshot>,
    future: Vec<Snapshot>,
    typed: Option<Instant>,
    // Keep the original selection even when a reconversion first marks unchanged text.
    before_mark: Option<Snapshot>,
}

pub fn normalize(text: &str) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.into()
    }
}

/// End byte offset of every user-perceived character of `text`.
pub fn grapheme_ends(text: &str) -> Vec<usize> {
    text.grapheme_indices(true)
        .map(|(start, piece)| start + piece.len())
        .collect()
}

// Clamp out-of-document requests and round a split surrogate down, never slice through it.
fn byte(s: &str, units: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += c.len_utf16();
        if n > units {
            return i;
        }
    }
    s.len()
}

impl Draft {
    pub fn new(text: String) -> Self {
        let head = text.len();
        Self {
            state: Snapshot {
                text,
                head,
                anchor: head,
            },
            ..Default::default()
        }
    }
    pub fn selection(&self) -> Range<usize> {
        let a = self.state.text.floor_char_boundary(self.state.anchor);
        let b = self.state.text.floor_char_boundary(self.state.head);
        a.min(b)..a.max(b)
    }
    pub fn select(&mut self, anchor: usize, head: usize) {
        self.state.anchor = self.state.text.floor_char_boundary(anchor);
        self.state.head = self.state.text.floor_char_boundary(head);
        self.typed = None;
    }
    pub fn select_all(&mut self) {
        self.select(0, self.state.text.len());
    }
    pub fn selected_text(&self) -> Option<&str> {
        let range = self.selection();
        (!range.is_empty())
            .then(|| self.state.text.get(range))
            .flatten()
    }
    pub fn cut(&mut self) -> Option<String> {
        let range = self.selection();
        if range.is_empty() {
            return None;
        }
        let removed = self.state.text.get(range.clone())?.to_owned();
        self.replace(range, "", false, None, false);
        Some(removed)
    }
    pub fn bytes(&self, r: Range<usize>) -> Range<usize> {
        byte(&self.state.text, r.start)..byte(&self.state.text, r.end.max(r.start))
    }
    pub fn units(&self, r: Range<usize>) -> Range<usize> {
        let s = &self.state.text;
        let lo = s.floor_char_boundary(r.start);
        let hi = s.floor_char_boundary(r.end.max(lo));
        let start = s[..lo].encode_utf16().count();
        start..start + s[lo..hi].encode_utf16().count()
    }
    pub fn previous(&self, word: bool) -> usize {
        let head = self.state.text.floor_char_boundary(self.state.head);
        let prefix = &self.state.text[..head];
        if word {
            prefix
                .unicode_word_indices()
                .next_back()
                .map_or(0, |(i, _)| i)
        } else {
            prefix
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
        }
    }
    pub fn next(&self, word: bool) -> usize {
        let head = self.state.text.floor_char_boundary(self.state.head);
        let s = &self.state.text[head..];
        head + if word {
            s.unicode_word_indices()
                .next()
                .map_or(s.len(), |(i, w)| i + w.len())
        } else {
            s.graphemes(true).next().map_or(0, str::len)
        }
    }
    pub fn word(&self, at: usize) -> Range<usize> {
        let at = self.state.text.floor_char_boundary(at);
        self.state
            .text
            .split_word_bound_indices()
            .find_map(|(start, word)| {
                let end = start + word.len();
                (at < end).then_some(start..end)
            })
            .unwrap_or(at..at)
    }
    fn record(&mut self, snapshot: Snapshot) {
        self.past.push_back(snapshot);
        let mut total_bytes = self
            .past
            .iter()
            .fold(0usize, |acc, entry| acc.saturating_add(entry.text.len()));
        while self.past.len() > MAX_HISTORY_ENTRIES
            || (self.past.len() > 1 && total_bytes > MAX_HISTORY_BYTES)
        {
            if let Some(evicted) = self.past.pop_front() {
                total_bytes = total_bytes.saturating_sub(evicted.text.len());
            }
        }
        self.future.clear();
    }
    /// A second composition may start before the first commit is delivered.
    pub(crate) fn committed_text(&self) -> &str {
        &self.before_mark.as_ref().unwrap_or(&self.state).text
    }

    /// Extend both sides of an in-progress composition. A later commit replaces
    /// just the candidate; undoing it leaves the dictated words in the draft.
    pub(crate) fn append_during_composition(&mut self, words: &str) {
        let Some(before) = self.before_mark.as_mut() else {
            return;
        };
        let undo = before.clone();
        let words = normalize(words.trim());
        for snapshot in [before, &mut self.state] {
            if !snapshot.text.is_empty() && !snapshot.text.ends_with(char::is_whitespace) {
                snapshot.text.push(' ');
            }
            snapshot.text.push_str(&words);
        }
        self.record(undo);
    }

    /// Whether the final text differs from the draft before composition began.
    pub fn finish_mark(&mut self) -> bool {
        self.mark = None;
        if let Some(snapshot) = self.before_mark.take()
            && snapshot.text != self.state.text
        {
            self.record(snapshot);
            return true;
        }
        false
    }
    pub fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|r| self.bytes(r))
            .or_else(|| {
                self.mark.as_ref().map(|r| {
                    let start = self.state.text.floor_char_boundary(r.start);
                    start..self.state.text.floor_char_boundary(r.end.max(start))
                })
            })
            .unwrap_or_else(|| self.selection())
    }
    // `range` is in document bytes. `within` is a UTF-16 selection relative to the NEW preedit.
    pub fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        marking: bool,
        within: Option<Range<usize>>,
        typing: bool,
    ) -> bool {
        let changed = self.replace_buffer(range, text, marking, within, typing);
        if !marking || text.is_empty() {
            self.finish_mark();
        }
        changed
    }
    /// A commit can repeat the last preedit verbatim. Conversely, deleting the mark
    /// can leave the original text unchanged. Compare against the undo snapshot.
    pub(crate) fn commit_mark(&mut self, target: Range<usize>, text: &str) -> bool {
        self.replace_buffer(target, text, false, None, false);
        self.finish_mark()
    }
    fn replace_buffer(
        &mut self,
        range: Range<usize>,
        text: &str,
        marking: bool,
        within: Option<Range<usize>>,
        typing: bool,
    ) -> bool {
        let start = self.state.text.floor_char_boundary(range.start);
        let range_end = self.state.text.floor_char_boundary(range.end.max(start));
        let range = start..range_end;
        let input = normalize(text);
        let changed = self.state.text[range.clone()] != input;
        let end = start + input.len();
        let burst = typing
            && !marking
            && self.mark.is_none()
            && range.is_empty()
            && input != "\n"
            && input.len() <= 4
            && input.chars().count() == 1;
        let merge = burst
            && self
                .typed
                .is_some_and(|t| t.elapsed() < Duration::from_millis(600));
        if marking && start < end && self.before_mark.is_none() {
            self.before_mark = Some(self.state.clone());
        }
        if changed {
            if self.before_mark.is_none() && !merge {
                self.record(self.state.clone());
            } else if self.before_mark.is_some() {
                self.future.clear();
            }
            self.state.text.replace_range(range, &input);
        }
        self.typed = burst.then(Instant::now);
        if marking && start < end {
            self.mark = Some(start..end);
        }
        let relative = |n| {
            let offset = byte(text, n);
            if text.contains('\r') {
                normalize(&text[..offset]).len()
            } else {
                offset
            }
        };
        let selection = within
            .map(|r| start + relative(r.start)..start + relative(r.end.max(r.start)))
            .unwrap_or(end..end);
        self.state.anchor = selection.start;
        self.state.head = selection.end;
        changed
    }
    /// A completion replaces the whole projection, but is a single edit in this draft.
    pub(crate) fn apply_completion(&mut self, text: String, caret: usize) {
        self.finish_mark();
        let next = Snapshot {
            text,
            ..Snapshot::default()
        };
        let previous = std::mem::replace(&mut self.state, next);
        self.select(caret, caret);
        self.record(previous);
    }

    pub(crate) fn reset_undo_history(&mut self) {
        self.past.clear();
        self.future.clear();
        self.typed = None;
        // An owner switch can skip set_text when both committed drafts are equal.
        // Restore that shared text, not the outgoing owner's in-progress replacement.
        if let Some(before) = self.before_mark.take() {
            self.state = before;
        }
        self.mark = None;
    }

    pub fn history(&mut self, redo: bool) -> bool {
        self.typed = None;
        if !redo {
            self.finish_mark();
        }
        let Some(next) = (if redo {
            self.future.pop()
        } else {
            self.past.pop_back()
        }) else {
            return false;
        };
        let old = std::mem::replace(&mut self.state, next);
        if redo {
            self.past.push_back(old);
        } else {
            self.future.push(old);
        }
        self.mark = None;
        self.before_mark = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paste_keeps_lines() {
        let mut d = Draft::default();
        d.replace(0..0, "A🍊\r\n你", false, None, false);
        assert_eq!(d.state.text, "A🍊\n你");
        assert_eq!(d.bytes(2..usize::MAX), 1..d.state.text.len());
        assert_eq!(d.units(d.bytes(1..3)), 1..3);
    }
    #[test]
    fn composition_is_one_edit_with_relative_utf16_selection() {
        let mut d = Draft::new("a🌱z".into());
        d.select(5, 1);
        d.replace(d.target(None), "ni", true, Some(1..2), false);
        d.replace(d.target(None), "🌴に", true, Some(2..3), false);
        assert_eq!(d.selection(), 5..8);
        d.replace(d.target(None), "你", false, None, true);
        assert_eq!(d.state.text, "a你z");
        assert!(d.history(false));
        assert_eq!(d.state.text, "a🌱z");
        assert_eq!(d.state.head, 1);
        assert!(!d.history(false));
        assert!(d.history(true));
        assert_eq!(d.state.text, "a你z");
    }
    #[test]
    fn reconversion_undo_starts_before_the_first_mark() {
        let mut d = Draft::new("かな".into());
        d.select(0, 6);
        d.replace(d.target(None), "かな", true, None, false);
        d.replace(d.target(None), "仮名", false, None, true);
        assert!(d.history(false));
        assert_eq!(d.state.text, "かな");
        assert_eq!(d.selection(), 0..6);
    }
    #[test]
    fn burst_and_graphemes() {
        let mut d = Draft::new("👨‍👩‍👧e\u{301}".into());
        let end = d.state.head;
        let mid = d.previous(false);
        assert_eq!(mid, "👨‍👩‍👧".len());
        d.select(mid, mid);
        assert_eq!(d.previous(false), 0);
        assert_eq!(d.next(false), end);
        for t in ["a", "b"] {
            d.replace(d.selection(), t, false, None, true);
        }
        assert!(d.history(false));
        assert_eq!(d.state.head, mid);
        d.replace(d.selection(), "X", false, None, true);
        assert!(!d.history(true));
    }
    #[test]
    fn changed_mark_clears_stale_redo_and_preserves_before_mark() {
        let mut d = Draft::new("a".into());
        d.replace(1..1, "b", false, None, false);
        assert!(d.history(false));
        assert_eq!(d.state.text, "a");
        // Unchanged reconversion preserves redo.
        d.replace(0..1, "a", true, None, false);
        assert!(d.history(true));
        assert_eq!(d.state.text, "ab");
        assert!(d.history(false));
        // Editing inside an active mark drops stale redo so Redo cannot lose `before_mark`.
        d.replace(1..1, "に", true, None, false);
        assert!(!d.history(true));
        assert_eq!(d.state.text, "aに");
        assert!(d.history(false));
        assert_eq!(d.state.text, "a");
    }
    #[test]
    fn undo_history_evicts_oldest_when_exceeding_byte_budget() {
        let mut d = Draft::default();
        let chunk = "x".repeat(4 * 1024 * 1024);
        for i in 0..6 {
            let next = format!("{chunk}{i}");
            d.replace(0..d.state.text.len(), &next, false, None, false);
        }
        let total: usize = d.past.iter().map(|s| s.text.len()).sum();
        assert!(total <= MAX_HISTORY_BYTES);
        assert!(!d.past.is_empty() && d.past.len() < 6);
        assert!(d.history(false));
        assert!(d.state.text.ends_with('4'));
    }
    #[test]
    fn target_clamps_out_of_bounds_inverted_and_mid_codepoint_mark() {
        let mut d = Draft::new("a🚀b".into());
        for (start, end) in [(0, 99), (2, 4), (3, 99), (5, 2), (99, 100)] {
            d.mark = Some(start..end);
            let r = d.target(None);
            assert!(r.start <= r.end && r.end <= d.state.text.len());
            assert!(d.state.text.is_char_boundary(r.start));
            assert!(d.state.text.is_char_boundary(r.end));
            let _ = &d.state.text[r];
        }
    }
}
