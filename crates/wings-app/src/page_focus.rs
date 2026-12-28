//! The keyboard while a web page covers the chat.
//!
//! The page has it from the moment it opens, like Hermes Desktop's page overlay
//! (`overlay-view.tsx`, `usePageOverlayFocus`): the message box that had it is gone. A page that
//! cannot be shown leaves it with the window. Nothing here waits for a page to load, so a slow one
//! never takes the keyboard from what the user types in meanwhile.

use std::time::Instant;

use gpui::{App, Context, FocusHandle, Focusable, WeakFocusHandle, Window};
use wings_shell::model::NavDestination;

use crate::focus_return::{forget_presses, open_blocking_mask};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace_mutations::group_chat_glue::has_active_room;

#[derive(Default)]
pub(crate) struct PageFocus {
    /// The opening of a page that was last given the keyboard.
    opening: u64,
    given: Option<WeakFocusHandle>,
    /// Stands for the page's native view, which only macOS has.
    #[cfg(test)]
    pub(crate) stand_in: Option<FocusHandle>,
}

#[cfg(test)]
impl PageFocus {
    pub(crate) fn track(&self, slot: gpui::Div) -> gpui::Div {
        use gpui::InteractiveElement;
        match &self.stand_in {
            Some(handle) => slot.track_focus(handle),
            None => slot,
        }
    }
}

/// The web page on screen, where the platform shows it as a native view.
fn page_handle(ws: &Ws, cx: &App) -> Option<FocusHandle> {
    let page = &ws.secondary;
    if page.last_note.is_some() || page.has_async_init_error() || !page.is_shown(cx) {
        return None;
    }
    #[cfg(test)]
    if let Some(handle) = &page.page_focus.stand_in {
        return Some(handle.clone());
    }
    page.with_host(cx, |host| host.native_view().map(|v| v.focus_handle(cx)))
        .flatten()
}

/// Run on every frame, so that every way to open, reload, lose or leave a page is covered.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let given = ws.secondary.page_focus.given.as_ref();
    let held = given
        .and_then(WeakFocusHandle::upgrade)
        .filter(|handle| handle.is_focused(window));
    if ws.shell.active_nav.is_native() {
        // Most ways back focus the chat themselves; the page is gone for the others.
        if held.is_some() {
            if has_active_room(ws) {
                ws.focus_composer_opt(Some(window), cx);
            } else {
                ws.restore_chats_focus(window, cx);
            }
        }
        return;
    }
    let opening = ws.secondary.idle_generation();
    let opened = ws.secondary.page_focus.opening != opening;
    let page = page_handle(ws, cx);
    if !opened && (held.is_none() || held == page) {
        return;
    }
    // A menu or dialog over the page keeps the keyboard until it closes.
    if open_blocking_mask(ws, window, cx) != 0 {
        return;
    }
    let state = &mut ws.secondary.page_focus;
    state.opening = opening;
    state.given = page.as_ref().map(FocusHandle::downgrade);
    // The key that opened the page may be let go inside it, unseen by this window.
    forget_presses(ws);
    let Some(page) = page else {
        return ws.restore_root_focus(Some(window), cx);
    };
    ws.pending_focus_root = false;
    ws.workspace.composer.focused = false;
    window.focus(&page, cx);
}

/// The page had no use for an Escape. It closes what lies over the page, or else the page.
pub(crate) fn escape(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    if ws.shell.active_nav.is_native() {
        // Already back: a second press in the page must not reach the chat.
    } else if open_blocking_mask(ws, window, cx) != 0 {
        ws.handle_escape(false, window, cx);
    } else {
        ws.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
    }
}
