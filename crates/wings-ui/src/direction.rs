//! Base direction of chat prose and the composer.
//!
//! `Auto` reads each block from its first strong character, like `unicode-bidi: plaintext`; the
//! other two are the reader's explicit choice. The direction decides which edge a block starts
//! from and the order of the text, code and link pieces on a line. Code blocks never ask and stay
//! left to right.
//!
//! GPUI `0.3.0` shapes a run of text with the direction of its own first strong character and has
//! no way to override it, so a forced direction does not reorder mixed scripts inside one run.

use std::cell::Cell;

/// The Text direction setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextDirection {
    /// Each block follows its first strong character.
    #[default]
    Auto,
    /// Every block starts at the left.
    Ltr,
    /// Every block starts at the right.
    Rtl,
}

impl TextDirection {
    /// Decodes the saved value; anything else is `Auto`, as in Hermes Desktop.
    pub fn from_saved(raw: Option<&str>) -> Self {
        match raw {
            Some("ltr") => Self::Ltr,
            Some("rtl") => Self::Rtl,
            _ => Self::Auto,
        }
    }
}

thread_local! {
    static CHOSEN: Cell<TextDirection> = const { Cell::new(TextDirection::Auto) };
}

/// The direction in use.
pub fn chosen() -> TextDirection {
    CHOSEN.with(Cell::get)
}

/// Sets the direction, returning `true` when it changed.
pub fn set_chosen(direction: TextDirection) -> bool {
    CHOSEN.with(|c| c.replace(direction)) != direction
}

/// Whether a block made of `parts` starts at the right. Leave code out of `parts`: it has no say.
pub fn is_rtl<'a>(parts: impl IntoIterator<Item = &'a str>) -> bool {
    match chosen() {
        TextDirection::Ltr => false,
        TextDirection::Rtl => true,
        TextDirection::Auto => parts.into_iter().find_map(first_strong).unwrap_or(false),
    }
}

/// Whether `text` holds any right-to-left letter, which GPUI's own wrapping cannot break into
/// lines. Plain ASCII, the common case, is ruled out without looking at letters.
pub fn has_rtl(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(is_rtl_letter)
}

/// Order in which pieces of a line appear from left to right, by the Unicode bidirectional
/// algorithm. `sides` come from [`resolve_sides`].
pub fn visual_order(sides: &[bool], line_rtl: bool) -> Vec<usize> {
    let mut order: Vec<usize> = (0..sides.len()).collect();
    // Groups against the line's direction are turned around within it.
    for group in order.chunk_by_mut(|a, b| sides[*a] == sides[*b]) {
        if sides[group[0]] != line_rtl {
            group.reverse();
        }
    }
    if line_rtl {
        order.reverse();
    }
    order
}

/// Gives each piece of a paragraph its direction. A piece without one of its own (`None`) joins
/// neighbours that agree, on whichever line they ended up, else it follows the paragraph.
pub fn resolve_sides(pieces: &[Option<bool>], line_rtl: bool) -> Vec<bool> {
    let side = |at: usize| {
        pieces[at].unwrap_or_else(|| {
            let before = pieces[..at].iter().rev().find_map(|p| *p);
            let after = pieces[at..].iter().find_map(|p| *p);
            let (before, after) = (before.unwrap_or(line_rtl), after.unwrap_or(line_rtl));
            if before == after { before } else { line_rtl }
        })
    };
    (0..pieces.len()).map(side).collect()
}

/// Direction of the first strong character: `Some(true)` for right to left.
pub fn first_strong(text: &str) -> Option<bool> {
    text.chars().find_map(|ch| {
        if is_rtl_letter(ch) {
            Some(true)
        } else {
            // Digits, marks and punctuation are not letters and have no direction of their own.
            ch.is_alphabetic().then_some(false)
        }
    })
}

/// Letters of the right-to-left scripts, by block; their digits and marks are excluded.
fn is_rtl_letter(ch: char) -> bool {
    matches!(ch, '\u{200f}')
        || (ch.is_alphabetic()
            && matches!(
                u32::from(ch),
                0x0590..=0x08ff | 0xfb1d..=0xfdff | 0xfe70..=0xfeff | 0x1_0800..=0x1_0fff
                    | 0x1_e800..=0x1_efff
            ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_reads_the_first_strong_character() {
        set_chosen(TextDirection::Auto);
        for (text, rtl) in [
            ("hello", false),
            ("مرحبا hello", true),
            ("hello مرحبا", false),
            ("123, ... שלום", true),
            ("٣٤ abc", false),
            ("你好", false),
            ("12 + 3", false),
            ("", false),
        ] {
            assert_eq!(is_rtl([text]), rtl, "{text:?}");
        }
        assert!(is_rtl(["1. ", "سلام"]));
    }

    #[test]
    fn an_explicit_choice_wins_over_the_text() {
        assert!(set_chosen(TextDirection::Rtl));
        assert!(is_rtl(["hello"]) && is_rtl([""]));
        assert!(set_chosen(TextDirection::Ltr));
        assert!(!is_rtl(["مرحبا"]));
        assert!(set_chosen(TextDirection::Auto));
    }

    #[test]
    fn pieces_keep_their_reading_order_within_a_direction() {
        let (l, r, code) = (Some(false), Some(true), None);
        let order = |pieces: &[_], rtl| visual_order(&resolve_sides(pieces, rtl), rtl);
        // English in a right-to-left line moves as one; code at its end goes to the far side.
        assert_eq!(order(&[l, code, l, code], true), [3, 0, 1, 2]);
        assert_eq!(order(&[r, code, r], true), [2, 1, 0]);
        assert_eq!(order(&[r, l, l, r], true), [3, 1, 2, 0]);
        assert_eq!(order(&[l, r, code, r, l], false), [0, 3, 2, 1, 4]);
        assert_eq!(order(&[l, code, l], false), [0, 1, 2]);
        assert!(order(&[], true).is_empty());
        // Code that ends a line belongs with the English that goes on below it.
        let sides = resolve_sides(&[l, code, l], true);
        assert_eq!(visual_order(&sides[..2], true), [0, 1]);
    }

    #[test]
    fn unknown_saved_values_are_auto() {
        for raw in [None, Some(""), Some("RTL"), Some("auto"), Some("up")] {
            assert_eq!(TextDirection::from_saved(raw), TextDirection::Auto);
        }
        assert_eq!(TextDirection::from_saved(Some("rtl")), TextDirection::Rtl);
    }
}
