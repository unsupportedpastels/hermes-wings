//! The tab shortcuts over the right side: Close, Reopen, Next and the numbered tabs work on the
//! panel the pointer is over, else on the one used last (`tree/tab-zone-target.ts`,
//! `tree/close-focused-tab.ts`, `store/closed-tabs.ts`).

use std::cell::Cell;
use std::rc::Rc;

use gpui::{Bounds, Div, Focusable, InteractiveElement, ParentElement, Pixels, Styled, Window};
use wings_shell::narrow::Side;

use super::tabs::{self, Tab};
use super::{Cx, Scope, Tool, Ws, open, show_overview, state, terminal};
use crate::secondary_fallback::bounds_probe;

/// Names Overview in the list of closed tabs; tools use [`Tool::key`].
const OVERVIEW_KEY: &str = "overview";

type Place = Rc<Cell<Option<Bounds<Pixels>>>>;

/// Where the chat and the right side are, and which of them was clicked or opened last.
#[derive(Clone, Default)]
pub(crate) struct Zones {
    right: Place,
    chat: Place,
    right_last: Rc<Cell<bool>>,
}

impl Zones {
    /// The right side was clicked or opened after the chat.
    pub(super) fn is_right_last(&self) -> bool {
        self.right_last.get()
    }
    pub(super) fn use_right(&self) {
        self.right_last.set(true);
    }
}

/// Follows where the right side is and whether the last click went to it.
pub(super) fn watch_right(ws: &Ws, pane: Div) -> Div {
    let zones = &ws.browser_pane.tools.zones;
    let (inside, outside) = (zones.right_last.clone(), zones.right_last.clone());
    pane.relative()
        .child(bounds_probe(&zones.right))
        .capture_any_mouse_down(move |_, _, _| inside.set(true))
        .on_mouse_down_out(move |_, _, _| outside.set(false))
}

/// Follows where the chat is.
pub(crate) fn watch_chat(ws: &Ws, stage: Div) -> Div {
    let probe = bounds_probe(&ws.browser_pane.tools.zones.chat);
    stage.relative().child(probe)
}

/// True while the right side shows a tool, a web pane or Overview.
fn on_screen(ws: &Ws) -> bool {
    let pane = &ws.browser_pane;
    let any = pane.tools.front().is_some() || pane.is_active() || ws.shell.overview_open;
    any && ws.shell.shows(Side::Right)
}

/// Whether the tab shortcuts belong to the right side.
fn owns_keys(ws: &Ws, window: &Window, cx: &Cx<'_>) -> bool {
    if !on_screen(ws) {
        return false;
    }
    let zones = &ws.browser_pane.tools.zones;
    if window.is_window_hovered() {
        let at = window.mouse_position();
        let over = |place: &Place| place.get().is_some_and(|b| b.contains(&at));
        if over(&zones.right) {
            return true;
        }
        if over(&zones.chat) {
            return false;
        }
    }
    zones.is_right_last() && !ws.composer_input.focus_handle(cx).is_focused(window)
}

/// Close: shuts the shell being typed in, a panel lying over the chat, or the front tab of the
/// right side. `false` leaves the key to the chat's tabs.
pub(crate) fn close_front(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    if terminal::has_focus(ws, window, cx) {
        terminal::close_active(ws, window, cx);
        return true;
    }
    if crate::narrow_glue::escape(ws, cx) {
        return true;
    }
    if !owns_keys(ws, window, cx) {
        return false;
    }
    match tabs::tabs(ws).1 {
        Tab::Overview => close_overview(ws, window, cx),
        tab => tabs::close_tab(ws, tab, window, cx),
    }
    true
}

/// Puts Overview away. A tool that is still open comes forward in its place.
fn close_overview(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    ws.shell.overview_open = false;
    ws.shell.record_closed_pane(OVERVIEW_KEY);
    if let Some(tool) = state(ws).tabs().first().copied() {
        open(ws, tool, window, cx);
    }
    cx.notify();
}

/// Brings back the tabs of the right side that were closed after the last closed chat. `true` once
/// one is on screen again; tabs that are open already or have nothing to show are passed over.
pub(crate) fn reopen_last(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    while let Some(key) = ws.shell.take_closed_pane() {
        if key == OVERVIEW_KEY {
            if !ws.shell.overview_open {
                show_overview(ws, cx);
                return true;
            }
            continue;
        }
        let Some(tool) = Tool::from_key(&key).filter(|t| !state(ws).tabs().contains(t)) else {
            continue;
        };
        if tool == Tool::Terminal || Scope::capture(ws, cx).cwd.is_some() {
            open(ws, tool, window, cx);
            return true;
        }
    }
    false
}

/// The tabs the numbered and Next Tab shortcuts move through, when they belong to the right side.
fn strip(ws: &Ws, window: &Window, cx: &Cx<'_>) -> Option<(Vec<Tab>, Tab)> {
    let strip = owns_keys(ws, window, cx).then(|| tabs::tabs(ws))?;
    (strip.0.len() > 1).then_some(strip)
}

/// Shows the `number`th tab of the right side. `None` leaves the key to the chat's tabs, and
/// `Some(false)` means there is no such tab.
pub(crate) fn select_nth(
    ws: &mut Ws,
    number: usize,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> Option<bool> {
    let (all, _) = strip(ws, window, cx)?;
    let tab = number.checked_sub(1).and_then(|at| all.get(at)).copied();
    if let Some(tab) = tab {
        bring(ws, tab, window, cx);
    }
    Some(tab.is_some())
}

/// Moves to the next or previous tab of the right side, returning `false` when the shortcut
/// belongs to the chat's tabs.
pub(crate) fn step(ws: &mut Ws, by: isize, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    let Some((all, front)) = strip(ws, window, cx) else {
        return false;
    };
    let (len, at) = (all.len(), all.iter().position(|t| *t == front));
    let next = at.unwrap_or(0) + if by < 0 { len - 1 } else { 1 };
    bring(ws, all[next % len], window, cx);
    true
}

/// Shows `tab`. A message being written keeps the keyboard.
fn bring(ws: &mut Ws, tab: Tab, window: &mut Window, cx: &mut Cx<'_>) {
    let composer = ws.composer_input.focus_handle(cx);
    let writing = composer.is_focused(window);
    tabs::select(ws, tab, window, cx);
    if writing {
        window.focus(&composer, cx);
    }
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
