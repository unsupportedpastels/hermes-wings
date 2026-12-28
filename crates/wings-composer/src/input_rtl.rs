//! Line breaking and alignment for right-to-left paragraphs in the editor.
//!
//! GPUI `0.3.0` wraps a shaped paragraph in the order its glyphs appear on screen, which puts the
//! end of a right-to-left paragraph on the first row. Such paragraphs are broken here in reading
//! order and each row is shaped on its own. Every other paragraph keeps GPUI's own wrapping.

use std::ops::Range;
use std::rc::Rc;

use gpui::{Pixels, SharedString, TextRun, Window, WrappedLine};
use wings_ui::direction::{self, TextDirection};
use wings_ui::scale::px;

/// Where a layout's lines start, and the direction setting it was made for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Side {
    made_for: TextDirection,
    shifts: Rc<[Pixels]>,
}

impl Side {
    pub(crate) fn new(shifts: Vec<Pixels>) -> Self {
        Self {
            made_for: direction::chosen(),
            shifts: shifts.into(),
        }
    }

    /// Whether the direction setting is still the one this layout was made for.
    pub(crate) fn is_current(&self) -> bool {
        self.made_for == direction::chosen()
    }

    /// How far each of `count` lines is moved to the right.
    pub(crate) fn shifts(&self, count: usize) -> impl Iterator<Item = Pixels> + '_ {
        (0..count).map(|at| self.shifts.get(at).copied().unwrap_or(px(0.0)))
    }
}

/// Shaped lines with where each one starts in the text and how far it is moved to the right.
#[derive(Default)]
pub(crate) struct Shaped {
    pub(crate) lines: Vec<WrappedLine>,
    pub(crate) bases: Vec<usize>,
    pub(crate) shifts: Vec<Pixels>,
}

impl Shaped {
    /// Paragraphs GPUI has wrapped itself, one line each, starting at the left.
    pub(crate) fn unmoved(lines: Vec<WrappedLine>) -> Self {
        let mut base = 0;
        let mut bases = Vec::with_capacity(lines.len());
        for line in &lines {
            bases.push(base);
            base += line.text.len() + 1;
        }
        let shifts = vec![px(0.0); lines.len()];
        Self {
            lines,
            bases,
            shifts,
        }
    }
}

/// Whether any paragraph of `text` needs this module.
pub(crate) fn applies(text: &str) -> bool {
    direction::chosen() == TextDirection::Rtl || direction::has_rtl(text)
}

/// Shapes `text` paragraph by paragraph.
pub(crate) fn shape(
    text: &str,
    font_size: Pixels,
    runs: &[TextRun],
    wrap_width: Option<Pixels>,
    window: &Window,
) -> Shaped {
    let mut out = Shaped::default();
    let mut base = 0;
    for paragraph in text.split('\n') {
        let whole = base..base + paragraph.len();
        let rtl = direction::is_rtl([paragraph]);
        if rtl || direction::has_rtl(paragraph) {
            let measure = |range: Range<usize>| {
                line(text, range, font_size, runs, None, window).map_or(px(0.0), |l| l.width())
            };
            let rows = wrap_width.map_or_else(
                || vec![whole.clone()],
                |width| break_rows(text, whole.clone(), |range| measure(range) <= width),
            );
            for row in rows {
                let shaped = line(text, row.clone(), font_size, runs, None, window);
                let shaped = shaped.unwrap_or_default();
                let room = wrap_width.map_or(px(0.0), |width| width - shaped.width());
                out.bases.push(row.start);
                out.shifts
                    .push(if rtl { room.max(px(0.0)) } else { px(0.0) });
                out.lines.push(shaped);
            }
        } else {
            let shaped = line(text, whole, font_size, runs, wrap_width, window);
            out.bases.push(base);
            out.shifts.push(px(0.0));
            out.lines.push(shaped.unwrap_or_default());
        }
        base += paragraph.len() + 1;
    }
    out
}

fn line(
    text: &str,
    range: Range<usize>,
    font_size: Pixels,
    runs: &[TextRun],
    wrap_width: Option<Pixels>,
    window: &Window,
) -> Option<WrappedLine> {
    if range.is_empty() {
        return None;
    }
    let part = SharedString::from(text[range.clone()].to_owned());
    let runs = runs_in(runs, &range);
    let shaped = window
        .text_system()
        .shape_text(part, font_size, &runs, wrap_width, None);
    shaped.ok()?.into_iter().next()
}

/// The part of `runs` that covers `range`.
fn runs_in(runs: &[TextRun], range: &Range<usize>) -> Vec<TextRun> {
    let mut start = 0;
    let mut out = Vec::new();
    for run in runs {
        let end = start + run.len;
        let len = end.min(range.end).saturating_sub(start.max(range.start));
        if len > 0 {
            out.push(TextRun { len, ..run.clone() });
        }
        start = end;
    }
    out
}

/// Fills rows with as many words as `fits` accepts; a word too long for a row is split.
fn break_rows(
    text: &str,
    whole: Range<usize>,
    fits: impl Fn(Range<usize>) -> bool,
) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut start = whole.start;
    while start < whole.end {
        if fits(start..whole.end) {
            break;
        }
        let rest = &text[start..whole.end];
        let word_ends: Vec<usize> = rest
            .char_indices()
            .filter(|(_, ch)| ch.is_whitespace() && *ch != '\u{00A0}')
            .map(|(at, ch)| start + at + ch.len_utf8())
            .collect();
        // Trailing spaces hang past the edge, so a word is measured without them.
        let word = |end: &usize| fits(start..start + text[start..*end].trim_end().len());
        let count = word_ends.partition_point(word);
        let end = if count > 0 {
            word_ends[count - 1]
        } else {
            let ends: Vec<usize> = rest
                .char_indices()
                .map(|(at, ch)| start + at + ch.len_utf8())
                .collect();
            let count = ends.partition_point(|end| fits(start..*end)).max(1);
            ends[count - 1]
        };
        rows.push(start..end);
        start = end;
    }
    if start < whole.end || rows.is_empty() {
        rows.push(start..whole.end);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str, columns: usize) -> Vec<&str> {
        let fits = |range: Range<usize>| text[range].chars().count() <= columns;
        break_rows(text, 0..text.len(), fits)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn rows_follow_reading_order() {
        assert_eq!(rows("אבג דהו זחט", 7), ["אבג דהו ", "זחט"]);
        assert_eq!(rows("אבג", 7), ["אבג"]);
        assert_eq!(rows("", 7), [""]);
    }

    #[test]
    fn a_word_longer_than_a_row_is_split() {
        assert_eq!(rows("אבגדה ו", 2), ["אב", "גד", "ה ", "ו"]);
        assert_eq!(rows("אב", 0), ["א", "ב"]);
    }

    #[test]
    fn break_rows_keeps_nbsp_icon_glued_to_label() {
        // Icon spacer (3 NBSPs) + "ab" = 5 chars: must wrap together after "אבג ",
        // never leaving the NBSP spacer stranded at the end of row 0.
        assert_eq!(
            rows("אבג \u{00A0}\u{00A0}\u{00A0}ab", 7),
            ["אבג ", "\u{00A0}\u{00A0}\u{00A0}ab"]
        );
    }
}
