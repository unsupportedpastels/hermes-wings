//! `@` in a group's message box: its members, in the list the normal message box uses
//! (`GroupMentionInput`, Desktop plugins/hermes-bots/group-chat-parts.tsx:195).

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Context, Div, InteractiveElement, KeyDownEvent, MouseButton, ParentElement, Styled, Window, div,
};
use wings_composer::model::ComposerAction;
use wings_composer::view::completion_popover::{
    CompletionItem, CompletionKind, completion_key_handler, detect_trigger,
    render_completion_popover,
};
use wings_i18n::generated::strings;
use wings_protocol::groups::CanonicalRoomMember;
use wings_protocol::groups_room::resolve_member_name;

use super::super::room::{ActiveGroupRoom, is_room_stale};
use super::{ViewCtx, keep_draft};
use crate::workspace::WingsWorkspace as Ws;

type WsCx<'a> = Context<'a, Ws>;
type OnAction = Rc<dyn Fn(ComposerAction, &mut Window, &mut gpui::App)>;

fn option(handle: &str, about: &str) -> CompletionItem {
    CompletionItem {
        trigger: '@',
        insert: format!("@{handle}"),
        label: format!("@{handle}"),
        description: Some(about.to_owned()),
        kind: CompletionKind::Agent,
    }
}

/// Who `@query` can mean: everyone, then each member by handle or name.
pub(super) fn options(members: &[CanonicalRoomMember], query: &str) -> Vec<CompletionItem> {
    let query = query.to_lowercase();
    let everyone = ["everyone", "all"].into_iter();
    let everyone = everyone
        .filter(|h| h.starts_with(&query))
        .map(|h| option(h, strings::BOTS_GROUP_EVERYONE_META));
    let named = members.iter().filter(|m| !m.handle.trim().is_empty());
    let named = named.filter(|m| {
        let name = resolve_member_name(m).to_lowercase();
        m.handle.to_lowercase().starts_with(&query) || name.starts_with(&query)
    });
    everyone
        .chain(named.map(|m| option(&m.handle, resolve_member_name(m))))
        .collect()
}

/// Follows the message box: opens, narrows or closes the list for the word at the caret.
pub(in super::super) fn refresh(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let Some(input) = ws.group_chats.room_composer.as_ref() else {
        return;
    };
    let caret = input.read(cx).cursor_offset();
    let Some(room) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    if !room.sending && (room.pending_send.is_some() || !room.journal_restored) {
        room.mentions.dismiss_completions();
        return;
    }
    let word = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let found = detect_trigger(&room.draft, caret)
        .filter(|t| t.trigger == '@' && t.query.chars().all(word))
        .map(|t| {
            let members = room.room.as_ref().map_or(&[][..], |r| &r.members);
            options(members, t.query)
        })
        .unwrap_or_default();
    let list = &mut room.mentions;
    if found.is_empty() {
        list.dismiss_completions();
        return;
    }
    room.mention_gen = room.mention_gen.wrapping_add(1);
    list.text.clone_from(&room.draft);
    list.completion_items.clone_from(&found);
    list.completion_open = true;
    list.completion_selected = 0;
    list.completion_cursor = caret;
}

/// A receipt or Reply can replace the prefix without a typing event. Keep an
/// open pick on the same handle, but never restore its old copy of the draft.
pub(in super::super) fn refresh_open(ws: &mut Ws, cx: &mut WsCx<'_>) {
    let Some(room) = ws
        .group_chats
        .active_room
        .as_ref()
        .filter(|r| r.mentions.completion_open)
    else {
        return;
    };
    let list = &room.mentions;
    let selected = list
        .completion_items
        .get(list.completion_selected)
        .map(|i| i.insert.clone());
    refresh(ws, cx);
    if let Some(room) = ws.group_chats.active_room.as_mut()
        && let Some(idx) = room
            .mentions
            .completion_items
            .iter()
            .position(|i| Some(&i.insert) == selected.as_ref())
    {
        room.mentions.completion_selected = idx;
    }
}

fn act(ws: &mut Ws, action: ComposerAction, cx: &mut WsCx<'_>) {
    if ws.group_chats.room_composing(cx) {
        return;
    }
    let Some(room) = ws.group_chats.active_room.as_mut() else {
        return;
    };
    if !room.sending && (room.pending_send.is_some() || !room.journal_restored) {
        room.mentions.dismiss_completions();
        return;
    }
    let list = &mut room.mentions;
    match action {
        ComposerAction::MoveCompletion(by) => {
            let n = list.completion_items.len() as isize;
            if n > 0 {
                let next = (list.completion_selected as isize + by).rem_euclid(n);
                list.completion_selected = next as usize;
            }
        }
        ComposerAction::AcceptCompletion(at) => {
            let Some(caret) = list.accept_completion_at(at, list.completion_cursor) else {
                return;
            };
            let text = list.text.clone();
            room.draft.clone_from(&text);
            if let Some(input) = ws.group_chats.room_composer.clone() {
                input.update(cx, |i, cx| {
                    i.set_text(text, cx);
                    i.set_cursor_offset(caret, cx);
                });
            }
            keep_draft(ws, false, cx);
        }
        ComposerAction::DismissCompletion => _ = list.dismiss_completions(),
        _ => return,
    }
    cx.notify();
}

fn handler(room: &ActiveGroupRoom, cx: &WsCx<'_>) -> OnAction {
    let weak = cx.entity().downgrade();
    let (owner, list_gen) = (room.input_owner, room.mention_gen);
    Rc::new(move |action, _, cx| {
        let _ = weak.update(cx, |ws, cx| {
            if !is_room_stale(ws, owner, cx)
                && ws
                    .group_chats
                    .active_room
                    .as_ref()
                    .is_some_and(|r| r.mention_gen == list_gen)
            {
                act(ws, action, cx);
            }
        });
    })
}

/// The list, above the message box.
pub(super) fn list(vc: &ViewCtx<'_>, window: &mut Window, cx: &WsCx<'_>) -> Option<Div> {
    let room = vc.active;
    if !room.mentions.completion_open {
        return None;
    }
    let input = room.composer.clone()?;
    // The shared popover reports only the click. Remember whether its press
    // belonged to the IME, even if a commit redraws the same row before release.
    let key = ("room-mention-press", room.room_gen).into();
    let blocked = window.with_global_id(key, |id, w| {
        w.with_element_state::<Rc<Cell<bool>>, _>(id, |old, _| {
            let state = old.unwrap_or_default();
            (state.clone(), state)
        })
    });
    let press = blocked.clone();
    let pick = handler(room, cx);
    let click: OnAction = Rc::new(move |action, w, cx| {
        if !blocked.get() {
            pick(action, w, cx);
        }
    });
    let menu = render_completion_popover(&room.mentions, vc.theme, &click)?;
    // The deferred rows sit outside this zero-size anchor. Observe the press
    // without consuming it or changing focus anywhere else in the window.
    Some(
        div()
            .size_0()
            .on_mouse_down_out(move |ev, _, cx| {
                if ev.button == MouseButton::Left {
                    press.set(input.read(cx).marked_range().is_some());
                }
            })
            .child(menu),
    )
}

/// Up, Down, Enter, Tab and Escape belong to the list while it is open.
pub(super) fn keys(
    room: &ActiveGroupRoom,
    cx: &WsCx<'_>,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut gpui::App) + 'static + use<> {
    completion_key_handler(&room.mentions, &handler(room, cx))
}

#[cfg(test)]
#[path = "group_chat_mentions_tests.rs"]
mod tests;
