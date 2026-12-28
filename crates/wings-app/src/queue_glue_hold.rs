//! Host wiring for the detached-worker pause row: recheck, saved progress, and the
//! lost-turn acknowledgement that a hold must block.

use gpui::BorrowAppContext;
use serde_json::Value;
use wings_composer::model::ComposerAction;
use wings_protocol::api::Connection;
use wings_protocol::core::queue::MAX_QUEUED;
use wings_protocol::core::queue::detached_hold::state::{
    DetachedHoldAction, DetachedHoldVerb, HoldProgress,
};
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};

use super::{C, Pcg, restore_guard, toast_queue_error};
use crate::live_client::helpers::focus_displayed_view_guard;
use crate::live_rest::percent_encode;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

const PROGRESS_PAGE_LIMIT: usize = 120;

/// Extracts a pause-row control from the composer's action channel.
pub(super) fn decode(action: &ComposerAction) -> Option<DetachedHoldAction> {
    match action {
        ComposerAction::ToggleQueuedExpand(id) => DetachedHoldAction::from_row_id(id),
        _ => None,
    }
}

/// Unescapes an ordinary queued-row id from `ComposerAction::ToggleQueuedExpand`.
pub(super) fn decode_queue_row_id(id: &str) -> &str {
    DetachedHoldAction::decode_queue_row_id(id)
}

/// Returns `true` when `tab` cannot take another queued prompt: at capacity, or
/// holding a busy-turn payload that [`Client::can_queue_tab`] refuses.
pub(super) fn queue_blocked(client: &Client, tab: &Tab) -> bool {
    let payload = !tab.draft.trim().is_empty() || !tab.files.items().is_empty();
    tab.queue.total_visible_len() >= MAX_QUEUED
        || (tab.chat.busy && payload && !client.can_queue_tab(tab))
}

/// Returns `true` when the ghost `Steer` button should be mounted for `tab` (including
/// offline/re-attaching so it renders disabled without shifting layout, matching
/// Desktop `busy-submit-state.ts:51-52` and `portal-actions.tsx:94`).
pub(super) fn can_steer_ui(client: &Client, tab: &Tab, has_reply: bool) -> bool {
    client.can_steer_tab_with_reply(tab, has_reply)
        || (client.phase_for(tab) != Phase::Online
            && tab.chat.busy
            && !tab.chat.id.is_empty()
            && !tab.retry
            && !tab.secret_waiting
            && tab.chat.questions.is_empty()
            && tab.files.items().is_empty()
            && !has_reply
            && !tab.draft.trim().is_empty()
            && !wings_protocol::core::slash::command(tab.draft.trim_start())
            && tab.queue.editing.is_none())
}

/// Redraws other windows when they also hold `view` as a shared tab (`window_tabs`).
pub(super) fn notify_shared(view: u64, cx: &mut C<'_>) {
    let own = cx.entity_id();
    if crate::window_tabs::view_held(own, view, true, cx) {
        crate::live_client::helpers::redraw_windows(Some(own), false, cx);
    }
}

/// Runs `f` against this window's displayed tab and reprojects the workspace.
pub(super) fn with_displayed<R>(
    ws: &mut WingsWorkspace,
    cx: &mut C<'_>,
    f: impl FnOnce(&mut Client) -> R,
) -> Option<(u64, R)> {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return None;
    }
    let displayed = displayed_view_id(ws);
    let (view, prev, out) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let view = c.tabs.get(idx)?.view_id;
        Some((view, prev, f(c)))
    })?;
    ws.project_client_now(cx);
    restore_guard(prev, cx);
    notify_shared(view, cx);
    cx.notify();
    Some((view, out))
}

/// Runs `f` against this window's displayed tab and reprojects only when `f` returns `true`.
pub(super) fn with_displayed_if(
    ws: &mut WingsWorkspace,
    cx: &mut C<'_>,
    reset_timeline: bool,
    f: impl FnOnce(&mut Client) -> bool,
) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let Some((view, prev, changed)) = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let view = c.tabs.get(idx)?.view_id;
        Some((view, prev, f(c)))
    }) else {
        return false;
    };
    if changed {
        if reset_timeline {
            ws.live.last_timeline_rev = None;
        }
        ws.project_client_now(cx);
        notify_shared(view, cx);
        cx.notify();
    }
    restore_guard(prev, cx);
    changed
}

/// Applies a late reply to the tab that asked, then projects only this window's
/// currently displayed view under a focus guard so another window's selection
/// cannot replace it.
fn apply_reply(ws: &mut WingsWorkspace, view: u64, cx: &mut C<'_>, f: impl FnOnce(&mut Tab)) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let displayed = ws.is_live_mode().then(|| displayed_view_id(ws));
    let guard = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        if let Some(tab) = c.tabs.iter_mut().find(|t| t.view_id == view) {
            f(tab);
        }
        focus_displayed_view_guard(c, displayed?).map(|(_, prev)| prev)
    });
    if let Some(prev) = guard {
        ws.project_client_now(cx);
        restore_guard(prev, cx);
        cx.notify();
    }
    notify_shared(view, cx);
}

/// Dispatches one pause-row control against the displayed tab.
pub(super) fn handle(ws: &mut WingsWorkspace, action: DetachedHoldAction, cx: &mut C<'_>) {
    let id = action.admission_id;
    match action.verb {
        DetachedHoldVerb::CheckAgain => recheck(ws, id, cx),
        DetachedHoldVerb::Inspect => inspect(ws, id, cx),
        DetachedHoldVerb::CloseInspect => {
            let _ = with_displayed(ws, cx, |c| c.close_hold_progress(&id));
        }
        DetachedHoldVerb::Collapse | DetachedHoldVerb::Expand => {
            let compact = action.verb == DetachedHoldVerb::Collapse;
            let _ = with_displayed(ws, cx, |c| c.set_hold_compact(&id, compact));
        }
    }
}

fn recheck(ws: &mut WingsWorkspace, id: String, cx: &mut C<'_>) {
    let Some((view, Some(reply))) = with_displayed(ws, cx, |c| c.recheck_held_admission(&id))
    else {
        return;
    };
    cx.spawn(async move |this, cx| {
        let reply = reply.recv().await.unwrap_or_else(|e| Err(e.to_string()));
        let _ = this.update(cx, |ws, cx| {
            apply_reply(ws, view, cx, |tab| tab.finish_hold_check(&id, reply));
        });
    })
    .detach();
}

fn inspect(ws: &mut WingsWorkspace, id: String, cx: &mut C<'_>) {
    let opened = with_displayed(ws, cx, |c| {
        c.open_hold_progress(&id)
            .map(|request_id| (request_id, c.profile_rest_account(), c.chat.stored.clone()))
    });
    let Some((view, Some((request_id, account, stored)))) = opened else {
        return;
    };
    let page = cx
        .background_executor()
        .spawn(async move { read_progress(account, &stored) });
    cx.spawn(async move |this, cx| {
        let progress = page.await;
        let _ = this.update(cx, |ws, cx| {
            apply_reply(ws, view, cx, |tab| {
                tab.finish_hold_progress(&id, request_id, progress)
            });
        });
    })
    .detach();
}

/// Builds the read-only request for the newest stored message page.
pub(super) fn progress_request(profile: &str, stored: &str) -> Option<ProxyRequest> {
    let sid = stored.trim();
    if sid.is_empty() || matches!(sid, "." | "..") {
        return None;
    }
    let profile = percent_encode(profile);
    let query = format!(
        "profile={profile}&limit={PROGRESS_PAGE_LIMIT}&offset=0&order=latest\
         &include_compacted=true&tool_preview_chars=2048"
    );
    Some(ProxyRequest {
        method: "GET".into(),
        path: format!("/api/sessions/{}/messages", percent_encode(sid)),
        query: Some(query),
        ..Default::default()
    })
}

fn read_progress(account: Option<Connection>, stored: &str) -> HoldProgress {
    let page = account.and_then(|account| {
        let request = progress_request(&account.profile, stored)?;
        let response = HttpProxyClient::new(account).ok()?.forward(&request).ok()?;
        (200..=299)
            .contains(&response.status)
            .then(|| serde_json::from_slice::<Value>(&response.body).ok())
            .flatten()
    });
    page.as_ref()
        .map_or(HoldProgress::Failed, HoldProgress::from_page)
}

/// Acknowledges a lost (`unknown`) server-owned queued turn via `prompt.resolve_unknown`.
/// Returns `true` when `id` referred to an `unknown` row (handled, even if the RPC failed).
pub(crate) fn resolve_unknown_queued(ws: &mut WingsWorkspace, id: &str, cx: &mut C<'_>) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let tab = c.tabs.get(idx)?;
        let hidden = matches!(c.phase_for(tab), Phase::Lost | Phase::Connecting);
        if hidden
            || !tab
                .queue
                .canonical
                .find_row(id)
                .is_some_and(|r| r.is_lost())
        {
            crate::live_client::helpers::restore_view_guard(c, prev);
            return None;
        }
        let res = if c.resolve_lost_admission(id) {
            Ok(())
        } else {
            let err = c
                .tabs
                .get(c.selected)
                .map(|t| t.error.clone())
                .unwrap_or_default();
            Err(err)
        };
        Some((prev, res))
    });
    match outcome {
        Some((prev, Ok(()))) => {
            ws.live.last_timeline_rev = None;
            ws.project_client_now(cx);
            restore_guard(prev, cx);
            cx.notify();
            true
        }
        Some((prev, Err(err))) => {
            ws.project_client_now(cx);
            toast_queue_error(ws, &err, cx);
            restore_guard(prev, cx);
            true
        }
        None => false,
    }
}
