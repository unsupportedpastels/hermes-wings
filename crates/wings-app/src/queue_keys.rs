//! Up and Down in the message box while messages are queued (`composer/index.tsx`).
//!
//! The queue comes before the prompt history: recalling a sent prompt while the same text still
//! waits in the queue would send it twice.

use gpui::{BorrowAppContext, Context, Focusable, KeyDownEvent, Window};

use super::{
    Pcg, displayed_tab, displayed_view_id, edit_queued_message, focus_displayed_view_guard,
    restore_guard, sync_after_swap, sync_composer_text_from_input,
};
use crate::workspace::WingsWorkspace;

/// Returns `true` when the key belonged to the queue.
pub(crate) fn walk(
    ws: &mut WingsWorkspace,
    event: &KeyDownEvent,
    window: &Window,
    cx: &mut Context<'_, WingsWorkspace>,
) -> bool {
    let older = match event.keystroke.key.as_str() {
        "up" => true,
        "down" => false,
        _ => return false,
    };
    let input = ws.composer_input.read(cx);
    if event.keystroke.modifiers.modified()
        || input.completion_open()
        || input.marked_range().is_some()
        || !input.focus_handle(cx).is_focused(window)
        || !ws.is_live_mode()
        || !cx.has_global::<Pcg>()
    {
        return false;
    }
    let composer = &ws.workspace.composer;
    if composer.queue_ui.editing_id.is_some() {
        step(ws, older, cx);
        return true;
    }
    let blank = input.text().trim().is_empty() && composer.editing_message.is_none();
    let newest = composer.queued_messages.last().map(|item| item.id.clone());
    let Some(newest) = newest.filter(|_| older && blank) else {
        return false;
    };
    edit_queued_message(ws, &newest, cx);
    true
}

fn step(ws: &mut WingsWorkspace, older: bool, cx: &mut Context<'_, WingsWorkspace>) {
    let displayed = displayed_view_id(ws);
    let text = sync_composer_text_from_input(ws, cx);
    let reply = ws.workspace.composer.pending_reply.clone();
    let moved = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let tab = displayed_tab(c, displayed)?;
        if tab.files.reading() || tab.files.uploading() {
            return None;
        }
        let (at, before) = focus_displayed_view_guard(c, displayed)?;
        let tab = &mut c.tabs[at];
        let view = tab.view_id;
        tab.draft = text;
        tab.set_pending_reply(reply);
        let draft = c
            .step_queued_edit(older)
            .then(|| c.tabs.get(c.selected).map(|tab| tab.draft.clone()))
            .flatten();
        Some((view, before, draft))
    });
    if let Some((view, before, draft)) = moved {
        if let Some(draft) = draft {
            sync_after_swap(ws, view, draft, cx);
        }
        restore_guard(before, cx);
    }
}

#[cfg(test)]
#[path = "queue_keys_tests.rs"]
mod tests;
