//! Single-line [`ComposerInput`] backing the sidebar search field so it shares select-all,
//! copy/cut/paste, caret movement, delete, word/line delete, undo/redo, macOS `Ctrl+A/E/B/F/D/H/K/T/Y`,
//! and IME composition with the message box, command palette, and find bar.

use gpui::{
    AnyElement, App, AppContext, Context, Entity, Focusable, IntoElement, Keystroke, Subscription,
    Window,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;
use wings_sidebar::model::SidebarAction;

use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

/// Lazily initialized sidebar search [`ComposerInput`] and its workspace subscription.
pub(super) struct SidebarSearchInput {
    entity: Entity<ComposerInput>,
    _sub: Subscription,
    last_synced: String,
}

impl SidebarSearchInput {
    pub(super) fn entity(&self) -> Entity<ComposerInput> {
        self.entity.clone()
    }
}

fn ensure(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> Entity<ComposerInput> {
    if let Some(existing) = ws.live.chat_searches.input.as_ref() {
        return existing.entity.clone();
    }
    let initial = ws.workspace.sidebar.search_query.clone();
    let entity = cx.new(|cx| {
        let mut inp = ComposerInput::new(strings::SIDEBAR_SEARCH_PLACEHOLDER, true, cx);
        inp.set_list_owned_keys(true);
        inp.sidebar_label_hint();
        if !initial.is_empty() {
            inp.set_text(initial.clone(), cx);
        }
        inp
    });
    let sub = cx.subscribe_in(&entity, window, |ws, _, event, _, cx| match event {
        ComposerInputEvent::Changed(text) => {
            if let Some(slot) = ws.live.chat_searches.input.as_mut() {
                slot.last_synced.clone_from(text);
            }
            if ws
                .workspace
                .sidebar
                .apply(SidebarAction::SetSearch(text.clone()))
            {
                super::sync_sidebar(ws, cx);
                crate::workspace::cached_panes::notify_sidebar_change(ws, cx);
            }
        }
        ComposerInputEvent::FocusChanged(focused) => {
            if *focused {
                let mut changed = false;
                if ws.workspace.composer.focused {
                    ws.workspace.composer.focused = false;
                    changed = true;
                }
                if !ws.workspace.sidebar.search_open || !ws.workspace.sidebar.search_focused {
                    ws.workspace.sidebar.search_open = true;
                    ws.workspace.sidebar.search_focused = true;
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            } else if ws.workspace.sidebar.search_focused {
                ws.workspace.sidebar.search_focused = false;
                cx.notify();
            }
        }
        _ => {}
    });
    ws.live.chat_searches.input = Some(SidebarSearchInput {
        entity: entity.clone(),
        _sub: sub,
        last_synced: initial,
    });
    entity
}

fn sync_text(ws: &mut Ws, cx: &mut Cx<'_>) {
    let query = ws.workspace.sidebar.search_query.clone();
    let Some(slot) = ws.live.chat_searches.input.as_mut() else {
        return;
    };
    if slot.last_synced == query {
        return;
    }
    let entity = slot.entity.clone();
    let updated = entity.update(cx, |inp, cx| {
        if inp.marked_range().is_some() {
            return false;
        }
        if inp.text() != query {
            if query.is_empty() {
                inp.clear(cx);
            } else {
                inp.set_text(query.clone(), cx);
            }
        }
        true
    });
    if updated && let Some(slot) = ws.live.chat_searches.input.as_mut() {
        slot.last_synced = query;
    }
}

/// Ensures the sidebar search input exists, syncs its text, and focuses it.
/// Returns `true` when focus or composer state changed.
pub(crate) fn focus(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    let entity = ensure(ws, window, cx);
    sync_text(ws, cx);
    let was_composer = ws.workspace.composer.focused;
    ws.workspace.composer.focused = false;
    ws.pending_focus_root = false;
    let handle = entity.focus_handle(cx);
    let already = handle.is_focused(window);
    if !already {
        window.focus(&handle, cx);
    }
    window.refresh();
    was_composer || !already
}

/// Moves focus off the sidebar search input back to the workspace root when it currently holds focus.
pub(crate) fn blur(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> bool {
    if !is_focused(ws, window, cx) {
        return false;
    }
    let root = ws.focus.clone();
    window.focus(&root, cx);
    true
}

/// Syncs focus and buffer after `SidebarAction::ToggleSearch` succeeded.
pub(crate) fn on_toggle(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.workspace.sidebar.search_open {
        focus(ws, window, cx);
    } else {
        if let Some(slot) = ws.live.chat_searches.input.as_mut() {
            slot.last_synced.clear();
            slot.entity.update(cx, |inp, cx| inp.clear(cx));
        }
        blur(ws, window, cx);
    }
}

/// Applies `SidebarAction::BlurSearch` and releases real focus when the input still holds it.
pub(crate) fn on_blur_action(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let state_changed = ws.workspace.sidebar.apply(SidebarAction::BlurSearch);
    if blur(ws, window, cx) || state_changed {
        cx.notify();
    }
}

/// Keeps the lazily created sidebar search input aligned with `SidebarState` on render frames.
pub(crate) fn sync(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if ws.workspace.sidebar.is_search_visible() {
        ensure(ws, window, cx);
        sync_text(ws, cx);
        if !ws.workspace.sidebar.search_focused {
            blur(ws, window, cx);
        }
    } else if ws.live.chat_searches.input.is_some() {
        sync_text(ws, cx);
        blur(ws, window, cx);
    }
}

/// Returns the rendered [`AnyElement`] when the sidebar search row is visible and initialized.
pub(crate) fn element(ws: &Ws) -> Option<AnyElement> {
    if !ws.workspace.sidebar.is_search_visible() {
        return None;
    }
    ws.live
        .chat_searches
        .input
        .as_ref()
        .map(|slot| slot.entity.clone().into_any_element())
}

pub(crate) fn is_focused(ws: &Ws, window: &Window, cx: &App) -> bool {
    ws.live
        .chat_searches
        .input
        .as_ref()
        .is_some_and(|slot| slot.entity.focus_handle(cx).is_focused(window))
}

/// Returns `true` for unmodified list-navigation keys that `ComposerInput` lets bubble while
/// focused, so `WingsWorkspace` stops propagation before GPUI's fallback IME input pass turns
/// `Enter` into a space.
pub(crate) fn is_list_nav_key(ks: &Keystroke) -> bool {
    let m = ks.modifiers;
    !m.platform
        && !m.control
        && !m.alt
        && !m.shift
        && !m.function
        && matches!(ks.key.as_str(), "up" | "down" | "enter")
}

#[cfg(test)]
#[path = "sidebar_search_input_tests.rs"]
pub(crate) mod tests;
