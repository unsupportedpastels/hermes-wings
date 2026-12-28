//! Connects shortcuts to features that live in other modules.
//!
//! To turn on a shortcut from [`AWAITING`], add a line to [`HOOKS`]. Until then it stays
//! off and leaves its keys alone, so no shortcut looks bound and does nothing.

use gpui::{Context, Window};

use crate::keymap_run::chat_clear;
use crate::right_panel::{self, Tool, terminal::Command};
use crate::workspace::WingsWorkspace;

/// Returns `false` to let the next action bound to the same keys run.
pub(crate) type Hook = fn(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) -> bool;

/// `(action id, handler)`. An entry also replaces a built-in handler for the same id.
pub(crate) const HOOKS: &[(&str, Hook)] = &[
    ("workspace.newWorktree", |ws, window, cx| {
        when_clear(ws, |ws| {
            crate::status_card::dialogs::new_worktree_shortcut(ws, window, cx);
        })
    }),
    ("view.flipPanes", |ws, _, cx| {
        when_clear(ws, |ws| {
            // Never rearrange a covered dock through its sheet.
            if ws.shell.narrow.sheet.is_none() {
                crate::interface_mode::dock_order::flip(ws, cx);
            }
        })
    }),
    ("view.toggleSimpleMode", |ws, _, cx| {
        when_clear(ws, |ws| crate::interface_mode::toggle(ws, cx))
    }),
    ("view.toggleReview", |ws, window, cx| {
        when_clear(ws, |ws| right_panel::review::toggle(ws, window, cx))
    }),
    ("view.showFiles", |ws, window, cx| {
        when_clear(ws, |ws| right_panel::open(ws, Tool::Files, window, cx))
    }),
    ("view.showTerminal", |ws, window, cx| {
        terminal(ws, Command::Toggle, window, cx)
    }),
    ("view.newTerminal", |ws, window, cx| {
        terminal(ws, Command::New, window, cx)
    }),
    ("view.nextTerminal", |ws, window, cx| {
        terminal(ws, Command::Next, window, cx)
    }),
    ("view.prevTerminal", |ws, window, cx| {
        terminal(ws, Command::Previous, window, cx)
    }),
    ("view.closeTerminal", |ws, window, cx| {
        terminal(ws, Command::Close, window, cx)
    }),
];

/// Runs `act` when the chat is on screen with no menu or dialog above it.
fn when_clear(ws: &mut WingsWorkspace, act: impl FnOnce(&mut WingsWorkspace)) -> bool {
    let clear = chat_clear(ws);
    if clear {
        act(ws);
    }
    clear
}

/// Switching and closing need a terminal on screen; otherwise their keys stay free.
fn terminal(
    ws: &mut WingsWorkspace,
    command: Command,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let shown = ws.browser_pane.tools.front() == Some(Tool::Terminal);
    (shown || matches!(command, Command::Toggle | Command::New))
        && when_clear(ws, |ws| {
            right_panel::terminal::run(ws, command, window, cx);
        })
}

/// Shortcuts whose feature this build does not have.
pub(crate) const AWAITING: &[&str] = &["view.cycleSidebarGrouping", "view.toggleHud"];

fn terminal_flip_binding(
    ws: &WingsWorkspace,
    key: &gpui::Keystroke,
    window: &Window,
    cx: &gpui::App,
) -> bool {
    if !ws.shell.narrow.is_wide() || !right_panel::terminal::has_focus(ws, window, cx) {
        return false;
    }
    let Some(combo) = crate::keymap::combo_from_keystroke(key, crate::keymap_run::IS_MACOS) else {
        return false;
    };
    crate::keymap_glue::with_keymap(cx, |map| map.actions_for(&combo) == ["view.flipPanes"])
}

fn altgr(key: &gpui::Keystroke) -> bool {
    key.modifiers.control && key.modifiers.alt && key.key_char.is_some()
}

// Claim a bound Flip before the terminal encodes it as control input.
pub(crate) fn terminal_flip(
    ws: &mut WingsWorkspace,
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !altgr(&event.keystroke)
        && !crate::menu_gate::any_popup_open(ws, window, cx)
        && terminal_flip_binding(ws, &event.keystroke, window, cx)
    {
        crate::keymap_run::try_key(ws, event, window, cx);
    }
}

// The terminal lets AltGr bubble so the input handler can commit the glyph.
// Don't turn that same key back into a shortcut on the way out.
pub(crate) fn bubble_key(
    ws: &mut WingsWorkspace,
    event: &gpui::KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if altgr(&event.keystroke) && terminal_flip_binding(ws, &event.keystroke, window, cx) {
        return;
    }
    crate::workspace_mutations::group_chat_glue::handle_key_down(ws, event, window, cx);
}
