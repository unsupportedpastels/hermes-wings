//! Single-line [`ComposerInput`] backing the "All tabs" dropdown search field so it shares
//! paste, copy, cut, select all, caret movement, delete, word delete, undo/redo, and IME
//! with the sidebar search and command palette (parity13 finding #16).

use std::collections::HashMap;

use gpui::{
    AnyElement, App, AppContext, BorrowAppContext, Context, Entity, FocusHandle, Focusable, Global,
    IntoElement, Subscription, Window, WindowId,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::tabs::search_tabs;
use wings_shell::frame::ShellFrame;
use wings_shell::model::ShellAction;

use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

struct Slot {
    entity: Entity<ComposerInput>,
    placeholder: String,
    _sub: Subscription,
}

#[derive(Default)]
struct TabListInputs(HashMap<WindowId, Slot>);
impl Global for TabListInputs {}

fn prune(map: &mut HashMap<WindowId, Slot>, app: &App) {
    let live = app.windows();
    map.retain(|id, _| live.iter().any(|w| w.window_id() == *id));
}

fn entity_for(window: &Window, cx: &App) -> Option<Entity<ComposerInput>> {
    let id = window.window_handle().window_id();
    cx.try_global::<TabListInputs>()?
        .0
        .get(&id)
        .map(|slot| slot.entity.clone())
}

fn ensure(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> Entity<ComposerInput> {
    if let Some(existing) = entity_for(window, cx) {
        return existing;
    }
    let placeholder = search_tabs(ws.shell.tabs.len());
    let entity = cx.new(|cx| {
        let mut inp = ComposerInput::new(placeholder.clone(), true, cx);
        inp.set_list_owned_keys(true);
        inp.sidebar_label_hint();
        inp
    });
    let sub = cx.subscribe_in(&entity, window, |ws, _, event, window, cx| match event {
        ComposerInputEvent::Changed(text) => {
            if let Some(list) = ws.shell.tab_list.as_mut()
                && list.query != *text
            {
                list.query.clone_from(text);
                list.at = 0;
                list.pointed = false;
                cx.notify();
            }
        }
        // Modified `Enter` reaches here because `list_owned_keys` only bypasses unmodified `Enter`.
        ComposerInputEvent::Submit(_) => {
            let Some(list) = ws.shell.tab_list.as_ref() else {
                return;
            };
            let shown = ws.shell.listed_tabs();
            let at = list.at.min(shown.len().saturating_sub(1));
            if let Some(id) = shown.get(at).map(|t| t.id.clone()) {
                pick(ws, id, window, cx);
            }
        }
        _ => {}
    });
    let win_id = window.window_handle().window_id();
    let stored = entity.clone();
    cx.update_default_global::<TabListInputs, _>(|state, app| {
        prune(&mut state.0, app);
        state.0.insert(
            win_id,
            Slot {
                entity: stored,
                placeholder,
                _sub: sub,
            },
        );
    });
    entity
}

/// Clears, aligns placeholder, and focuses the tab-list input when the dropdown opens.
pub(super) fn opened(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let entity = ensure(ws, window, cx);
    let placeholder = search_tabs(ws.shell.tabs.len());
    let win_id = window.window_handle().window_id();
    entity.update(cx, |inp, cx| {
        inp.set_list_owned_keys(true);
        inp.set_placeholder(placeholder.clone(), cx);
        inp.clear(cx);
    });
    cx.update_default_global::<TabListInputs, _>(|state, _| {
        if let Some(slot) = state.0.get_mut(&win_id) {
            slot.placeholder = placeholder;
        }
    });
    ws.pending_focus_root = false;
    let focus = entity.focus_handle(cx);
    window.focus(&focus, cx);
    window.refresh();
}

/// Dismisses the tab list, clears its input, and selects `id` without leaving the popover open
/// in live mode (where `ShellAction::SelectTab` skips `ShellState::select_tab`).
pub(super) fn pick(ws: &mut Ws, id: String, window: &mut Window, cx: &mut Cx<'_>) {
    closed(window, cx);
    ws.shell.tab_menu_open = false;
    ws.shell.tab_list = None;
    ws.shell.tab_menu_anchor = None;
    ws.handle_shell_action(ShellAction::SelectTab(id), window, cx);
    ws.restore_chats_focus(window, cx);
}

/// Clears the tab-list input and its undo history when the dropdown closes.
pub(super) fn closed(window: &Window, cx: &mut Cx<'_>) {
    if let Some(entity) = entity_for(window, cx) {
        entity.update(cx, |inp, cx| inp.clear(cx));
    }
}

pub(super) fn is_focused(window: &Window, cx: &App) -> bool {
    entity_for(window, cx).is_some_and(|e| e.focus_handle(cx).is_focused(window))
}

pub(super) fn is_composing(window: &Window, cx: &App) -> bool {
    entity_for(window, cx).is_some_and(|e| {
        e.focus_handle(cx).is_focused(window) && e.read(cx).marked_range().is_some()
    })
}

pub(super) fn matches_handle(handle: &FocusHandle, cx: &App) -> bool {
    cx.try_global::<TabListInputs>().is_some_and(|state| {
        state
            .0
            .values()
            .any(|s| s.entity.focus_handle(cx) == *handle)
    })
}

/// Attaches the tab-list [`ComposerInput`] to `frame` while the dropdown is open, or clears
/// stale text/undo state after a backdrop/selection dismissal.
pub(super) fn attach(
    ws: &mut Ws,
    frame: ShellFrame,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> ShellFrame {
    let open = ws.shell.tab_menu_open && ws.shell.tab_list.is_some();
    if !open {
        if let Some(entity) = entity_for(window, cx)
            && !entity.read(cx).text().is_empty()
        {
            entity.update(cx, |inp, cx| inp.clear(cx));
        }
        return frame;
    }
    let entity = ensure(ws, window, cx);
    let placeholder = search_tabs(ws.shell.tabs.len());
    let win_id = window.window_handle().window_id();
    let changed = cx
        .try_global::<TabListInputs>()
        .and_then(|s| s.0.get(&win_id))
        .is_none_or(|slot| slot.placeholder != placeholder);
    if changed {
        entity.update(cx, |inp, cx| inp.set_placeholder(placeholder.clone(), cx));
        cx.update_default_global::<TabListInputs, _>(|state, _| {
            if let Some(slot) = state.0.get_mut(&win_id) {
                slot.placeholder = placeholder;
            }
        });
    }
    let el: AnyElement = entity.into_any_element();
    frame.tab_list_input(el)
}
