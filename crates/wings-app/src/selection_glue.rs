//! Focus-isolated keyboard shortcuts, Edit-menu action routing, and transcript-selection
//! action handling for [`WingsWorkspace`].

use gpui::{App, ClipboardItem, Context, Div, Focusable, InteractiveElement, Window};
use wings_shell::model::NavDestination;
use wings_transcript::find_reply_target_index;
use wings_transcript::model::TranscriptAction;

use crate::bootstrap::{Copy, Paste, SelectAll};
use crate::right_panel::files::find as file_find;
use crate::right_panel::panel_sel;
use crate::workspace::WingsWorkspace;
use crate::workspace::workspace_scroll::older;
use crate::workspace_mutations::group_chat_glue as gc;

#[path = "composer_focus.rs"]
pub(crate) mod composer_focus;

/// Returns `true` only when the native 1:1 chat transcript is active with no modal,
/// popover, overlay filter, or editable input focused.
pub(crate) fn can_handle_transcript_selection_key(
    ws: &WingsWorkspace,
    window: &Window,
    cx: &App,
) -> bool {
    can_handle_selection_key(ws, window, cx, false)
}

fn can_handle_selection_key(ws: &WingsWorkspace, window: &Window, cx: &App, room: bool) -> bool {
    let sh = &ws.shell;
    let sb = &ws.workspace.sidebar;
    let blocked_surface = sh.active_nav != NavDestination::Chats
        || ws.show_connect()
        || gc::has_active_room(ws) != room
        || sb.search_focused
        || crate::menu_gate::any_blocking_surface(ws, window, cx);
    if blocked_surface {
        return false;
    }
    let inputs = [
        &ws.composer_input,
        &ws.gateway_input,
        &ws.token_input,
        &ws.rename_input,
        &ws.clarify_input,
        &ws.prompts.input,
        &ws.browser_pane.url_input,
        &ws.group_chats.search_input,
        &ws.group_chats.name_input,
    ];
    if inputs.iter().any(|i| i.focus_handle(cx).is_focused(window)) {
        return false;
    }
    // Also decline when any other child focus handle (such as private group-room inputs
    // or a deferred picker) holds focus instead of the workspace root.
    window.focused(cx).is_none_or(|handle| handle == ws.focus)
}

/// Attaches bubbling `Copy`, `Paste`, and `SelectAll` action handlers to the workspace root container.
pub(crate) fn attach_actions(root: Div, cx: &mut Context<WingsWorkspace>) -> Div {
    root.on_action(cx.listener(on_copy_action))
        .on_action(cx.listener(on_paste_action))
        .on_action(cx.listener(on_select_all_action))
}

fn on_paste_action(
    ws: &mut WingsWorkspace,
    _: &Paste,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let handled = if ws.showing_split() {
        composer_focus::surface_allows(ws, window, cx, false)
            && ws.on_front(cx, |chat, cx| composer_focus::try_paste(chat, window, cx)) == Some(true)
    } else {
        composer_focus::try_paste(ws, window, cx)
    };
    if !handled {
        cx.propagate();
    }
}

fn on_copy_action(
    ws: &mut WingsWorkspace,
    _: &Copy,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !try_copy_shortcut(ws, window, cx) {
        cx.propagate();
    }
}

fn on_select_all_action(
    ws: &mut WingsWorkspace,
    _: &SelectAll,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if !try_select_all_shortcut(ws, window, cx) {
        cx.propagate();
    }
}

/// Copies the active transcript selection silently when eligible; returns `true` if handled.
pub(crate) fn try_copy_shortcut(
    ws: &mut WingsWorkspace,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if file_find::copy(ws, window, cx) || panel_sel::copy(ws, window, cx) {
        return true;
    }
    if ws.showing_split() {
        return !ws.workspace.sidebar.search_focused
            && !crate::menu_gate::any_blocking_surface(ws, window, cx)
            && ws.on_front(cx, |chat, cx| try_copy_shortcut(chat, window, cx)) == Some(true);
    }
    if gc::has_active_room(ws) {
        if !can_handle_selection_key(ws, window, cx, true) {
            return false;
        }
        let Some(active) = ws.group_chats.active_room.as_ref() else {
            return false;
        };
        let text = gc::with_selection_messages(active, |msgs| active.selection.selected_text(msgs));
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        return true;
    }
    if !can_handle_transcript_selection_key(ws, window, cx) {
        return false;
    }
    let text = ws
        .workspace
        .transcript
        .selection
        .selected_text(&ws.workspace.transcript.messages);
    if text.is_empty() {
        return false;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    true
}

/// Selects all eligible transcript messages when focus is on the transcript; returns `true` if handled.
pub(crate) fn try_select_all_shortcut(
    ws: &mut WingsWorkspace,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if file_find::select_all(ws, window, cx) || panel_sel::select_all(ws, window, cx) {
        return true;
    }
    if ws.showing_split() {
        return !ws.workspace.sidebar.search_focused
            && !crate::menu_gate::any_blocking_surface(ws, window, cx)
            && ws.on_front(cx, |chat, cx| try_select_all_shortcut(chat, window, cx)) == Some(true);
    }
    if gc::has_active_room(ws) {
        if !can_handle_selection_key(ws, window, cx, true) {
            return false;
        }
        let Some(active) = ws.group_chats.active_room.as_ref() else {
            return false;
        };
        let changed = gc::with_selection_messages(active, |msgs| {
            !msgs.is_empty() && active.selection.select_all(msgs)
        });
        if changed {
            cx.notify();
        }
        return changed || active.selection.has_selection();
    }
    if !can_handle_transcript_selection_key(ws, window, cx)
        || ws.workspace.transcript.messages.is_empty()
    {
        return false;
    }
    let tr = &ws.workspace.transcript;
    let changed = tr.selection.select_all(&tr.messages);
    if changed {
        cx.notify();
    }
    let handled = changed || tr.selection.has_selection();
    older::want_whole(ws, Some(older::AfterWhole::SelectAll), cx);
    handled
}

/// `KeyDownEvent` fallback for `Cmd/Ctrl+C` and `Cmd/Ctrl+A` when app menus are not installed.
pub(crate) fn try_key(
    ws: &mut WingsWorkspace,
    key: &str,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let handled = if key.eq_ignore_ascii_case("c") {
        try_copy_shortcut(ws, window, cx)
    } else if key.eq_ignore_ascii_case("a") {
        try_select_all_shortcut(ws, window, cx)
    } else {
        false
    };
    if handled {
        cx.stop_propagation();
    }
    handled
}

fn has_clearable_state(selection: &wings_transcript::TranscriptSelection) -> bool {
    selection.is_dragging() || *selection != Default::default()
}

/// Dismisses an open transcript context menu first, or clears an active selection otherwise.
pub(crate) fn dismiss(ws: &WingsWorkspace) -> bool {
    let sel = ws
        .group_chats
        .active_room
        .as_ref()
        .map_or(&ws.workspace.transcript.selection, |r| &r.selection);
    // Skip `clear()` when nothing is active so Escape does not wipe hit targets without redrawing.
    sel.dismiss_context_menu()
        || panel_sel::dismiss(ws)
        || (has_clearable_state(sel) && sel.clear())
}

/// Handles `ComposerInputEvent::FocusChanged`, clearing any transcript selection on focus gain.
pub(crate) fn on_composer_focus(
    ws: &mut WingsWorkspace,
    focused: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    let changed = ws.workspace.composer.focused != focused;
    let selection = &ws.workspace.transcript.selection;
    // Skip a redundant clear when focus was already applied and no selection state remains:
    // focus observation runs after prepaint, so `clear()` would wipe hit targets without redrawing.
    let mut notify = focused && (changed || has_clearable_state(selection)) && selection.clear();
    if changed {
        ws.workspace.composer.focused = focused;
        if focused {
            ws.workspace.sidebar.search_focused = false;
        }
        notify = true;
    }
    if notify {
        cx.notify();
    }
}

/// Arms a one-shot `JumpToReply` highlight pulse when `target_id` resolves to a message with an ID.
pub(crate) fn pulse_reply_target(
    ws: &mut WingsWorkspace,
    target_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some(idx) = find_reply_target_index(&ws.workspace.transcript.messages, target_id) else {
        return false;
    };
    let id = ws.workspace.transcript.messages[idx].id.as_str();
    if id.is_empty() {
        return false;
    }
    let changed = ws.workspace.transcript.selection.pulse_reply_target(id);
    if changed {
        cx.notify();
    }
    changed
}

/// Handles `TranscriptAction::CopySelection` (silent clipboard write), `FocusTranscript`,
/// and `JumpToReply` highlight pulsing.
pub(crate) fn handle(
    ws: &mut WingsWorkspace,
    action: TranscriptAction,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        TranscriptAction::CopySelection(text) => {
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        TranscriptAction::FocusTranscript => {
            ws.workspace
                .transcript
                .selection
                .set_scroll_handle(Some(ws.transcript_scroll.clone()));
            ws.workspace.composer.focused = false;
            ws.workspace.sidebar.search_focused = false;
            ws.restore_root_focus(window, cx);
            cx.notify();
        }
        TranscriptAction::JumpToReply(target_id) => {
            let _ = pulse_reply_target(ws, &target_id, cx);
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "composer_focus_controls_tests.rs"]
mod composer_focus_controls_tests;
#[cfg(test)]
#[path = "composer_focus_paste_tests.rs"]
mod composer_focus_paste_tests;
#[cfg(test)]
#[path = "composer_focus_tests.rs"]
mod composer_focus_tests;
#[cfg(test)]
#[path = "selection_glue_ext_tests.rs"]
mod ext_tests;
#[cfg(test)]
#[path = "selection_focus_tests.rs"]
mod focus_tests;
#[cfg(test)]
#[path = "link_whole_tests.rs"]
mod link_whole_tests;
#[cfg(test)]
#[path = "selection_margin_tests.rs"]
mod margin_tests;
#[cfg(test)]
#[path = "selection_glue_tests.rs"]
mod tests;
