//! Group chats that need the user while they are closed. See `wings_protocol::core::room_waits`.

use std::time::Instant;

use gpui::{App, BorrowAppContext, Context, Window};
use wings_protocol::core::elsewhere::unix_now;
use wings_protocol::groups_room::{METHOD_GROUPS_STATE, build_room_state_params};
use wings_shell::model::NavDestination;
use wings_sidebar::group_chat_section::{GroupChatAction, GroupChatLiveState};
use wings_sidebar::waiting::WaitingRoom;

use super::{GAP, refresh_windows};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_glue::handle_group_action;

type C<'a> = Context<'a, WingsWorkspace>;

/// Starts the id a notification gives a group chat, so that it is not taken for a chat.
pub(crate) const ID_PREFIX: &str = "group-chat:";

/// Reads the listed rooms that are due, the open one excepted: its own view reads that.
pub(super) fn tick(ws: &mut WingsWorkspace, now: Instant, cx: &mut C<'_>) {
    let groups = &ws.group_chats;
    let open = groups.active_room.as_ref().map(|r| r.room_id.as_str());
    let listed = groups.sidebar.rooms.iter();
    let listed = listed.filter(|r| r.is_canonical && Some(r.room_id.as_str()) != open);
    let ids: Vec<String> = listed.map(|r| r.room_id.clone()).collect();
    let own = crate::remote_tabs::home_profile(ws);
    let asked = cx.update_global::<Pcg, _>(|g, _| {
        let front = g.0.focus_home();
        let (due, link) = g.0.take_rooms_due(&ids, now, GAP);
        let ask = |id: String| {
            let profile = groups.room_profiles.get(&id).map_or(own, String::as_str);
            let params = build_room_state_params(profile, &id, false).ok()?;
            let reply = g.0.agent_rpc(Some(profile), METHOD_GROUPS_STATE, params);
            Some((id, link, reply))
        };
        let asked: Vec<_> = due.into_iter().filter_map(ask).collect();
        g.0.focus_slot(front);
        asked
    });
    for (id, link, reply) in asked {
        App::spawn(cx, async move |cx| {
            let reply = reply.recv().await.ok().and_then(Result::ok);
            cx.update(|cx| {
                if cx.update_global::<Pcg, _>(|g, _| {
                    g.0.answer_room(&id, link, reply.as_ref(), unix_now())
                }) {
                    refresh_windows(cx);
                }
            });
        })
        .detach();
    }
    show(ws, cx);
}

/// Marks the rooms that wait in the list, which a new list or another window may have changed.
fn show(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let waits = cx.global::<Pcg>().0.waiting_rooms();
    let open = ws.group_chats.active_room.as_ref();
    let open = open.map(|r| r.room_id.clone());
    let mut changed = false;
    let mut waiting = Vec::new();
    for row in &mut ws.group_chats.sidebar.rooms {
        let wait = waits.get(&row.room_id);
        if let Some(wait) = wait.filter(|w| w.only_here) {
            waiting.push(WaitingRoom {
                key: row.key.clone(),
                name: row.name.clone(),
                since: wait.since,
            });
        }
        let needs = row.live_state == GroupChatLiveState::NeedsYou;
        // The open room's view knows better, for example that members work on meanwhile.
        if needs != wait.is_some() && open.as_ref() != Some(&row.room_id) {
            row.live_state = if needs {
                GroupChatLiveState::Idle
            } else {
                GroupChatLiveState::NeedsYou
            };
            changed = true;
        }
    }
    if ws.workspace.sidebar.waiting_rooms != waiting {
        ws.workspace.sidebar.waiting_rooms = waiting;
        changed = true;
    }
    if changed {
        cx.notify();
    }
}

/// Opens the group chat `room`, from any page.
pub(crate) fn open(ws: &mut WingsWorkspace, room: &str, w: &mut Window, cx: &mut C<'_>) {
    let mut rows = ws.group_chats.sidebar.rooms.iter();
    let Some(key) = rows.find(|r| r.room_id == room || r.key == room) else {
        return;
    };
    let action = GroupChatAction::OpenRoom(key.key.clone());
    if ws.shell.active_nav != NavDestination::Chats {
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
    }
    handle_group_action(ws, action, w, cx);
}
