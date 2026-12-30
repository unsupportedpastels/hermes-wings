//! Idempotent stop fence (`groups.stop`) covering in-flight canonical group sends
//! (Hermes Desktop `plugins/hermes-bots/canonical-group-workspace.tsx:679-726`).

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::Value;
use wings_i18n::generated::strings;
use wings_protocol::groups::new_group_uuid;
use wings_protocol::groups_room::{
    METHOD_GROUPS_STOP, build_room_stop_params, parse_room_stop_result,
};

use super::super::super::rpc::send_rpc;
use super::super::feed::read_after_change;
use super::super::send_journal as journal;
use super::super::{RoomFence, can_dispatch_live, is_room_stale, room_fence};
use super::{RpcOut, UnsentNotice, binding_of, preset_of, settle_unsent};
use crate::workspace::WingsWorkspace as Ws;

type WsCx<'a> = Context<'a, Ws>;
type StopRx = async_channel::Receiver<Result<Value, String>>;

/// Requests an idempotent stop fence (`groups.stop`) covering any in-flight send.
pub(in super::super::super) fn stop_room(ws: &mut Ws, cx: &mut WsCx<'_>) -> bool {
    can_dispatch_live(ws) && stop_room_unguarded(ws, cx)
}

fn begin_stop_rpc(ws: &mut Ws, fresh: bool, cx: &mut WsCx<'_>) -> Option<(String, StopRx)> {
    let (profile, room_id, cancel_id) = ws.group_chats.active_room.as_mut().map(|r| {
        if fresh {
            r.stop_intent = None;
        }
        let cid = r.stop_intent.get_or_insert_with(new_group_uuid).clone();
        (r.profile.clone(), r.room_id.clone(), cid)
    })?;
    let params = build_room_stop_params(&profile, &room_id, &cancel_id).ok()?;
    let rx = send_rpc(ws, &profile, METHOD_GROUPS_STOP, params, false, cx)?;
    Some((cancel_id, rx))
}

fn apply_stop_reply(ws: &mut Ws, cancel_id: &str, out: RpcOut) -> Result<u64, String> {
    match out {
        Some(Ok(v)) => match parse_room_stop_result(&v) {
            Ok(res) => {
                if let Some(r) = ws.group_chats.active_room.as_mut()
                    && r.stop_intent.as_deref() == Some(cancel_id)
                {
                    r.stop_intent = None;
                }
                Ok(res.cancelled)
            }
            Err(_) => Err(strings::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned()),
        },
        Some(Err(msg)) => {
            use wings_protocol::core::plain_reason::{Asked, apply};
            Err(apply(Asked::Change, &msg))
        }
        None => Err(strings::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned()),
    }
}

pub(in super::super::super) fn stop_room_unguarded(ws: &mut Ws, cx: &mut WsCx<'_>) -> bool {
    let (room_gen, replay, hold_before_wire, waiter) = {
        let Some(r) = ws.group_chats.active_room.as_mut() else {
            return false;
        };
        if !r.is_canonical || r.stopping {
            return false;
        }
        r.stopping = true;
        r.error = None;
        r.notice = None;
        let replay = r.stop_intent.is_some();
        let mut hold = None;
        let mut waiter = None;
        if let Some(flight) = r.in_flight_send.as_mut() {
            flight.stopped = true;
            if !flight.dispatched {
                hold = r.in_flight_send.take().map(|f| {
                    let b = binding_of(r);
                    let p = r.pending_send.clone();
                    r.sending = false;
                    r.send_flight.reset();
                    (f, b, p)
                });
            } else {
                let (tx, rx) = async_channel::bounded(1);
                flight.add_waiter(tx);
                waiter = Some(rx);
            }
        }
        (r.room_gen, replay, hold, waiter)
    };
    if let Some((flight, binding, pending)) = hold_before_wire {
        if let Some(exact) = pending {
            let preset = preset_of(ws);
            let left = match journal::hand_back_if_unattempted(
                preset.as_deref(),
                &binding,
                &exact.event_id,
                cx,
            ) {
                Ok(left) => left,
                Err(_) => Some(exact.attempts.max(1)),
            };
            settle_unsent(
                ws,
                &exact,
                &flight.sent_text,
                left,
                UnsentNotice {
                    hint: strings::BOTS_CANONICAL_SEND_STOPPED,
                    error: None,
                },
                cx,
            );
        }
        flight.notify(false);
    }
    let Some((first_cid, first_rx)) = begin_stop_rpc(ws, false, cx) else {
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            r.stopping = false;
            r.error = Some(strings::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned());
        }
        cx.notify();
        return false;
    };
    let fence = room_fence(ws, room_gen, 0, cx);
    cx.spawn(async move |weak, cx| {
        run_stop_fence(weak, fence, replay, waiter, (first_cid, first_rx), cx).await;
    })
    .detach();
    cx.notify();
    true
}

async fn run_stop_fence(
    weak: WeakEntity<Ws>,
    fence: RoomFence,
    replay: bool,
    waiter: Option<async_channel::Receiver<bool>>,
    first: (String, StopRx),
    cx: &mut AsyncApp,
) {
    let (first_cid, first_rx) = first;
    let may_have_posted = match waiter {
        Some(rx) => rx.recv().await.unwrap_or(false),
        None => false,
    };
    let first_out = first_rx.recv().await.ok();
    let first_res = weak
        .update(cx, |ws, cx| {
            (!is_room_stale(ws, fence, cx)).then(|| apply_stop_reply(ws, &first_cid, first_out))
        })
        .ok()
        .flatten();
    let Some(first_res) = first_res else {
        return;
    };
    let mut total = if may_have_posted {
        let base = first_res.unwrap_or(0);
        let second = weak
            .update(cx, |ws, cx| {
                (!is_room_stale(ws, fence, cx))
                    .then(|| begin_stop_rpc(ws, true, cx))
                    .flatten()
            })
            .ok()
            .flatten();
        match second {
            Some((cid, rx)) => {
                let out = rx.recv().await.ok();
                let res = weak
                    .update(cx, |ws, cx| {
                        (!is_room_stale(ws, fence, cx)).then(|| apply_stop_reply(ws, &cid, out))
                    })
                    .ok()
                    .flatten();
                match res {
                    Some(Ok(n)) => Ok(base.saturating_add(n)),
                    Some(Err(e)) => Err(e),
                    None => return,
                }
            }
            None => Err(strings::BOTS_CANONICAL_PENDING_ACTION_UNCONFIRMED.to_owned()),
        }
    } else {
        first_res
    };
    if replay && total == Ok(0) {
        let extra = weak
            .update(cx, |ws, cx| {
                let working = !is_room_stale(ws, fence, cx)
                    && ws
                        .group_chats
                        .active_room
                        .as_ref()
                        .and_then(|r| r.state_meta.driver_status.as_ref())
                        .is_some_and(|d| d.working);
                working.then(|| begin_stop_rpc(ws, true, cx)).flatten()
            })
            .ok()
            .flatten();
        if let Some((cid, rx)) = extra {
            let out = rx.recv().await.ok();
            let Ok(Some(res)) = weak.update(cx, |ws, cx| {
                (!is_room_stale(ws, fence, cx)).then(|| apply_stop_reply(ws, &cid, out))
            }) else {
                return;
            };
            total = res;
        }
    }
    let _ = weak.update(cx, |ws, cx| {
        if is_room_stale(ws, fence, cx) {
            return;
        }
        let Some(active) = ws.group_chats.active_room.as_mut() else {
            return;
        };
        active.stopping = false;
        match total {
            Ok(_) => {
                active.notice = Some(strings::BOTS_CANONICAL_STOPPED.to_owned());
                read_after_change(ws, cx);
            }
            Err(msg) => {
                active.error = Some(msg);
            }
        }
        cx.notify();
    });
}
