//! Single-line [`ComposerInput`] backing the command palette search field so it shares
//! paste, copy, cut, select all, caret movement, delete, word delete, undo/redo, and IME
//! with the message box and find bar.

use gpui::{
    AnyElement, App, AppContext, Context, Entity, Focusable, IntoElement, KeyDownEvent,
    Subscription, Window,
};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_shell::command_palette::palette_search_placeholder;
use wings_shell::command_rank::rank_commands;
use wings_shell::frame::ShellFrame;
use wings_shell::model::ShellAction;

use crate::workspace::WingsWorkspace;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

/// Lazily initialized command-palette [`ComposerInput`] and its workspace subscription.
pub(super) struct PaletteInput {
    entity: Entity<ComposerInput>,
    _sub: Subscription,
}

impl PaletteInput {
    pub(super) fn entity(&self) -> Entity<ComposerInput> {
        self.entity.clone()
    }
}

fn ensure(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) -> Entity<ComposerInput> {
    if let Some(existing) = ws.palette.input.as_ref() {
        return existing.entity.clone();
    }
    let placeholder = palette_search_placeholder(ws.shell.command_page);
    let entity = cx.new(|cx| {
        let mut inp = ComposerInput::new(placeholder, true, cx);
        inp.set_list_owned_keys(true);
        inp
    });
    let sub = cx.subscribe_in(&entity, window, |ws, _, event, window, cx| match event {
        ComposerInputEvent::Changed(text) => {
            if ws.shell.command_query != *text {
                ws.shell.command_query = text.clone();
                ws.shell.command_selected_index = 0;
                super::search_changed(ws, cx);
                super::follow_highlight(ws, cx);
                cx.notify();
            }
        }
        // Modified `Enter` (e.g. Cmd/Ctrl/Shift+Enter) reaches here because `list_owned_keys`
        // only bypasses unmodified `Enter`.
        ComposerInputEvent::Submit(_) => {
            let sh = &ws.shell;
            let shown = rank_commands(&sh.commands, &sh.command_query, sh.command_page);
            let at = sh.command_selected_index.min(shown.len().saturating_sub(1));
            if let Some((id, true)) = shown.get(at).map(|c| (c.id.clone(), c.enabled)) {
                ws.handle_shell_action(ShellAction::RunCommand(id), window, cx);
            }
        }
        _ => {}
    });
    ws.palette.input = Some(PaletteInput {
        entity: entity.clone(),
        _sub: sub,
    });
    entity
}

/// Clears, aligns placeholder, and focuses the palette input when the palette opens.
pub(super) fn opened(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    let entity = ensure(ws, window, cx);
    let placeholder = palette_search_placeholder(ws.shell.command_page);
    let query = ws.shell.command_query.clone();
    entity.update(cx, |inp, cx| {
        inp.set_list_owned_keys(true);
        inp.set_placeholder(placeholder, cx);
        if query.is_empty() {
            inp.clear(cx);
        } else {
            inp.set_text(query, cx);
        }
    });
    ws.pending_focus_root = false;
    let focus = entity.focus_handle(cx);
    window.focus(&focus, cx);
    window.refresh();
}

/// Clears the palette input and its undo history when the palette closes.
pub(super) fn closed(ws: &mut Ws, cx: &mut Cx<'_>) {
    if let Some(slot) = ws.palette.input.as_ref() {
        slot.entity.update(cx, |inp, cx| inp.clear(cx));
    }
}

/// Keeps placeholder and buffer aligned after stepping into or out of a nested palette page.
pub(super) fn sync(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(slot) = ws.palette.input.as_ref() else {
        return;
    };
    let placeholder = palette_search_placeholder(ws.shell.command_page);
    let query = ws.shell.command_query.clone();
    slot.entity.update(cx, |inp, cx| {
        inp.set_placeholder(placeholder, cx);
        if inp.text() != query && inp.marked_range().is_none() {
            if query.is_empty() {
                inp.clear(cx);
            } else {
                inp.set_text(query, cx);
            }
        }
    });
}

pub(super) fn is_focused(ws: &Ws, window: &Window, cx: &App) -> bool {
    ws.palette
        .input
        .as_ref()
        .is_some_and(|slot| slot.entity.focus_handle(cx).is_focused(window))
}

pub(super) fn is_composing(ws: &Ws, window: &Window, cx: &App) -> bool {
    ws.palette.input.as_ref().is_some_and(|slot| {
        slot.entity.focus_handle(cx).is_focused(window)
            && slot.entity.read(cx).marked_range().is_some()
    })
}

/// Steps back from a nested palette page on plain `Backspace` when the search field is empty.
pub(super) fn try_step_back(
    ws: &mut Ws,
    ev: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Cx<'_>,
) -> bool {
    if !ws.shell.command_palette_open || ws.shell.command_page.is_none() {
        return false;
    }
    let m = ev.keystroke.modifiers;
    let no_mod = !m.platform && !m.control && !m.alt && !m.function;
    if !no_mod || ev.keystroke.key != "backspace" {
        return false;
    }
    let empty = ws.palette.input.as_ref().map_or_else(
        || ws.shell.command_query.is_empty(),
        |slot| {
            let inp = slot.entity.read(cx);
            inp.marked_range().is_none() && inp.text().is_empty()
        },
    );
    if !empty {
        return false;
    }
    cx.stop_propagation();
    ws.handle_shell_action(ShellAction::CommandPaletteBack, window, cx);
    true
}

fn element(ws: &Ws) -> Option<AnyElement> {
    if !ws.shell.command_palette_open {
        return None;
    }
    let entity = ws.palette.input.as_ref()?.entity.clone();
    Some(entity.into_any_element())
}

/// Attaches the palette's [`ComposerInput`] to `frame` when the palette is open.
pub(super) fn attach(ws: &Ws, frame: ShellFrame) -> ShellFrame {
    match element(ws) {
        Some(el) => frame.command_palette_input(el),
        None => frame,
    }
}
