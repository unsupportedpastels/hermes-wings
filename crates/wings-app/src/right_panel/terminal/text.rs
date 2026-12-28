//! Finds words, lines, and web addresses in the terminal's text.

use std::ops::Range;

use super::screen::Screen;

/// A place in the terminal: a lasting line number and a column.
pub(super) type Place = (usize, usize);
/// A web address and where it is shown.
pub(super) type Found = (Place, Place, String);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Unit {
    #[default]
    Character,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Selection {
    /// The unit first clicked, as a range.
    pub(super) anchor: (Place, Place),
    pub(super) from: Place,
    pub(super) to: Place,
    pub(super) unit: Unit,
}

/// The web address under a cell: one the program marked, or one spelled out in the text.
pub(super) fn link_at(screen: &Screen, (line, x): Place) -> Option<Found> {
    let cell = screen.line(line)?.cells.get(x)?;
    if let Some(url) = screen.link(cell.style) {
        let same = |i: usize| {
            let cells = &screen.line(line)?.cells;
            cells.get(i).filter(|c| c.style.link == cell.style.link)
        };
        let from = (0..=x).rev().take_while(|&i| same(i).is_some()).last()?;
        let to = (x..).take_while(|&i| same(i).is_some()).last()? + 1;
        return Some(((line, from), (line, to), url.to_owned()));
    }
    // An address may continue over wrapped rows.
    let mut first = line;
    while first > screen.first_line() && screen.line(first - 1).is_some_and(|r| r.wrapped) {
        first -= 1;
    }
    let mut chars: Vec<(char, Place)> = Vec::new();
    for number in first.. {
        let Some(row) = screen.line(number) else {
            break;
        };
        let cells = row.cells.iter().enumerate().filter(|(_, c)| c.width > 0);
        chars.extend(cells.map(|(i, c)| (c.c, (number, i))));
        if !row.wrapped {
            break;
        }
    }
    let at = chars.iter().rposition(|(_, p)| *p <= (line, x))?;
    let range = url_around(&chars, at)?;
    let (from, last) = (chars[range.start].1, chars[range.end - 1].1);
    let url = chars[range].iter().map(|(c, _)| c).collect();
    Some((from, (last.0, last.1 + 1), url))
}

pub(super) fn columns(line: usize, from: Place, to: Place, cols: usize) -> Option<Range<usize>> {
    if line < from.0 || line > to.0 {
        return None;
    }
    let start = if line == from.0 { from.1 } else { 0 };
    let end = if line == to.0 { to.1 } else { cols };
    (start < end).then_some(start..end.min(cols))
}

/// Extends a selection to `place`, a whole unit at a time.
pub(super) fn extend(screen: &Screen, mut q: Selection, place: Place) -> Selection {
    let reached = match q.unit {
        Unit::Character => (place, place),
        unit => unit_at(screen, place, unit),
    };
    q.from = q.anchor.0.min(reached.0);
    q.to = q.anchor.1.max(reached.1);
    q
}

pub(super) fn unit_at(screen: &Screen, (line, x): Place, unit: Unit) -> (Place, Place) {
    let cols = screen.size().0;
    if unit == Unit::Line {
        return ((line, 0), (line, cols));
    }
    let Some(row) = screen.line(line) else {
        return ((line, x), (line, x));
    };
    let x = x.min(row.cells.len().saturating_sub(1));
    let stops = |c: char| c.is_whitespace() || "()[]{}',\"`".contains(c);
    let kind = stops(row.cells[x].c);
    let same = |i: &usize| row.cells.get(*i).is_some_and(|c| stops(c.c) == kind);
    if kind {
        return ((line, x), (line, x + 1));
    }
    let from = (0..=x).rev().take_while(same).last().unwrap_or(x);
    let to = (x..cols).take_while(same).last().unwrap_or(x);
    ((line, from), (line, to + 1))
}

/// The web address in `chars` that covers position `at`.
fn url_around(chars: &[(char, Place)], at: usize) -> Option<Range<usize>> {
    let ends = |c: char| c.is_whitespace() || c.is_control() || "\"<>\\^`{|}".contains(c);
    let from = (0..=at).rev().take_while(|&i| !ends(chars[i].0)).last()?;
    let mut to = (at..chars.len())
        .take_while(|&i| !ends(chars[i].0))
        .last()?
        + 1;
    let text: Vec<char> = chars[from..to].iter().map(|(c, _)| *c).collect();
    let starts = |i: usize, scheme: &str| {
        let mut rest = text[i..].iter();
        scheme.chars().all(|c| rest.next() == Some(&c))
    };
    let begin = (0..=at - from)
        .rev()
        .find(|&i| starts(i, "https://") || starts(i, "http://"))?;
    while to > at + 1 && ".,;:!?)]}'".contains(chars[to - 1].0) {
        to -= 1;
    }
    let long_enough = to - (from + begin) > "http://".len();
    (long_enough && at < to).then_some(from + begin..to)
}
