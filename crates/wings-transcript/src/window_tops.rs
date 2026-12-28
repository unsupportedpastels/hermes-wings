//! Where the rows of a long chat are, for whoever asks: the timeline, jumps and find.

use std::rc::Rc;

use gpui::ScrollHandle;

use super::{WindowMetrics, WindowRenderPlan};
use crate::row_facts::Shared;

/// Row positions of a drawn chat, worked out when asked for.
#[derive(Clone)]
pub(crate) struct WindowTops {
    pub(super) metrics: WindowMetrics,
    pub(super) facts: Shared,
    pub(super) generation: u64,
    pub(crate) first_drawn: usize,
}

impl std::fmt::Debug for WindowTops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WindowTops(from {})", self.first_drawn)
    }
}

impl WindowTops {
    /// Top of message `id` below the first row; a folded message is where its `Worked` line is.
    pub(crate) fn top_of(&self, id: &str) -> Option<f32> {
        let facts = self.facts.borrow();
        let row = facts.row_of(id)?;
        let inner = self.metrics.0.borrow();
        if inner.generation != self.generation || row >= inner.rows.len() {
            return None;
        }
        if facts.plans[row].shown {
            return Some(inner.row_visual_top(row));
        }
        let start = facts.line_row(row)?;
        Some(if facts.plans[start].shown {
            inner.row_top_offset(start) + facts.tops[start]
        } else {
            inner.row_visual_top(start)
        })
    }
}

impl WindowMetrics {
    /// Names what the chat scrolls in, so that long messages can leave out what is far away.
    pub fn set_scroll(&self, scroll: &ScrollHandle) {
        self.0.borrow_mut().scroll = Some(scroll.clone());
    }
    pub(crate) fn scroll(&self) -> Option<ScrollHandle> {
        self.0.borrow().scroll.clone()
    }
    /// Tells this handle from every other that is in use.
    pub(crate) fn address(&self) -> usize {
        Rc::as_ptr(&self.0).addr()
    }
}

impl WindowRenderPlan {
    /// Where every row is after this frame.
    pub(super) fn tops(&self) -> WindowTops {
        WindowTops {
            metrics: self.metrics.clone(),
            facts: Rc::clone(&self.facts),
            generation: self.generation,
            first_drawn: if self.visible.is_empty() {
                self.unmeasured.start
            } else {
                self.visible.start
            },
        }
    }
}
