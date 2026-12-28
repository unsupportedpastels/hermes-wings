//! The same scaled horizontal constraints drive layout and the prepaint width check.

#[cfg(test)]
#[path = "reading_width_tests.rs"]
mod reading_width_tests;
#[cfg(test)]
#[path = "resize_tests.rs"]
mod tests;

use gpui::{Bounds, Pixels};
use wings_tokens::generated::spacing;
use wings_ui::{Theme, scale::px};

use crate::model::TranscriptState;

#[derive(Clone, Copy)]
pub(crate) struct ReadingColumn {
    pub(super) gutter: Pixels,
    pub(super) inset: Pixels,
    pub(super) maximum: Option<Pixels>,
    theme: Theme,
    settled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CappedColumn {
    row_width: Pixels,
    theme: Theme,
    scale: f32,
}

impl ReadingColumn {
    pub(crate) fn new(state: &TranscriptState, theme: Theme) -> Self {
        Self {
            gutter: px(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER),
            // Compact spacing follows the window, not the width left by docked panes.
            inset: px(if state.prompt_ui.narrow {
                spacing::PORTAL_SPACE_COMPACT
            } else {
                spacing::PORTAL_COMPOSER_INSET
            }),
            maximum: state.reading_width.max_width_px().map(px),
            theme,
            settled: !state.busy
                && !state.session_loading
                && !state.find.open
                && !state.selection.is_used()
                && state.prompt_ui.editing.is_none(),
        }
    }

    /// The host scroll mask includes both gutters. Never round up to the cap: even
    /// a small difference in available width can move a word to the next line.
    pub(super) fn capped(self, viewport: Pixels, scale: f32) -> Option<CappedColumn> {
        let maximum = self.maximum?;
        (self.settled
            && viewport >= maximum + self.gutter * 2.0
            && scale.is_finite()
            && scale > 0.0)
            .then_some(CappedColumn {
                row_width: maximum - self.inset * 2.0,
                theme: self.theme,
                scale,
            })
    }
}

impl CappedColumn {
    /// Confirm the laid-out children actually stretch to the expected width.
    pub(crate) fn matches(self, children: &[Bounds<Pixels>]) -> bool {
        children
            .iter()
            .all(|child| child.size.width == self.row_width)
    }
}
