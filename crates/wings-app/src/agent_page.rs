//! `preview.read` and `preview.act`: the agent reads and works the page in the in-app browser
//! (Desktop `right-rail/preview-reader.ts`, `preview-act.ts`).
//!
//! Only the chat on screen reaches a page, and only its own: the pane closes when another chat
//! comes forward unless the user pinned it. Every step checks that the gateway still waits, so a
//! Stop between two steps ends the action.
use super::super::super::{RightPaneMode, sync_scope};
use super::{Ws, owns_browser_pane, shows_session};
use crate::agent_requests::{Answer, respond, still_wanted};
use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Value, json};
use std::time::Duration;
use wings_protocol::core::window_requests::{WindowRequest, WindowRequestKey};
use wings_webview::page;

/// One read, in the page's own units (UTF-16), so `start` and `count` page as on Desktop.
const MAX_CHARS: usize = 24_000;
/// How long a page gets to react before it is looked at again.
const SETTLE: Duration = Duration::from_millis(220);
const PAGE_TIMEOUT: Duration = Duration::from_secs(8);
const NOTHING_OPEN: &str =
    "No live page is open in the in-app browser — open one with open_preview first.";
const NAVIGATED: &str = "The page stopped answering right after — it is probably navigating. \
    Call elements to see where you landed.";
const LOADING: &str = "The page has not finished loading — retry in a moment.";
const NO_VAULT: &str = "This app cannot fill saved passwords into the in-app browser.";
const GOING: &str = "Page is loading — call elements to see what is on it.";
const CHAT_CLOSED: &str = "The chat was closed before the action started.";
const OTHER_CHAT_PIN: &str = "Stopped: this page belongs to another chat and is no longer \
    shared with this one, because the user moved to another chat or unpinned it. Input already \
    sent stays. Open a page of your own to go on.";

pub(crate) enum Trip {
    Answered(Value),
    /// The page went away or never answered.
    Silent,
    Failed(String),
}

/// Access check for the chat identified by `key` against the single in-app browser pane.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PageAccess {
    Owned,
    OtherChatPin,
    None,
}

fn page_access(ws: &mut Ws, key: &WindowRequestKey, cx: &mut Context<Ws>) -> PageAccess {
    sync_scope(ws, cx);
    let pane = &ws.browser_pane;
    if pane.mode != RightPaneMode::Browser || !pane.host.is_open() {
        return PageAccess::None;
    }
    let owner = (Some(key.session.as_str()), key.profile.as_str());
    if owns_browser_pane(pane, owner) {
        PageAccess::Owned
    } else if pane.pinned {
        PageAccess::OtherChatPin
    } else {
        PageAccess::None
    }
}

/// Runs `script` in the page of the chat `key` names.
pub(crate) async fn run(
    ws: &WeakEntity<Ws>,
    key: &WindowRequestKey,
    script: String,
    cx: &mut AsyncApp,
) -> Trip {
    let (tx, rx) = async_channel::bounded(1);
    let started = ws.update(cx, |ws, cx| {
        if !still_wanted(key, cx) || !shows_session(ws, &key.session, &key.profile, cx) {
            return Err(CHAT_CLOSED);
        }
        match page_access(ws, key, cx) {
            PageAccess::Owned => {}
            PageAccess::OtherChatPin => return Err(OTHER_CHAT_PIN),
            PageAccess::None => return Err(NOTHING_OPEN),
        }
        let Some(backend) = ws.browser_pane.host.backend_mut() else {
            return Err(NOTHING_OPEN);
        };
        let late = tx.clone();
        let done = move |result| {
            // A full channel means the wait already ended.
            let _ = tx.try_send(Some(result));
        };
        backend.evaluate_script(&script, Box::new(done));
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(PAGE_TIMEOUT).await;
            let _ = late.try_send(None);
        })
        .detach();
        Ok(())
    });
    match started {
        Ok(Ok(())) => {}
        Ok(Err(why)) => return Trip::Failed(why.to_owned()),
        Err(_) => return Trip::Failed(CHAT_CLOSED.to_owned()),
    }
    match rx.recv().await {
        Ok(Some(Ok(text))) => match serde_json::from_str(&text) {
            Ok(value) => Trip::Answered(value),
            Err(_) => Trip::Failed("The page did not answer the action.".to_owned()),
        },
        Ok(Some(Err(why))) => Trip::Failed(format!("The page rejected the action: {why}")),
        Ok(None) | Err(_) => Trip::Silent,
    }
}

/// Cuts `text` to the window asked for.
fn read_window(mut base: Value, text: &str, params: &Value) -> Value {
    let units: Vec<u16> = text.encode_utf16().collect();
    let total = units.len();
    let number = |key: &str| {
        let n = params[key].as_i64()?;
        Some(usize::try_from(n).unwrap_or(0))
    };
    let start = number("start").unwrap_or(0).min(total);
    let count = number("count").unwrap_or(MAX_CHARS).clamp(1, MAX_CHARS);
    let end = (start + count).min(total);
    base["start"] = json!(start);
    base["end"] = json!(end);
    base["total_chars"] = json!(total);
    base["text"] = json!(String::from_utf16_lossy(&units[start..end]));
    base
}

pub(crate) fn read(ws: &mut Ws, request: WindowRequest, cx: &mut Context<Ws>) {
    let WindowRequest { key, params, .. } = request;
    let owner = (Some(key.session.as_str()), key.profile.as_str());
    let live = page_access(ws, &key, cx) == PageAccess::Owned;
    if !live && !owns_browser_pane(&ws.browser_pane, owner) {
        return respond(&key, Ok(None), cx);
    }
    let url = ws.browser_pane.active_url();
    let title = ws.browser_pane.nav_state().title;
    cx.spawn(async move |ws, cx| {
        let mut base = json!({"kind": "url", "title": title, "url": url});
        let text = match run(&ws, &key, page::READ.to_owned(), cx).await {
            Trip::Answered(page) => {
                for field in ["title", "url"] {
                    if page[field].as_str().is_some_and(|v| !v.is_empty()) {
                        base[field] = page[field].clone();
                    }
                }
                page["text"].as_str().unwrap_or_default().to_owned()
            }
            Trip::Silent | Trip::Failed(_) => {
                base["note"] = json!(LOADING);
                String::new()
            }
        };
        let answer = Ok(Some(read_window(base, &text, &params)));
        let _ = ws.update(cx, |_, cx| respond(&key, answer, cx));
    })
    .detach();
}

fn failed(error: impl Into<String>) -> Answer {
    Ok(Some(json!({"success": false, "error": error.into()})))
}

/// The wire's fields as the page engine names them.
fn action_of(p: &Value) -> Value {
    let mut action = json!({"kind": p["action"], "allowShortcut": p["allow_shortcut"] == true});
    for key in [
        "amount", "full", "key", "max", "ref", "selector", "submit", "text", "to",
    ] {
        if !p[key].is_null() {
            action[key] = p[key].clone();
        }
    }
    action
}

pub(crate) fn act(ws: &mut Ws, request: WindowRequest, cx: &mut Context<Ws>) {
    let WindowRequest { key, params, .. } = request;
    let kind = params["action"].as_str().unwrap_or_default().to_owned();
    if kind == "vault" {
        return respond(&key, failed(NO_VAULT), cx);
    }
    match page_access(ws, &key, cx) {
        PageAccess::Owned => {}
        PageAccess::OtherChatPin => return respond(&key, failed(OTHER_CHAT_PIN), cx),
        PageAccess::None => return respond(&key, failed(NOTHING_OPEN), cx),
    }
    if matches!(kind.as_str(), "back" | "forward" | "reload") {
        match kind.as_str() {
            "back" => super::super::super::go_back(ws, cx),
            "forward" => super::super::super::go_forward(ws, cx),
            _ => super::super::super::reload(ws, cx),
        }
        let went = json!({"success": true, "acted": kind, "note": GOING});
        return respond(&key, Ok(Some(went)), cx);
    }
    let script = page::act(&action_of(&params));
    // These only look or mark; the rest change the page, so it is read again after it settles.
    let looks = matches!(
        kind.as_str(),
        "elements" | "pin" | "unpin" | "hold" | "strobe"
    );
    cx.spawn(async move |ws, cx| {
        let mut result = match run(&ws, &key, script, cx).await {
            Trip::Answered(result) => result,
            // The action almost certainly landed: a page that goes quiet after a click navigated.
            Trip::Silent => json!({"success": true, "acted": kind, "note": NAVIGATED}),
            Trip::Failed(why) => json!({"success": false, "error": why}),
        };
        if !looks && result["success"] == true && result["note"].is_null() {
            cx.background_executor().timer(SETTLE).await;
            match run(&ws, &key, page::look_again(), cx).await {
                Trip::Answered(after) => {
                    for field in ["elements", "delta", "url", "title"] {
                        if !after[field].is_null() {
                            result[field] = after[field].clone();
                        }
                    }
                }
                Trip::Silent | Trip::Failed(_) => result["note"] = json!(NAVIGATED),
            }
        }
        let _ = ws.update(cx, |_, cx| respond(&key, Ok(Some(result)), cx));
    })
    .detach();
}

#[cfg(test)]
#[path = "agent_page_tests.rs"]
mod tests;
