//! Titles of the chats that sent messages link to (`lib/session-link-title.ts`).
//!
//! The lists the window already has answer first. A chat in none of them is asked for once.

use std::collections::HashSet;

use gpui::Context;
use wings_transcript::user_refs::{chat_id, has_chat_title, set_chat_title, take_drawn_chats};

use crate::live_rest::cond::{SessionDetailResult, fetch_session_detail};
use crate::live_rest_ext::RestTarget;
use crate::workspace::WingsWorkspace as Ws;

const MAX_ASKED: usize = 512;

/// The chats asked for on this connection.
#[derive(Default)]
pub(crate) struct Asked {
    generation: u64,
    chats: HashSet<String>,
}

/// Finds the titles of the chats that the last frame drew.
pub(crate) fn sync(ws: &mut Ws, cx: &mut Context<Ws>) {
    for chat in take_drawn_chats() {
        let title = ws.session_title_for(chat_id(&chat));
        if set_chat_title(&chat, &title) {
            cx.notify();
        } else if !has_chat_title(&chat) {
            ask(ws, chat, cx);
        }
    }
}

fn ask(ws: &mut Ws, chat: String, cx: &mut Context<Ws>) {
    let agent = chat
        .split_once('/')
        .map(|(agent, _)| agent.trim().to_owned());
    let Ok(Some(target)) = RestTarget::capture(ws, agent.as_deref(), None) else {
        return;
    };
    let asked = &mut ws.live.linked_chats;
    if asked.generation != target.connection_generation || asked.chats.len() >= MAX_ASKED {
        *asked = Asked {
            generation: target.connection_generation,
            chats: HashSet::new(),
        };
    }
    if !asked.chats.insert(chat.clone()) {
        return;
    }
    let id = chat_id(&chat).to_owned();
    let read = move |t: &RestTarget| {
        let agent = t.profile.as_deref().unwrap_or_default();
        match fetch_session_detail(&t.client, agent, &id) {
            SessionDetailResult::Found(row) => ["title", "preview"]
                .iter()
                .filter_map(|key| row[*key].as_str())
                .find(|text| !text.trim().is_empty())
                .map(str::to_owned),
            _ => None,
        }
    };
    let Ok(reply) = target.spawn_blocking("wings-linked-chat", read) else {
        return;
    };
    cx.spawn(async move |weak, cx| {
        if let Ok(Some(title)) = reply.recv().await {
            let _ = weak.update(cx, |_, cx| {
                if set_chat_title(&chat, &title) {
                    cx.notify();
                }
            });
        }
    })
    .detach();
}
