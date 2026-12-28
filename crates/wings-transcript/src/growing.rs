//! Parses a reply that is still being written without parsing its finished part again.
//!
//! Finished text is cut into pieces where the parser began a new block after an empty line. The
//! last two blocks stay open, because the next words can still change them: a line turns into a
//! table, a list goes on. A piece is parsed once and kept like a finished message.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Index;
use std::sync::Arc;

use crate::markdown::{Block, parse_markdown_for_message};
use crate::raw_html::{code_span_end, step_line_fence};

#[path = "growing_fence.rs"]
mod fence;

/// Finished text is put aside once there is this much of it.
const PIECE: usize = 2 * 1024;
/// Blocks at the end that the next words can still change.
const OPEN_BLOCKS: usize = 2;
/// Replies being written at once.
const MAX_REPLIES: usize = 8;

/// The blocks of a message, in one or more pieces.
#[derive(Clone, Debug, Default)]
pub(crate) struct Blocks {
    pieces: Vec<Arc<[Block]>>,
    /// How many blocks there are up to the end of each piece.
    ends: Vec<usize>,
}

impl Blocks {
    fn push(&mut self, piece: Arc<[Block]>) {
        self.ends.push(self.len() + piece.len());
        self.pieces.push(piece);
    }

    pub(crate) fn len(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Block> {
        self.pieces.iter().flat_map(|piece| piece.iter())
    }

    pub(crate) fn get(&self, index: usize) -> Option<&Block> {
        let piece = self.ends.partition_point(|&end| end <= index);
        let blocks = self.pieces.get(piece)?;
        blocks.get(index + blocks.len() - self.ends[piece])
    }

    /// Whether block `index` is the same in both.
    pub(crate) fn same(&self, other: &Self, index: usize) -> bool {
        match (self.get(index), other.get(index)) {
            (Some(a), Some(b)) => std::ptr::eq(a, b) || a == b,
            _ => false,
        }
    }
}

impl Index<usize> for Blocks {
    type Output = Block;
    fn index(&self, index: usize) -> &Block {
        self.get(index).expect("a block of the message")
    }
}

impl From<Arc<[Block]>> for Blocks {
    fn from(blocks: Arc<[Block]>) -> Self {
        let mut all = Self::default();
        all.push(blocks);
        all
    }
}

/// The part of a reply that is finished, and where its pieces end.
#[derive(Default)]
struct Finished {
    text: String,
    cuts: Vec<usize>,
}

/// Where the blocks of the text being parsed begin.
struct Starts {
    text: usize,
    len: usize,
    at: Vec<usize>,
}

thread_local! {
    static REPLIES: RefCell<VecDeque<Finished>> = const { RefCell::new(VecDeque::new()) };
    static STARTS: RefCell<Option<Starts>> = const { RefCell::new(None) };
}

/// Notes that a block which is not part of another begins with `line`.
pub(crate) fn note_start(line: &str) {
    STARTS.with_borrow_mut(|starts| {
        let Some(starts) = starts else {
            return;
        };
        // A line of a changed copy of the text is somewhere else.
        let at = line.as_ptr().addr().checked_sub(starts.text);
        starts.at.extend(at.filter(|&at| at < starts.len));
    });
}

/// Whether a line of `input` can define a footnote. Notes are numbered over the whole reply and
/// stand at its end, so its parts cannot be parsed on their own.
fn defines_notes(input: &str) -> bool {
    let mut lines = input.lines().map(str::trim_start);
    lines.any(|line| line.starts_with("[^") && line.contains("]:"))
}

/// Parses `input`; for a reply being written only the text after its finished part.
pub(crate) fn parse(input: &str, streaming: bool) -> Blocks {
    if !streaming || input.len() < PIECE {
        return parse_markdown_for_message(input, streaming).into();
    }
    if let Some(blocks) = fence::grow(input) {
        return blocks.into();
    }
    if defines_notes(input) {
        return parse_markdown_for_message(input, true).into();
    }
    let mut finished = REPLIES.with_borrow_mut(|replies| {
        let known = (replies.iter().enumerate()).filter(|(_, r)| input.starts_with(&r.text));
        let longest = known.max_by_key(|(_, r)| r.text.len()).map(|(i, _)| i);
        longest.and_then(|i| replies.remove(i)).unwrap_or_default()
    });
    let mut blocks = Blocks::default();
    let mut from = 0;
    for &cut in &finished.cuts {
        blocks.push(parse_markdown_for_message(&input[from..cut], false));
        from = cut;
    }
    let tail = &input[from..];
    STARTS.set(Some(Starts {
        text: tail.as_ptr().addr(),
        len: tail.len(),
        at: Vec::new(),
    }));
    let parsed = parse_markdown_for_message(tail, true);
    let starts = STARTS.take().map(|s| s.at).unwrap_or_default();
    if from == 0 {
        fence::remember(input, &starts, &parsed);
    }
    blocks.push(parsed);
    for cut in cuts(tail, &starts) {
        finished.cuts.push(from + cut);
    }
    if let Some(&end) = finished.cuts.last() {
        finished.text.push_str(&input[finished.text.len()..end]);
        REPLIES.with_borrow_mut(|replies| {
            if replies.len() >= MAX_REPLIES {
                replies.pop_front();
            }
            replies.push_back(finished);
        });
    }
    blocks
}

/// Where `text`, whose blocks begin at `starts`, can be cut for good.
fn cuts(text: &str, starts: &[usize]) -> Vec<usize> {
    let mut cuts = Vec::new();
    let mut from = 0;
    for &at in &starts[..starts.len().saturating_sub(OPEN_BLOCKS)] {
        let alone = text[..at].ends_with("\n\n") && !text[at..].starts_with([' ', '\t']);
        if !alone || at < from + PIECE {
            continue;
        }
        // An HTML element can reach over any number of blocks.
        if may_hold_tag(&text[from..at]) {
            break;
        }
        cuts.push(at);
        from = at;
    }
    cuts
}

/// Whether an HTML tag may begin in `text`, outside of code, as `raw_html::scan_tags` reads it.
fn may_hold_tag(text: &str) -> bool {
    if !text.contains('<') {
        return false;
    }
    let bytes = text.as_bytes();
    let (mut i, mut line_start, mut list_cols) = (0, true, Vec::new());
    let (mut para_end, mut open_runs) = (0, Vec::new());
    while i < bytes.len() {
        if line_start && let Some(end) = step_line_fence(text, i, &mut list_cols) {
            i = end;
            continue;
        }
        line_start = bytes[i] == b'\n';
        match bytes[i] {
            b'\\' if bytes.get(i + 1) != Some(&b'\n') => i += 2,
            b'`' => {
                if i >= para_end {
                    para_end = text[i..].find("\n\n").map_or(text.len(), |n| i + n);
                    open_runs.clear();
                }
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                let end = (!open_runs.contains(&run))
                    .then(|| code_span_end(bytes, i, para_end))
                    .flatten();
                if end.is_none() {
                    open_runs.push(run);
                }
                i = end.unwrap_or(i + run);
            }
            b'<' => match bytes.get(i + 1) {
                Some(b) if !matches!(b, b'/' | b'!') && !b.is_ascii_alphabetic() => i += 1,
                _ => return true,
            },
            _ => i += 1,
        }
    }
    false
}

#[cfg(test)]
pub(crate) fn finished_len() -> usize {
    REPLIES.with_borrow(|replies| replies.back().map_or(0, |r| r.text.len()))
}

#[cfg(test)]
#[path = "growing_tests.rs"]
mod tests;
