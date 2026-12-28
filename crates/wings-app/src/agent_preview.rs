//! Live events that act on the window: `preview.open`, `preview.close`, `pane.reveal` and
//! the screen install's log and result (Desktop `use-preview-routing.ts`,
//! `store/pane-focus.ts`, `plugins/hermes-bots/screen-install.tsx`).
//!
//! The runtime pump takes the whole queue on every wake, so nothing waits for a later
//! screen: an event acts now, in a window showing its chat, or it is dropped. The other
//! queued kinds already changed the chat when they arrived, or Desktop ignores them.

use super::super::{
    BrowserPaneState, RightPaneMode, bot_screen, build_browser_host, close_pane, finish_open,
    sync_host_config, sync_scope,
};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::right_panel::{self, Tool};
use crate::workspace::{WingsWorkspace, draft_store::displayed_view_id};
use crate::workspace_mutations::{group_chat_glue::has_active_room, norm_profile};
use gpui::{App, Context, Window};
use serde_json::Value;
use wings_webview::WebViewError;
use wings_webview::guards::{deny_real_web_view, real_web_view_denied};

#[path = "agent_page.rs"]
pub(crate) mod page;

type Ws = WingsWorkspace;

/// Takes every queued event. Call once per wake, before the windows.
pub(crate) fn take(cx: &App) -> Vec<Value> {
    cx.try_global::<Pcg>()
        .map(|g| g.0.take_upstream_events())
        .unwrap_or_default()
}

/// Desktop `sessionIsOnScreen`: only a chat the user can see may move the window. An event
/// that names no chat acts in the active window.
fn on_screen(ws: &Ws, event: &Value, window: &Window, cx: &App) -> bool {
    if !ws.shell.active_nav.is_native() || has_active_room(ws) || event["replayed"] == true {
        return false;
    }
    let Some(session) = event["session_id"].as_str() else {
        return window.is_window_active();
    };
    shows_session(
        ws,
        session,
        event["profile"].as_str().unwrap_or_default(),
        cx,
    )
}

/// Whether the window shows this chat of this agent.
pub(crate) fn shows_session(ws: &Ws, session: &str, profile: &str, cx: &App) -> bool {
    if !ws.shell.active_nav.is_native() || has_active_room(ws) {
        return false;
    }
    let client = &cx.global::<Pcg>().0;
    displayed_tab(client, displayed_view_id(ws)).is_some_and(|tab| {
        tab.chat.id == session && norm_profile(&tab.profile) == norm_profile(profile)
    })
}

/// Applies `events` to one window.
pub(crate) fn apply(ws: &mut Ws, events: &[Value], window: &mut Window, cx: &mut Context<Ws>) {
    for event in events {
        let payload = &event["payload"];
        let kind = event["type"].as_str().unwrap_or_default();
        if matches!(kind, "display.install.log" | "display.install.done") {
            bot_screen::rpc::push_install(ws, event["profile"].as_str(), payload);
            continue;
        }
        if matches!(
            kind,
            "preview.restart.progress" | "preview.restart.complete"
        ) {
            super::restart::report(ws, event, window, cx);
            continue;
        }
        if !matches!(
            kind,
            "preview.open" | "preview.close" | "pane.reveal" | "tip.show"
        ) || !on_screen(ws, event, window, cx)
        {
            continue;
        }
        let url = payload["url"].as_str().unwrap_or_default().trim();
        let owner = (
            event["session_id"].as_str(),
            event["profile"].as_str().unwrap_or_default(),
        );
        match kind {
            "preview.open" => open(ws, owner, url, window, cx),
            "preview.close" => close(ws, owner, url, cx),
            "tip.show" => crate::agent_requests::tips::from_agent(ws, payload, cx),
            _ => reveal(ws, payload["pane"].as_str().unwrap_or_default(), window, cx),
        }
    }
}

/// Shows the pane the agent names; one already on screen stays.
fn reveal(ws: &mut Ws, pane: &str, window: &mut Window, cx: &mut Context<Ws>) {
    match pane {
        "sessions" if !ws.shell.sidebar_open => ws.toggle_sidebar(cx),
        "files" => right_panel::reveal(ws, Tool::Files, window, cx),
        "review" => right_panel::reveal(ws, Tool::Review, window, cx),
        "terminal" => right_panel::reveal(ws, Tool::Terminal, window, cx),
        _ => {}
    }
}

/// Whether `owner` (an optional `session_id` and its `profile`) owns the open browser pane.
pub(super) fn owns_browser_pane(pane: &BrowserPaneState, owner: (Option<&str>, &str)) -> bool {
    pane.mode == RightPaneMode::Browser
        && pane
            .scope
            .as_ref()
            .is_some_and(|scope| scope.owned_by(owner.0, owner.1))
}

/// Opens a web page in the pane. Unlike a click, it never starts the system browser: the
/// user did not ask this computer to open anything. A URL the pane refuses is ignored.
fn open(
    ws: &mut Ws,
    owner: (Option<&str>, &str),
    url: &str,
    window: &mut Window,
    cx: &mut Context<Ws>,
) {
    sync_scope(ws, cx);
    if ws.browser_pane.pinned
        && ws.browser_pane.mode == RightPaneMode::Browser
        && !owns_browser_pane(&ws.browser_pane, owner)
    {
        return;
    }
    sync_host_config(ws, cx);
    let Ok(url) = ws.browser_pane.validate_preview_url(url) else {
        return;
    };
    bot_screen::rpc::close_for_browser(ws, cx);
    if cfg!(test) && !real_web_view_denied() {
        deny_real_web_view();
    }
    let result = if ws.browser_pane.host.is_open() {
        let mount = |_: &_, _: &_, _| Err(WebViewError::NotMounted);
        ws.browser_pane.host.open_with(&url, mount)
    } else {
        let host = build_browser_host(ws, cx);
        ws.browser_pane.host.open_with_host(&url, host, window, cx)
    };
    let _ = finish_open(ws, url, true, result, |_| Ok(()), cx);
    // A tool in front of the browser gives way to the page.
    ws.browser_pane.tools.yield_front();
}

fn shows(pane: &BrowserPaneState, url: &str) -> bool {
    let wanted = pane.validate_preview_url(url);
    let wanted = wanted.as_deref().unwrap_or(url);
    pane.active_url() == wanted || pane.requested_url.as_deref() == Some(wanted)
}

/// Closes the page the agent names, or an unpinned one when it names none.
/// A pinned page owned by another chat is never closed here, even when named by URL.
fn close(ws: &mut Ws, owner: (Option<&str>, &str), url: &str, cx: &mut Context<Ws>) {
    sync_scope(ws, cx);
    let pane = &ws.browser_pane;
    if pane.mode != RightPaneMode::Browser
        || (pane.scope.is_some() && !owns_browser_pane(pane, owner))
    {
        return;
    }
    let named = if url.is_empty() {
        !pane.pinned
    } else {
        shows(pane, url)
    };
    if named {
        close_pane(ws, cx);
    }
}

#[cfg(test)]
#[path = "agent_preview_tests.rs"]
pub(crate) mod tests;
