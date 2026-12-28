//! Shows a linked chat by its title, as Desktop does (`session-link-title.ts`).
//!
//! The draft keeps the reference itself, `@session:agent/id`; only what is drawn differs. A
//! reference whose title is not known is drawn as it is.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

use crate::input::ComposerInput;
use crate::refs::{ChipTone, chip_spans};

/// Longest title drawn; the rest is cut so one chat cannot fill the composer.
const MAX_CHARS: usize = 48;
const MAX_TITLES: usize = 512;

#[derive(Default)]
struct Titles {
    known: HashMap<String, String>,
    /// Changes with every title, so a drawn draft can tell that it is out of date.
    version: u64,
}

thread_local! {
    static TITLES: RefCell<Titles> = RefCell::default();
}

/// The title as drawn: one line, no control characters, a sensible length.
fn clean(title: &str) -> String {
    let words: Vec<&str> = title
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(MAX_CHARS) {
        Some((cut, _)) => format!("{}…", line[..cut].trim_end()),
        None => line,
    }
}

/// Remembers the title behind a reference such as `@session:default/id`.
pub fn remember(reference: &str, title: &str) {
    let title = clean(title);
    if title.is_empty() {
        return;
    }
    TITLES.with_borrow_mut(|titles| {
        if titles.known.get(reference) == Some(&title) {
            return;
        }
        if titles.known.len() >= MAX_TITLES {
            titles.known.clear();
        }
        titles.known.insert(reference.to_owned(), title);
        titles.version += 1;
    });
}

/// Every chat reference in `text`.
pub fn references(text: &str) -> Vec<&str> {
    if !text.contains("@session:") {
        return Vec::new();
    }
    let chips = chip_spans(text).into_iter();
    chips
        .filter(|c| c.tone == ChipTone::Session)
        .map(|c| &text[c.range])
        .collect()
}

pub(crate) fn version() -> u64 {
    TITLES.with_borrow(|titles| titles.version)
}

/// What to draw for one reference.
pub fn shown(token: &str) -> String {
    known_title(token).unwrap_or_else(|| token.to_owned())
}

pub use crate::ref_display::parse_session_ref;

/// Returns the remembered title for `token`, or `None` when none is cached.
pub(crate) fn known_title(token: &str) -> Option<String> {
    TITLES.with_borrow(|titles| titles.known.get(token).cloned())
}

/// Painted icon slot recorded in [`Shown`] for one hydrated chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChipIcon {
    pub(crate) display_start: usize,
    pub(crate) spacer_len: usize,
    pub(crate) src_start: usize,
    pub(crate) src_end: usize,
    pub(crate) tone: ChipTone,
}

/// Where the drawn text differs from the draft.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    /// Matching ranges of the draft and of the drawn text, in order.
    spans: Vec<(Range<usize>, Range<usize>)>,
    icons: Vec<ChipIcon>,
    pub(crate) version: u64,
    pub(crate) catalog_version: u64,
}

impl Shown {
    pub(crate) fn empty_current() -> Self {
        Self {
            spans: Vec::new(),
            icons: Vec::new(),
            version: version(),
            catalog_version: crate::ref_catalog::version(),
        }
    }

    pub(crate) fn set_spans(
        &mut self,
        spans: Vec<(Range<usize>, Range<usize>)>,
        icons: Vec<ChipIcon>,
    ) {
        self.spans = spans;
        self.icons = icons;
    }

    pub(crate) fn icons(&self) -> &[ChipIcon] {
        &self.icons
    }

    pub(crate) fn is_current(&self, text: &str) -> bool {
        (self.version == version() || !text.contains('@'))
            && (self.catalog_version == crate::ref_catalog::version() || !text.contains('/'))
    }

    /// The text to draw for a multiline draft, and how the two match up.
    #[cfg(test)]
    pub(crate) fn of(text: &str) -> (Option<String>, Self) {
        let (drawn, shown, _) = crate::ref_display::build_display(text, None, "");
        (drawn, shown)
    }

    pub(crate) fn to_display(&self, offset: usize) -> usize {
        let idx = self.spans.partition_point(|(src, _)| src.start < offset);
        match idx.checked_sub(1).and_then(|i| self.spans.get(i)) {
            None => offset,
            Some((src, out)) if offset < src.end => out.start,
            Some((src, out)) => out.end.saturating_add(offset.saturating_sub(src.end)),
        }
    }

    pub(crate) fn to_source(&self, offset: usize) -> usize {
        let idx = self.spans.partition_point(|(_, out)| out.start < offset);
        match idx.checked_sub(1).and_then(|i| self.spans.get(i)) {
            None => offset,
            Some((src, out)) if offset < out.end => {
                // Inside an atomic chip: the nearer side of it.
                let middle = usize::midpoint(out.start, out.end);
                if offset < middle { src.start } else { src.end }
            }
            Some((src, out)) => src.end.saturating_add(offset.saturating_sub(out.end)),
        }
    }

    pub(crate) fn source_around(&self, offset: usize) -> Option<Range<usize>> {
        let idx = self.spans.partition_point(|(src, _)| src.start < offset);
        let (src, _) = idx.checked_sub(1).and_then(|i| self.spans.get(i))?;
        (offset < src.end).then(|| src.clone())
    }

    pub(crate) fn source_starting_at(&self, offset: usize) -> Option<Range<usize>> {
        let idx = self.spans.partition_point(|(src, _)| src.start < offset);
        let (src, _) = self.spans.get(idx)?;
        (src.start == offset).then(|| src.clone())
    }
}

/// The hydrated reference strictly around `offset`, which a caret must not stand inside.
#[cfg(test)]
pub(crate) fn around(text: &str, offset: usize) -> Option<Range<usize>> {
    crate::ref_display::around_chip(text, None, None, offset)
}

impl ComposerInput {
    /// Removes the hydrated reference immediately after the caret whole, as Backspace does.
    pub(crate) fn delete_title_ahead(&mut self) -> bool {
        if self.single_line || self.masked || !self.draft.selection().is_empty() {
            return false;
        }
        let head = self
            .draft
            .state
            .text
            .floor_char_boundary(self.draft.state.head);
        let cached = self
            .last_layout
            .as_ref()
            .filter(|l| {
                !l.single_line
                    && !l.masked
                    && l.text.as_ref() == self.draft.state.text
                    && l.marked_range == self.draft.mark
            })
            .map(|l| &l.shown);
        let chip = crate::ref_display::chip_starting_at(
            &self.draft.state.text,
            self.draft.mark.as_ref(),
            cached,
            head,
        );
        chip.is_some_and(|chip| self.draft.replace(chip, "", false, None, false))
    }

    /// Keeps a selection from ending inside a hydrated reference chip.
    pub(crate) fn around_titles(&self, anchor: usize, head: usize) -> (usize, usize) {
        if self.single_line || self.masked {
            return (anchor, head);
        }
        let text = &self.draft.state.text;
        let mark = self.draft.mark.as_ref();
        let cached = self
            .last_layout
            .as_ref()
            .filter(|l| {
                !l.single_line
                    && !l.masked
                    && l.text.as_ref() == text.as_str()
                    && l.marked_range == self.draft.mark
            })
            .map(|l| &l.shown);
        let beyond = |at: usize, right: bool| {
            let at = text.floor_char_boundary(at);
            match crate::ref_display::around_chip(text, mark, cached, at) {
                Some(chip) if right => chip.end,
                Some(chip) => chip.start,
                None => at,
            }
        };
        let to = beyond(head, head > self.draft.state.head);
        let from = if anchor == head {
            to
        } else {
            beyond(anchor, anchor > head)
        };
        (from, to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_chat_is_drawn_by_its_title_and_offsets_follow() {
        let (one, two) = ("@session:default/titled-1", "@session:ada/titled-2");
        remember(one, "Release\n notes");
        remember(two, "Größe");
        let text = format!("see {one} and {two}, ok @session:default/unknown");
        let (drawn, shown) = Shown::of(&text);
        let drawn = drawn.unwrap();
        // A reference without a remembered title uses the short fallback id (session-refs.ts:69).
        assert_eq!(drawn, "see Release notes and titled-2, ok unknown");
        let text = text.replace(',', " ");
        let (drawn2, shown2) = Shown::of(&text);
        let drawn2 = drawn2.unwrap();
        assert_eq!(drawn2, "see Release notes and Größe  ok unknown");
        for (needle, src, out) in [
            ("see", &text, &drawn2),
            (" and ", &text, &drawn2),
            ("ok", &text, &drawn2),
        ] {
            let (a, b) = (src.find(needle).unwrap(), out.find(needle).unwrap());
            assert_eq!(
                (shown2.to_display(a), shown2.to_source(b)),
                (b, a),
                "{needle}"
            );
        }
        assert_eq!(shown.to_display(text.len()), drawn.len());
        assert_eq!(shown2.to_source(drawn2.len()), text.len());
        // Inside a title only its two ends exist.
        let (start, end) = (4, 4 + one.len());
        assert_eq!(shown2.to_source(5), start);
        assert_eq!(shown2.to_source(16), end);
        assert_eq!(shown2.to_display(start + 3), 4);
        assert_eq!(around(&text, start + 3), Some(start..end));
        assert_eq!(around(&text, start), None);
        assert_eq!(around(&text, end), None);
    }

    #[test]
    fn titles_are_one_short_line_and_changes_are_noticed() {
        let token = "@session:default/titled-3";
        remember(token, " \n ");
        assert_eq!(shown(token), token, "an empty title changes nothing");
        remember(token, &"é".repeat(400));
        assert_eq!(shown(token).chars().count(), MAX_CHARS + 1);
        let before = version();
        remember(token, "New name");
        assert_ne!(version(), before);
        let before = version();
        remember(token, "New name");
        assert_eq!(version(), before);
        assert_eq!(references(&format!("a {token} @file:x b")), [token]);
    }
}
