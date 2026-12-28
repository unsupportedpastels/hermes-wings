//! Renaming an open group chat in its header.

use gpui::{AppContext, Context, Entity, Focusable, Subscription, Window};
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;

use super::super::room::{is_room_online, rename_room};
use crate::workspace::WingsWorkspace;

/// Owner-scoped inline header rename state for the currently open canonical group chat room.
pub(in super::super) struct RoomRenameState {
    pub(in super::super) room_id: String,
    pub(in super::super) input: Entity<ComposerInput>,
    _sub: Subscription,
}

/// Opens inline title editing for the active canonical group chat room when online and idle.
pub(in super::super) fn begin_room_rename(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !is_room_online(ws) {
        return;
    }
    let Some((room_id, title)) = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|r| r.is_canonical && !r.action_busy && !r.stopping)
        .map(|r| (r.room_id.clone(), r.title().to_owned()))
    else {
        return;
    };
    if let Some(ex) = ws
        .group_chats
        .room_rename
        .as_ref()
        .filter(|r| r.room_id == room_id)
    {
        if let Some(w) = window {
            w.focus(&ex.input.read(cx).focus_handle(cx), cx);
        }
        return;
    }
    let input = cx.new(|cx| {
        let mut f = ComposerInput::new(strings::BOTS_GROUP_NAME_PLACEHOLDER, true, cx)
            .with_primary_selection();
        f.set_text(title, cx);
        f.select_all();
        f
    });
    let sub = cx.subscribe(&input, |this, _, ev, cx| match ev {
        ComposerInputEvent::Changed(_) => cx.notify(),
        ComposerInputEvent::Submit(t) => submit_room_rename(this, Some(t.clone()), None, cx),
        ComposerInputEvent::Escape => cancel_room_rename(this, None, cx),
        _ => {}
    });
    ws.workspace.composer.focused = false;
    ws.workspace.sidebar.search_focused = false;
    ws.group_chats.room_rename = Some(RoomRenameState {
        room_id,
        input: input.clone(),
        _sub: sub,
    });
    if let Some(w) = window {
        w.focus(&input.read(cx).focus_handle(cx), cx);
    }
    cx.notify();
}

/// Cancels inline group room renaming without dispatching `groups.rename`.
pub(in super::super) fn cancel_room_rename(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.group_chats.room_rename.take().is_some() {
        ws.restore_root_focus(window, cx);
        cx.notify();
    }
}

/// Submits the active inline group room rename via `groups.rename`.
pub(in super::super) fn submit_room_rename(
    ws: &mut WingsWorkspace,
    text: Option<String>,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some((room_id, raw)) = ws.group_chats.room_rename.as_ref().map(|r| {
        let val = text.unwrap_or_else(|| r.input.read(cx).text().to_owned());
        (r.room_id.clone(), val)
    }) else {
        return;
    };
    let cur = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|r| r.is_canonical && r.room_id == room_id)
        .map(|r| r.title().to_owned());
    if cur.is_none_or(|t| raw.trim() == t.trim()) {
        return cancel_room_rename(ws, window, cx);
    }
    if rename_room(ws, &room_id, &raw, cx) {
        ws.group_chats.room_rename = None;
        ws.restore_root_focus(window, cx);
        cx.notify();
    }
}
