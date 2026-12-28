//! Left-to-right placement of the pieces of a paragraph that holds right-to-left text.
//!
//! Follows the browser: a piece of text has the direction of its letters, a link chip reads left
//! to right, and inline code takes the direction of what is around it. Neighbours of one direction
//! keep their reading order as a group, whichever side the line starts from.

use wings_ui::direction::{self, first_strong};

use crate::markdown_render::inline_flow::{PackedFragment, PackedLine};
use crate::user_text::StyledSpan;
use crate::view::display_text::InlineTextRun;

/// Splits text where the direction changes between words, so each piece reads one way.
pub(super) fn by_direction(run: InlineTextRun) -> Vec<InlineTextRun> {
    if !direction::has_rtl(&run.text) {
        return if run.is_empty() {
            Vec::new()
        } else {
            vec![run]
        };
    }
    let mut cuts = vec![0];
    let mut last = None;
    for (at, word) in words(&run.text) {
        let side = first_strong(word);
        if side.is_some() {
            if last.is_some() && last != side {
                cuts.push(at);
            }
            last = side;
        }
    }
    cuts.push(run.text.len());
    let piece = |ends: &[usize]| {
        let whole = ends[0]..ends[1];
        let within = |span: &StyledSpan| {
            let start = span.range.start.max(whole.start);
            let end = span.range.end.min(whole.end);
            (start < end).then(|| StyledSpan {
                range: start - whole.start..end - whole.start,
                style: span.style,
            })
        };
        InlineTextRun {
            text: run.text[whole.clone()].to_owned(),
            spans: run.spans.iter().filter_map(within).collect(),
        }
    };
    cuts.windows(2).map(piece).collect()
}

/// Words of `text` with the spaces after them, and where each starts.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    text.split_inclusive(char::is_whitespace).map(move |word| {
        let start = at;
        at += word.len();
        (start, word)
    })
}

/// The left edge of each piece of each line, or `None` when all are already where they belong.
pub(super) fn lefts(
    lines: &[PackedLine],
    runs: &[InlineTextRun],
    rtl: bool,
) -> Option<Vec<Vec<f32>>> {
    let side = |frag: &PackedFragment| match frag {
        PackedFragment::Text { run_idx, range, .. } => {
            first_strong(runs.get(*run_idx)?.text.get(range.clone())?)
        }
        PackedFragment::Widget { .. } => Some(false),
        PackedFragment::Code { .. } => None,
    };
    let pieces = || lines.iter().flat_map(|line| &line.fragments);
    if !rtl && !pieces().any(|frag| side(frag) == Some(true)) {
        return None;
    }
    let sides = direction::resolve_sides(&pieces().map(side).collect::<Vec<_>>(), rtl);
    let mut rest = sides.as_slice();
    let place = |line: &PackedLine| {
        let (sides, after) = rest.split_at(line.fragments.len());
        rest = after;
        let mut out = vec![0.0; sides.len()];
        let mut x = 0.0;
        for at in direction::visual_order(sides, rtl) {
            out[at] = x;
            let next = line.fragments.get(at + 1);
            let end = next.map_or(line.width, PackedFragment::x);
            x += (end - line.fragments[at].x()).max(0.0);
        }
        out
    };
    Some(lines.iter().map(place).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_text::InlineStyle;

    fn run(text: &str) -> InlineTextRun {
        let mut run = InlineTextRun::default();
        run.push(text, InlineStyle::default());
        run
    }

    fn text(run_idx: usize, len: usize, x: f32) -> PackedFragment {
        PackedFragment::Text {
            run_idx,
            range: 0..len,
            x,
        }
    }

    fn link(x: f32) -> PackedFragment {
        PackedFragment::Widget {
            widget_idx: 0,
            x,
            height: 16.0,
        }
    }

    fn line(width: f32, fragments: Vec<PackedFragment>) -> PackedLine {
        PackedLine {
            y: 0.0,
            height: 22.0,
            width,
            fragments,
        }
    }

    #[test]
    fn text_splits_between_words_where_the_direction_changes() {
        let mut mixed = run("שלום 12 see ");
        let bold = InlineStyle {
            bold: true,
            ..InlineStyle::default()
        };
        mixed.push("the עולם", bold);
        let pieces = by_direction(mixed);
        let texts: Vec<_> = pieces.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(texts, ["שלום 12 ", "see the ", "עולם"]);
        let spans: Vec<_> = pieces.iter().map(|p| p.spans.clone()).collect();
        let span = |range| StyledSpan { range, style: bold };
        assert_eq!(spans, [vec![], vec![span(4..8)], vec![span(0..8)]]);
        assert_eq!(by_direction(run("plain")), [run("plain")]);
        assert!(by_direction(run("")).is_empty());
    }

    #[test]
    fn pieces_follow_the_direction_of_the_paragraph() {
        // Text of width 30, a link of width 20, text of width 50.
        let packed = |len| {
            [line(
                100.0,
                vec![text(0, len, 0.0), link(30.0), text(0, len, 50.0)],
            )]
        };
        let english = [run("see")];
        assert_eq!(lefts(&packed(3), &english, false), None);
        let same = Some(vec![vec![0.0, 30.0, 50.0]]);
        assert_eq!(lefts(&packed(3), &english, true), same);
        let hebrew = [run("אבג")];
        let turned = Some(vec![vec![70.0, 50.0, 0.0]]);
        assert_eq!(lefts(&packed(6), &hebrew, true), turned);
    }
}
