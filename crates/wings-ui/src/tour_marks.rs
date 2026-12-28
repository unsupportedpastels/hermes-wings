//! Where the parts of a window a tour can point at were last drawn (Desktop `data-tour`).
use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{Bounds, IntoElement, Pixels, Styled, Window, WindowId, canvas, deferred};

type Drawn = HashMap<&'static str, Bounds<Pixels>>;

thread_local! {
    /// Per window: this frame and the one before it.
    static MARKS: RefCell<HashMap<WindowId, (Drawn, Drawn)>> = RefCell::default();
}

/// Add as a child of the element `id` names. It takes no space.
pub fn mark(id: &'static str) -> impl IntoElement {
    let probe = canvas(
        move |bounds, window, _| {
            let window = window.window_handle().window_id();
            MARKS.with_borrow_mut(|m| m.entry(window).or_default().0.insert(id, bounds));
        },
        |_, (), _, _| {},
    );
    // It draws nothing and only measures its parent.
    deferred(probe.absolute().inset_0())
}

/// Call at the start of a window's render: what is not drawn again is gone.
pub fn begin_frame(window: &Window) {
    let window = window.window_handle().window_id();
    MARKS.with_borrow_mut(|m| {
        let (now, before) = m.entry(window).or_default();
        *before = std::mem::take(now);
    });
}

/// Keeps `id` where it was, for a part of the window that may not be drawn again.
pub fn carry(window: &Window, id: &'static str) {
    let window = window.window_handle().window_id();
    MARKS.with_borrow_mut(|m| {
        let (now, before) = m.entry(window).or_default();
        if let Some(bounds) = before.get(id) {
            now.entry(id).or_insert(*bounds);
        }
    });
}

/// Forgets a closed window.
pub fn forget(window: WindowId) {
    MARKS.with_borrow_mut(|m| m.remove(&window));
}

/// Where `id` is on screen, if it is.
pub fn bounds_of(window: &Window, id: &str) -> Option<Bounds<Pixels>> {
    let window = window.window_handle().window_id();
    MARKS.with_borrow(|m| {
        let (now, before) = m.get(&window)?;
        let drawn = if now.is_empty() { before } else { now };
        drawn.get(id).copied()
    })
}
