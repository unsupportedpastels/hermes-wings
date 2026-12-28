//! "Ask the agent to restart the server" on a page that did not load (Desktop `preview-pane.tsx`,
//! `store/preview.ts`). A background agent does the work on the gateway and reports by task.
use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use std::time::Duration;
use wings_i18n::generated::strings as s;
use wings_shell::model::ToastTone;

use super::super::retry;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{displayed_tab, focus_view_guard, restore_view_guard};
use crate::workspace::{WingsWorkspace, draft_store::displayed_view_id};

type Ws = WingsWorkspace;

/// How long a silent task is waited for.
const TIMEOUT: Duration = Duration::from_secs(45);
const MAX_EARLY: usize = 8;
const MAX_MESSAGE: usize = 200;

/// The one restart of a window. It counts as running until its result or [`TIMEOUT`].
pub(crate) struct Restart {
    /// Tells this request from an earlier one.
    number: u64,
    /// The gateway's name for the work, once it answered.
    task: Option<String>,
    /// Reports that came before the name did.
    early: Vec<Value>,
    session: String,
    pub(super) url: String,
    /// The last thing the agent said. Blank until then.
    pub(super) message: String,
    pub(super) running: bool,
}

fn short(text: &str) -> String {
    text.trim().chars().take(MAX_MESSAGE).collect()
}

/// Asks the shown chat's gateway to bring the page's server back up.
pub(super) fn ask(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    let url = ws.browser_pane.active_url();
    let busy = ws.browser_pane.restart.as_ref().is_some_and(|r| r.running);
    if busy || url.is_empty() || !cx.has_global::<Pcg>() {
        return;
    }
    let displayed = displayed_view_id(ws);
    let sent = cx.update_global::<Pcg, _>(|g, _| {
        let tab = displayed_tab(&g.0, displayed).filter(|t| !t.chat.id.is_empty())?;
        let (view, session) = (tab.view_id, tab.chat.id.clone());
        let mut params = json!({"session_id": session, "url": url});
        if let Some(cwd) = tab.chat.cwd.as_deref().filter(|c| !c.is_empty()) {
            params["cwd"] = json!(cwd);
        }
        let (_, back) = focus_view_guard(&mut g.0, view)?;
        let reply = g.0.rpc_result("preview.restart", params);
        restore_view_guard(&mut g.0, back);
        Some((session, reply))
    });
    let Some((session, reply)) = sent else {
        return ws.push_toast(s::PREVIEW_WEB_RESTART_FAILED, None, ToastTone::Danger);
    };
    let number = ws.browser_pane.restart.as_ref().map_or(1, |r| r.number + 1);
    ws.browser_pane.restart = Some(Restart {
        number,
        task: None,
        early: Vec::new(),
        session,
        url,
        message: String::new(),
        running: true,
    });
    cx.notify();
    cx.spawn_in(window, async move |ws, cx| {
        let reply = reply.recv().await;
        let _ = ws.update_in(cx, |ws, window, cx| {
            started(
                ws,
                number,
                reply.unwrap_or_else(|_| Err(String::new())),
                window,
                cx,
            );
        });
    })
    .detach();
    // Counted from the click, so a gateway that never answers does not leave it running.
    cx.spawn(async move |ws, cx| {
        cx.background_executor().timer(TIMEOUT).await;
        let _ = ws.update(cx, |ws, cx| {
            let restart = ws.browser_pane.restart.as_mut();
            if let Some(r) = restart.filter(|r| r.number == number && r.running) {
                r.running = false;
                r.message = s::PREVIEW_WEB_STILL_WORKING.to_owned();
                cx.notify();
            }
        });
    })
    .detach();
}

fn current(ws: &mut Ws, number: u64) -> Option<&mut Restart> {
    let restart = ws.browser_pane.restart.as_mut();
    restart.filter(|r| r.number == number && r.running)
}

fn started(
    ws: &mut Ws,
    number: u64,
    reply: Result<Value, String>,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    let Some(restart) = current(ws, number) else {
        return;
    };
    let task = reply.as_ref().ok().and_then(|v| v["task_id"].as_str());
    let Some(task) = task.filter(|t| !t.is_empty()) else {
        let why = reply.err().map(|why| short(&why)).filter(|w| !w.is_empty());
        restart.running = false;
        ws.push_toast(s::PREVIEW_WEB_RESTART_FAILED, why, ToastTone::Danger);
        return cx.notify();
    };
    restart.task = Some(task.to_owned());
    let early = std::mem::take(&mut restart.early);
    ws.push_toast(
        s::PREVIEW_WEB_RESTARTING_TITLE,
        Some(s::PREVIEW_WEB_RESTARTING.to_owned()),
        ToastTone::Neutral,
    );
    for event in early {
        report(ws, &event, window, cx);
    }
    cx.notify();
}

/// A `preview.restart.progress` or `preview.restart.complete` event. Only this window's own task
/// counts, and only until its first result.
pub(super) fn report(ws: &mut Ws, event: &Value, window: &mut Window, cx: &mut Context<Ws>) {
    let Some(restart) = ws.browser_pane.restart.as_mut().filter(|r| r.running) else {
        return;
    };
    if event["session_id"] != restart.session.as_str() {
        return;
    }
    let payload = &event["payload"];
    let Some(task) = &restart.task else {
        if restart.early.len() < MAX_EARLY {
            restart.early.push(event.clone());
        }
        return;
    };
    if payload["task_id"] != task.as_str() {
        return;
    }
    let text = payload["text"].as_str().unwrap_or_default();
    restart.message = short(text);
    cx.notify();
    if event["type"] != "preview.restart.complete" {
        return;
    }
    restart.running = false;
    let (url, said) = (restart.url.clone(), restart.message.clone());
    let failed = text.trim().to_lowercase().starts_with("error:");
    let or = |fallback: &str| {
        Some(if said.is_empty() {
            fallback.to_owned()
        } else {
            said.clone()
        })
    };
    if failed {
        let text = or(s::PREVIEW_WEB_RESTART_FAILED_MESSAGE);
        return ws.push_toast(
            s::PREVIEW_WEB_RESTART_FAILED_TITLE,
            text,
            ToastTone::Warning,
        );
    }
    let text = or(s::PREVIEW_WEB_RELOADING_NOW);
    ws.push_toast(s::PREVIEW_WEB_RESTARTED_TITLE, text, ToastTone::Success);
    // The user may have gone to another page meanwhile.
    if ws.browser_pane.is_active() && ws.browser_pane.active_url() == url {
        ws.browser_pane.restart = None;
        retry(ws, window, cx);
    }
}

#[cfg(test)]
#[path = "browser_restart_tests.rs"]
mod tests;
