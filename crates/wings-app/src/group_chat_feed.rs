//! Reads the open group chat: on a push, on a slow backstop, and never while hidden
//! (Desktop plugins/hermes-bots/canonical-group-workspace.tsx:335-520).

use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context};
use wings_i18n::generated::strings;
use wings_protocol::core::Phase;
use wings_protocol::groups_room::{
    METHOD_GROUPS_STATE, build_room_state_params, parse_room_state_result,
};
use wings_sidebar::filter::encode_sort_f64;
use wings_sidebar::group_chat_section::GroupChatLiveState;

use super::super::rpc::send_rpc;
use super::actions::{GroupChangePlan, LogPageState, dispatch_log_page, plan_group_change_refresh};
use super::{
    RoomFence, RoomStateMeta, can_dispatch_live, is_room_online, is_room_stale, room_fence,
};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

const CLOCK_TICK: Duration = Duration::from_secs(1);

/// Starts or triggers incremental polling for the active canonical room when live and due.
///
/// Safe to invoke during render: never calls `cx.notify()` synchronously.
pub(crate) fn poll_active_room_if_due(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !can_dispatch_live(ws) {
        return;
    }
    let _ = drain_group_changes_unguarded(ws, cx);
    let Some((is_canonical, has_task, due)) = ws.group_chats.active_room.as_ref().map(|r| {
        let elapsed_ok = r
            .last_poll_at
            .is_none_or(|t| t.elapsed() >= r.poll_interval());
        (r.is_canonical, r.poll_task.is_some(), elapsed_ok)
    }) else {
        return;
    };
    if !is_canonical {
        return;
    }
    if due {
        if let Some(active) = ws.group_chats.active_room.as_mut() {
            active.last_poll_at = Some(Instant::now());
        }
        let _ = read_room(ws, cx);
    }
    if !has_task {
        schedule_poll(ws, cx);
    }
}

pub(super) fn schedule_poll(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !can_dispatch_live(ws) {
        return;
    }
    let Some((room_gen, interval)) = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|r| r.is_canonical)
        .map(|r| (r.room_gen, r.poll_interval()))
    else {
        return;
    };
    let fence = room_fence(ws, room_gen, 0, cx);
    let task = cx.spawn(async move |weak, cx| {
        let mut delay = interval;
        loop {
            cx.background_executor().timer(delay).await;
            let next = weak
                .update(cx, |this, cx| {
                    if is_room_stale(this, fence, cx) || !can_dispatch_live(this) {
                        return None;
                    }
                    let active = this.group_chats.active_room.as_mut()?;
                    if !active.is_canonical {
                        return None;
                    }
                    let every = active.poll_interval();
                    if active.seen {
                        active.last_poll_at = Some(Instant::now());
                        let _ = read_room(this, cx);
                    } else {
                        active.missed = true;
                    }
                    Some(every)
                })
                .ok()
                .flatten();
            match next {
                Some(d) => delay = d,
                None => break,
            }
        }
    });
    if let Some(active) = ws.group_chats.active_room.as_mut()
        && active.room_gen == room_gen
    {
        active.poll_task = Some(task);
    }
}

/// Explicitly refreshes the active room's state and log on user action.
pub(in super::super) fn refresh_active_room(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(active) = ws.group_chats.active_room.as_mut() {
        active.error = None;
        active.notice = None;
    }
    if can_dispatch_live(ws) {
        let _ = read_room(ws, cx);
    }
    cx.notify();
}

#[cfg(test)]
pub(in super::super) fn fetch_room_state(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    can_dispatch_live(ws) && fetch_room_state_unguarded(ws, cx)
}

pub(in super::super) fn fetch_room_state_unguarded(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some((profile, room_id, room_gen, token)) =
        ws.group_chats.active_room.as_mut().and_then(|r| {
            r.is_canonical
                .then(|| r.state_flight.try_begin())
                .flatten()
                .map(|t| (r.profile.clone(), r.room_id.clone(), r.room_gen, t))
        })
    else {
        return false;
    };
    let Ok(params) = build_room_state_params(&profile, &room_id, false) else {
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            let _ = r.state_flight.finish(token);
        }
        return false;
    };
    let Some(rx) = send_rpc(ws, &profile, METHOD_GROUPS_STATE, params, false, cx) else {
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            let _ = r.state_flight.finish(token);
            r.loading = false;
        }
        return false;
    };
    let fence = room_fence(ws, room_gen, token, cx);
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |this, cx| finish_room_state(this, fence, out, cx));
    })
    .detach();
    true
}

fn finish_room_state(
    ws: &mut WingsWorkspace,
    fence: RoomFence,
    outcome: Option<Result<serde_json::Value, String>>,
    cx: &mut Context<WingsWorkspace>,
) {
    if is_room_stale(ws, fence, cx) {
        return;
    }
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    if !active.state_flight.finish(fence.token) {
        return;
    }
    match outcome {
        Some(Ok(val)) => match parse_room_state_result(&val) {
            Ok(state) => {
                let now = wings_protocol::core::elsewhere::unix_now();
                cx.update_global::<Pcg, _>(|g, _| g.0.hear_room(&active.room_id, &val, now));
                let epoch_changed = active.state_meta.authority_epoch.is_some()
                    && state.room.authority_epoch != active.state_meta.authority_epoch;
                let seq_regressed = state
                    .latest_seq
                    .is_some_and(|latest| latest < active.last_seq);
                if epoch_changed || seq_regressed {
                    active.events.clear();
                    active.last_seq = 0;
                    active.log_flight.reset();
                }
                let room_id = state.room.room_id.clone();
                let room_name = state.room.name.clone();
                let member_count = state.room.members.len();
                let meta = RoomStateMeta {
                    latest_seq: state.latest_seq,
                    authority_epoch: state.room.authority_epoch,
                    context: state.context,
                    driver_status: state.driver_status,
                    loaded: true,
                    pushes: state.change_events,
                };
                // An answer that says nothing new repaints nothing.
                let moved = epoch_changed
                    || seq_regressed
                    || active.error.is_some()
                    || active.state_meta != meta
                    || active.room.as_ref() != Some(&state.room);
                let was_loading = active.loading;
                active.state_meta = meta;
                active.room = Some(state.room.clone());
                active.error = None;
                if !active.log_flight.is_in_flight() {
                    active.loading = false;
                }
                let moved = moved || active.loading != was_loading;
                let updated_at = state.room.updated_at;
                // A gateway that does not say how long the log is has it read every time.
                let need_reload = epoch_changed
                    || seq_regressed
                    || !active.log_flight.is_in_flight()
                        && active
                            .state_meta
                            .latest_seq
                            .is_none_or(|latest| latest > active.last_seq);
                let from_start = epoch_changed || seq_regressed;
                let live = active.live();
                let live_state = if live.attention.approvals + live.attention.others > 0 {
                    GroupChatLiveState::NeedsYou
                } else if live.failed() {
                    GroupChatLiveState::Failed
                } else if live.working {
                    GroupChatLiveState::Working
                } else {
                    GroupChatLiveState::Idle
                };
                ws.group_chats
                    .cached_rooms
                    .insert(room_id.clone(), state.room);
                if let Some(row) = ws
                    .group_chats
                    .sidebar
                    .rooms
                    .iter_mut()
                    .find(|r| r.room_id == room_id)
                {
                    row.live_state = live_state;
                    if !room_name.trim().is_empty() {
                        row.name = room_name;
                    }
                    row.member_count = member_count;
                    if let Some(at) = updated_at {
                        row.updated_at_bits = encode_sort_f64(at);
                    }
                }
                if need_reload {
                    let _ = fetch_room_log_unguarded(ws, from_start, cx);
                }
                if moved {
                    cx.notify();
                }
                after_read(ws, cx);
            }
            Err(err) => fail_state(ws, err.to_string(), cx),
        },
        Some(Err(msg)) => {
            use wings_protocol::core::plain_reason::{Asked, apply};
            fail_state(ws, apply(Asked::Read, &msg), cx)
        }
        None => fail_state(ws, strings::BOTS_CANONICAL_READ_TIMED_OUT.to_owned(), cx),
    }
}

/// The route may be down, so its pushes are lost too: read again soon, not at the backstop.
fn fail_state(ws: &mut WingsWorkspace, why: String, cx: &mut Context<WingsWorkspace>) {
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    active.loading = false;
    let first = active.error.replace(why).is_none();
    if std::mem::take(&mut active.state_meta.pushes) {
        schedule_poll(ws, cx);
    }
    if first {
        // The room may have been deleted on another device.
        let _ = super::super::refresh_rooms_unguarded(ws, cx);
    }
    cx.notify();
    after_read(ws, cx);
}

/// Reads the open room: its state, then only the log it has not seen. While a read is out
/// this queues one more after it.
pub(in super::super) fn read_room(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return false;
    };
    if active.state_flight.is_in_flight() || active.log_flight.is_in_flight() {
        active.read_again = true;
        return false;
    }
    fetch_room_state_unguarded(ws, cx)
}

/// Reads the room after the user changed it. A read that is still out was asked before that:
/// its answer is not shown, and nothing waits for it.
pub(in super::super) fn read_after_change(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) {
    if let Some(active) = ws.group_chats.active_room.as_mut() {
        active.state_flight.reset();
        active.log_flight.reset();
        active.read_again = false;
    }
    let _ = read_room(ws, cx);
}

/// Runs the one read queued behind the last, and starts the clock of a member that began.
pub(super) fn after_read(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    let reading = active.state_flight.is_in_flight() || active.log_flight.is_in_flight();
    if !reading && std::mem::take(&mut active.read_again) {
        let _ = read_room(ws, cx);
    }
    sync_clock(ws, cx);
    super::super::peers::renew(ws, cx);
}

fn sync_clock(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    if !active.live().ticks() {
        active.clock = None;
        return;
    }
    if active.clock.is_some() {
        return;
    }
    let room_gen = active.room_gen;
    let task = cx.spawn(async move |weak, cx| {
        loop {
            cx.background_executor().timer(CLOCK_TICK).await;
            let going = weak.update(cx, |ws, cx| {
                let open = ws.group_chats.active_room.as_ref();
                let open = open.filter(|r| r.room_gen == room_gen && r.live().ticks())?;
                // Only these rows: the messages above them stay as they are drawn.
                if open.seen {
                    open.typing.update(cx, |_, cx| cx.notify());
                }
                Some(())
            });
            if going.ok().flatten().is_none() {
                break;
            }
        }
    });
    active.clock = Some(task);
}

/// Follows whether the window is on screen: nothing is read for a room nobody can see, and
/// what it missed is read once when it shows again.
pub(super) fn set_seen(ws: &mut WingsWorkspace, seen: bool, cx: &mut Context<WingsWorkspace>) {
    let Some(active) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    active.seen = seen;
    if seen && active.missed && can_dispatch_live(ws) {
        if let Some(active) = ws.group_chats.active_room.as_mut() {
            active.missed = false;
        }
        let _ = read_room(ws, cx);
    }
}

#[cfg(test)]
pub(in super::super) fn fetch_room_log(
    ws: &mut WingsWorkspace,
    from_start: bool,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    can_dispatch_live(ws) && fetch_room_log_unguarded(ws, from_start, cx)
}

pub(in super::super) fn fetch_room_log_unguarded(
    ws: &mut WingsWorkspace,
    from_start: bool,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let Some((room_gen, since_seq, token)) = ws.group_chats.active_room.as_mut().and_then(|r| {
        r.is_canonical
            .then(|| r.log_flight.try_begin())
            .flatten()
            .map(|t| (r.room_gen, if from_start { 0 } else { r.last_seq }, t))
    }) else {
        return false;
    };
    let fence = room_fence(ws, room_gen, token, cx);
    let state = LogPageState {
        fence,
        since_seq,
        replace: from_start,
        page_idx: 0,
        accum: Vec::new(),
    };
    if !dispatch_log_page(ws, state, cx) {
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            let _ = r.log_flight.finish(token);
            r.loading = false;
        }
        return false;
    }
    true
}

/// Drains queued `groups.changed` / `room.members_changed` pushes when live and unguarded.
///
/// Safe to invoke during render: never calls `cx.notify()` synchronously.
pub(super) fn drain_group_changes(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> GroupChangePlan {
    if !can_dispatch_live(ws) {
        return GroupChangePlan::default();
    }
    drain_group_changes_unguarded(ws, cx)
}

pub(in super::super) fn drain_group_changes_unguarded(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> GroupChangePlan {
    if !is_room_online(ws) || !cx.has_global::<Pcg>() {
        return GroupChangePlan::default();
    }
    let client = &cx.global::<Pcg>().0;
    if client.phase != Phase::Online {
        return GroupChangePlan::default();
    }
    let changes = client.group_changes_after(&mut ws.group_chats.pushes_read);
    if changes.is_empty() {
        return GroupChangePlan::default();
    }
    let active_id = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|r| r.is_canonical)
        .map(|r| r.room_id.clone());
    let plan = plan_group_change_refresh(
        &changes,
        active_id.as_deref(),
        &mut ws.group_chats.seen_broadcasts,
    );
    if plan.refresh_active_room {
        let mut seen = false;
        if let Some(active) = ws.group_chats.active_room.as_mut() {
            seen = active.seen;
            active.missed |= !seen;
            active.last_poll_at = Some(Instant::now());
        }
        if seen {
            let _ = read_room(ws, cx);
            schedule_poll(ws, cx);
        }
    }
    if plan.refresh_room_list {
        let _ = super::super::refresh_rooms_unguarded(ws, cx);
    }
    plan
}
