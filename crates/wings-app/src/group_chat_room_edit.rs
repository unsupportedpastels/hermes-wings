//! Renaming a group chat or changing its settings from its row in the sidebar
//! (`canonical-group-registry.tsx` `requestRoomMenuAction`).

use std::time::{Duration, Instant};

use gpui::{Context, Window};
use wings_i18n::generated::strings as s;
use wings_sidebar::group_chat_section::RoomEdit;

use super::super::room::is_room_online;
use super::{begin_room_rename, settings};
use crate::workspace::WingsWorkspace as Ws;

/// How long a room may take to come on screen, so that one that never does opens no editor on a
/// later visit. Reading a room that is on screen may take longer.
const WAITS_FOR: Duration = Duration::from_secs(10);

/// An edit asked for in the sidebar, until its room is on screen.
pub(in super::super) struct AskedEdit {
    key: String,
    edit: RoomEdit,
    until: Instant,
}

impl AskedEdit {
    pub(in super::super) fn new(key: String, edit: RoomEdit) -> Self {
        let until = Instant::now() + WAITS_FOR;
        Self { key, edit, until }
    }
}

/// Starts the edit once the room is open and read.
pub(crate) fn run_asked_edit(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    run_at(ws, Instant::now(), window, cx);
}

fn run_at(ws: &mut Ws, now: Instant, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(asked) = &ws.group_chats.asked_edit else {
        return;
    };
    let edit = asked.edit;
    let room = ws.group_chats.active_room.as_ref();
    let room = room.filter(|r| r.room_key == asked.key);
    if room.is_none() && now >= asked.until {
        ws.group_chats.asked_edit = None;
        return;
    }
    let ready = room.is_some_and(|r| r.state_meta.loaded && !r.action_busy && !r.stopping);
    if !ready || !is_room_online(ws) {
        return;
    }
    ws.group_chats.asked_edit = None;
    match edit {
        RoomEdit::Rename => begin_room_rename(ws, Some(window), cx),
        RoomEdit::Settings => {
            let room = ws.group_chats.active_room.as_mut();
            if let Some(room) = room.filter(|r| !settings::offered(r)) {
                let (what, why) = (
                    s::BOTS_CANONICAL_ROOM_SETTINGS,
                    s::BOTS_CANONICAL_STATUS_UNAVAILABLE,
                );
                room.error = Some(format!("{what}: {why}"));
                cx.notify();
            } else {
                settings::open(ws, window, cx);
            }
        }
    }
}

#[cfg(test)]
#[path = "group_chat_room_edit_tests.rs"]
mod tests;
