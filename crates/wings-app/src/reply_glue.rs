//! Owner-scoped quote-reply state, action wiring, submit/reject recovery, and jump-to-reply
//! helpers for [`crate::workspace::WingsWorkspace`].
//!
//! Matches Hermes Desktop `6ecdb1f5`:
//! - `apps/desktop/src/store/reply-target.ts` (per-scope map, migration on scope rotation)
//! - `apps/desktop/src/app/chat/composer/hooks/use-composer-submit.ts` (clear on send, restore on reject)
//! - `apps/desktop/src/app/chat/composer/busy-submit-state.ts` (queue instead of steer when quoting)
//! - `apps/desktop/src/lib/reply-jump.ts` (row-id then message-id jump resolution)

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock, Weak};

use gpui::{App, BorrowAppContext, Context, Global, Window};
use wings_protocol::core::{Client, ReplyTo, Tab};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_transcript::{find_reply_target_index, reply_excerpt};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{displayed_tab, focus_displayed_view_guard, restore_view_guard};
use crate::live_project_rows::project_reply_preview;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{WingsWorkspace, selection_glue, workspace_scroll};

const MAX_REPLY_SCOPES: usize = 256;
const SYNTHETIC_ROW_ID_PREFIX: &str = "history-synthetic-reply-row-";

type ProxyWeak = Weak<RwLock<Option<HttpProxyClient>>>;
type C<'a> = Context<'a, WingsWorkspace>;

/// In-memory per-scope pending quote-reply map for a single workspace owner.
///
/// Mirrors `store/reply-target.ts:66-121`: keys are composer scope identifiers
/// (`"<profile>:<session_id>"` or `"<profile>:view-<view_id>"` for blank tabs), and
/// `view_scopes` tracks each live tab's most recent scope so `session_id` rotation
/// migrates the pending quote without losing it or overwriting an existing target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReplyScopeMap {
    targets: HashMap<String, ReplyTo>,
    view_scopes: HashMap<u64, String>,
}

impl ReplyScopeMap {
    /// Returns the pending reply stored for `scope`, if any.
    pub(crate) fn get(&self, scope: &str) -> Option<&ReplyTo> {
        (!scope.is_empty())
            .then(|| self.targets.get(scope))
            .flatten()
    }

    /// Inserts or replaces the pending reply for `scope`, returning `true` when changed.
    pub(crate) fn set(&mut self, scope: &str, target: ReplyTo) -> bool {
        if scope.is_empty() {
            return false;
        }
        if self.targets.get(scope) == Some(&target) {
            return false;
        }
        if !self.targets.contains_key(scope)
            && self.targets.len() >= MAX_REPLY_SCOPES
            && let Some(evict) = self.targets.keys().min().cloned()
        {
            self.targets.remove(&evict);
        }
        self.targets.insert(scope.to_owned(), target);
        true
    }

    /// Removes and returns the pending reply for `scope`, if any.
    pub(crate) fn remove(&mut self, scope: &str) -> Option<ReplyTo> {
        (!scope.is_empty())
            .then(|| self.targets.remove(scope))
            .flatten()
    }

    /// Restores `target` for `scope` only when no newer quote has been installed
    /// (`use-composer-submit.ts:232-236`).
    pub(crate) fn restore_if_absent(&mut self, scope: &str, target: ReplyTo) -> bool {
        if scope.is_empty() || self.targets.contains_key(scope) {
            return false;
        }
        self.set(scope, target)
    }

    /// Moves a pending reply from `from` to `to` when a tab's scope key rotates.
    ///
    /// Always removes `from` when present; an existing quote at `to` wins
    /// (`store/reply-target.ts:99-121`).
    pub(crate) fn migrate(&mut self, from: &str, to: &str) -> bool {
        if from.is_empty() || to.is_empty() || from == to {
            return false;
        }
        let Some(target) = self.targets.remove(from) else {
            return false;
        };
        if !self.targets.contains_key(to) {
            self.set(to, target);
        }
        true
    }

    /// Associates `view_id` with `scope`, migrating any prior scope bound to that view.
    pub(crate) fn bind_view(&mut self, view_id: u64, scope: &str) -> bool {
        if scope.is_empty() {
            return false;
        }
        let prev = self.view_scopes.insert(view_id, scope.to_owned());
        prev.as_deref()
            .is_some_and(|old| old != scope && self.migrate(old, scope))
    }

    /// Drops `view_id` and removes its scope's pending reply when no other live view shares it.
    pub(crate) fn remove_view(&mut self, view_id: u64) -> Option<ReplyTo> {
        let scope = self.view_scopes.remove(&view_id)?;
        let shared = self.view_scopes.values().any(|s| s == &scope);
        (!shared).then(|| self.targets.remove(&scope)).flatten()
    }

    /// Removes every tracked view absent from `live_views` along with unreferenced targets.
    pub(crate) fn retain_views(&mut self, live_views: &HashSet<u64>) {
        let stale: Vec<u64> = self
            .view_scopes
            .keys()
            .copied()
            .filter(|vid| !live_views.contains(vid))
            .collect();
        for vid in stale {
            self.remove_view(vid);
        }
    }

    /// Clears all pending replies and view bindings (disconnect / reset).
    pub(crate) fn clear(&mut self) {
        self.targets.clear();
        self.view_scopes.clear();
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
}

struct OwnerReplies {
    owner: ProxyWeak,
    conn_gen: u64,
    live_mode: bool,
    last_scope: Option<String>,
    map: ReplyScopeMap,
}

impl OwnerReplies {
    fn sync_epoch(&mut self, ws: &WingsWorkspace) {
        let live = ws.is_live_mode();
        if self.conn_gen != ws.live.connection_generation || self.live_mode != live {
            self.map.clear();
            clear_message_tops(ws);
            self.conn_gen = ws.live.connection_generation;
            self.live_mode = live;
            self.last_scope = None;
        }
    }

    fn note_scope(&mut self, ws: &WingsWorkspace, next: Option<&str>) {
        if self.last_scope.as_deref() != next || next.is_none() {
            clear_message_tops(ws);
            self.last_scope = next.map(str::to_owned);
        }
    }
}

/// GPUI `App`-scoped (never a Rust `static`) table of owner-scoped [`ReplyScopeMap`]s.
///
/// Keyed by each workspace's unique `LiveState::http_client` allocation and guarded by a
/// [`ProxyWeak`] so closed workspaces are evicted automatically on subsequent access.
#[derive(Default)]
struct ReplyStore(RefCell<HashMap<usize, OwnerReplies>>);

impl Global for ReplyStore {}

/// Snapshot of a tab's reply scope captured immediately before processing `CloseTab`.
pub(crate) enum CapturedTabScope {
    LiveView(u64),
    Scope { raw_id: String, key: String },
}

fn owner_key(ws: &WingsWorkspace) -> usize {
    Arc::as_ptr(&ws.live.http_client) as usize
}

fn norm_profile(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default"
    } else {
        trimmed
    }
}

/// Returns the stable composer scope key for `tab` (`"<profile>:<session_id>"` when bound,
/// otherwise `"<profile>:view-<view_id>"`).
pub(crate) fn tab_scope_key(tab: &Tab) -> String {
    let profile = norm_profile(&tab.profile);
    let sid = [tab.chat.stored.as_str(), tab.chat.id.as_str()]
        .into_iter()
        .find(|s| !s.is_empty());
    match sid {
        Some(id) => format!("{profile}:{id}"),
        None => format!("{profile}:view-{}", tab.view_id),
    }
}

fn fixture_scope_key(ws: &WingsWorkspace) -> Option<String> {
    let id = ws
        .workspace
        .active_session_id
        .as_deref()
        .or_else(|| ws.shell.active_tab().map(|t| t.id.as_str()))
        .filter(|s| !s.is_empty())?;
    Some(format!(
        "{}:{id}",
        norm_profile(&ws.workspace.active_profile)
    ))
}

fn with_owner_mut<R>(
    ws: &WingsWorkspace,
    cx: &mut App,
    f: impl FnOnce(&mut OwnerReplies) -> R,
) -> R {
    let key = owner_key(ws);
    cx.update_default_global::<ReplyStore, _>(|store, _| {
        let mut map = store.0.borrow_mut();
        map.retain(|_, entry| entry.owner.strong_count() > 0);
        let entry = map.entry(key).or_insert_with(|| OwnerReplies {
            owner: Arc::downgrade(&ws.live.http_client),
            conn_gen: ws.live.connection_generation,
            live_mode: ws.is_live_mode(),
            last_scope: None,
            map: ReplyScopeMap::default(),
        });
        entry.sync_epoch(ws);
        f(entry)
    })
}

fn reconcile_live(
    map: &mut ReplyScopeMap,
    client: &Client,
    displayed: Option<u64>,
) -> (Option<String>, Option<ReplyTo>) {
    let mut live_views = HashSet::with_capacity(client.tabs.len());
    for tab in &client.tabs {
        live_views.insert(tab.view_id);
        let scope = tab_scope_key(tab);
        map.bind_view(tab.view_id, &scope);
        match tab.pending_reply() {
            Some(reply) => {
                map.set(&scope, reply.clone());
            }
            None => {
                map.remove(&scope);
            }
        }
    }
    map.retain_views(&live_views);
    let Some(active) = displayed_tab(client, displayed) else {
        return (None, None);
    };
    let scope = tab_scope_key(active);
    let pending = map.get(&scope).cloned();
    (Some(scope), pending)
}

fn tops_scope_key(ws: &WingsWorkspace) -> Option<String> {
    let scope = fixture_scope_key(ws)?;
    let mode = if ws.is_live_mode() { "live" } else { "fix" };
    Some(format!("{mode}:{}:{scope}", ws.live.connection_generation))
}

fn clear_message_tops(ws: &WingsWorkspace) {
    ws.workspace.transcript.message_tops.borrow_mut().clear();
    *ws.workspace.transcript.message_tops_scope.borrow_mut() = None;
}

/// Clears cached `message_tops` whenever the active mode, epoch, session, or live tab no
/// longer matches the scope recorded during render — even before `ReplyStore` is initialized.
fn clear_stale_message_tops_in(ws: &WingsWorkspace, cx: &App) {
    let Some(ws_scope) = tops_scope_key(ws) else {
        clear_message_tops(ws);
        return;
    };
    let recorded = ws.workspace.transcript.message_tops_scope.borrow().clone();
    if recorded.as_deref() != Some(ws_scope.as_str()) {
        clear_message_tops(ws);
        return;
    }
    if ws.is_live_mode()
        && let Some(global) = cx.try_global::<Pcg>()
    {
        let live_scope = displayed_tab(&global.0, displayed_view_id(ws)).map(tab_scope_key);
        if live_scope.is_none() || live_scope != fixture_scope_key(ws) {
            clear_message_tops(ws);
        }
    }
}

/// Stamps `message_tops_scope` before building the transcript, clearing stale entries first
/// whenever the owning scope changed or became empty.
pub(crate) fn prepare_message_tops_for_render(ws: &WingsWorkspace) {
    let cur = tops_scope_key(ws);
    let mut slot = ws.workspace.transcript.message_tops_scope.borrow_mut();
    if *slot != cur || cur.is_none() {
        ws.workspace.transcript.message_tops.borrow_mut().clear();
        *slot = cur;
    }
}

/// Returns `true` when cached `message_tops` belong to `ws`'s current mode, epoch, and scope.
pub(crate) fn has_matching_tops_scope(ws: &WingsWorkspace) -> bool {
    tops_scope_key(ws).is_some_and(|cur| {
        ws.workspace
            .transcript
            .message_tops_scope
            .borrow()
            .as_deref()
            == Some(cur.as_str())
    })
}

/// Clears `view_id`'s transient composer draft quote before closing it so `Client::closed`
/// cannot resurrect a closed tab's draft quote when reopened, preserving an open queued edit's
/// own quote and restoring the removed quote if `Client::close` declined to close.
pub(crate) fn close_tab_clearing_reply(client: &mut Client, view_id: u64, working: bool) {
    let Some(idx) = client.index_of(view_id) else {
        return;
    };
    let prev = client.tabs[idx].replace_draft_reply_raw(None);
    if working {
        client.close_confirmed(idx);
    } else {
        client.close(idx);
    }
    if let Some(reply) = prev
        && let Some(still) = client.index_of(view_id)
    {
        let _ = client.tabs[still].replace_draft_reply_raw(Some(reply));
    }
}

/// Captures the scope of `tab_id` before `ShellAction::CloseTab` removes it.
pub(crate) fn capture_tab_scope(ws: &WingsWorkspace, tab_id: &str) -> CapturedTabScope {
    if ws.is_live_mode()
        && let Some(view_id) = ws.live.tab_view_ids.get(tab_id).copied()
    {
        return CapturedTabScope::LiveView(view_id);
    }
    CapturedTabScope::Scope {
        raw_id: tab_id.to_owned(),
        key: format!("{}:{tab_id}", norm_profile(&ws.workspace.active_profile)),
    }
}

/// Removes a previously captured tab's pending reply once the tab is no longer open.
pub(crate) fn remove_captured_scope(ws: &WingsWorkspace, captured: CapturedTabScope, cx: &mut App) {
    let still_open = match &captured {
        CapturedTabScope::LiveView(vid) => cx
            .try_global::<Pcg>()
            .is_some_and(|g| g.0.tabs.iter().any(|t| t.view_id == *vid)),
        CapturedTabScope::Scope { raw_id, .. } => ws.shell.tabs.iter().any(|t| t.id == *raw_id),
    };
    if still_open {
        return;
    }
    with_owner_mut(ws, cx, |entry| match captured {
        CapturedTabScope::LiveView(vid) => {
            entry.map.remove_view(vid);
        }
        CapturedTabScope::Scope { key, .. } => {
            entry.map.remove(&key);
        }
    });
}

/// Reconciles `ws`'s owner-scoped reply map and `composer.pending_reply` after tab/session/mode
/// transitions, clearing cached `MessageTops` when the active scope changes.
pub(crate) fn sync_active(ws: &mut WingsWorkspace, cx: &mut App) {
    clear_stale_message_tops_in(ws, cx);
    let (scope, pending) = if ws.is_live_mode() {
        let displayed = displayed_view_id(ws);
        let missing_tab = cx
            .try_global::<Pcg>()
            .is_some_and(|g| displayed_tab(&g.0, displayed).is_none());
        let Some(store) = cx.try_global::<ReplyStore>() else {
            if missing_tab {
                ws.workspace.composer.pending_reply = None;
            }
            return;
        };
        let mut guard = store.0.borrow_mut();
        guard.retain(|_, entry| entry.owner.strong_count() > 0);
        let Some(entry) = guard.get_mut(&owner_key(ws)) else {
            if missing_tab {
                ws.workspace.composer.pending_reply = None;
            }
            return;
        };
        entry.sync_epoch(ws);
        let (scope, pending) = cx.try_global::<Pcg>().map_or((None, None), |g| {
            reconcile_live(&mut entry.map, &g.0, displayed)
        });
        entry.note_scope(ws, scope.as_deref());
        (scope, pending)
    } else {
        let scope = fixture_scope_key(ws);
        let pending = with_owner_mut(ws, cx, |entry| {
            entry.note_scope(ws, scope.as_deref());
            scope.as_deref().and_then(|s| entry.map.get(s).cloned())
        });
        (scope, pending)
    };
    if ws.is_live_mode() && scope.is_none() {
        ws.workspace.composer.pending_reply = None;
    } else if ws.workspace.composer.pending_reply != pending {
        ws.workspace.composer.pending_reply = pending;
    }
}

/// Read-only-`App` reconciliation invoked during render (`workspace_scroll_hold::sync_gates`)
/// so disconnects, resets, and `Enter` submits keep `ReplyStore` aligned with `Client::tabs`.
pub(crate) fn sync_active_read(ws: &mut WingsWorkspace, cx: &App) {
    clear_stale_message_tops_in(ws, cx);
    let Some(store) = cx.try_global::<ReplyStore>() else {
        return;
    };
    let mut guard = store.0.borrow_mut();
    guard.retain(|_, entry| entry.owner.strong_count() > 0);
    let Some(entry) = guard.get_mut(&owner_key(ws)) else {
        return;
    };
    entry.sync_epoch(ws);
    if !ws.is_live_mode() {
        let scope = fixture_scope_key(ws);
        entry.note_scope(ws, scope.as_deref());
        return;
    }
    let displayed = displayed_view_id(ws);
    let (scope, pending) = cx.try_global::<Pcg>().map_or((None, None), |g| {
        reconcile_live(&mut entry.map, &g.0, displayed)
    });
    entry.note_scope(ws, scope.as_deref());
    if ws.workspace.composer.pending_reply != pending {
        ws.workspace.composer.pending_reply = pending;
    }
}

fn enrich_durable_row_id(rows: &[wings_protocol::core::Row], reply: &mut ReplyTo) -> bool {
    let ephemeral_key = reply
        .message_id
        .as_deref()
        .and_then(|id| id.strip_prefix("row-"))
        .and_then(|raw| raw.parse::<u64>().ok());
    if reply.row_id.is_some() {
        if ephemeral_key.is_some() {
            reply.message_id = None;
        }
        return reply.row_id.is_some_and(|d| d > 0)
            || reply.message_id.as_deref().is_some_and(|s| !s.is_empty());
    }
    let Some(key) = ephemeral_key else {
        return true;
    };
    let Some(dur) = rows
        .iter()
        .find(|r| r.key == key)
        .and_then(|r| r.durable_id)
        .filter(|&d| d > 0)
    else {
        reply.message_id = None;
        return false;
    };
    reply.row_id = Some(dur);
    reply.message_id = None;
    true
}

/// Installs `reply` as the active composer's pending quote target and focuses the composer.
pub(crate) fn start_reply(
    ws: &mut WingsWorkspace,
    mut reply: ReplyTo,
    window: Option<&mut Window>,
    cx: &mut C<'_>,
) {
    reply.excerpt = reply_excerpt(&reply.excerpt);
    let has_anchor =
        reply.message_id.as_deref().is_some_and(|s| !s.is_empty()) || reply.row_id.is_some();
    if reply.excerpt.is_empty() || !has_anchor {
        return;
    }
    if ws.is_live_mode() {
        if !cx.has_global::<Pcg>() {
            return;
        }
        let page = workspace_scroll::timeline_glue::actions::rows(ws, cx);
        let displayed = page
            .and_then(|_| ws.live.last_timeline_rev.map(|t| t.0))
            .or_else(|| displayed_view_id(ws));
        let installed = cx.update_global::<Pcg, _>(|g, _| {
            let idx = match displayed {
                Some(view) => g.0.index_of(view)?,
                None => g.0.selected,
            };
            let tab = g.0.tabs.get_mut(idx)?;
            if !enrich_durable_row_id(page.unwrap_or_else(|| tab.rows()), &mut reply) {
                return None;
            }
            tab.set_pending_reply(Some(reply.clone()));
            Some((tab.view_id, tab_scope_key(tab), reply.clone()))
        });
        let Some((view_id, scope, stored)) = installed else {
            return;
        };
        with_owner_mut(ws, cx, |entry| {
            entry.note_scope(ws, Some(&scope));
            entry.map.bind_view(view_id, &scope);
            entry.map.set(&scope, stored.clone());
        });
        ws.workspace.composer.pending_reply = Some(stored);
    } else {
        let Some(scope) = fixture_scope_key(ws) else {
            return;
        };
        with_owner_mut(ws, cx, |entry| {
            entry.note_scope(ws, Some(&scope));
            entry.map.set(&scope, reply.clone());
        });
        ws.workspace.composer.pending_reply = Some(reply);
    }
    ws.focus_composer_opt(window, cx);
}

/// Cancels the displayed view's pending quote target and projects the resulting
/// tab state under a single view guard, returning `true` when one was cleared.
pub(crate) fn cancel_reply_and_sync(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> bool {
    let prev = if ws.is_live_mode() && cx.has_global::<Pcg>() {
        let displayed = displayed_view_id(ws);
        let Some(prev) = cx.update_global::<Pcg, _>(|g, _| {
            focus_displayed_view_guard(&mut g.0, displayed).map(|(_, p)| p)
        }) else {
            return false;
        };
        prev
    } else {
        None
    };
    let cleared = cancel_reply(ws, cx);
    if cleared {
        crate::queue_glue::sync_after_cancel_reply(ws, cx);
    }
    if prev.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
    cleared
}

/// Clears the displayed composer's pending quote target, returning `true` when one was cleared.
pub(crate) fn cancel_reply(ws: &mut WingsWorkspace, cx: &mut App) -> bool {
    if ws.is_live_mode() {
        if !cx.has_global::<Pcg>() {
            return ws.workspace.composer.pending_reply.take().is_some();
        }
        let displayed = displayed_view_id(ws);
        let tab_info = cx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
            let Some(tab) = c.tabs.get_mut(idx) else {
                restore_view_guard(c, prev);
                return None;
            };
            let had = tab.clear_pending_reply().is_some();
            let info = (tab.view_id, tab_scope_key(tab), had);
            restore_view_guard(c, prev);
            Some(info)
        });
        let Some((view_id, scope, had)) = tab_info else {
            return false;
        };
        let mut cleared = ws.workspace.composer.pending_reply.take().is_some() || had;
        with_owner_mut(ws, cx, |entry| {
            entry.map.bind_view(view_id, &scope);
            cleared |= entry.map.remove(&scope).is_some();
        });
        cleared
    } else {
        let mut cleared = ws.workspace.composer.pending_reply.take().is_some();
        if let Some(scope) = fixture_scope_key(ws) {
            with_owner_mut(ws, cx, |entry| {
                cleared |= entry.map.remove(&scope).is_some();
            });
        }
        cleared
    }
}

/// Scrolls the transcript to the message referenced by `target_id` (matching rendered IDs
/// directly, or resolving synthetic durable row anchors against the active live tab).
/// The stored row a reply names whose message was not loaded when it was drawn.
pub(crate) fn synthetic_row(target_id: &str) -> Option<u64> {
    let row = target_id
        .strip_prefix(SYNTHETIC_ROW_ID_PREFIX)?
        .parse()
        .ok();
    row.filter(|&d| d > 0)
}

pub(crate) fn jump_to_reply(ws: &mut WingsWorkspace, target_id: &str, cx: &mut C<'_>) {
    if target_id.is_empty() {
        return;
    }
    let msgs = &ws.workspace.transcript.messages;
    let resolved = find_reply_target_index(msgs, target_id).or_else(|| {
        let dur = synthetic_row(target_id)?;
        let tab = workspace_scroll::older::displayed_tab(ws, cx)?;
        let rows =
            workspace_scroll::timeline_glue::actions::rows(ws, cx).unwrap_or_else(|| tab.rows());
        let key = rows.iter().find(|r| r.durable_id == Some(dur))?.key;
        find_reply_target_index(msgs, &format!("row-{key}"))
    });
    if let Some(idx) = resolved {
        workspace_scroll::timeline_glue::navigation::wanted::clear_notice(ws, cx);
        clear_stale_message_tops_in(ws, cx);
        workspace_scroll::scroll_to_message_index(ws, idx);
        let resolved_id = ws.workspace.transcript.messages[idx].id.clone();
        let _ = selection_glue::pulse_reply_target(ws, &resolved_id, cx);
        cx.notify();
    } else if ws.workspace.transcript.has_older {
        workspace_scroll::timeline_glue::navigation::wanted::clear_notice(ws, cx);
        workspace_scroll::older::load_reply(ws, target_id, cx);
    } else {
        workspace_scroll::timeline_glue::navigation::wanted::gone(ws, cx);
    }
}

/// Submits the composer draft, attaching any pending quote-reply on the active tab before
/// delegating to `submit_live_draft` (whose `Client::send` queues instead of steering while
/// busy), clearing the quote on send, and restoring it on synchronous rejection.
pub(crate) fn submit_composer(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let input_text = ws.composer_input.read(cx).text().to_owned();
    if ws.workspace.composer.text.is_empty() && !input_text.is_empty() {
        ws.workspace.composer.text = input_text;
    }
    if crate::saved_sidebar::send_later(ws, cx) {
        return;
    }
    let Some(reply) = ws.workspace.composer.pending_reply.clone() else {
        return ws.submit_composer_draft(cx);
    };
    if ws.workspace.composer.send_disabled {
        return;
    }
    if !ws.is_live_mode() {
        submit_fixture_with_reply(ws, reply, cx);
        return;
    }
    submit_live_with_reply(ws, reply, cx);
}

fn submit_fixture_with_reply(ws: &mut WingsWorkspace, reply: ReplyTo, cx: &mut C<'_>) {
    if !ws.workspace.composer.can_submit() {
        return;
    }
    let scope = fixture_scope_key(ws);
    ws.workspace.composer.pending_reply = None;
    if let Some(ref s) = scope {
        with_owner_mut(ws, cx, |entry| {
            entry.map.remove(s);
        });
    }
    let prev_len = ws.workspace.transcript.messages.len();
    ws.submit_composer_draft(cx);
    if ws.workspace.transcript.messages.len() == prev_len {
        let restored = scope.as_deref().is_none_or(|s| {
            with_owner_mut(ws, cx, |entry| {
                entry.map.restore_if_absent(s, reply.clone())
            })
        });
        if restored && ws.workspace.composer.pending_reply.is_none() {
            ws.workspace.composer.pending_reply = Some(reply);
        }
        cx.notify();
        return;
    }
    let empty_durable = HashMap::new();
    let preview = project_reply_preview(
        &reply,
        &ws.workspace.transcript.messages[..prev_len],
        &empty_durable,
        false,
    );
    let pushed_id = ws.workspace.transcript.messages[prev_len].id.clone();
    ws.workspace.transcript.messages[prev_len].reply_to = Some(preview.clone());
    if let Some(sid) = ws.workspace.active_session_id.as_deref()
        && let Some(rec) = ws.workspace.sessions.get_mut(sid)
        && let Some(last) = rec.messages.last_mut()
        && last.id == pushed_id
    {
        last.reply_to = Some(preview);
    }
    cx.notify();
}

fn submit_live_with_reply(ws: &mut WingsWorkspace, reply: ReplyTo, cx: &mut C<'_>) {
    if !cx.has_global::<Pcg>() {
        ws.submit_live_draft(cx);
        return;
    }
    let displayed = displayed_view_id(ws);
    let Some(prev) = cx.update_global::<Pcg, _>(|g, _| {
        focus_displayed_view_guard(&mut g.0, displayed).map(|(_, p)| p)
    }) else {
        return;
    };
    submit_live_with_reply_focused(ws, reply, cx);
    if prev.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
}

fn submit_live_with_reply_focused(ws: &mut WingsWorkspace, reply: ReplyTo, cx: &mut C<'_>) {
    let active = ws
        .can_submit_live(cx)
        .then(|| {
            let g = &cx.global::<Pcg>().0;
            g.tabs.get(g.selected).map(|t| {
                (
                    t.view_id,
                    tab_scope_key(t),
                    t.files.reading() || t.files.is_sending(),
                )
            })
        })
        .flatten();
    let raw = ws.workspace.composer.text.clone();
    let has_body = !raw.trim().is_empty() || !ws.workspace.composer.attachments.is_empty();
    let Some((before_view, scope, _)) = active.filter(|(_, _, loading)| !loading && has_body)
    else {
        ws.submit_live_draft(cx);
        return;
    };
    let was_editing = cx.update_global::<Pcg, _>(|g, _| {
        let Some(tab) = g.0.tabs.get_mut(g.0.selected) else {
            return false;
        };
        if tab.pending_reply() != Some(&reply) {
            tab.set_pending_reply(Some(reply.clone()));
        }
        tab.queue.editing.is_some()
    });
    ws.workspace.composer.pending_reply = None;
    with_owner_mut(ws, cx, |entry| {
        entry.map.bind_view(before_view, &scope);
        entry.map.remove(&scope);
    });
    let admitted = ws.submit_live_draft_admitted(cx);
    let kept = cx.update_global::<Pcg, _>(|g, _| {
        let idx = g.0.index_of(before_view)?;
        let tab = g.0.tabs.get_mut(idx)?;
        let keep_reply = !admitted && (!was_editing || tab.queue.editing.is_some());
        if keep_reply && tab.pending_reply().is_none() {
            tab.set_pending_reply(Some(reply.clone()));
        }
        tab.pending_reply()
            .cloned()
            .map(|r| (tab.view_id, tab_scope_key(tab), r))
    });
    if let Some((view_id, next_scope, restored)) = kept {
        with_owner_mut(ws, cx, |entry| {
            entry.map.bind_view(view_id, &next_scope);
            entry.map.restore_if_absent(&next_scope, restored.clone());
        });
        ws.workspace.composer.pending_reply = Some(restored);
    }
    sync_active(ws, cx);
    cx.notify();
}

#[cfg(test)]
#[path = "reply_glue_tests.rs"]
mod tests;
