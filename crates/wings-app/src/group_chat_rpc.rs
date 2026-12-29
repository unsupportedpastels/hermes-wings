//! Async JSON-RPC dispatch and completion handlers for `groups.*` (`QA-8` Part 2).
//!
//! Extracted from `group_chat_glue.rs` via `#[path]` to keep both files under `800` LOC.

#[path = "group_chat_send_gate.rs"]
pub(super) mod send_gate;

use std::collections::{HashMap, HashSet};

use gpui::{App, BorrowAppContext, Context};
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_protocol::groups::{
    CanonicalRoom, GROUP_CHAT_LIST_PAGE_LIMIT, GroupCreateRequest, METHOD_GROUPS_CAPABILITIES,
    METHOD_GROUPS_CREATE, METHOD_GROUPS_DISBAND, METHOD_GROUPS_LIST_ALL, build_capabilities_params,
    build_create_params, build_disband_params, build_list_params, canonical_group_key,
    compare_room_order, new_group_uuid, parse_capabilities_result, parse_create_result,
    parse_disband_result, parse_list_result,
};
use wings_shell::model::ToastTone;
use wings_sidebar::group_chat_section::{
    GroupChatMemberFace, GroupChatRow, member_faces_from_canonical,
};

use super::{
    close_create_dialog, is_offline_workspace, is_test_isolated, norm_conn, sidebar_epoch,
    sync_sidebar_flag,
};
use crate::fixture_parse::format_relative_time;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_dialog::{
    CreateIntent, GroupCapabilityStatus, format_created_toast, format_disbanded_toast, intent_key,
    map_create_rpc_error, map_disband_rpc_error, validate_create_group_draft,
};
use crate::workspace_mutations::norm_profile;

const MAX_LIST_PAGES: usize = 20;
const MAX_CACHED_ROOMS: usize = 2_000;

#[derive(Clone, Copy)]
pub(super) struct FlightFence {
    conn: u64,
    sidebar_epoch: Option<u128>,
    state: u64,
    dialog: u64,
    list: u64,
    token: u64,
}

pub(super) fn fence_for(ws: &WingsWorkspace, token: u64, cx: &App) -> FlightFence {
    FlightFence {
        conn: ws.live.connection_generation,
        sidebar_epoch: sidebar_epoch(cx),
        state: ws.group_chats.generation,
        dialog: ws.group_chats.dialog_generation,
        list: ws.group_chats.list_generation,
        token,
    }
}

pub(super) fn is_scope_stale(ws: &WingsWorkspace, fence: FlightFence, cx: &App) -> bool {
    ws.is_stale_conn(fence.conn)
        || sidebar_epoch(cx) != fence.sidebar_epoch
        || ws.group_chats.generation != fence.state
}

fn is_dialog_stale(ws: &WingsWorkspace, fence: FlightFence, cx: &App) -> bool {
    is_scope_stale(ws, fence, cx) || ws.group_chats.dialog_generation != fence.dialog
}

fn is_list_stale(ws: &WingsWorkspace, fence: FlightFence, cx: &App) -> bool {
    is_scope_stale(ws, fence, cx)
        || ws.group_chats.list_generation != fence.list
        || !ws.group_chats.list_flight.is_token(fence.token)
}

pub(super) fn send_rpc(
    ws: &WingsWorkspace,
    profile: &str,
    method: &'static str,
    params: serde_json::Value,
    check_roster: bool,
    cx: &mut Context<WingsWorkspace>,
) -> Option<async_channel::Receiver<Result<serde_json::Value, String>>> {
    if is_offline_workspace(ws)
        || ws.connection_mode != ConnectionMode::Connected
        || !cx.has_global::<Pcg>()
    {
        return None;
    }
    cx.update_global::<Pcg, _>(|g, _| {
        // The room can belong to a different agent from the one in front.
        // Deliver a grant on the owner's own socket, never by relaxing the
        // transport's cross-agent write check. Start from the home account.
        if method == wings_protocol::groups_peers::METHOD_PEER_REGISTER {
            if profile.is_empty()
                || profile.trim() != profile
                || wings_protocol::remote_owner::is_remote(profile)
            {
                return None;
            }
            let front = g.0.agent_slot();
            g.0.focus_slot(0);
            let reply = if g.0.profile() == profile {
                Some(g.0.agent_rpc(Some(profile), method, params))
            } else {
                g.0.plugin_request(Some(profile), method, params)
            };
            g.0.focus_slot(front);
            return reply;
        }
        let allowed = !check_roster || profile == g.0.profile() || g.0.agent_available(profile);
        (g.0.phase == Phase::Online && allowed)
            .then(|| g.0.agent_rpc(Some(profile), method, params))
    })
}

pub(crate) fn retry_capabilities(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if is_test_isolated() {
        return false;
    }
    if let Some(st) = ws.group_chats.create.as_mut() {
        st.capability = GroupCapabilityStatus::Checking;
        st.error = None;
        cx.notify();
    }
    request_capabilities_unguarded(ws, cx)
}

#[cfg(test)]
pub(crate) fn request_capabilities(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    !is_test_isolated() && request_capabilities_unguarded(ws, cx)
}

pub(crate) fn request_capabilities_unguarded(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let profile = norm_profile(&ws.workspace.active_profile).to_owned();
    let Ok(params) = build_capabilities_params(&profile) else {
        return false;
    };
    let Some(token) = ws.group_chats.caps_flight.try_begin() else {
        return false;
    };
    let Some(rx) = send_rpc(ws, &profile, METHOD_GROUPS_CAPABILITIES, params, false, cx) else {
        let _ = ws.group_chats.caps_flight.finish(token);
        if let Some(st) = ws.group_chats.create.as_mut() {
            st.capability = GroupCapabilityStatus::Unavailable;
            cx.notify();
        }
        return false;
    };
    let fence = fence_for(ws, token, cx);
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok().and_then(Result::ok);
        let _ = weak.update(cx, |this, cx| {
            if is_dialog_stale(this, fence, cx) || !this.group_chats.caps_flight.finish(fence.token)
            {
                return;
            }
            match out.and_then(|v| parse_capabilities_result(&v).ok()) {
                Some(caps) => {
                    this.group_chats.last_capabilities = Some(caps.clone());
                    if let Some(st) = this.group_chats.create.as_mut() {
                        st.apply_capabilities(caps);
                    }
                    super::peers::check_targets(this, cx);
                }
                None => {
                    if let Some(st) = this.group_chats.create.as_mut() {
                        st.capability = GroupCapabilityStatus::Unavailable;
                    }
                }
            }
            cx.notify();
        });
    })
    .detach();
    true
}

pub(crate) fn submit_create(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) -> bool {
    !is_test_isolated() && submit_create_unguarded(ws, cx)
}

pub(crate) fn submit_create_unguarded(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let profile = norm_profile(&ws.workspace.active_profile).to_owned();
    let Some(st) = ws.group_chats.create.as_mut() else {
        return false;
    };
    if st.flight.is_in_flight() {
        return false;
    }
    let (trimmed, members) = match validate_create_group_draft(st) {
        Ok(valid) => valid,
        Err(err) => {
            (st.error, st.notice) = (Some(err.message()), None);
            cx.notify();
            return false;
        }
    };
    let key = intent_key(
        st.active_connection_id.as_deref(),
        &profile,
        &trimmed,
        &members,
    );
    if !st.intent.as_ref().is_some_and(|i| i.key == key) {
        let Ok(req) = GroupCreateRequest::new(
            new_group_uuid(),
            Some(&trimmed),
            &members,
            st.active_connection_id.as_deref(),
        ) else {
            st.error = Some(strings::BOTS_CANONICAL_CREATE_REFUSED.to_owned());
            cx.notify();
            return false;
        };
        st.intent = Some(CreateIntent {
            key,
            request: req,
            uncertain: false,
        });
    }
    let Some(req) = st.intent.as_ref().map(|i| i.request.clone()) else {
        return false;
    };
    let Ok(params) = build_create_params(&profile, &req) else {
        st.error = Some(strings::BOTS_CANONICAL_CREATE_REFUSED.to_owned());
        cx.notify();
        return false;
    };
    let Some(token) = st.flight.try_begin() else {
        return false;
    };
    (st.error, st.notice) = (None, None);
    let Some(rx) = send_rpc(ws, &profile, METHOD_GROUPS_CREATE, params, false, cx) else {
        if let Some(st) = ws.group_chats.create.as_mut() {
            let _ = st.flight.finish(token);
            st.error = Some(strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE.to_owned());
        }
        cx.notify();
        return false;
    };
    ws.group_chats.invalidate_list(false);
    let fence = fence_for(ws, token, cx);
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |this, cx| {
            finish_create(this, fence, &profile, &trimmed, out, cx)
        });
    })
    .detach();
    cx.notify();
    true
}

pub(super) fn finish_create(
    ws: &mut WingsWorkspace,
    fence: FlightFence,
    profile: &str,
    trimmed_name: &str,
    outcome: Option<Result<serde_json::Value, String>>,
    cx: &mut Context<WingsWorkspace>,
) {
    if is_dialog_stale(ws, fence, cx) {
        return;
    }
    let Some(st) = ws.group_chats.create.as_mut() else {
        return;
    };
    if !st.flight.finish(fence.token) {
        return;
    }
    match outcome {
        Some(Ok(val)) => match parse_create_result(&val) {
            Ok(room) => {
                let (rname, count) = (room.name.clone(), room.members.len());
                let key = upsert_room(ws, room.clone(), profile);
                ws.group_chats.sidebar.selected_key = Some(key.clone());
                ws.group_chats.invalidate_list(true);
                sync_sidebar_flag(ws);
                close_create_dialog(ws, None, cx);
                super::room::open_created_room(ws, room.clone(), &key, profile, cx);
                super::peers::invite_all(ws, &room, profile, cx);
                ws.push_toast(
                    strings::BOTS_GROUP_NEW_TITLE,
                    Some(format_created_toast(&rname, count)),
                    ToastTone::Success,
                );
                if !is_test_isolated() {
                    let _ = refresh_rooms_unguarded(ws, cx);
                }
                cx.notify();
            }
            Err(_) => {
                st.error = Some(strings::BOTS_CANONICAL_CREATE_REFUSED.to_owned());
                cx.notify();
            }
        },
        Some(Err(msg)) => {
            let was_uncertain = st.intent.as_ref().is_some_and(|i| i.uncertain);
            let (text, is_notice, clear) = map_create_rpc_error(&msg, trimmed_name, was_uncertain);
            if clear {
                st.intent = None;
            }
            if is_notice {
                (st.notice, st.error) = (Some(text), None);
            } else {
                (st.error, st.notice) = (Some(text), None);
            }
            cx.notify();
        }
        None => {
            if let Some(intent) = st.intent.as_mut() {
                intent.uncertain = true;
            }
            (st.notice, st.error) = (
                Some(strings::BOTS_CANONICAL_CREATE_UNCERTAIN.to_owned()),
                None,
            );
            cx.notify();
        }
    }
}

pub(crate) fn submit_disband(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) -> bool {
    !is_test_isolated() && submit_disband_unguarded(ws, cx)
}

pub(crate) fn submit_disband_unguarded(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some(st) = ws.group_chats.disband.as_mut() else {
        return false;
    };
    if st.flight.is_in_flight() {
        return false;
    }
    let (profile, room_id, cancel_id) =
        (st.profile.clone(), st.room_id.clone(), st.cancel_id.clone());
    let Ok(params) = build_disband_params(&profile, &room_id, &cancel_id) else {
        st.error = Some(strings::BOTS_CANONICAL_DISBAND_UNCONFIRMED.to_owned());
        cx.notify();
        return false;
    };
    let Some(token) = st.flight.try_begin() else {
        return false;
    };
    st.error = None;
    let Some(rx) = send_rpc(ws, &profile, METHOD_GROUPS_DISBAND, params, true, cx) else {
        if let Some(st) = ws.group_chats.disband.as_mut() {
            let _ = st.flight.finish(token);
            st.error = Some(strings::BOTS_CANONICAL_DISBAND_UNCONFIRMED.to_owned());
        }
        cx.notify();
        return false;
    };
    ws.group_chats.invalidate_list(false);
    let fence = fence_for(ws, token, cx);
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |this, cx| {
            finish_disband(this, fence, &room_id, out, cx)
        });
    })
    .detach();
    cx.notify();
    true
}

fn finish_disband(
    ws: &mut WingsWorkspace,
    fence: FlightFence,
    room_id: &str,
    outcome: Option<Result<serde_json::Value, String>>,
    cx: &mut Context<WingsWorkspace>,
) {
    if is_dialog_stale(ws, fence, cx) {
        return;
    }
    let Some(st) = ws.group_chats.disband.as_mut() else {
        return;
    };
    if st.room_id != room_id || !st.flight.finish(fence.token) {
        return;
    }
    let confirmed = match outcome {
        Some(Ok(val)) => parse_disband_result(&val).is_ok_and(|res| res.confirms_room(room_id)),
        Some(Err(msg)) => {
            st.error = Some(map_disband_rpc_error(&msg));
            cx.notify();
            return;
        }
        None => false,
    };
    if !confirmed {
        st.error = Some(strings::BOTS_CANONICAL_DISBAND_UNCONFIRMED.to_owned());
        cx.notify();
        return;
    }
    let (key, name) = (st.key.clone(), st.name.clone());
    ws.group_chats.disband = None;
    ws.group_chats.bump_generations(false);
    ws.group_chats
        .sidebar
        .rooms
        .retain(|r| r.room_id != room_id);
    ws.group_chats.room_profiles.remove(room_id);
    ws.group_chats.cached_rooms.remove(room_id);
    let was_active = ws
        .group_chats
        .active_room
        .as_ref()
        .is_some_and(|r| r.room_id == room_id || r.room_key == key);
    if was_active {
        let _ = super::room::close_active_room_silent(ws, cx);
    }
    if ws.group_chats.sidebar.selected_key.as_deref() == Some(key.as_str()) {
        ws.group_chats.sidebar.selected_key = None;
    }
    if ws.group_chats.sidebar.menu_room_id.as_deref() == Some(room_id) {
        ws.group_chats.sidebar.dismiss_menu();
    }
    ws.group_chats.invalidate_list(true);
    sync_sidebar_flag(ws);
    ws.pending_focus_root = true;
    ws.push_toast(
        strings::BOTS_GROUP_DISBAND_DONE,
        Some(format_disbanded_toast(&name)),
        ToastTone::Success,
    );
    if !is_test_isolated() {
        let _ = refresh_rooms_unguarded(ws, cx);
    }
    cx.notify();
}

#[cfg(test)]
pub(crate) fn refresh_rooms(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) -> bool {
    !is_test_isolated() && refresh_rooms_unguarded(ws, cx)
}

pub(crate) fn refresh_rooms_unguarded(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some(token) = ws.group_chats.list_flight.try_begin() else {
        return false;
    };
    ws.group_chats.list_failed = false;
    let fence = fence_for(ws, token, cx);
    if !fetch_list_page(ws, fence, 0, 0, Vec::new(), cx) {
        let _ = ws.group_chats.list_flight.finish(token);
        ws.group_chats.list_failed = true;
        return false;
    }
    true
}

fn fetch_list_page(
    ws: &WingsWorkspace,
    fence: FlightFence,
    offset: usize,
    page_idx: usize,
    accum: Vec<CanonicalRoom>,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if page_idx >= MAX_LIST_PAGES {
        return false;
    }
    let profile = norm_profile(&ws.workspace.active_profile).to_owned();
    let Ok(params) = build_list_params(&profile, GROUP_CHAT_LIST_PAGE_LIMIT, offset) else {
        return false;
    };
    let Some(rx) = send_rpc(ws, &profile, METHOD_GROUPS_LIST_ALL, params, false, cx) else {
        return false;
    };
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok().and_then(Result::ok);
        let _ = weak.update(cx, |this, cx| {
            finish_list_page(this, fence, offset, page_idx, accum, out, cx);
        });
    })
    .detach();
    true
}

pub(super) fn finish_list_page(
    ws: &mut WingsWorkspace,
    fence: FlightFence,
    offset: usize,
    page_idx: usize,
    mut accum: Vec<CanonicalRoom>,
    outcome: Option<serde_json::Value>,
    cx: &mut Context<WingsWorkspace>,
) {
    if is_list_stale(ws, fence, cx) {
        return;
    }
    let Some(page) = outcome.and_then(|v| parse_list_result(&v, Some(offset)).ok()) else {
        if ws.group_chats.list_flight.finish(fence.token) {
            ws.group_chats.list_failed = true;
        }
        return;
    };
    for room in page.rooms {
        if accum.len() >= MAX_CACHED_ROOMS {
            break;
        }
        if room.disbanded_at.is_none() {
            accum.push(room);
        }
    }
    if let Some(next) = page.next_offset
        && accum.len() < MAX_CACHED_ROOMS
        && page_idx + 1 < MAX_LIST_PAGES
    {
        if !fetch_list_page(ws, fence, next, page_idx + 1, accum, cx)
            && ws.group_chats.list_flight.finish(fence.token)
        {
            ws.group_chats.list_failed = true;
        }
        return;
    }
    if !ws.group_chats.list_flight.finish(fence.token) {
        return;
    }
    replace_rooms(ws, accum);
    ws.group_chats.list_loaded = true;
    ws.group_chats.list_failed = false;
    sync_sidebar_flag(ws);
    cx.notify();
}

fn room_row(
    ws: &WingsWorkspace,
    room: &CanonicalRoom,
    fallback_profile: &str,
) -> (String, String, GroupChatRow) {
    let conn = norm_conn(&ws.workspace.connection_id);
    let owner = room
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_profile);
    let key = canonical_group_key(conn, owner, &room.room_id);
    let rel = room
        .updated_at
        .map(|ts| format_relative_time(ts, ws.workspace.reference_epoch_s))
        .unwrap_or_default();
    (
        key.clone(),
        owner.to_owned(),
        GroupChatRow::from_canonical(key, room, rel),
    )
}

fn sort_rows(rows: &mut [GroupChatRow]) {
    rows.sort_by(|a, b| {
        compare_room_order(Some(a.updated_at()), &a.key, Some(b.updated_at()), &b.key)
    });
}

fn resolve_sidebar_faces(ws: &WingsWorkspace, room: &CanonicalRoom) -> Vec<GroupChatMemberFace> {
    fn ne(s: &str) -> Option<&str> {
        let t = s.trim();
        (!t.is_empty()).then_some(t)
    }
    let mut faces = member_faces_from_canonical(room);
    for (face, member) in faces.iter_mut().zip(room.members.iter()) {
        let is_peer = member
            .target
            .as_ref()
            .and_then(|t| t.get("kind"))
            .and_then(|v| v.as_str())
            .is_some_and(|k| k == "peer");
        if is_peer {
            continue;
        }
        let target_profile = member
            .target
            .as_ref()
            .and_then(|t| t.get("profile"))
            .and_then(|v| v.as_str())
            .and_then(ne);
        let keys = [
            target_profile,
            ne(&member.profile),
            ne(&member.handle),
            ne(&member.member_id),
        ];
        let app = keys
            .iter()
            .flatten()
            .find_map(|k| ws.live.cached_appearances.get(*k));
        let asset = keys
            .iter()
            .flatten()
            .find_map(|k| {
                ws.live
                    .cached_avatar_assets
                    .get(*k)
                    .and_then(|v| v.as_deref())
            })
            .and_then(ne);
        let spec = keys
            .iter()
            .flatten()
            .find_map(|k| ws.workspace.sidebar.agent_avatars.get(*k));
        let shape_only = app
            .and_then(|a| a.image_kind.as_deref())
            .and_then(ne)
            .is_some_and(|v| v.eq_ignore_ascii_case("shape"));
        face.photo_url = if shape_only {
            None
        } else {
            asset
                .or_else(|| app.and_then(|a| a.image.as_deref()).and_then(ne))
                .or_else(|| spec.and_then(|s| s.image_url.as_deref()).and_then(ne))
                .map(str::to_owned)
        };
        face.shape = app
            .and_then(|a| a.shape.as_deref())
            .and_then(ne)
            .or_else(|| spec.and_then(|s| s.icon_name.as_deref()).and_then(ne))
            .map(str::to_owned);
        face.color = spec
            .and_then(|s| s.mask_id.as_deref())
            .and_then(ne)
            .or_else(|| app.and_then(|a| a.color.as_deref()).and_then(ne))
            .or_else(|| spec.and_then(|s| s.color_key.as_deref()).and_then(ne))
            .map(str::to_owned);
    }
    faces
}

fn replace_rooms(ws: &mut WingsWorkspace, rooms: Vec<CanonicalRoom>) {
    let fallback = norm_profile(&ws.workspace.active_profile).to_owned();
    let (mut rows, mut profiles, mut cached, mut faces, mut seen) = (
        Vec::with_capacity(rooms.len()),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashSet::new(),
    );
    for room in rooms {
        if !seen.insert(room.room_id.clone()) {
            continue;
        }
        let (key, owner, row) = room_row(ws, &room, &fallback);
        faces.insert(key, resolve_sidebar_faces(ws, &room));
        profiles.insert(row.room_id.clone(), owner);
        cached.insert(row.room_id.clone(), room);
        rows.push(row);
    }
    sort_rows(&mut rows);
    if let Some(sel) = ws.group_chats.sidebar.selected_key.as_deref()
        && !rows.iter().any(|r| r.key == sel)
    {
        ws.group_chats.sidebar.selected_key = None;
    }
    ws.group_chats.sidebar.rooms = rows;
    ws.group_chats.sidebar.member_faces = faces;
    ws.group_chats.room_profiles = profiles;
    ws.group_chats.cached_rooms = cached;
}

pub(super) fn upsert_room(
    ws: &mut WingsWorkspace,
    room: CanonicalRoom,
    fallback_profile: &str,
) -> String {
    let (key, owner, row) = room_row(ws, &room, fallback_profile);
    let faces = resolve_sidebar_faces(ws, &room);
    ws.group_chats
        .room_profiles
        .insert(row.room_id.clone(), owner);
    ws.group_chats
        .cached_rooms
        .insert(row.room_id.clone(), room);
    ws.group_chats
        .sidebar
        .member_faces
        .insert(key.clone(), faces);
    ws.group_chats
        .sidebar
        .rooms
        .retain(|r| r.room_id != row.room_id);
    ws.group_chats.sidebar.rooms.push(row);
    sort_rows(&mut ws.group_chats.sidebar.rooms);
    key
}
