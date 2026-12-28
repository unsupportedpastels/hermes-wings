//! The text being edited, line by line, with undo.
//!
//! Every line keeps the ending it came with, so text that is not touched is written back exactly.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// A place in the text: line, then byte within the line.
pub(super) type Pos = (usize, usize);

/// Most steps that can be undone.
const MAX_UNDO: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Lf,
    CrLf,
    /// The last line.
    None,
}

impl End {
    const fn text(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::None => "",
        }
    }
}

#[derive(Debug)]
struct Line {
    text: String,
    end: End,
}

/// Splits text into lines; the last one has no ending.
fn split(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for piece in text.split_inclusive('\n') {
        let (body, end) = match piece.strip_suffix('\n') {
            Some(body) => match body.strip_suffix('\r') {
                Some(body) => (body, End::CrLf),
                None => (body, End::Lf),
            },
            None => (piece, End::None),
        };
        lines.push(Line {
            text: body.to_owned(),
            end,
        });
    }
    if lines.last().is_none_or(|l| l.end != End::None) {
        lines.push(Line {
            text: String::new(),
            end: End::None,
        });
    }
    lines
}

/// One change: `removed` stood at `at` and `inserted` took its place.
#[derive(Debug)]
struct Edit {
    at: Pos,
    removed: String,
    inserted: String,
    before: (Pos, Pos),
    /// More typing may still join this step.
    open: bool,
}

/// Where the caret goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up(usize),
    Down(usize),
    LineStart,
    LineEnd,
    Start,
    End,
}

#[derive(Debug)]
pub(super) struct Buffer {
    lines: Vec<Line>,
    /// Length of the whole text in bytes.
    len: usize,
    pub(super) anchor: Pos,
    pub(super) caret: Pos,
    /// Column kept while moving up and down through shorter lines, in characters.
    goal: Option<usize>,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
}

impl Buffer {
    pub(super) fn new(text: &str) -> Self {
        Self {
            lines: split(text),
            len: text.len(),
            anchor: (0, 0),
            caret: (0, 0),
            goal: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
    pub(super) fn text(&self) -> String {
        let mut out = String::with_capacity(self.len);
        for line in &self.lines {
            out.push_str(&line.text);
            out.push_str(line.end.text());
        }
        out
    }
    /// Whether the text is `other`, without building it.
    pub(super) fn is_text(&self, other: &str) -> bool {
        if self.len != other.len() {
            return false;
        }
        let mut rest = other.as_bytes();
        self.lines.iter().all(|line| {
            [line.text.as_bytes(), line.end.text().as_bytes()]
                .into_iter()
                .all(|part| {
                    let same = rest.get(..part.len()) == Some(part);
                    rest = rest.get(part.len()..).unwrap_or_default();
                    same
                })
        })
    }
    pub(super) const fn len(&self) -> usize {
        self.len
    }
    /// Cuts sorted parts of the whole text into parts of each line.
    pub(super) fn by_line<T: Clone>(
        &self,
        parts: Vec<(Range<usize>, T)>,
    ) -> Vec<Vec<(Range<usize>, T)>> {
        let mut parts = parts.into_iter().peekable();
        let mut start = 0;
        let mut out = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            let end = start + line.text.len();
            let next = end + line.end.text().len();
            let mut found = Vec::new();
            while let Some((range, _)) = parts.peek() {
                if range.start >= end {
                    break;
                }
                let cut = range.start.max(start) - start..range.end.min(end) - start;
                let (more, reaches_on) = (range.end > start, range.end > next);
                if let Some((_, value)) = parts.peek().filter(|_| more) {
                    found.push((cut, value.clone()));
                }
                if reaches_on {
                    break;
                }
                parts.next();
            }
            out.push(found);
            start = next;
        }
        out
    }
    pub(super) fn count(&self) -> usize {
        self.lines.len()
    }
    pub(super) fn line(&self, at: usize) -> &str {
        self.lines.get(at).map_or("", |l| &l.text)
    }
    pub(super) fn selection(&self) -> Range<Pos> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    pub(super) fn has_selection(&self) -> bool {
        self.anchor != self.caret
    }
    pub(super) fn slice(&self, range: Range<Pos>) -> String {
        let (from, to) = (range.start, range.end);
        if from.0 == to.0 {
            return self.line(from.0)[from.1..to.1].to_owned();
        }
        let mut out = String::new();
        for (i, line) in self.lines[from.0..=to.0].iter().enumerate() {
            let at = from.0 + i;
            let start = if at == from.0 { from.1 } else { 0 };
            if at == to.0 {
                out.push_str(&line.text[start..to.1]);
            } else {
                out.push_str(&line.text[start..]);
                out.push_str(line.end.text());
            }
        }
        out
    }

    /// The nearest place that exists.
    pub(super) fn clamp(&self, (line, col): Pos) -> Pos {
        let line = line.min(self.lines.len() - 1);
        (line, self.line(line).floor_char_boundary(col))
    }

    fn end_of(&self, at: Pos, text: &str) -> Pos {
        match text.rfind('\n') {
            Some(last) => (at.0 + text.matches('\n').count(), text.len() - last - 1),
            None => (at.0, at.1 + text.len()),
        }
    }

    /// Puts `text` in the place of `range`.
    fn splice(&mut self, range: Range<Pos>, text: &str) -> Pos {
        let (from, to) = (range.start, range.end);
        let removed = self.slice(from..to).len();
        self.len = self.len - removed + text.len();
        let end = self.end_of(from, text);
        if from.0 == to.0 && !text.contains('\n') {
            self.lines[from.0].text.replace_range(from.1..to.1, text);
            return end;
        }
        let head = self.line(from.0)[..from.1].to_owned();
        let (tail, last) = (&self.lines[to.0], self.lines[to.0].end);
        let mut new = split(&format!("{head}{text}{}", &tail.text[to.1..]));
        if let Some(line) = new.last_mut() {
            line.end = last;
        }
        self.lines.splice(from.0..=to.0, new);
        end
    }

    fn replace(&mut self, range: Range<Pos>, text: &str, typed: bool) {
        let before = (self.anchor, self.caret);
        let removed = self.slice(range.clone());
        if removed.is_empty() && text.is_empty() {
            return;
        }
        let end = self.splice(range.clone(), text);
        (self.anchor, self.caret, self.goal) = (end, end, None);
        self.redo.clear();
        let joins = typed && removed.is_empty() && !text.contains(char::is_whitespace);
        if joins
            && let Some(last) = self.undo.last()
            && last.open
            && self.end_of(last.at, &last.inserted) == range.start
            && let Some(last) = self.undo.last_mut()
        {
            last.inserted.push_str(text);
            return;
        }
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(Edit {
            at: range.start,
            removed,
            inserted: text.to_owned(),
            before,
            open: typed && !text.contains('\n'),
        });
    }

    /// The ending new lines get: that of the lines around them.
    fn ending(&self) -> End {
        let line = self.caret.0;
        let near = [line, line.wrapping_sub(1), 0];
        let mut ends = near.iter().filter_map(|i| Some(self.lines.get(*i)?.end));
        ends.find(|e| *e != End::None).unwrap_or(End::Lf)
    }

    /// Replaces the selection, giving new lines the ending the text already uses.
    pub(super) fn insert(&mut self, text: &str, typed: bool) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = text.replace('\n', self.ending().text());
        self.replace(self.selection(), &text, typed);
    }

    /// A candidate, its revisions, and its final spelling are a single undo step.
    pub(super) fn compose(&mut self, range: Range<Pos>, text: &str, continuing: bool) {
        if continuing
            && self.undo.last().is_some_and(|last| {
                last.at == range.start && self.end_of(last.at, &last.inserted) == range.end
            })
        {
            let end = self.splice(range, text);
            (self.anchor, self.caret, self.goal) = (end, end, None);
            if let Some(last) = self.undo.last_mut() {
                text.clone_into(&mut last.inserted);
            }
        } else {
            self.replace(range, text, false);
        }
    }

    /// Replaces `range` supplied by the platform.
    pub(super) fn insert_at(&mut self, range: Range<Pos>, text: &str) {
        (self.anchor, self.caret) = (range.start, range.end);
        self.insert(text, true);
    }

    /// Starts a new line indented like this one.
    pub(super) fn new_line(&mut self) {
        let start = self.selection().start;
        let line = &self.line(start.0)[..start.1];
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let text = format!("\n{}", &line[..indent]);
        self.insert(&text, false);
    }

    /// Removes the selection, or what lies between the caret and where `to` leads.
    pub(super) fn delete(&mut self, to: Move) {
        if !self.has_selection() {
            self.go(to, true);
        }
        self.replace(self.selection(), "", false);
    }

    /// Like [`Self::delete`], returning the removed text (empty when nothing was removed).
    pub(super) fn delete_returning(&mut self, to: Move) -> String {
        if !self.has_selection() {
            self.go(to, true);
        }
        let range = self.selection();
        let removed = self.slice(range.clone());
        if !removed.is_empty() {
            self.replace(range, "", false);
        }
        removed
    }

    /// Swaps the two graphemes around a collapsed caret on the current line (macOS `Ctrl+T`).
    pub(super) fn transpose_chars(&mut self) {
        if self.has_selection() {
            return;
        }
        let (row, col) = self.clamp(self.caret);
        let line = self.line(row);
        let bounds: Vec<usize> = line
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain(std::iter::once(line.len()))
            .collect();
        if bounds.len() < 3 {
            return;
        }
        let idx = bounds.partition_point(|&b| b < col);
        let pivot = if idx == 0 {
            1
        } else if idx >= bounds.len() - 1 {
            bounds.len() - 2
        } else {
            idx
        };
        let (a, mid, b) = (bounds[pivot - 1], bounds[pivot], bounds[pivot + 1]);
        let swapped = format!("{}{}", &line[mid..b], &line[a..mid]);
        self.replace((row, a)..(row, b), &swapped, false);
        self.place((row, b), false);
    }

    /// Indents the selected lines, or takes one step of indentation away.
    pub(super) fn indent(&mut self, out: bool) {
        let range = self.selection();
        if !out && range.start.0 == range.end.0 {
            return self.insert("  ", false);
        }
        // A selection ending at the start of a line does not include that line.
        let last = range.end.0 - usize::from(range.end.1 == 0 && range.end.0 > range.start.0);
        let mut text = String::new();
        for at in range.start.0..=last {
            let line = self.line(at);
            if out {
                let step = if line.starts_with('\t') {
                    1
                } else {
                    line.bytes().take(2).take_while(|b| *b == b' ').count()
                };
                text.push_str(&line[step..]);
            } else {
                text.push_str(if line.is_empty() { "" } else { "  " });
                text.push_str(line);
            }
            if at < last {
                text.push_str(self.lines[at].end.text());
            }
        }
        let whole = (range.start.0, 0)..(last, self.line(last).len());
        if self.slice(whole.clone()) == text {
            return;
        }
        self.replace(whole, &text, false);
        (self.anchor, self.caret) = ((range.start.0, 0), (last, self.line(last).len()));
        if range.start == range.end {
            self.anchor = self.caret;
        }
    }

    pub(super) fn undo(&mut self) {
        let Some(edit) = self.undo.pop() else {
            return;
        };
        let end = self.end_of(edit.at, &edit.inserted);
        self.splice(edit.at..end, &edit.removed);
        (self.anchor, self.caret) = edit.before;
        self.goal = None;
        self.redo.push(edit);
    }

    pub(super) fn redo(&mut self) {
        let Some(mut edit) = self.redo.pop() else {
            return;
        };
        let end = self.end_of(edit.at, &edit.removed);
        let caret = self.splice(edit.at..end, &edit.inserted);
        (self.anchor, self.caret, self.goal) = (caret, caret, None);
        edit.open = false;
        self.undo.push(edit);
    }

    /// Later typing starts a step of its own.
    fn close_step(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.open = false;
        }
    }

    pub(super) fn place(&mut self, at: Pos, select: bool) {
        self.close_step();
        self.caret = self.clamp(at);
        self.goal = None;
        if !select {
            self.anchor = self.caret;
        }
    }

    pub(super) fn select_all(&mut self) {
        self.close_step();
        let last = self.lines.len() - 1;
        (self.anchor, self.caret) = ((0, 0), (last, self.line(last).len()));
    }

    /// Selects the word at `at`.
    pub(super) fn select_word(&mut self, at: Pos) {
        let (line, col) = self.clamp(at);
        let text = self.line(line);
        let word = text
            .split_word_bound_indices()
            .find(|(i, w)| col < i + w.len())
            .or_else(|| text.split_word_bound_indices().next_back());
        let (from, len) = word.map_or((0, 0), |(i, w)| (i, w.len()));
        self.place((line, from), false);
        self.place((line, from + len), true);
    }

    /// Selects a whole line with its ending.
    pub(super) fn select_line(&mut self, line: usize) {
        self.place((line, 0), false);
        let end = if line + 1 < self.lines.len() {
            (line + 1, 0)
        } else {
            (line, usize::MAX)
        };
        self.place(end, true);
    }

    pub(super) fn go(&mut self, to: Move, select: bool) {
        self.close_step();
        let selected = self.selection();
        // Without Shift a selection collapses to the side the arrow points to.
        if self.has_selection() && !select {
            match to {
                Move::Left => return self.place(selected.start, false),
                Move::Right => return self.place(selected.end, false),
                _ => {}
            }
        }
        let (line, col) = self.caret;
        let text = self.line(line);
        let next = match to {
            Move::Left | Move::WordLeft if col == 0 => match line.checked_sub(1) {
                Some(up) => (up, self.line(up).len()),
                None => (0, 0),
            },
            Move::Right | Move::WordRight if col == text.len() => {
                if line + 1 < self.lines.len() {
                    (line + 1, 0)
                } else {
                    (line, col)
                }
            }
            Move::Left => {
                let step = text[..col].graphemes(true).next_back();
                (line, col - step.map_or(0, str::len))
            }
            Move::Right => {
                let step = text[col..].graphemes(true).next();
                (line, col + step.map_or(0, str::len))
            }
            Move::WordLeft => {
                let mut words = text[..col].unicode_word_indices();
                (line, words.next_back().map_or(0, |(i, _)| i))
            }
            Move::WordRight => {
                let word = text[col..].unicode_word_indices().next();
                (line, word.map_or(text.len(), |(i, w)| col + i + w.len()))
            }
            Move::Up(n) | Move::Down(n) => {
                let goal = self
                    .goal
                    .unwrap_or_else(|| text[..col].graphemes(true).count());
                let up = matches!(to, Move::Up(_));
                let last = self.lines.len() - 1;
                let next = if up && line == 0 {
                    (0, 0)
                } else if !up && line == last {
                    (last, self.line(last).len())
                } else {
                    let to = if up {
                        line.saturating_sub(n)
                    } else {
                        (line + n).min(last)
                    };
                    let text = self.line(to);
                    let col = text.grapheme_indices(true).nth(goal);
                    (to, col.map_or(text.len(), |(i, _)| i))
                };
                self.place(next, select);
                self.goal = Some(goal);
                return;
            }
            Move::LineStart => {
                // First to where the text begins, then to the very start.
                let first = text.len() - text.trim_start().len();
                (line, if col == first { 0 } else { first })
            }
            Move::LineEnd => (line, text.len()),
            Move::Start => (0, 0),
            Move::End => {
                let last = self.lines.len() - 1;
                (last, self.line(last).len())
            }
        };
        self.place(next, select);
    }
}
