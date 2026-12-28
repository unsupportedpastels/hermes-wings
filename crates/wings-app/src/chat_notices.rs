//! Messages about chats that are not on screen, and about chats that changed under the user
//! (`gateway-event/status.ts`, `gateway-event/input-requests.ts`, `use-background-queue-drain.ts`).
//!
//! It reads what the chats already know at each sync and asks nothing, except once when a queued
//! message could not be sent: whether its chat still exists.
use std::collections::{HashMap, HashSet};

use gpui::{BorrowAppContext, Context};
use wings_i18n::generated::strings as s;
use wings_protocol::core::chat::news::ChatNews;
use wings_protocol::core::queue::is_queue_stuck_error;
use wings_protocol::core::{Client, Tab};
use wings_shell::model::{ToastItem, ToastTone as Tone};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_bridge::run_off_thread;
use crate::live_client::helpers::displayed_tab;
use crate::live_rest::cond::{SessionDetailResult, fetch_session_detail};
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::draft_store::displayed_view_id;

type Cx<'a> = Context<'a, Ws>;

#[derive(Default)]
pub(crate) struct ChatNotices {
    /// How much news of each chat this window has read. `None` before its first look.
    heard: Option<HashMap<u64, u64>>,
    /// Queued messages whose chat was looked for.
    looked: HashSet<String>,
}

fn failed(tab: &Tab, error: &str, disk_full: bool) -> ToastItem {
    // One full disk breaks many chats and is said once.
    if disk_full {
        let id = format!("chat-disk-full:{}", tab.profile);
        let title = s::NOTIFICATIONS_ERRORS_DISK_FULL;
        return ToastItem::new(id, title, Tone::Danger).with_detail(error);
    }
    let id = format!("chat-error:{error}");
    let toast = ToastItem::new(id, s::ASSISTANT_THREAD_ERROR_TOAST_TITLE, Tone::Danger);
    crate::toast_errors::explain(toast, Some(error.to_owned()))
}

fn timed_out(tab: &Tab, kind: &str, name: &str) -> Option<ToastItem> {
    let text = crate::approval_glue::timed_out_text(Some(kind), name)?;
    let id = format!("approval-timeout:{}:{}", tab.view_id, tab.chat.news.told());
    let toast = ToastItem::new(id, text, Tone::Warning);
    // A folder or site has no time limit in the settings.
    let limited = !kind.ends_with(":access") && !kind.ends_with(":network");
    Some(if limited {
        toast.with_action(
            s::ASSISTANT_APPROVAL_OPEN_SAFETY_SETTINGS,
            format!("{}safety", crate::backend_warnings::COMMAND_PREFIX),
        )
    } else {
        toast
    })
}

fn news(tab: &Tab, on_screen: bool, news: &ChatNews) -> Option<ToastItem> {
    match news {
        // The chat on screen shows its error card, and an empty account has its own message.
        ChatNews::Failed { .. } if on_screen || tab.chat.billing_block.is_some() => None,
        ChatNews::Failed { error, disk_full } => Some(failed(tab, error, *disk_full)),
        ChatNews::ApprovalTimedOut { kind, name } => timed_out(tab, kind, name),
        ChatNews::Compressed(text) => {
            let id = format!("chat-compressed:{}", tab.view_id);
            Some(ToastItem::new(id, text.clone(), Tone::Success))
        }
    }
}

/// A queued message that was given up on in a chat nobody is looking at.
fn stuck(client: &Client, front: Option<u64>) -> Vec<(u64, String)> {
    let stuck = client
        .tabs
        .iter()
        .filter(|t| Some(t.view_id) != front && t.queue.parked && is_queue_stuck_error(&t.error));
    let first = |t: &Tab| Some((t.view_id, t.queue.entries.first()?.id.clone()));
    stuck.filter_map(first).collect()
}

pub(crate) fn sync(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let front = displayed_tab(client, displayed_view_id(ws)).map(|t| t.view_id);
    let mut toasts = Vec::new();
    let mut heard = HashMap::with_capacity(client.tabs.len());
    for tab in &client.tabs {
        let (view, told) = (tab.view_id, tab.chat.news.told());
        heard.insert(view, told);
        // A new window does not repeat what the others said.
        let Some(before) = &ws.chat_notices.heard else {
            continue;
        };
        let before = before.get(&view).copied().unwrap_or_default().min(told);
        let on_screen = Some(view) == front;
        let new = tab.chat.news.since(before);
        toasts.extend(new.filter_map(|n| news(tab, on_screen, n)));
    }
    let stuck = stuck(client, front);
    ws.chat_notices.heard = Some(heard);
    for (view, entry) in stuck {
        if ws.chat_notices.looked.insert(entry.clone()) {
            look_for_chat(ws, view, entry, cx);
        }
    }
    if toasts.is_empty() {
        return;
    }
    for toast in toasts {
        ws.shell.push_toast(toast);
    }
    cx.notify();
}

/// Asks the gateway once whether the chat of a message that could not be sent still exists. Only a
/// clear "no" drops the message: a chat that merely is not in the list may be archived.
fn look_for_chat(ws: &Ws, view: u64, entry: String, cx: &mut Cx<'_>) {
    let client = &cx.global::<Pcg>().0;
    let tab = client.tabs.iter().find(|t| t.view_id == view);
    let Some(tab) = tab else {
        return;
    };
    let Some(http) = crate::remote_chats::client_of(ws, &tab.profile) else {
        return;
    };
    let same = |url: &str| crate::job_undo::same_machine(&http.connection().url, url);
    let machine = crate::job_undo::machine_of(client, &tab.profile);
    let profile = wings_protocol::remote_owner::wire_profile(&tab.profile).to_owned();
    let chat = tab.chat.stored.clone();
    if chat.is_empty() || !machine.as_deref().is_some_and(same) {
        return;
    }
    let ask = move || fetch_session_detail(&http, &profile, &chat);
    cx.spawn(async move |weak, cx| {
        let answer = run_off_thread("queued-chat", ask).await;
        let gone = matches!(answer, Some(SessionDetailResult::NotFound));
        let _ = weak.update(cx, |ws, cx| settle_stuck(ws, view, &entry, gone, cx));
    })
    .detach();
}

fn settle_stuck(ws: &mut Ws, view: u64, entry: &str, gone: bool, cx: &mut Cx<'_>) {
    let there = cx.update_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter_mut().find(|t| t.view_id == view)?;
        let at = tab.queue.entries.iter().position(|e| e.id == entry)?;
        if gone {
            tab.queue.entries.remove(at);
        }
        Some(())
    });
    if there.is_none() {
        return;
    }
    let (title, body) = if gone {
        (
            s::COMPOSER_QUEUE_DROPPED_TITLE,
            s::COMPOSER_QUEUE_DROPPED_BODY,
        )
    } else {
        (s::COMPOSER_QUEUE_STUCK_TITLE, s::COMPOSER_QUEUE_STUCK_BODY)
    };
    let mut toast = ToastItem::new(format!("chat-queue:{view}"), title, Tone::Neutral);
    toast.message = Some(body.to_owned());
    ws.shell.push_toast(toast);
    cx.notify();
}

#[cfg(test)]
#[path = "chat_notices_tests.rs"]
mod tests;
