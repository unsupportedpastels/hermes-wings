//! What a reply gets beyond its own text: footnotes numbered and moved to the end, and quotation
//! marks around quotes. Runs on parsed blocks and keeps every list and table where it is in memory,
//! because their side tables find them by address.

use std::collections::HashMap;

use super::{Block, Inline, parse_markdown};

/// Marks ids given here. Parsed footnote ids can never contain `]`, so no text can forge one.
const NUMBER: &str = "]n:";
const BACK: &str = "]b:";
/// Stands on both sides of an added quotation mark, takes no room, and tells copying what to drop.
const JOINER: char = '\u{2060}';
const MARKS: [[char; 2]; 2] = [['“', '”'], ['‘', '’']];

/// Parses a message of a room, which shows quotes without quotation marks.
pub fn parse_room_message(input: &str) -> Vec<Block> {
    arrange(parse_markdown(input), false)
}

/// Parses a reply.
pub(crate) fn parse_reply(input: &str) -> Vec<Block> {
    arrange(parse_markdown(input), true)
}

/// What a footnote node shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note<'a> {
    /// The number of a note, raised.
    Number(&'a str),
    /// The way back to where the note is mentioned; the second mention and later ones are counted.
    Back(Option<&'a str>),
    /// Mentions a note that does not exist, so it is plain text.
    Unknown(&'a str),
}

pub(crate) fn note(id: &str) -> Note<'_> {
    if let Some(number) = id.strip_prefix(NUMBER) {
        Note::Number(number)
    } else if let Some(nth) = id.strip_prefix(BACK) {
        Note::Back((nth != "1").then_some(nth))
    } else {
        Note::Unknown(id)
    }
}

/// The text a footnote node adds to a copy.
pub(crate) fn note_text(id: &str) -> String {
    match note(id) {
        Note::Number(number) => number.to_owned(),
        Note::Back(_) => String::new(),
        Note::Unknown(id) => format!("[^{id}]"),
    }
}

fn is_mark(c: char) -> bool {
    MARKS.iter().flatten().any(|m| *m == c)
}

/// Removes the quotation marks added here from selected text; those of the author stay.
pub(crate) fn without_marks(text: String) -> String {
    if !text.contains(JOINER) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == JOINER {
            if chars.peek().copied().is_some_and(is_mark) {
                chars.next();
                chars.next_if_eq(&JOINER);
            }
        } else if is_mark(c) && chars.peek() == Some(&JOINER) {
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// Numbers and moves footnotes, and with `quotes` puts quotation marks around quotes.
fn arrange(mut blocks: Vec<Block>, quotes: bool) -> Vec<Block> {
    if quotes {
        for block in &mut blocks {
            quote(block, &mut 0);
        }
    }
    let defined = |b: &Block| matches!(b, Block::Footnote { id, .. } if !id.contains(']'));
    if !blocks.iter().any(defined) {
        return blocks;
    }
    let mut notes = Notes::default();
    blocks.retain_mut(|block| match block {
        Block::Footnote { id, inlines } if !id.contains(']') => {
            let found = (std::mem::take(id), std::mem::take(inlines));
            // The first definition of a name counts.
            notes.bodies.entry(found.0).or_insert(Some(found.1));
            false
        }
        _ => true,
    });
    notes.number_blocks(&mut blocks);
    // A note may mention further notes, which then follow.
    let mut bodies = Vec::new();
    while bodies.len() < notes.order.len() {
        let id = notes.order[bodies.len()].clone();
        let body = notes.bodies.get_mut(&id).and_then(Option::take);
        let mut body = body.unwrap_or_default();
        notes.number(&mut body);
        bodies.push((id, body));
    }
    for (at, (id, mut inlines)) in bodies.into_iter().enumerate() {
        let mentions = notes.numbers.get(&id).map_or(1, |(_, count)| *count);
        inlines.extend((1..=mentions).map(|n| Inline::FootnoteRef(format!("{BACK}{n}"))));
        let id = format!("{NUMBER}{}", at + 1);
        blocks.push(Block::Footnote { id, inlines });
    }
    blocks
}

#[derive(Default)]
struct Notes {
    bodies: HashMap<String, Option<Vec<Inline>>>,
    /// Number of each mentioned note, and how often it is mentioned.
    numbers: HashMap<String, (usize, usize)>,
    order: Vec<String>,
}

impl Notes {
    fn number_blocks(&mut self, blocks: &mut [Block]) {
        for block in blocks {
            match block {
                Block::Heading { inlines, .. }
                | Block::Paragraph(inlines)
                | Block::Footnote { inlines, .. } => self.number(inlines),
                Block::BulletList(items) | Block::OrderedList { items, .. } => {
                    for item in items {
                        self.number(&mut item.inlines);
                        self.number_blocks(&mut item.children);
                    }
                }
                Block::Blockquote(inner) | Block::Callout { blocks: inner, .. } => {
                    self.number_blocks(inner);
                }
                Block::Table { headers, rows } => {
                    for cell in headers.iter_mut().chain(rows.iter_mut().flatten()) {
                        self.number(cell);
                    }
                }
                Block::CodeBlock { .. } | Block::MathBlock(_) | Block::Rule => {}
            }
        }
    }

    fn number(&mut self, inlines: &mut [Inline]) {
        for inline in inlines {
            match inline {
                Inline::Bold(inner) | Inline::Italic(inner) | Inline::Strikethrough(inner) => {
                    self.number(inner);
                }
                Inline::FootnoteRef(id) if self.bodies.contains_key(id) => {
                    let next = self.order.len() + 1;
                    let entry = self.numbers.entry(id.clone()).or_insert((next, 0));
                    entry.1 += 1;
                    let (number, count) = *entry;
                    if count == 1 {
                        self.order.push(id.clone());
                    }
                    *id = format!("{NUMBER}{number}");
                }
                _ => {}
            }
        }
    }
}

/// A paragraph drawn as text. One that is only a link or picture may become a card instead.
fn is_prose(block: &Block) -> bool {
    match block {
        Block::Paragraph(inlines) => match inlines.as_slice() {
            [] => false,
            [only] => !matches!(only, Inline::Link { .. } | Inline::Image { .. }),
            _ => true,
        },
        _ => false,
    }
}

/// Puts marks before the first and after the last paragraph of a quote. `depth` counts the quotes
/// still open around it, so a quote in a quote gets single marks.
fn quote(block: &mut Block, depth: &mut usize) {
    match block {
        Block::Blockquote(inner) => {
            // A disclosure is a quote only on the inside.
            let hidden =
                matches!(inner.first(), Some(Block::Footnote { id, .. }) if id.contains(']'));
            let first = inner.iter().position(is_prose).filter(|_| !hidden);
            let last = inner.iter().rposition(is_prose).filter(|_| !hidden);
            for (at, block) in inner.iter_mut().enumerate() {
                if Some(at) == first {
                    add(block, 0, *depth);
                    *depth += 1;
                }
                if Some(at) == last {
                    *depth = depth.saturating_sub(1);
                    add(block, 1, *depth);
                }
                quote(block, depth);
            }
        }
        Block::Callout { blocks, .. } => {
            for block in blocks {
                quote(block, depth);
            }
        }
        Block::BulletList(items) | Block::OrderedList { items, .. } => {
            for block in items.iter_mut().flat_map(|i| &mut i.children) {
                quote(block, depth);
            }
        }
        _ => {}
    }
}

fn add(block: &mut Block, side: usize, depth: usize) {
    if let Block::Paragraph(inlines) = block {
        let mark = MARKS[depth.min(1)][side];
        let mark = Inline::Text(format!("{JOINER}{mark}{JOINER}"));
        let at = if side == 0 { 0 } else { inlines.len() };
        inlines.insert(at, mark);
    }
}

/// Maps each backtick-run start byte to the next matching-length closing run (or `usize::MAX`).
pub(super) fn build_backtick_table(bytes: &[u8]) -> Vec<usize> {
    let mut out = vec![usize::MAX; bytes.len()];
    let mut next_by_len = std::collections::HashMap::new();
    let mut i = bytes.len();
    while i > 0 {
        if bytes[i - 1] != b'`' {
            i -= 1;
            continue;
        }
        let end = i;
        while i > 0 && bytes[i - 1] == b'`' {
            i -= 1;
        }
        let len = end - i;
        // If `\` escapes the leading tick of a multi-tick run, scanning enters at `i + 1`.
        if len >= 2 {
            out[i + 1] = next_by_len.get(&(len - 1)).copied().unwrap_or(usize::MAX);
        }
        out[i] = next_by_len.insert(len, i).unwrap_or(usize::MAX);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::parse_markdown_for_message;

    fn plain(inlines: &[Inline]) -> String {
        let one = |i: &Inline| match i {
            Inline::Text(t) => t.replace(JOINER, ""),
            Inline::Bold(x) => plain(x),
            Inline::FootnoteRef(id) => match note(id) {
                Note::Number(n) => format!("<{n}>"),
                Note::Back(n) => format!("<back{}>", n.unwrap_or_default()),
                Note::Unknown(id) => format!("[^{id}]"),
            },
            other => format!("{other:?}"),
        };
        inlines.iter().map(one).collect()
    }

    fn lines(blocks: &[Block], out: &mut Vec<String>) {
        for block in blocks {
            match block {
                Block::Paragraph(i) => out.push(plain(i)),
                Block::Footnote { id, inlines } => {
                    out.push(format!("{}: {}", note_text(id), plain(inlines)));
                }
                Block::BulletList(items) | Block::OrderedList { items, .. } => {
                    for item in items {
                        out.push(format!("- {}", plain(&item.inlines)));
                        lines(&item.children, out);
                    }
                }
                Block::Blockquote(inner) => lines(inner, out),
                _ => out.push("?".into()),
            }
        }
    }

    fn shown(source: &str) -> Vec<String> {
        let mut out = Vec::new();
        lines(&parse_markdown_for_message(source, true), &mut out);
        out
    }

    #[test]
    fn notes_are_numbered_by_mention_and_stand_at_the_end() {
        let source = "One[^b] two[^a], again[^b] and[^gone].\n\n[^a]: First, see[^c]\n[^b]: **Second**\n[^c]: Third\n[^unused]: Nobody\n\nLast.\n\n- item[^a]";
        assert_eq!(
            shown(source),
            [
                "One<1> two<2>, again<1> and[^gone].",
                "Last.",
                "- item<2>",
                "1: Second<back><back2>",
                "2: First, see<3><back><back2>",
                "3: Third<back>",
            ]
        );
    }

    #[test]
    fn quotes_get_marks_and_quotes_inside_get_single_ones() {
        assert_eq!(shown("> a\n>\n> b"), ["“a", "b”"]);
        assert_eq!(shown("> a\n>\n> > b\n>\n> c"), ["“a", "‘b’", "c”"]);
        assert_eq!(shown("> - a\n>\n> b\n\n> c"), ["- a", "“b”", "“c”"]);
        assert_eq!(shown("a > b"), ["a > b"]);
        // Rooms show quotes without marks.
        let mut out = Vec::new();
        lines(&parse_room_message("> a"), &mut out);
        assert_eq!(out, ["a"]);
    }

    #[test]
    fn spaced_lists_keep_their_notes_and_numbers() {
        let source = "4. a[^n]\n\n2. b\n\n[^n]: note";
        assert_eq!(shown(source), ["- ", "a<1>", "- ", "b", "1: note<back>"]);
        let blocks = parse_markdown_for_message(source, false);
        let Block::OrderedList { start, items } = &blocks[0] else {
            panic!("list");
        };
        assert_eq!(super::super::ordered_list_numbers(*start, items), [4, 2]);
    }

    #[test]
    fn copies_keep_only_the_marks_of_the_author() {
        let added = |c: char| format!("{JOINER}{c}{JOINER}");
        let text = format!("{}He said “no”.{}", added('“'), added('”'));
        assert_eq!(without_marks(text), "He said “no”.");
        // Selections that end or start next to a mark.
        assert_eq!(without_marks(format!("x\n{JOINER}“")), "x\n");
        assert_eq!(without_marks(format!("”{JOINER}\ny")), "\ny");
        assert_eq!(without_marks(format!("a{JOINER}b “c”")), "ab “c”");
    }

    #[test]
    fn written_numbers_survive_in_lists_that_mention_notes() {
        let source = "3. a[^n]\n1. b\n\n[^n]: note";
        for _ in 0..2 {
            let blocks = parse_markdown_for_message(source, false);
            let Block::OrderedList { start, items } = &blocks[0] else {
                panic!("list");
            };
            assert_eq!(super::super::ordered_list_numbers(*start, items), [3, 1]);
        }
    }
}
