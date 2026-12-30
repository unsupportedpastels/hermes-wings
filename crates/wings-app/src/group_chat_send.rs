//! Idempotent canonical group chat send and stop state machine
//! (Hermes Desktop `plugins/hermes-bots/canonical-group-workspace.tsx:547-726`).
//!
//! Unlike Hermes Desktop, the composer remains usable while a send is in flight:
//! typing meanwhile never clears or mutates `pending_send`, and any new words
//! stay separate from the in-flight intent (or move into `held_draft` until an
//! unconfirmed send is settled).

use async_channel::Sender;
use gpui::Context;
use serde_json::Value;
use wings_i18n::generated::strings;
use wings_protocol::core::send_gate::SEND_STOPPED_ERROR;
use wings_protocol::groups::attachments::build_room_send_params_with_attachments;
use wings_protocol::groups_room::{merge_room_events, parse_room_send_result};

use super::super::room_view::attachments::{set_staged_attachments, staged_attachments};
use super::super::room_view::{
    keep_draft, refresh_mentions, remainder_after_sent, restore_draft,
    send_room_message_with_attachments,
};
use super::super::rpc::send_gate::{ask_text, dispatch_send};
use super::feed::read_after_change;
use super::send_journal::{
    self as journal, HeldDraft, PreparedSend, RoomBinding, SendPayload, hold_draft,
};
use super::{ActiveGroupRoom, RoomFence, can_dispatch_live, is_room_stale, room_fence};
use crate::workspace::WingsWorkspace as Ws;

#[path = "group_chat_stop.rs"]
mod stop;

pub(in super::super) use stop::stop_room;
#[cfg(test)]
pub(in super::super) use stop::stop_room_unguarded;

type WsCx<'a> = Context<'a, Ws>;
type RpcOut = Option<Result<Value, String>>;
type SendOut = Option<Result<Value, (String, bool)>>;

/// Tracks a currently running send so `Stop` and composer edits stay isolated from it.
pub(crate) struct InFlightSend {
    pub(crate) sent_text: String,
    pub(crate) dispatched: bool,
    pub(crate) stopped: bool,
    waiters: Vec<Sender<bool>>,
}

impl InFlightSend {
    fn add_waiter(&mut self, tx: Sender<bool>) {
        self.waiters.push(tx);
    }

    fn notify(self, may_have_posted: bool) {
        for tx in self.waiters {
            let _ = tx.try_send(may_have_posted);
        }
    }
}

pub(in super::super) fn binding_of(room: &ActiveGroupRoom) -> RoomBinding {
    RoomBinding::new(&room.connection_id, &room.profile, &room.room_id)
}

fn preset_of(ws: &Ws) -> Option<String> {
    ws.options.state_preset.clone()
}

fn current_box_text(ws: &Ws, cx: &WsCx<'_>) -> String {
    ws.group_chats
        .room_composer
        .as_ref()
        .map(|c| c.read(cx).text().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| ws.group_chats.active_room.as_ref().map(|r| r.draft.clone()))
        .unwrap_or_default()
}

pub(super) fn exact_box_text(ws: &Ws, cx: &WsCx<'_>) -> String {
    // A receipt may arrive during the next edit. Never move a transient
    // candidate into held text or the draft store.
    ws.group_chats
        .room_composer
        .as_ref()
        .filter(|c| c.read(cx).marked_range().is_none())
        .map(|c| c.read(cx).text().to_owned())
        .unwrap_or_else(|| {
            ws.group_chats
                .active_room
                .as_ref()
                .map_or_default(|r| r.draft.clone())
        })
}

pub(super) fn set_box_text(ws: &mut Ws, text: &str, caret: Option<usize>, cx: &mut WsCx<'_>) {
    if let Some(room) = ws.group_chats.active_room.as_mut() {
        text.clone_into(&mut room.draft);
    }
    if let Some(input) = ws.group_chats.room_composer.clone() {
        let same = input.read(cx).text() == text;
        if !same {
            input.update(cx, |i, cx| {
                i.set_text(text, cx);
                let pos = caret.unwrap_or(text.len()).min(text.len());
                i.set_cursor_offset(pos, cx);
            });
        }
    }
}

fn stash_extra(ws: &mut Ws, sent_text: &str, now: &str) {
    let extra = remainder_after_sent(sent_text, now);
    if extra.trim().is_empty() {
        return;
    }
    if let Some(room) = ws.group_chats.active_room.as_mut() {
        let next = HeldDraft {
            text: extra.to_owned(),
            attachments: Vec::new(),
            reply: None,
        };
        room.held_draft = hold_draft(room.held_draft.take(), next);
    }
}

fn restore_intent_into_box(ws: &mut Ws, exact: &PreparedSend, cx: &mut WsCx<'_>) {
    let rg = ws.group_chats.active_room.as_ref().map(|r| r.room_gen);
    set_box_text(ws, &exact.text, None, cx);
    super::super::room_view::refresh_open_mentions(ws, cx);
    if let Some(rg) = rg {
        set_staged_attachments(ws, rg, exact.attachments.clone(), cx);
    }
}

fn release_composer(ws: &mut Ws, sent_text: &str, now: &str, cx: &mut WsCx<'_>) {
    let extra = remainder_after_sent(sent_text, now).to_owned();
    let old_caret = ws
        .group_chats
        .room_composer
        .as_ref()
        .map(|i| i.read(cx).cursor_offset())
        .unwrap_or(now.len());
    let (rg, merged, had_held) = {
        let Some(room) = ws.group_chats.active_room.as_mut() else {
            return;
        };
        let held = room.held_draft.take();
        let held_words = std::mem::take(&mut room.held_dictation);
        let had_held =
            held.as_ref().is_some_and(|h| !h.is_empty()) || !held_words.trim().is_empty();
        let tail = HeldDraft {
            text: if extra.trim().is_empty() {
                String::new()
            } else {
                extra.clone()
            },
            attachments: Vec::new(),
            reply: None,
        };
        let mut merged = hold_draft(held, tail).unwrap_or_default();
        if !held_words.trim().is_empty() {
            merged.text = crate::voice_ctrl::append_transcript(&merged.text, &held_words);
        }
        room.pending_send = None;
        room.restored_pending = false;
        room.draft_thread = None;
        room.reply = merged.reply.clone();
        (room.room_gen, merged, had_held)
    };
    let caret = if !had_held && now.len() >= extra.len() && merged.text == extra {
        Some(old_caret.saturating_sub(now.len() - extra.len()))
    } else {
        None
    };
    set_box_text(ws, &merged.text, caret, cx);
    super::super::room_view::refresh_open_mentions(ws, cx);
    set_staged_attachments(ws, rg, merged.attachments, cx);
    keep_draft(ws, true, cx);
}

fn stash_held_dictation_on_unsent(ws: &mut Ws) {
    if let Some(room) = ws.group_chats.active_room.as_mut() {
        let words = std::mem::take(&mut room.held_dictation);
        if !words.trim().is_empty() {
            match room.held_draft.as_mut() {
                Some(held) => {
                    held.text = crate::voice_ctrl::append_transcript(&held.text, &words);
                }
                None => {
                    room.held_draft = Some(HeldDraft {
                        text: words,
                        attachments: Vec::new(),
                        reply: None,
                    });
                }
            }
        }
    }
    crate::voice_ctrl::cancel_if_disconnected(ws);
}

fn finished_elsewhere(ws: &mut Ws, sent_text: &str, cx: &mut WsCx<'_>) {
    let now = exact_box_text(ws, cx);
    release_composer(ws, sent_text, &now, cx);
    if let Some(room) = ws.group_chats.active_room.as_mut() {
        room.sending = false;
        room.send_hint = Some(strings::BOTS_CANONICAL_SEND_SETTLED_ELSEWHERE.to_owned());
    }
    cx.notify();
}

struct UnsentNotice {
    hint: &'static str,
    error: Option<String>,
}

fn settle_unsent(
    ws: &mut Ws,
    exact: &PreparedSend,
    sent_text: &str,
    left: Option<u64>,
    notice: UnsentNotice,
    cx: &mut WsCx<'_>,
) {
    let Some(left) = left else {
        finished_elsewhere(ws, sent_text, cx);
        return;
    };
    let now = exact_box_text(ws, cx);
    stash_extra(ws, sent_text, &now);
    if left == 0 {
        if let Some(room) = ws.group_chats.active_room.as_mut() {
            room.editing_send = Some(exact.event_id.clone());
            room.draft_thread = exact.draft_thread();
            if room.reply.as_ref().and_then(|r| r.thread.as_deref())
                != Some(exact.thread_id.as_str())
            {
                room.reply = None;
            }
            room.pending_send = None;
            room.restored_pending = false;
            room.send_hint = Some(notice.hint.to_owned());
            room.error = notice.error;
        }
    } else if let Some(room) = ws.group_chats.active_room.as_mut() {
        let mut kept = exact.clone();
        kept.attempts = left;
        room.pending_send = Some(kept);
        room.restored_pending = false;
        room.send_hint = Some(strings::BOTS_CANONICAL_SEND_MAYBE.to_owned());
        room.error = notice.error;
    }
    restore_intent_into_box(ws, exact, cx);
    stash_held_dictation_on_unsent(ws);
    keep_draft(ws, true, cx);
    cx.notify();
}

/// Retries loading a failed group send journal for the active room.
pub(in super::super) fn reload_journal(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let preset = preset_of(ws);
    journal::reload(preset.as_deref(), cx);
    if let Some(room) = ws.group_chats.active_room.as_mut() {
        room.journal_error = None;
    }
    restore_draft(ws, cx);
    cx.notify();
}

/// Sends or retries the active room's message using an idempotent journaled `event_id`.
pub(in super::super) fn send_room_message(ws: &mut Ws, cx: &mut WsCx<'_>) -> bool {
    can_dispatch_live(ws) && send_room_message_unguarded(ws, cx)
}

pub(in super::super) fn send_room_message_unguarded(ws: &mut Ws, cx: &mut WsCx<'_>) -> bool {
    // Send and retry read the visible box and journal it, not just the committed draft.
    if ws.group_chats.room_composing(cx) {
        return false;
    }
    let Some((rg, binding, delivered, existing_pending, replacing)) =
        ws.group_chats.active_room.as_mut().and_then(|r| {
            if !r.is_canonical || !r.journal_restored || r.sending || r.stopping {
                return None;
            }
            if r.state_meta.loaded && r.state_meta.driver_status.is_none() {
                r.error = Some(strings::BOTS_CANONICAL_DRIVER_UNAVAILABLE.to_owned());
                return None;
            }
            Some((
                r.room_gen,
                binding_of(r),
                r.delivered_send.clone(),
                r.pending_send.clone(),
                r.editing_send.clone(),
            ))
        })
    else {
        cx.notify();
        return false;
    };
    let (uploading, staged) = staged_attachments(ws, rg, cx);
    if uploading {
        return false;
    }
    let preset = preset_of(ws);
    if let Some(eid) = delivered {
        if let Err(err) = journal::retire(preset.as_deref(), &binding, &eid, cx) {
            if let Some(r) = ws.group_chats.active_room.as_mut() {
                r.error = Some(err);
            }
            cx.notify();
            return false;
        }
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            r.delivered_send = None;
        }
    }
    let raw_text = current_box_text(ws, cx);
    let (reply, draft_thread) = ws
        .group_chats
        .active_room
        .as_ref()
        .map_or((None, None), |r| (r.reply.clone(), r.draft_thread.clone()));
    let (exact, from_pending) = if let Some(pending) = existing_pending {
        stash_extra(ws, &pending.text, &raw_text);
        (pending, true)
    } else {
        if raw_text.trim().is_empty() && staged.is_empty() {
            return false;
        }
        let thread = reply
            .as_ref()
            .and_then(|r| r.thread.clone())
            .or(draft_thread);
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            r.editing_send = None;
        }
        let payload = SendPayload {
            text: &raw_text,
            attachments: &staged,
            thread: thread.as_deref(),
        };
        let res = match replacing.as_deref() {
            Some(eid) => journal::replace(preset.as_deref(), &binding, eid, payload, cx),
            None => journal::prepare(preset.as_deref(), &binding, payload, cx).map(Some),
        };
        match res {
            Ok(Some(entry)) => (entry, false),
            Ok(None) => {
                if let Some(r) = ws.group_chats.active_room.as_mut() {
                    r.send_hint = Some(strings::BOTS_CANONICAL_SEND_SETTLED_ELSEWHERE.to_owned());
                }
                cx.notify();
                return false;
            }
            Err(err) => {
                if let Some(r) = ws.group_chats.active_room.as_mut() {
                    r.editing_send = replacing;
                    r.error = Some(err);
                }
                cx.notify();
                return false;
            }
        }
    };
    let reply_thread = reply.as_ref().and_then(|r| r.thread.as_deref());
    if !from_pending
        && !exact.same_payload(&raw_text, &staged, reply_thread)
        && let Some(r) = ws.group_chats.active_room.as_mut()
    {
        let own = HeldDraft {
            text: raw_text,
            attachments: staged,
            reply,
        };
        r.held_draft = hold_draft(r.held_draft.take(), own);
        r.reply = None;
    }
    let Some(token) = ws
        .group_chats
        .active_room
        .as_mut()
        .and_then(|r| r.send_flight.try_begin())
    else {
        return false;
    };
    if let Some(r) = ws.group_chats.active_room.as_mut() {
        r.pending_send = Some(exact.clone());
        r.restored_pending = false;
        r.draft_thread = exact.draft_thread();
        r.sending = true;
        r.error = None;
        r.notice = None;
        r.send_hint = None;
        r.stop_intent = None;
        r.in_flight_send = Some(InFlightSend {
            sent_text: exact.text.clone(),
            dispatched: false,
            stopped: false,
            waiters: Vec::new(),
        });
    }
    restore_intent_into_box(ws, &exact, cx);
    keep_draft(ws, true, cx);
    let fence = room_fence(ws, rg, token, cx);
    let trimmed = exact.text.trim().to_owned();
    let Some(answer) = ask_text(cx, &trimmed) else {
        let ok = dispatch_prepared(ws, fence, &binding, exact, None, cx);
        cx.notify();
        return ok;
    };
    cx.spawn(async move |weak, cx| {
        let passed = answer.recv().await.ok().flatten();
        let _ = weak.update(cx, |ws, cx| {
            finish_middleware(ws, fence, &binding, exact, passed, cx);
        });
    })
    .detach();
    cx.notify();
    true
}

fn finish_middleware(
    ws: &mut Ws,
    fence: RoomFence,
    binding: &RoomBinding,
    exact: PreparedSend,
    passed: Option<String>,
    cx: &mut WsCx<'_>,
) {
    if is_room_stale(ws, fence, cx) {
        return;
    }
    let valid = ws
        .group_chats
        .active_room
        .as_ref()
        .is_some_and(|r| r.send_flight.is_token(fence.token));
    if !valid {
        return;
    }
    let stopped = ws
        .group_chats
        .active_room
        .as_ref()
        .and_then(|r| r.in_flight_send.as_ref())
        .is_some_and(|f| f.stopped);
    if stopped {
        fail_before_wire(
            ws,
            (fence, false),
            (binding, &exact),
            UnsentNotice {
                hint: strings::BOTS_CANONICAL_SEND_STOPPED,
                error: None,
            },
            cx,
        );
        return;
    }
    let passed = passed.filter(|t| !t.trim().is_empty() || !exact.attachments.is_empty());
    let Some(text) = passed else {
        fail_before_wire(
            ws,
            (fence, false),
            (binding, &exact),
            UnsentNotice {
                hint: strings::BOTS_CANONICAL_SEND_STOPPED,
                error: Some(SEND_STOPPED_ERROR.to_owned()),
            },
            cx,
        );
        return;
    };
    let override_text = (exact.attempts == 0 && text.trim() != exact.text.trim()).then_some(text);
    let _ = dispatch_prepared(ws, fence, binding, exact, override_text.as_deref(), cx);
    cx.notify();
}

fn dispatch_prepared(
    ws: &mut Ws,
    fence: RoomFence,
    binding: &RoomBinding,
    exact: PreparedSend,
    override_text: Option<&str>,
    cx: &mut WsCx<'_>,
) -> bool {
    let preset = preset_of(ws);
    let updated = match journal::attempt(
        preset.as_deref(),
        binding,
        &exact.event_id,
        override_text,
        cx,
    ) {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            let (flight, sent_text) = end_flight(ws, fence.token, &exact.text);
            if let Some(f) = flight {
                finished_elsewhere(ws, &sent_text, cx);
                f.notify(false);
            }
            return false;
        }
        Err(err) => {
            let (flight, sent_text) = end_flight(ws, fence.token, &exact.text);
            if let Some(f) = flight {
                let left = Some(exact.attempts);
                settle_unsent(
                    ws,
                    &exact,
                    &sent_text,
                    left,
                    UnsentNotice {
                        hint: strings::BOTS_CANONICAL_SEND_STOPPED,
                        error: Some(err),
                    },
                    cx,
                );
                f.notify(false);
            }
            return false;
        }
    };
    if let Some(r) = ws.group_chats.active_room.as_mut() {
        r.pending_send = Some(updated.clone());
        if let Some(f) = r.in_flight_send.as_mut() {
            f.dispatched = true;
        }
    }
    let params = build_room_send_params_with_attachments(
        &binding.profile,
        &binding.room_id,
        &updated.event_id,
        &updated.text,
        Some(&updated.thread_id),
        &updated.attachments,
    );
    let rx = match dispatch_send(ws, &binding.profile, params, cx) {
        Ok(rx) => rx,
        Err(why) => {
            fail_before_wire(
                ws,
                (fence, true),
                (binding, &updated),
                UnsentNotice {
                    hint: strings::BOTS_CANONICAL_SEND_REFUSED,
                    error: Some(why.to_owned()),
                },
                cx,
            );
            return false;
        }
    };
    let binding = binding.clone();
    cx.spawn(async move |weak, cx| {
        let out = rx.recv().await.ok();
        let _ = weak.update(cx, |ws, cx| {
            finish_send(ws, fence, &binding, &updated, out, cx)
        });
    })
    .detach();
    true
}

fn end_flight(ws: &mut Ws, token: u64, fallback_text: &str) -> (Option<InFlightSend>, String) {
    let Some(r) = ws.group_chats.active_room.as_mut() else {
        return (None, fallback_text.to_owned());
    };
    if !r.send_flight.finish(token) {
        return (None, fallback_text.to_owned());
    }
    r.sending = false;
    let flight = r.in_flight_send.take();
    let sent = flight
        .as_ref()
        .map_or_else(|| fallback_text.to_owned(), |f| f.sent_text.clone());
    (flight, sent)
}

fn fail_before_wire(
    ws: &mut Ws,
    (fence, attempted): (RoomFence, bool),
    (binding, exact): (&RoomBinding, &PreparedSend),
    notice: UnsentNotice,
    cx: &mut WsCx<'_>,
) {
    let (flight, sent_text) = end_flight(ws, fence.token, &exact.text);
    let Some(flight) = flight else {
        return;
    };
    let preset = preset_of(ws);
    let release = if attempted {
        journal::withdraw(preset.as_deref(), binding, &exact.event_id, cx)
    } else {
        journal::hand_back_if_unattempted(preset.as_deref(), binding, &exact.event_id, cx)
    };
    let left = match release {
        Ok(left) => left,
        Err(_) => Some(exact.attempts.max(1)),
    };
    settle_unsent(ws, exact, &sent_text, left, notice, cx);
    flight.notify(false);
}

fn finish_send(
    ws: &mut Ws,
    fence: RoomFence,
    binding: &RoomBinding,
    exact: &PreparedSend,
    outcome: SendOut,
    cx: &mut WsCx<'_>,
) {
    let preset = preset_of(ws);
    let parsed_ok = match &outcome {
        Some(Ok(val)) => parse_room_send_result(val)
            .ok()
            .filter(|r| r.confirms(&exact.event_id)),
        _ => None,
    };
    let unadmitted = matches!(&outcome, Some(Err((_, true))));
    if is_room_stale(ws, fence, cx) {
        if parsed_ok.is_some() {
            let _ = journal::retire(preset.as_deref(), binding, &exact.event_id, cx);
            let reopened_same = ws.group_chats.active_room.as_ref().is_some_and(|r| {
                !r.sending
                    && binding_of(r) == *binding
                    && r.pending_send
                        .as_ref()
                        .is_some_and(|p| p.event_id == exact.event_id)
            });
            if reopened_same {
                finished_elsewhere(ws, &exact.text, cx);
            }
        } else if unadmitted {
            let _ = journal::withdraw(preset.as_deref(), binding, &exact.event_id, cx);
        }
        return;
    }
    let (flight, sent_text) = end_flight(ws, fence.token, &exact.text);
    let Some(flight) = flight else {
        return;
    };
    if let Some(res) = parsed_ok {
        let retired = journal::retire(preset.as_deref(), binding, &exact.event_id, cx).is_ok();
        if let Some(active) = ws.group_chats.active_room.as_mut() {
            if !retired {
                active.delivered_send = Some(exact.event_id.clone());
            }
            active.error = None;
            active.send_hint = None;
            if let Some(ev) = res.event {
                let _ = merge_room_events(&mut active.events, vec![ev]);
            }
        }
        let now = exact_box_text(ws, cx);
        release_composer(ws, &sent_text, &now, cx);
        read_after_change(ws, cx);
        cx.notify();
        flight.notify(true);
        return;
    }
    if unadmitted {
        let left = match journal::withdraw(preset.as_deref(), binding, &exact.event_id, cx) {
            Ok(left) => left,
            Err(_) => Some(exact.attempts.max(1)),
        };
        settle_unsent(
            ws,
            exact,
            &sent_text,
            left,
            UnsentNotice {
                hint: strings::BOTS_CANONICAL_SEND_REFUSED,
                error: None,
            },
            cx,
        );
        flight.notify(false);
        return;
    }
    let now = exact_box_text(ws, cx);
    stash_extra(ws, &sent_text, &now);
    let err = match outcome {
        Some(Ok(_)) => Some(strings::BOTS_CANONICAL_UNCONFIRMED_SEND.to_owned()),
        Some(Err((msg, _))) => {
            use wings_protocol::core::plain_reason::{Asked, apply};
            Some(apply(Asked::Change, &msg))
        }
        None => None,
    };
    if let Some(active) = ws.group_chats.active_room.as_mut() {
        active.pending_send = Some(exact.clone());
        active.restored_pending = false;
        active.send_hint = Some(strings::BOTS_CANONICAL_SEND_MAYBE.to_owned());
        active.error = err;
    }
    restore_intent_into_box(ws, exact, cx);
    stash_held_dictation_on_unsent(ws);
    keep_draft(ws, true, cx);
    cx.notify();
    flight.notify(true);
}

/// Applies a settled room dictation transcript to the active canonical room's draft, or holds
/// it inline while a send is in flight without queuing a second send (matching Desktop
/// `room-composer-claim.ts:121-131`).
/// Returns `false` when there is neither dictated text nor an existing draft to send.
pub(crate) fn deliver_dictation(
    ws: &mut Ws,
    text: &str,
    send_now: bool,
    cx: &mut WsCx<'_>,
) -> bool {
    let trimmed = text.trim();
    if !send_now && trimmed.is_empty() {
        return false;
    }
    let Some((sending, locked, rg)) = ws.group_chats.active_room.as_ref().map(|r| {
        (
            r.sending,
            !r.is_canonical || !r.journal_restored || r.stopping || r.pending_send.is_some(),
            r.room_gen,
        )
    }) else {
        return true;
    };
    if sending {
        if trimmed.is_empty() {
            return false;
        }
        if let Some(r) = ws.group_chats.active_room.as_mut() {
            r.held_dictation = crate::voice_ctrl::append_transcript(&r.held_dictation, trimmed);
        }
        cx.notify();
        return true;
    }
    if locked {
        return true;
    }
    let cur = exact_box_text(ws, cx);
    let next = if trimmed.is_empty() {
        cur
    } else {
        crate::voice_ctrl::append_transcript(&cur, trimmed)
    };
    if !trimmed.is_empty() {
        set_box_text(ws, &next, None, cx);
        keep_draft(ws, true, cx);
        refresh_mentions(ws, cx);
    }
    if send_now {
        let has_files = !staged_attachments(ws, rg, cx).1.is_empty();
        if next.trim().is_empty() && !has_files {
            return false;
        }
        let _ = send_room_message_with_attachments(ws, cx);
    }
    cx.notify();
    true
}
