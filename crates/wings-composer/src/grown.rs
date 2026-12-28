//! When the draft needs its own row: once the text no longer fits the single one.
//!
//! Matches Desktop `use-portal-composer-grown.ts`: the width of the single row is remembered, and
//! the draft returns to it only when it fits with room to spare, so it never flips back and forth.

use std::rc::Rc;
use wings_ui::scale::chat_px;
use wings_ui::scale::design;

use gpui::{Bounds, Pixels, TextRun, Window, WindowTextSystem, font};
use wings_tokens::generated::font_size;
use wings_ui::Theme;

use super::TriggerBounds;

/// Room a draft must leave before it returns to the single row.
const COLLAPSE_ROOM_PX: f32 = 24.0;
/// Horizontal padding of the single-row editor, both sides.
const EDITOR_PAD_PX: f32 = 8.0;
/// Enough characters to be wider than any composer; longer drafts are not measured whole.
const MEASURED_CHARS: usize = 1_000;

#[derive(Clone, Default)]
pub(super) struct Grown {
    on: bool,
    /// Text width of the single row, from when it was last drawn.
    row_px: f32,
    /// Measures text before layout, so a draft never shows at the wrong height first.
    text: Option<Rc<WindowTextSystem>>,
}

impl std::fmt::Debug for Grown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Grown({}, {})", self.on, self.row_px)
    }
}

impl Grown {
    fn fits(&self, text: &str) -> bool {
        let Some(system) = self.text.as_ref().filter(|_| !text.trim().is_empty()) else {
            return true;
        };
        !next(self.on, self.row_px, text_width(text, system))
    }
}

/// Whether a draft `text_px` wide takes its own row.
fn next(on: bool, row_px: f32, text_px: f32) -> bool {
    let room = if on { COLLAPSE_ROOM_PX } else { 0.0 };
    row_px > 0.0 && text_px > row_px - room
}

/// The start of a draft, as far as its width matters.
fn measured_part(text: &str) -> String {
    let drawn = crate::ref_display::display_for_measure(text);
    let text = drawn.as_deref().unwrap_or(text);
    let line = text.lines().next().unwrap_or_default();
    line.chars().take(MEASURED_CHARS).collect()
}

fn text_width(text: &str, system: &WindowTextSystem) -> f32 {
    let text = measured_part(text);
    let mut face = font(wings_ui::faces::body());
    face.weight = Theme::weight_regular();
    let run = TextRun {
        len: text.len(),
        font: face,
        color: gpui::transparent_black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let size = chat_px(font_size::PORTAL_TYPE_COMPOSER_SIZE);
    let line = system.shape_line(text.into(), size, &[run], None);
    design(line.width)
}

impl TriggerBounds {
    /// Decides whether the draft about to be drawn takes its own row.
    pub(crate) fn grows(&self, text: &str) -> bool {
        let grown = &mut self.0.borrow_mut().grown;
        grown.on = !grown.fits(text);
        grown.on
    }

    /// Remembers the single row as it was drawn. `true` when the draft no longer fits it.
    pub(crate) fn record_row(&self, text: &str, bounds: Bounds<Pixels>, window: &Window) -> bool {
        let grown = &mut self.0.borrow_mut().grown;
        grown.row_px = (design(bounds.size.width) - EDITOR_PAD_PX).floor();
        grown.text = Some(Rc::clone(window.text_system()));
        !grown.fits(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_when_the_row_is_full_and_returns_only_with_room_to_spare() {
        assert!(!next(false, 300.0, 300.0));
        assert!(next(false, 300.0, 301.0));
        // Inside the margin nothing flips, whichever way it is laid out.
        assert!(next(true, 300.0, 290.0) && !next(false, 300.0, 290.0));
        assert!(!next(true, 300.0, 276.0));
        assert!(!next(false, 0.0, 9_999.0), "nothing measured yet");
    }

    #[test]
    fn only_the_start_of_a_long_draft_is_measured() {
        assert_eq!(measured_part("a\nb"), "a");
        assert_eq!(measured_part(&"é".repeat(200_000)).chars().count(), 1_000);
    }
}
