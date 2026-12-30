//! Closing and reopening tabs, for live chats and for fixtures.

use std::time::Instant;

use gpui::{BorrowAppContext, Context, Window};
use wings_protocol::core::Client;
use wings_shell::model::{NavDestination, ShellAction, TabItem};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::secret_prompt_modal::close_tab;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::reply_glue;

type WsCx<'a> = Context<'a, WingsWorkspace>;

fn tab_close_targets(ws: &WingsWorkspace, action: &ShellAction) -> Vec<(String, String)> {
    let sh = &ws.shell;
    let can = |t: &TabItem| t.closeable && !sh.is_tab_pinned(t);
    let pair = |t: &TabItem| (t.id.clone(), t.title.clone());
    match action {
        ShellAction::CloseTab(id) => {
            if sh.pinned_tab_ids.contains(id) || sh.tabs.iter().any(|t| t.id == *id && !can(t)) {
                return Vec::new();
            }
            let title = sh
                .tabs
                .iter()
                .find(|t| t.id == *id)
                .map(|t| t.title.clone())
                .unwrap_or_default();
            vec![(id.clone(), title)]
        }
        ShellAction::CloseOtherTabs(keep) if sh.tabs.iter().any(|t| t.id == *keep) => sh
            .visual_tabs()
            .into_iter()
            .filter(|t| t.id != *keep && can(t))
            .map(pair)
            .collect(),
        ShellAction::CloseTabsToRight(id) => {
            let ord = sh.visual_tabs();
            ord.iter()
                .position(|t| t.id == *id)
                .map_or_else(Vec::new, |p| {
                    ord[p + 1..]
                        .iter()
                        .copied()
                        .filter(|t| can(t))
                        .map(pair)
                        .collect()
                })
        }
        _ => Vec::new(),
    }
}

/// Captures reply scopes for tabs about to be closed by a tab-close [`ShellAction`].
pub(crate) fn capture_closing_tab_scopes(
    ws: &WingsWorkspace,
    action: &ShellAction,
) -> Vec<reply_glue::CapturedTabScope> {
    tab_close_targets(ws, action)
        .into_iter()
        .map(|(id, _)| reply_glue::capture_tab_scope(ws, &id))
        .collect()
}

/// Applies `CloseTab`, `CloseOtherTabs`, or `CloseTabsToRight` in live and fixture modes.
/// Returns `true` when `sync_live_after` already notified.
pub(crate) fn close_tabs_action(
    ws: &mut WingsWorkspace,
    action: &ShellAction,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    let targets = tab_close_targets(ws, action);
    ws.shell.tab_context_menu = None;
    if targets.is_empty() {
        return false;
    }
    if ws.is_live_mode() && cx.has_global::<Pcg>() {
        return close_targets(ws, targets, w, cx);
    }
    for (id, _) in &targets {
        crate::voice_ctrl::cancel_if_active_tab(ws, id);
    }
    let changed = match action {
        ShellAction::CloseTab(id) => ws.shell.close_tab(id),
        ShellAction::CloseOtherTabs(id) => ws.shell.close_other_tabs(id) > 0,
        ShellAction::CloseTabsToRight(id) => ws.shell.close_tabs_to_right(id) > 0,
        _ => false,
    };
    if changed {
        let next = ws.shell.active_tab().map(|t| t.id.clone());
        ws.workspace
            .select_session(next.as_deref(), Some(&mut ws.shell));
    }
    false
}

/// Closes `targets` of a live window. Quiet ones go at once; the working ones are asked about.
fn close_targets(
    ws: &mut WingsWorkspace,
    targets: Vec<(String, String)>,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    let client = &cx.global::<Pcg>().0;
    let view = |id: &str| ws.live.tab_view_ids.get(id).copied();
    let other = |id: &str| {
        view(id).is_some_and(|v| crate::window_tabs::view_held(cx.entity_id(), v, true, cx))
    };
    let can =
        |(id, _): &(String, String)| other(id) || view(id).is_some_and(|v| client.can_close(v));
    let works = |(id, _): &(String, String)| {
        !other(id) && view(id).is_some_and(|v| client.asks_to_close(v))
    };
    let (working, quiet): (Vec<_>, Vec<_>) = targets.into_iter().filter(can).partition(works);
    let closed = close_views(ws, quiet, w, cx);
    close_tab::ask(ws, working, w, cx);
    closed
}

/// Closes a working tab after the user said yes.
pub(crate) fn close_working_tab(
    ws: &mut WingsWorkspace,
    tab: (String, String),
    w: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let scope = reply_glue::capture_tab_scope(ws, &tab.0);
    close_views(ws, vec![tab], w, cx);
    reply_glue::remove_captured_scope(ws, scope, cx);
    reply_glue::sync_active(ws, cx);
}

/// Closes every closeable tab of the window.
pub(crate) fn close_all_tabs(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut WsCx<'_>) {
    let tabs = ws.shell.visual_tabs().into_iter();
    let can = |t: &&TabItem| t.closeable && !ws.shell.is_tab_pinned(t);
    let targets: Vec<_> = tabs
        .filter(can)
        .map(|t| (t.id.clone(), t.title.clone()))
        .collect();
    if ws.is_live_mode() && cx.has_global::<Pcg>() {
        close_targets(ws, targets, w, cx);
        return;
    }
    for (id, _) in targets {
        ws.handle_shell_action(ShellAction::CloseTab(id), w, cx);
    }
}

/// Skips flushing when this window's active tab is shared with another window and has no local
/// edit since its last snapshot, so a stale empty/older composer never overwrites a peer's draft.
pub(crate) fn flush_draft_unless_clean_shared(
    ws: &mut WingsWorkspace,
    active: Option<u64>,
    cx: &mut WsCx<'_>,
) {
    let owner = ws
        .chat_owner
        .as_ref()
        .map_or(cx.entity_id(), |o| o.window.entity_id());
    let clean_shared = active.is_some_and(|v| {
        let text = &ws.workspace.composer.text;
        let synced = match &ws.live_draft {
            Some((pg, pv, p)) => (*pg, *pv) == (ws.live.connection_generation, v) && p == text,
            None => text.is_empty(),
        };
        crate::window_tabs::view_held(owner, v, true, cx)
            && synced
            && ws.composer_input.read(cx).text() == *text
    });
    if !clean_shared {
        ws.flush_live_draft_now(cx);
    }
}

/// Flushes every live composer owned by `ws`: all mounted split panes (front
/// pane last, deterministically ordered) when split, otherwise `ws` itself.
pub(crate) fn flush_window_drafts(ws: &mut WingsWorkspace, cx: &mut WsCx<'_>) {
    let front = ws.front_chat();
    let panes = ws
        .live
        .splits
        .as_ref()
        .and_then(|s| s.host.as_ref())
        .map(|host| {
            let mut list = host.panes();
            list.sort_by_key(|(v, _)| (Some(*v) == front, *v));
            list
        });
    if let Some(panes) = panes {
        for (view, chat) in panes {
            chat.update(cx, |chat, cx| {
                flush_draft_unless_clean_shared(chat, Some(view), cx);
            });
        }
        return;
    }
    let active = crate::workspace::draft_store::displayed_view_id(ws);
    flush_draft_unless_clean_shared(ws, active, cx);
}

/// Flushes every live composer, saved window layout, and pending draft/unsent
/// queue synchronously before the app exits.
pub(crate) fn flush_all_before_exit(cx: &mut gpui::App) {
    for win in cx.windows() {
        if let Some(handle) = win.downcast::<WingsWorkspace>() {
            let _ = handle.update(cx, |ws, _, cx| flush_window_drafts(ws, cx));
        }
    }
    crate::window_tabs::flush(cx);
    crate::unsent_glue::save(cx);
    crate::unsent_glue::finish_writes(cx);
    let _ = crate::workspace::draft_store::restart_saved(cx);
}

fn close_views(
    ws: &mut WingsWorkspace,
    targets: Vec<(String, String)>,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    if targets.is_empty() {
        return false;
    }
    for (id, _) in &targets {
        crate::voice_ctrl::cancel_if_active_tab(ws, id);
    }
    let ids: Vec<String> = targets.iter().map(|(id, _)| id.clone()).collect();
    let active_tab = ws.shell.active_tab().map(|t| t.id.clone());
    let active_view = active_tab
        .as_deref()
        .and_then(|id| ws.live.tab_view_ids.get(id).copied());
    let closing_active = active_tab
        .as_deref()
        .is_some_and(|id| ids.iter().any(|c| c == id));
    flush_draft_unless_clean_shared(ws, active_view, cx);
    crate::window_tabs::step_off(ws, &ids, cx);
    let (mut closed_any, mut released_any) = (false, false);
    for (id, title) in targets {
        let Some(vid) = ws.live.tab_view_ids.get(&id).copied() else {
            continue;
        };
        let closed = if crate::window_tabs::release(vid, &id, cx) {
            released_any = true;
            true
        } else {
            cx.update_global::<Pcg, _>(|g, _| {
                reply_glue::close_tab_clearing_reply(&mut g.0, vid, true);
                g.0.index_of(vid).is_none()
            })
        };
        if closed {
            closed_any = true;
            ws.shell.record_closed_tab(id, title);
        }
    }
    if released_any {
        ws.live.last_projection_key = None;
    }
    if closed_any {
        let saved = if !closing_active && let Some(keep) = active_view {
            cx.update_global::<Pcg, _>(|g, _| {
                crate::live_client::helpers::focus_view_guard(&mut g.0, keep)
            })
            .and_then(|(_, prev)| prev)
        } else {
            None
        };
        let was_split = ws.showing_split();
        ws.sync_live_after(w, cx);
        if saved.is_some() {
            cx.update_global::<Pcg, _>(|g, _| {
                crate::live_client::helpers::restore_view_guard(&mut g.0, saved)
            });
        }
        if was_split && ws.shell.active_nav.is_native() && (closing_active || !ws.showing_split()) {
            ws.focus_composer(w, cx);
        }
    }
    closed_any
}

/// Applies `ShellAction::ReopenClosedTab` in live and fixture modes.
/// Returns `true` when navigation already notified.
pub(crate) fn reopen_closed_tab(
    ws: &mut WingsWorkspace,
    w: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    ws.shell.tab_context_menu = None;
    if crate::right_panel::keys::reopen_last(ws, w, cx) || ws.shell.closed_tabs.is_empty() {
        return false;
    }
    if ws.is_live_mode() && cx.has_global::<Pcg>() {
        if !ws.is_live_online(cx) {
            return false;
        }
        let Some(entry) =
            std::iter::from_fn(|| ws.shell.closed_tabs.pop()).find(|e| !e.id.trim().is_empty())
        else {
            return false;
        };
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
        crate::voice_ctrl::cancel_if_tab_changes(ws, &entry.id);
        let active_view = ws
            .shell
            .active_tab()
            .and_then(|t| ws.live.tab_view_ids.get(&t.id).copied());
        flush_draft_unless_clean_shared(ws, active_view, cx);
        if let Some(vid) = crate::window_tabs::reattach_shared(&entry.id, cx) {
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(i) = g.0.index_of(vid) {
                    g.0.select(i);
                }
            });
            crate::live_client::helpers::redraw_windows(Some(cx.entity_id()), false, cx);
            ws.live.last_projection_key = None;
            ws.sync_live_after(w, cx);
        } else if let Some(vid) = ws.live.tab_view_ids.get(&entry.id).copied() {
            cx.update_global::<Pcg, _>(|g, _| {
                if let Some(i) = g.0.index_of(vid) {
                    g.0.select(i);
                }
            });
            ws.sync_live_after(w, cx);
        } else {
            let snap = |c: &Client| {
                let t = c.tabs.get(c.selected);
                (
                    c.tabs.len(),
                    c.selected,
                    t.map(|x| (x.view_id, x.binding, x.chat.stored.len(), x.draft.len())),
                )
            };
            let reopened = cx.update_global::<Pcg, _>(|g, _| {
                let before = snap(&g.0);
                g.0.reopen_chat(None, &entry.id);
                snap(&g.0) != before
            });
            if reopened {
                ws.sync_live_after(w, cx);
            } else if !entry.id.starts_with("view-") {
                let _ = ws.open_in_new_tab(entry.id, w, cx);
            }
        }
    } else {
        let prev = ws.shell.active_tab().map(|t| t.id.clone());
        let Some(entry) = ws.shell.reopen_closed_tab() else {
            return false;
        };
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
        if prev.as_deref() != Some(entry.id.as_str()) {
            ws.cancel_voice();
        }
        ws.workspace
            .select_session(Some(&entry.id), Some(&mut ws.shell));
        ws.workspace.transcript.error_banner = None;
    }
    if !ws.shell.active_nav.is_native() {
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        return true;
    }
    false
}
