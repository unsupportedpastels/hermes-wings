//! Fenced room mutation RPCs (`groups.send`, `groups.stop`, `groups.continue`,
//! `groups.approve`/`retry`/`discard`) and log pagination completion (`QA-8` Part 3).

use gpui::Context;
use serde_json::{Value, json};
use wings_i18n::generated::strings;
use wings_protocol::core::group_push::GroupChange;
use wings_protocol::groups::new_group_uuid;
use wings_protocol::groups_room::{
    ApprovalChoice, CanonicalPendingAction, CanonicalRoomContext, CanonicalRoomEvent,
    GROUP_ROOM_LOG_PAGE_LIMIT, METHOD_GROUPS_CONTEXT, METHOD_GROUPS_CONTINUE, METHOD_GROUPS_LOG,
    METHOD_GROUPS_RENAME, build_pending_action_params, build_room_continue_params,
    build_room_log_params, build_room_rename_params, merge_room_events, parse_room_action_result,
    parse_room_continue_result, parse_room_log_result, parse_room_rename_result,
};

use super::super::room_view::{refused, settings};
use super::super::rpc::{FlightFence, fence_for, is_scope_stale, send_rpc};
use super::super::{is_test_isolated, refresh_rooms_unguarded};
use super::feed::{after_read, read_after_change};
use super::{RoomFence, can_dispatch_live, is_room_online, is_room_stale, room_fence};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::group_chat_dialog::format_i18n_1;
use crate::workspace_mutations::norm_profile;

const MAX_LOG_PAGES: usize = 20;
const MAX_ROOM_TITLE_CHARS: usize = 120;
const MAX_ROOM_CONTEXT_CHARS: usize = 16_384;
const MAX_SEEN_BROADCASTS: usize = 64;
const MAX_LEAD_MEMBER_ID_CHARS: usize = 128;
type Ws = WingsWorkspace;
type WsCx<'a> = Context<'a, Ws>;
type RoomCtx = CanonicalRoomContext;

fn fail_log(ws: &mut Ws, token: u64, msg: String, cx: &mut WsCx<'_>) {
    if let Some(r) = ws.group_chats.active_room.as_mut() {
        let _ = r.log_flight.finish(token);
        (r.loading, r.error) = (false, Some(msg));
    }
    cx.notify();
    after_read(ws, cx);
}

pub(super) struct LogPageState {
    pub(super) fence: RoomFence,
    pub(super) since_seq: u64,
    pub(super) replace: bool,
    pub(super) page_idx: usize,
    pub(super) accum: Vec<CanonicalRoomEvent>,
}

fn collect_page(accum: &mut Vec<CanonicalRoomEvent>, events: Vec<CanonicalRoomEvent>) {
    // Bound the data held between RPCs as well as the final displayed log.
    if accum.len() + events.len() > wings_protocol::groups_room::GROUP_ROOM_MAX_RETAINED_EVENTS {
        merge_room_events(accum, events);
    } else {
        accum.extend(events);
    }
}

#[test]
fn room_pages_never_carry_more_than_the_retained_log() {
    use wings_protocol::groups_room::GROUP_ROOM_MAX_RETAINED_EVENTS as CAP;
    let mut accum = Vec::new();
    for start in (0..CAP * 2).step_by(GROUP_ROOM_LOG_PAGE_LIMIT) {
        let end = start + GROUP_ROOM_LOG_PAGE_LIMIT;
        let page = (start + 1..=end)
            .map(|seq| serde_json::from_value(json!({"seq":seq,"kind":"message.member"})).unwrap())
            .collect();
        collect_page(&mut accum, page);
        assert_eq!(accum.len(), end.min(CAP));
        assert_eq!(
            accum.first().unwrap().seq as usize,
            end.saturating_sub(CAP) + 1
        );
        assert_eq!(accum.last().unwrap().seq as usize, end);
    }
}

pub(super) fn dispatch_log_page(ws: &Ws, state: LogPageState, cx: &mut WsCx<'_>) -> bool {
    if state.page_idx >= MAX_LOG_PAGES {
        return false;
    }
    let Some((profile, room_id)) = ws
        .group_chats
        .active_room
        .as_ref()
        .map(|r| (r.profile.clone(), r.room_id.clone()))
    else {
        return false;
    };
    let Ok(params) = build_room_log_params(
        &profile,
        &room_id,
        state.since_seq,
        GROUP_ROOM_LOG_PAGE_LIMIT,
        false,
    ) else {
        return false;
    };
    let Some(rx) = send_rpc(ws, &profile, METHOD_GROUPS_LOG, params, false, cx) else {
        return false;
    };
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |this, cx| finish_log_page(this, state, out, cx));
    })
    .detach();
    true
}

fn finish_log_page(
    ws: &mut Ws,
    mut state: LogPageState,
    outcome: Option<Result<Value, String>>,
    cx: &mut WsCx<'_>,
) {
    if is_room_stale(ws, state.fence, cx) {
        return;
    }
    let valid = ws
        .group_chats
        .active_room
        .as_ref()
        .is_some_and(|r| r.log_flight.is_token(state.fence.token));
    if !valid {
        return;
    }
    let page = match outcome {
        Some(Ok(val)) => match parse_room_log_result(&val, state.since_seq) {
            Ok(p) => p,
            Err(_) => {
                let m = strings::BOTS_CANONICAL_INVALID_LOG_CURSOR.to_owned();
                return fail_log(ws, state.fence.token, m, cx);
            }
        },
        Some(Err(msg)) => {
            use wings_protocol::core::plain_reason::{Asked, apply};
            return fail_log(ws, state.fence.token, apply(Asked::Read, &msg), cx);
        }
        None => {
            let m = strings::BOTS_CANONICAL_READ_TIMED_OUT.to_owned();
            return fail_log(ws, state.fence.token, m, cx);
        }
    };
    let page_last = page.last_seq;
    collect_page(&mut state.accum, page.events);
    if page.has_more
        && let Some(next_seq) = page.next_seq
        && state.page_idx + 1 < MAX_LOG_PAGES
    {
        let next = LogPageState {
            since_seq: next_seq,
            page_idx: state.page_idx + 1,
            ..state
        };
        if !dispatch_log_page(ws, next, cx)
            && let Some(r) = ws.group_chats.active_room.as_mut()
        {
            let _ = r.log_flight.finish(state.fence.token);
            r.loading = false;
            cx.notify();
        }
        return;
    }
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    if !active.log_flight.finish(state.fence.token) {
        return;
    }
    if state.replace {
        active.events.clear();
        active.last_seq = 0;
    }
    let fetched_max = state.accum.iter().map(|e| e.seq).max().unwrap_or(0);
    let _ = merge_room_events(&mut active.events, state.accum);
    active.last_seq = active.last_seq.max(fetched_max).max(page_last);
    active.loading = false;
    cx.notify();
    after_read(ws, cx);
}

/// Continues a paused bounded discussion (`groups.continue`) for the active room.
pub(in super::super) fn continue_room(ws: &mut Ws, id: String, cx: &mut WsCx<'_>) -> bool {
    can_dispatch_live(ws) && continue_room_unguarded(ws, id, cx)
}

pub(in super::super) fn continue_room_unguarded(
    ws: &mut Ws,
    id: String,
    cx: &mut WsCx<'_>,
) -> bool {
    let built = |p: &str, r: &str| {
        build_room_continue_params(p, r, &id).map(|v| (METHOD_GROUPS_CONTINUE, v))
    };
    dispatch_action_flight(
        ws,
        true,
        false,
        built,
        |_, v| parse_room_continue_result(v).is_ok_and(|r| r.continued),
        cx,
    )
}

/// Dispatches `groups.approve`, `groups.retry`, or `groups.discard` for a pending action.
pub(in super::super) fn act_room_approval(
    ws: &mut Ws,
    action: CanonicalPendingAction,
    choice: Option<ApprovalChoice>,
    cx: &mut WsCx<'_>,
) -> bool {
    can_dispatch_live(ws) && act_room_approval_unguarded(ws, action, choice, cx)
}

pub(in super::super) fn act_room_approval_unguarded(
    ws: &mut Ws,
    action: CanonicalPendingAction,
    choice: Option<ApprovalChoice>,
    cx: &mut WsCx<'_>,
) -> bool {
    if action.kind == "retry"
        && let Some(r) = ws.group_chats.active_room.as_mut()
    {
        r.stop_intent = None;
    }
    dispatch_action_flight(
        ws,
        false,
        true,
        |p, r| build_pending_action_params(p, r, &action, choice),
        |m, v| parse_room_action_result(m, v).is_ok_and(|r| r.confirmed),
        cx,
    )
}

fn dispatch_action_flight<E>(
    ws: &mut Ws,
    block_stopping: bool,
    err_on_build: bool,
    build: impl FnOnce(&str, &str) -> Result<(&'static str, Value), E>,
    confirm: fn(&str, &Value) -> bool,
    cx: &mut WsCx<'_>,
) -> bool {
    let Some((profile, room_id, room_gen, tok)) =
        ws.group_chats.active_room.as_mut().and_then(|r| {
            let ok = r.is_canonical && (!block_stopping || !r.stopping);
            let tok = ok.then(|| r.action_flight.try_begin()).flatten()?;
            (r.action_busy, r.error) = (true, None);
            Some((r.profile.clone(), r.room_id.clone(), r.room_gen, tok))
        })
    else {
        return false;
    };
    let Ok((method, params)) = build(&profile, &room_id) else {
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            let _ = r.action_flight.finish(tok);
            r.action_busy = false;
            if err_on_build {
                r.error = Some(unconfirmed_err());
            }
        }
        if err_on_build {
            cx.notify();
        }
        return false;
    };
    let task = params["task_id"].clone();
    let Some(rx) = send_rpc(ws, &profile, method, params, false, cx) else {
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            let _ = r.action_flight.finish(tok);
            r.action_busy = false;
        }
        return false;
    };
    let fence = room_fence(ws, room_gen, tok, cx);
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |this, cx| {
            if is_room_stale(this, fence, cx) {
                return;
            }
            let Some(a) = this.group_chats.active_room.as_mut() else {
                return;
            };
            if !a.action_flight.finish(fence.token) {
                return;
            }
            a.action_busy = false;
            let ok = matches!(&out, Some(Ok(v)) if confirm(method, v));
            if !ok {
                let why = out.and_then(Result::err);
                let why = why.map(|msg| {
                    use wings_protocol::core::plain_reason::{Asked, apply};
                    apply(Asked::Change, &refused(a, method, &task, &msg))
                });
                a.error = Some(why.unwrap_or_else(unconfirmed_err));
            }
            if ok {
                read_after_change(this, cx);
            }
            cx.notify();
        });
    })
    .detach();
    cx.notify();
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct GroupChangePlan {
    pub(super) refresh_active_room: bool,
    pub(super) refresh_room_list: bool,
}

pub(super) fn plan_group_change_refresh(
    changes: &[GroupChange],
    active_room_id: Option<&str>,
    seen: &mut Vec<String>,
) -> GroupChangePlan {
    let mut plan = GroupChangePlan::default();
    for change in changes {
        if change.rooms.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        let bid = change.broadcast.as_deref().map(str::trim);
        if let Some(id) = bid.filter(|s| !s.is_empty()) {
            if let Some(pos) = seen.iter().position(|s| s == id) {
                let item = seen.remove(pos);
                seen.push(item);
                continue;
            }
            if seen.len() >= MAX_SEEN_BROADCASTS {
                seen.remove(0);
            }
            seen.push(id.to_owned());
        }
        // The open room's own read brings its row up to date.
        plan.refresh_room_list |= match (&change.rooms, active_room_id) {
            (Some(ids), Some(open)) => ids.iter().any(|id| id != open),
            _ => true,
        };
        plan.refresh_active_room |= match (&change.rooms, active_room_id) {
            (None, Some(_)) => true,
            (Some(ids), Some(open)) => ids.iter().any(|id| id == open),
            _ => false,
        };
    }
    plan
}

fn unconfirmed_err() -> String {
    strings::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned()
}
fn req_ident(raw: &str) -> Result<&str, String> {
    let t = raw.trim();
    if t.is_empty() || raw.chars().any(char::is_control) {
        Err(unconfirmed_err())
    } else {
        Ok(t)
    }
}

fn build_rename_room_params(p: &str, r: &str, ev: &str, title: &str) -> Result<Value, String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(strings::PROFILES_NAME_REQUIRED.to_owned());
    }
    if trimmed.chars().count() > MAX_ROOM_TITLE_CHARS {
        return Err(format_i18n_1(
            "redesign.portalProjects.nameTooLong",
            "max",
            &MAX_ROOM_TITLE_CHARS.to_string(),
            strings::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED,
        ));
    }
    build_room_rename_params(p, r, ev, title).map_err(|_| unconfirmed_err())
}

fn build_context_room_params(
    profile: &str,
    room_id: &str,
    event_id: &str,
    ctx: &CanonicalRoomContext,
) -> Result<Value, String> {
    let (p, r, ev) = (
        req_ident(profile)?,
        req_ident(room_id)?,
        req_ident(event_id)?,
    );
    let bad_note = |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t');
    if ctx.purpose.chars().any(char::is_control) || ctx.notes.chars().any(bad_note) {
        return Err(unconfirmed_err());
    }
    let (purpose, notes) = (ctx.purpose.trim(), ctx.notes.trim());
    let total = purpose
        .chars()
        .count()
        .saturating_add(notes.chars().count());
    if total > MAX_ROOM_CONTEXT_CHARS {
        return Err(unconfirmed_err());
    }
    let mut params =
        json!({ "profile": p, "room_id": r, "event_id": ev, "purpose": purpose, "notes": notes });
    if let Some(raw_routing) = ctx.routing.as_deref() {
        let routing = raw_routing.trim();
        let raw_lead = ctx.lead_member_id.as_deref().unwrap_or("");
        let lead = raw_lead.trim();
        let valid = matches!(routing, "everyone" | "lead" | "auto")
            && !raw_lead.chars().any(char::is_control)
            && lead.chars().count() <= MAX_LEAD_MEMBER_ID_CHARS
            && (routing != "lead" || !lead.is_empty());
        if !valid {
            return Err(unconfirmed_err());
        }
        if let Some(obj) = params.as_object_mut() {
            obj.insert("routing".into(), Value::String(routing.to_owned()));
            let lv = if routing == "lead" { lead } else { "" };
            obj.insert("lead_member_id".into(), Value::String(lv.to_owned()));
        }
    }
    Ok(params)
}

struct RoomMetaTarget {
    profile: String,
    room_id: String,
    active_slot: Option<(u64, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MetaOp {
    Rename,
    Context,
}

fn is_active_target(ws: &Ws, t: &RoomMetaTarget) -> bool {
    let check = |r: &super::ActiveGroupRoom| {
        r.is_canonical
            && r.room_id == t.room_id
            && t.active_slot.is_none_or(|(g, _)| r.room_gen == g)
    };
    ws.group_chats.active_room.as_ref().is_some_and(check)
}
fn set_active_err(ws: &mut Ws, t: &RoomMetaTarget, msg: String) {
    if is_active_target(ws, t)
        && let Some(a) = ws.group_chats.active_room.as_mut()
    {
        a.error = Some(msg);
    }
}
fn claim_meta_completion(ws: &mut Ws, t: &RoomMetaTarget) -> bool {
    let Some((rg, tok)) = t.active_slot else {
        return true;
    };
    let Some(a) = ws
        .group_chats
        .active_room
        .as_mut()
        .filter(|r| r.room_gen == rg)
    else {
        return true;
    };
    if !a.action_flight.finish(tok) {
        return false;
    }
    a.action_busy = false;
    true
}
fn resolve_meta_target(ws: &mut Ws, raw_id: &str) -> Option<RoomMetaTarget> {
    let room_id = req_ident(raw_id).ok()?.to_owned();
    if let Some(a) = ws
        .group_chats
        .active_room
        .as_mut()
        .filter(|a| a.room_id == room_id)
    {
        let ok = a.is_canonical && !a.stopping;
        let tok = ok.then(|| a.action_flight.try_begin()).flatten()?;
        (a.action_busy, a.error) = (true, None);
        let (profile, active_slot) = (a.profile.clone(), Some((a.room_gen, tok)));
        return Some(RoomMetaTarget {
            profile,
            room_id,
            active_slot,
        });
    }
    let gc = &ws.group_chats;
    let row = gc.sidebar.rooms.iter().find(|r| r.room_id == room_id);
    if row.is_some_and(|r| !r.is_canonical) {
        return None;
    }
    let fallback = || norm_profile(&ws.workspace.active_profile).to_owned();
    let cached = || {
        gc.cached_rooms
            .get(&room_id)
            .and_then(|r| r.profile.clone())
    };
    let profile = gc
        .room_profiles
        .get(&room_id)
        .cloned()
        .or_else(cached)
        .or_else(|| row.map(|_| fallback()))?;
    Some(RoomMetaTarget {
        profile,
        room_id,
        active_slot: None,
    })
}
fn dispatch_room_meta(
    ws: &mut Ws,
    room_id: &str,
    op: MetaOp,
    build: impl FnOnce(&str, &str, &str) -> Result<Value, String>,
    cx: &mut WsCx<'_>,
) -> bool {
    if !is_room_online(ws) {
        return false;
    }
    let Some(t) = resolve_meta_target(ws, room_id) else {
        return false;
    };
    let (ev, method) = (
        new_group_uuid(),
        if op == MetaOp::Rename {
            METHOD_GROUPS_RENAME
        } else {
            METHOD_GROUPS_CONTEXT
        },
    );
    let sent = build(&t.profile, &t.room_id, &ev)
        .and_then(|p| send_rpc(ws, &t.profile, method, p, false, cx).ok_or_else(unconfirmed_err));
    let rx = match sent {
        Ok(rx) => rx,
        Err(msg) => {
            let _ = claim_meta_completion(ws, &t);
            set_active_err(ws, &t, msg);
            cx.notify();
            return false;
        }
    };
    if op == MetaOp::Rename {
        ws.group_chats.invalidate_list(false);
    }
    let fence = fence_for(ws, 0, cx);
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |this, cx| {
            finish_room_meta(this, fence, &t, op, out, cx)
        });
    })
    .detach();
    cx.notify();
    true
}
fn finish_room_meta(
    ws: &mut Ws,
    fence: FlightFence,
    t: &RoomMetaTarget,
    op: MetaOp,
    outcome: Option<Result<Value, String>>,
    cx: &mut WsCx<'_>,
) {
    if is_scope_stale(ws, fence, cx) || !claim_meta_completion(ws, t) {
        return;
    }
    let active_match = is_active_target(ws, t);
    let mut refresh = false;
    match (op, outcome) {
        (MetaOp::Rename, Some(Ok(v))) => match parse_room_rename_result(&v) {
            Ok(room) if room.room_id == t.room_id => {
                if active_match && let Some(a) = ws.group_chats.active_room.as_mut() {
                    (a.room, a.error) = (Some(room.clone()), None);
                }
                let name = room.name.trim().to_owned();
                ws.group_chats
                    .cached_rooms
                    .insert(room.room_id.clone(), room);
                let rows = &mut ws.group_chats.sidebar.rooms;
                if !name.is_empty()
                    && let Some(row) = rows.iter_mut().find(|r| r.room_id == t.room_id)
                {
                    row.name = name;
                }
                ws.group_chats.invalidate_list(true);
                refresh = active_match;
                if !is_test_isolated() {
                    let _ = refresh_rooms_unguarded(ws, cx);
                }
            }
            _ => set_active_err(ws, t, unconfirmed_err()),
        },
        (MetaOp::Context, Some(Ok(v))) if v.is_object() => {
            if active_match {
                settings::finish(ws, Ok(()), cx);
            }
            refresh = active_match;
        }
        (MetaOp::Context, out) if active_match => {
            use wings_protocol::core::plain_reason::{Asked, apply};
            let why = out
                .and_then(Result::err)
                .map(|m| apply(Asked::Change, &m))
                .unwrap_or_else(unconfirmed_err);
            settings::finish(ws, Err(why), cx);
        }
        (_, Some(Err(msg))) => {
            use wings_protocol::core::plain_reason::{Asked, apply};
            set_active_err(ws, t, apply(Asked::Change, &msg))
        }
        _ => set_active_err(ws, t, unconfirmed_err()),
    }
    if refresh {
        read_after_change(ws, cx);
    }
    cx.notify();
}
pub(in super::super) fn rename_room(ws: &mut Ws, id: &str, title: &str, cx: &mut WsCx<'_>) -> bool {
    can_dispatch_live(ws) && rename_room_unguarded(ws, id, title, cx)
}
fn rename_room_unguarded(ws: &mut Ws, id: &str, title: &str, cx: &mut WsCx<'_>) -> bool {
    let b = |p: &str, r: &str, e: &str| build_rename_room_params(p, r, e, title);
    dispatch_room_meta(ws, id, MetaOp::Rename, b, cx)
}
pub(super) fn update_room_context_unguarded(
    ws: &mut Ws,
    id: &str,
    ctx: &RoomCtx,
    cx: &mut WsCx<'_>,
) -> bool {
    let b = |p: &str, r: &str, e: &str| build_context_room_params(p, r, e, ctx);
    dispatch_room_meta(ws, id, MetaOp::Context, b, cx)
}

#[cfg(test)]
#[path = "group_chat_push_tests.rs"]
mod push_tests;
