//! How long pop-up messages stay (`store/notifications.ts`), and when they stay out of the way.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{ClipboardItem, Context, Task};
use wings_shell::model::ShellAction;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

type Cx<'a> = Context<'a, WingsWorkspace>;

/// Gateway notices bring their own times ([`crate::toast_ttl`]).
const GATEWAY_PREFIX: &str = "gw:";

struct Entry {
    showing: u64,
    left: Duration,
    /// `None` while the clock is stopped.
    until: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct ToastLife {
    entries: HashMap<String, Entry>,
    wake: Option<(Instant, Task<()>)>,
}

/// Starts, stops and resumes the clocks of the messages on screen.
pub(crate) fn sync(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    crate::crash_notice::sync(ws, cx);
    crate::damaged_files::sync(ws, cx);
    ws.shell.toast_deck.covered = is_covered(ws, cx);
    if ws.shell.toasts.is_empty() && ws.toast_life.entries.is_empty() {
        return;
    }
    let now = cx.background_executor().now();
    let (toasts, deck, life) = (&ws.shell.toasts, &ws.shell.toast_deck, &mut ws.toast_life);
    let lives = |id: &String| {
        let toast = toasts.iter().find(|t| t.id == *id);
        toast.is_some_and(|t| t.life().is_some())
    };
    life.entries.retain(|id, _| lives(id));
    for toast in toasts {
        let Some(left) = toast
            .life()
            .filter(|_| !toast.id.starts_with(GATEWAY_PREFIX))
        else {
            continue;
        };
        let showing = deck.showing(&toast.id);
        let fresh = || Entry {
            showing,
            left,
            until: None,
        };
        let entry = life.entries.entry(toast.id.clone()).or_insert_with(fresh);
        if entry.showing != showing {
            *entry = fresh();
        }
        let reading = toast.detail.as_ref().is_some_and(|d| d.open);
        if deck.is_held() || reading {
            if let Some(until) = entry.until.take() {
                entry.left = until.saturating_duration_since(now);
            }
        } else if entry.until.is_none() {
            entry.until = Some(now + entry.left);
        }
    }
    let next = life.entries.values().filter_map(|e| e.until).min();
    let Some(next) = next else {
        life.wake = None;
        return;
    };
    if life.wake.as_ref().is_some_and(|(at, _)| *at == next) {
        return;
    }
    let timer = cx
        .background_executor()
        .timer(next.saturating_duration_since(now));
    let task = cx.spawn(async move |weak, cx| {
        timer.await;
        let _ = weak.update(cx, expire);
    });
    ws.toast_life.wake = Some((next, task));
}

fn expire(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let now = cx.background_executor().now();
    let due = |e: &Entry| e.until.is_some_and(|at| at <= now);
    let life = &mut ws.toast_life;
    let over: Vec<String> = life
        .entries
        .iter()
        .filter(|(_, e)| due(e))
        .map(|(id, _)| id.clone())
        .collect();
    for id in over {
        ws.shell.dismiss_toast(&id);
    }
    cx.notify();
}

/// An approval, password or permission question is in front of the user. A message over it could
/// hide what is asked or take the click.
fn is_covered(ws: &WingsWorkspace, cx: &Cx<'_>) -> bool {
    if crate::device_consent::is_shown(ws, cx) {
        return true;
    }
    let in_chats = ws.shell.active_nav == wings_shell::model::NavDestination::Chats;
    if in_chats && crate::approval_glue::is_asking(ws) {
        return true;
    }
    let Some(client) = cx.try_global::<Pcg>() else {
        return false;
    };
    displayed_tab(&client.0, displayed_view_id(ws)).is_some_and(|tab| {
        tab.secret_waiting
            || in_chats
                && (tab.has_pending_confirmation() || tab.chat.questions.iter().any(|q| q.approval))
    })
}

/// "Clear all" closes each message the way its own button does. What a crash left behind stays
/// until it is closed itself.
pub(crate) fn clear(ws: &mut WingsWorkspace, cx: &mut Cx<'_>) {
    let ids: Vec<String> = ws.shell.toasts.iter().map(|t| t.id.clone()).collect();
    for id in ids.into_iter().filter(|id| id != crate::crash_notice::ID) {
        close(ws, &id, cx);
    }
}

pub(crate) fn close(ws: &mut WingsWorkspace, id: &str, cx: &mut Cx<'_>) {
    crate::toast_ttl::cancel(id, cx);
    crate::notice_actions::dismissed(ws, id, cx);
    crate::update_notices::dismissed(id, cx);
    crate::backend_warnings::dismissed(ws, id);
    ws.shell.dismiss_toast(id);
}

pub(crate) fn copy_detail(ws: &mut WingsWorkspace, id: String, cx: &mut Cx<'_>) {
    let toast = ws.shell.toasts.iter().find(|t| t.id == id);
    if let Some(detail) = toast.and_then(|t| t.detail.as_ref()) {
        cx.write_to_clipboard(ClipboardItem::new_string(detail.text.clone()));
        ws.shell.apply_action(&ShellAction::CopyToastDetail(id));
    }
}

#[cfg(test)]
#[path = "toast_life_tests.rs"]
mod tests;
