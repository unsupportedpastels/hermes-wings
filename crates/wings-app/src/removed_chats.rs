//! Keeps archived and deleted chats out of answers requested before the removal.
//!
//! `core/removed_sessions.rs` does this for `session.list` by request id. Project pages, older
//! pages and searches have no such id, so each takes a [`ReadMark`] when it is sent. An answer
//! to a later request is trusted again, which is how Undo restores a chat.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext, Global};

use super::{ConnKey, with_shared};
use crate::workspace_mutations::norm_profile;

/// Longer than any read stays unanswered.
const KEEP: Duration = Duration::from_secs(300);

/// When a read was sent, in removals seen so far.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadMark(u64);

/// Removals per `(gateway, agent, chat)`, so a chat with the same id elsewhere is left alone.
#[derive(Default)]
struct RemovedChats {
    count: u64,
    chats: HashMap<(String, String, String), (u64, Instant)>,
}
impl Global for RemovedChats {}

pub(crate) fn mark(cx: &App) -> ReadMark {
    ReadMark(cx.try_global::<RemovedChats>().map_or(0, |g| g.count))
}

/// Records confirmed removals, and drops the chats from the project rows windows share.
pub(crate) fn note(key: &ConnKey, profile: &str, ids: &[String], cx: &mut App) {
    let profile = norm_profile(profile);
    cx.update_default_global::<RemovedChats, _>(|g, _| {
        g.chats.retain(|_, (_, at)| at.elapsed() < KEEP);
        g.count += 1;
        for id in ids {
            let chat = (key.url.clone(), profile.to_owned(), id.clone());
            g.chats.insert(chat, (g.count, Instant::now()));
        }
    });
    with_shared(cx, |g| {
        if g.matches(key) {
            for ((p, _), rows) in &mut g.project_sessions {
                if p == profile {
                    rows.retain(|r| !ids.contains(&r.id));
                }
            }
        }
    });
}

/// Drops rows that name a chat removed after `mark`. `owner` tells a row's agent and chat id.
pub(crate) fn retain_present<T>(
    rows: &mut Vec<T>,
    key: &ConnKey,
    mark: ReadMark,
    cx: &App,
    owner: impl Fn(&T) -> (String, String),
) {
    let Some(g) = cx.try_global::<RemovedChats>() else {
        return;
    };
    if g.count == mark.0 {
        return;
    }
    rows.retain(|row| {
        let (profile, id) = owner(row);
        let chat = (key.url.clone(), norm_profile(&profile).to_owned(), id);
        g.chats.get(&chat).is_none_or(|(at, _)| *at <= mark.0)
    });
}
