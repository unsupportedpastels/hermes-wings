//! Replying to one message of a group chat, and the words not sent yet
//! (Desktop plugins/hermes-bots/{canonical-group-workspace,canonical-group-send}.ts).

use gpui::{
    Context, Div, Focusable, InteractiveElement, ParentElement, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, relative,
};
use serde_json::{Value, json};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::groups::CanonicalRoomMember;
use wings_protocol::groups::attachments::RoomAttachmentManifest;
use wings_protocol::groups_room::{CanonicalRoomEvent, parse_room_event_text, resolve_member_name};
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use super::super::room::send::binding_of;
use super::super::room::send_journal::{self as journal, HeldDraft, hold_draft};
use super::attachments::set_staged_attachments;
use super::{ViewCtx, fill_tpl, header_tooltip, row};
use crate::workspace::{WingsWorkspace as Ws, draft_store};

type WsCx<'a> = Context<'a, Ws>;

/// The message being answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RoomReply {
    pub(crate) member_id: Option<String>,
    pub(crate) name: String,
    pub(crate) quote: String,
    /// The conversation the answer goes into.
    pub(crate) thread: Option<String>,
}

fn draft_key(room_key: &str) -> String {
    format!("group:{room_key}")
}

fn reply_to_json(r: &RoomReply) -> Value {
    json!({ "member": r.member_id, "name": r.name, "quote": r.quote, "thread": r.thread })
}

fn reply_from_json(v: &Value) -> Option<RoomReply> {
    v.is_object().then(|| {
        let word = |key: &str| v[key].as_str().map(str::to_owned);
        RoomReply {
            member_id: word("member"),
            name: word("name").unwrap_or_default(),
            quote: word("quote").unwrap_or_default(),
            thread: word("thread"),
        }
    })
}

fn held_from_json(v: &Value) -> Option<HeldDraft> {
    if !v.is_object() {
        return None;
    }
    let text = v["text"].as_str().unwrap_or_default().to_owned();
    let attachments: Vec<RoomAttachmentManifest> =
        serde_json::from_value(v["attachments"].clone()).unwrap_or_default();
    let reply = reply_from_json(&v["reply"]);
    let held = HeldDraft {
        text,
        attachments,
        reply,
    };
    (!held.is_empty()).then_some(held)
}

/// Returns the portion of `now` typed beyond the `sent` message, leaving unrelated
/// words or extended identifiers (e.g. `firstly`) intact.
pub(in super::super) fn remainder_after_sent<'a>(sent: &str, now: &'a str) -> &'a str {
    let sent = sent.trim();
    let more = now.trim_start().strip_prefix(sent);
    match more.filter(|_| !sent.is_empty()) {
        Some(rest) if rest.trim().is_empty() => "",
        Some(more) if more.starts_with(char::is_whitespace) => more.trim_start(),
        _ => now,
    }
}

/// Remembers the open group's own draft and reply (the pending send itself lives
/// in `wings-group-sends.json`, never mixed into the draft store).
pub(in super::super) fn keep_draft(ws: &Ws, now: bool, cx: &mut WsCx<'_>) {
    let Some(room) = ws.group_chats.active_room.as_ref() else {
        return;
    };
    if !room.is_canonical || !room.journal_restored {
        return;
    }
    let (own_text, held) = if let Some(pending) = room.pending_send.as_ref() {
        let anchor = room
            .in_flight_send
            .as_ref()
            .map_or(pending.text.as_str(), |f| f.sent_text.as_str());
        let extra = remainder_after_sent(anchor, &room.draft);
        let tail = HeldDraft {
            text: if extra.trim().is_empty() {
                String::new()
            } else {
                extra.to_owned()
            },
            attachments: Vec::new(),
            reply: None,
        };
        (String::new(), hold_draft(room.held_draft.clone(), tail))
    } else {
        (room.draft.clone(), room.held_draft.clone())
    };
    let held = held.filter(|h| !h.is_empty());
    let empty = own_text.trim().is_empty() && room.reply.is_none() && held.is_none();
    let text = if empty {
        String::new()
    } else {
        let reply = room.reply.as_ref().map(reply_to_json);
        let held_json = held.as_ref().map(|h| {
            json!({
                "text": h.text,
                "attachments": h.attachments,
                "reply": h.reply.as_ref().map(reply_to_json),
            })
        });
        json!({ "text": own_text, "reply": reply, "held": held_json }).to_string()
    };
    draft_store::keep(ws, &draft_key(&room.room_key), &text, now, cx);
}

/// Restores the open group's durable pending send (if any) and unsent draft.
pub(in super::super) fn restore_draft(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let Some((room_key, rg, binding)) = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|r| r.is_canonical)
        .map(|r| (r.room_key.clone(), r.room_gen, binding_of(r)))
    else {
        return;
    };
    let kept = draft_store::kept(ws, &draft_key(&room_key), cx)
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let saved_text = kept
        .as_ref()
        .and_then(|k| k["text"].as_str())
        .unwrap_or_default()
        .to_owned();
    let saved_reply = kept.as_ref().and_then(|k| reply_from_json(&k["reply"]));
    let saved_held = kept.as_ref().and_then(|k| held_from_json(&k["held"]));
    let preset = ws.options.state_preset.clone();
    let journal_res = journal::read(preset.as_deref(), &binding, cx);
    let (show_text, show_attachments) = match journal_res {
        Err(err) => {
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.journal_restored = false;
                room.journal_error = Some(err);
            }
            return;
        }
        Ok(Some(entry)) if entry.handed_back => {
            let show = if saved_text.trim().is_empty() {
                entry.text.clone()
            } else {
                saved_text
            };
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.journal_restored = true;
                room.journal_error = None;
                room.editing_send = Some(entry.event_id.clone());
                room.draft_thread = entry.draft_thread();
                room.pending_send = None;
                room.restored_pending = false;
                room.draft.clone_from(&show);
                room.reply = saved_reply;
                room.held_draft = saved_held;
            }
            (show, entry.attachments)
        }
        Ok(Some(entry)) => {
            let mut held = saved_held;
            let rem = remainder_after_sent(&entry.text, &saved_text);
            if !rem.trim().is_empty() {
                held = hold_draft(
                    held,
                    HeldDraft {
                        text: rem.to_owned(),
                        attachments: Vec::new(),
                        reply: None,
                    },
                );
            }
            let matching_reply =
                saved_reply.filter(|r| r.thread.as_deref() == Some(entry.thread_id.as_str()));
            let show = entry.text.clone();
            let atts = entry.attachments.clone();
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.journal_restored = true;
                room.journal_error = None;
                room.pending_send = Some(entry.clone());
                room.restored_pending = true;
                room.editing_send = None;
                room.draft_thread = entry.draft_thread();
                room.draft.clone_from(&show);
                room.reply = matching_reply;
                room.held_draft = held;
            }
            (show, atts)
        }
        Ok(None) => {
            let (show, atts, reply, held) = if saved_text.trim().is_empty()
                && saved_reply.is_none()
                && let Some(h) = saved_held
            {
                (h.text, h.attachments, h.reply, None)
            } else {
                (saved_text, Vec::new(), saved_reply, saved_held)
            };
            if let Some(room) = ws.group_chats.active_room.as_mut() {
                room.journal_restored = true;
                room.journal_error = None;
                room.pending_send = None;
                room.restored_pending = false;
                room.editing_send = None;
                room.draft_thread = None;
                room.draft.clone_from(&show);
                room.reply = reply;
                room.held_draft = held;
            }
            (show, atts)
        }
    };
    set_staged_attachments(ws, rg, show_attachments, cx);
    if let Some(input) = ws.group_chats.room_composer.clone() {
        input.update(cx, |i, cx| {
            let end = show_text.len();
            i.set_text(show_text, cx);
            i.set_cursor_offset(end, cx);
        });
    }
}

/// Answers a message: its conversation, addressed to the member who wrote it.
fn begin_reply(ws: &mut Ws, reply: RoomReply, window: &mut Window, cx: &mut WsCx<'_>) {
    let Some(room) = ws
        .group_chats
        .active_room
        .as_mut()
        .filter(|r| r.journal_restored && !r.sending && r.pending_send.is_none())
    else {
        return;
    };
    let members = room.room.as_ref().map_or(&[][..], |r| &r.members);
    let author = reply.member_id.as_deref();
    let author = members
        .iter()
        .find(|m| Some(m.member_id.as_str()) == author);
    let tag = author.map(|m| format!("@{}", m.handle));
    if let Some(tag) = tag.filter(|tag| !room.draft.trim_start().starts_with(tag.as_str())) {
        room.draft = format!("{tag} {}", room.draft);
    }
    room.reply = Some(reply);
    let text = room.draft.clone();
    if let Some(input) = ws.group_chats.room_composer.clone() {
        input.update(cx, |i, cx| {
            let end = text.len();
            i.set_text(text, cx);
            i.set_cursor_offset(end, cx);
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
    }
    super::refresh_open_mentions(ws, cx);
    keep_draft(ws, false, cx);
    cx.notify();
}

fn cancel_reply(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let Some(room) = ws
        .group_chats
        .active_room
        .as_mut()
        .filter(|r| r.journal_restored && !r.sending && r.pending_send.is_none())
    else {
        return;
    };
    room.draft_thread = None;
    if room.reply.take().is_some() {
        keep_draft(ws, false, cx);
        cx.notify();
    }
}

fn first_line(text: &str) -> &str {
    let mut lines = text.lines().map(str::trim);
    lines.find(|l| !l.is_empty()).unwrap_or("")
}

/// Static GPUI hover group shared by group-chat message rows (GPUI `GroupHitboxes::pop` keeps keys).
pub(super) fn hover_group(_seq: u64) -> SharedString {
    SharedString::new_static("group-room-message")
}

/// Reply, shown while the pointer is on the message or the button has the keyboard.
pub(super) fn reply_button(
    event: &CanonicalRoomEvent,
    author: &str,
    member: Option<&CanonicalRoomMember>,
    vc: &ViewCtx<'_>,
    cx: &WsCx<'_>,
) -> Option<Stateful<Div>> {
    let text = parse_room_event_text(event);
    let thread = event.payload.get("thread_id").and_then(|t| t.as_str());
    if text.is_empty() || !vc.active.is_canonical || (member.is_none() && thread.is_none()) {
        return None;
    }
    let (theme, seq) = (*vc.theme, event.seq);
    let label = fill_tpl(strings::BOTS_CANONICAL_REPLY_TO, &[("name", author)]);
    let label = SharedString::from(label);
    let reply = RoomReply {
        member_id: member.map(|m| m.member_id.clone()),
        name: member.map_or(author, resolve_member_name).to_owned(),
        quote: first_line(&text).chars().take(200).collect(),
        thread: thread.map(str::to_owned),
    };
    let weak = cx.entity().downgrade();
    let tip = label.clone();
    Some(
        icon_button(
            ("group-room-reply", seq),
            Icon::CornerUpLeft,
            12.0,
            24.0,
            &theme,
        )
        .debug_selector(move || format!("group-room-reply-{seq}"))
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .opacity(0.0)
        .group_hover(hover_group(seq), |s| s.opacity(1.0))
        .focus_visible(move |s| s.opacity(1.0).border_1().border_color(theme.focus_ring()))
        .timed_tooltip(TipKind::Default, move |_, cx| {
            header_tooltip(tip.clone(), theme, cx)
        })
        .on_click(move |_, window, cx| {
            let _ = weak.update(cx, |ws, cx| begin_reply(ws, reply.clone(), window, cx));
        }),
    )
}

/// `Replying to Ada` and the start of what she said, above the message box.
pub(super) fn reply_chip(vc: &ViewCtx<'_>, cx: &WsCx<'_>) -> Option<Div> {
    let (reply, theme) = (vc.active.reply.as_ref()?, vc.theme);
    let label = fill_tpl(
        strings::BOTS_CANONICAL_REPLYING_TO,
        &[("name", &reply.name)],
    );
    let weak = cx.entity().downgrade();
    Some(
        row()
            .debug_selector(|| "group-room-reply-chip".to_owned())
            .min_w_0()
            .gap(px(6.0))
            .pl(px(7.0))
            .pr(px(3.0))
            .py(px(3.0))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .border_1()
            .border_color(theme.border_hairline())
            .bg(theme.color(colors::PORTAL_RAW_INK_5))
            .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
            .line_height(relative(1.4))
            .child(icon(Icon::CornerUpLeft, 12.0, theme.text_tertiary()))
            .child(
                div()
                    .flex_none()
                    .font_weight(Theme::weight_medium())
                    .text_color(theme.text_primary())
                    .child(SharedString::from(label)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_tertiary())
                    .child(SharedString::from(reply.quote.clone())),
            )
            .child(
                icon_button("group-room-reply-cancel", Icon::Close, 12.0, 20.0, theme)
                    .debug_selector(|| "group-room-reply-cancel".to_owned())
                    .role(Role::Button)
                    .aria_label(strings::BOTS_CANONICAL_CANCEL_REPLY)
                    .tab_index(0)
                    .on_click(move |_, _, cx| _ = weak.update(cx, cancel_reply)),
            ),
    )
}

#[cfg(test)]
mod group_tests {
    use super::hover_group;
    use std::collections::HashSet;

    #[test]
    fn group_room_reply_hover_group_stays_static_across_seqs() {
        let groups: HashSet<_> = (1..=40).map(hover_group).collect();
        assert_eq!(groups.len(), 1, "group chat hover group must stay static");
    }
}
