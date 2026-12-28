//! Puts a saved window back on a screen.

use gpui::{App, WindowOptions};

use crate::window_bounds::{DisplayRect, SavedWindowBounds, resolve_saved_bounds};

/// Puts a window where `saved` says, moved onto a screen that still exists.
pub(crate) fn place(
    options: &mut WindowOptions,
    saved: SavedWindowBounds,
    cascade: usize,
    cx: &App,
) {
    let primary = cx.primary_display();
    let primary_id = primary.as_ref().map(|d| d.id());
    let mut displays = cx.displays();
    if displays.is_empty()
        && let Some(p) = primary
    {
        displays.push(p);
    }
    let rects: Vec<DisplayRect> = displays
        .iter()
        .map(|d| DisplayRect {
            full: d.bounds(),
            visible: d.visible_bounds(),
            is_primary: Some(d.id()) == primary_id,
        })
        .collect();
    let resolved = resolve_saved_bounds(saved, &rects, cascade);
    options.window_bounds = Some(resolved.window_bounds);
    options.display_id = resolved
        .display_index
        .and_then(|i| displays.get(i).map(|d| d.id()));
}
