//! Reusable windowed row column backed by [`WindowMetrics`] and the transcript prepaint tracker.
//!
//! Group-chat history calls this instead of maintaining a second virtualized list so both
//! one-to-one chats and rooms share [`begin_window_frame`], [`probe_row`], remembered heights,
//! prepend anchor holds, and width-change invalidation.

use std::ops::Range;

use gpui::{Div, ParentElement, Pixels, Styled, div};
use wings_ui::{Theme, scale::px};

use super::{
    BLOCK_THRESHOLD, Viewport, WindowMetrics, begin_window_frame, planned_window, probe_row,
};
use crate::model::TranscriptState;
use crate::row_facts;
use crate::view::resize_column::ReadingColumn;
use crate::view::sticky_prompt::{ColumnChildMeta, attach_transcript_trackers};

/// Output of [`render_windowed_rows`], returning the column and the exact mounted index ranges.
pub struct WindowedRows {
    /// Column containing optional leading spacer, `visible` rows, optional trailing spacer, and
    /// `unmeasured` rows, with `WindowMetrics`'s prepaint tracker attached when windowed.
    pub column: Div,
    /// Indices mounted inside the primary visible window (with overscan).
    pub visible: Range<usize>,
    /// Indices mounted past the trailing spacer (typically the newest tail row).
    pub unmeasured: Range<usize>,
}

/// Renders `state.messages.len()` custom rows through `WindowMetrics` when at or above
/// [`BLOCK_THRESHOLD`], or mounts every row directly for short lists.
///
/// When `seed_cold` is `true`, empty or width-changed metrics are seeded with estimated heights so
/// cold opens of very long lists stay `O(visible)`. Pass `false` when crossing `BLOCK_THRESHOLD`
/// from an already-mounted short list (`31 -> 32`) so `begin_window_frame` performs one real
/// full measurement pass with zero jump, matching the one-to-one transcript.
pub fn render_windowed_rows(
    metrics: &WindowMetrics,
    state: &TranscriptState,
    viewport: Viewport,
    theme: Theme,
    seed_cold: bool,
    mut build_row: impl FnMut(usize) -> Div,
) -> WindowedRows {
    let count = state.messages.len();
    let mut column = div().flex().flex_col().w_full().min_w_0();
    if count == 0 {
        return WindowedRows {
            column,
            visible: 0..0,
            unmeasured: 0..0,
        };
    }
    if count < BLOCK_THRESHOLD {
        for idx in 0..count {
            column = column.child(build_row(idx));
        }
        return WindowedRows {
            column,
            visible: 0..count,
            unmeasured: 0..0,
        };
    }

    if seed_cold && metrics.is_empty() && !metrics.has_pending_resize() {
        metrics.seed_estimated_heights(viewport.size.width, state);
    }
    metrics.set_inner_row_margins();
    let shared = row_facts::of(&state.messages);
    let (children, weights) = {
        let f = shared.borrow();
        (f.children.clone(), f.weights.clone())
    };
    let (eff_vp, _guard, _) = begin_window_frame(metrics, state, viewport);
    let win = planned_window(count)
        .unwrap_or_else(|| metrics.with_inner_metrics(|m| m.window(0, count, eff_vp)));
    let (visible, unmeasured) = (win.visible.clone(), win.unmeasured.clone());

    let mut metas = Vec::with_capacity(visible.len() + unmeasured.len() + 2);
    let spacer = |h: Pixels| div().flex_none().h(h);
    let mut push_slot = |mut col: Div, metas: &mut Vec<ColumnChildMeta>, idx: usize| {
        let expected = children.get(idx).copied().unwrap_or(1);
        let weight = weights.get(idx).copied().unwrap_or(1);
        if expected == 0 {
            return col;
        }
        metas.push(ColumnChildMeta::plain(weight));
        col = col.child(probe_row(idx, build_row(idx)));
        for _ in 1..expected {
            metas.push(ColumnChildMeta::plain(0));
            col = col.child(div().flex_none().h(px(0.0)));
        }
        col
    };

    if win.leading > px(0.0) {
        metas.push(ColumnChildMeta::plain(0));
        column = column.child(spacer(win.leading));
    }
    for idx in win.visible {
        column = push_slot(column, &mut metas, idx);
    }
    if win.trailing > px(0.0) {
        metas.push(ColumnChildMeta::plain(0));
        column = column.child(spacer(win.trailing));
    }
    for idx in win.unmeasured {
        column = push_slot(column, &mut metas, idx);
    }

    let layout = ReadingColumn::new(state, theme);
    column = attach_transcript_trackers(column, metas, None, None, layout);
    WindowedRows {
        column,
        visible,
        unmeasured,
    }
}
