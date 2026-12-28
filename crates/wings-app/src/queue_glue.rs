//! Host wiring for composer queueing, mid-turn steering, inline queued-turn editing,
//! per-view queue disclosure state, and `Cmd/Ctrl+Shift+K` drain-next-queued.

use gpui::{BorrowAppContext, Context};
use wings_composer::model::{ComposerAction, ComposerState, QueueUiState, QueuedMessageItem};
use wings_i18n::generated::strings as s;
use wings_protocol::core::queue::{BusyInputMode, is_queue_stuck_error};
use wings_protocol::core::{Client, Phase, Tab};
use wings_shell::model::{NavDestination, ToastTone};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{displayed_tab, focus_displayed_view_guard, restore_view_guard};
use crate::prompt_suggestion_glue::sync_composer_input_suggestion;
use crate::subagent_glue::SubagentPollState;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace_actions::reply_glue;
use crate::workspace_actions::session_actions::prompt_history_glue;

#[path = "queue_glue_hold.rs"]
mod hold;
#[path = "queue_keys.rs"]
pub(crate) mod keys;
pub(crate) use hold::resolve_unknown_queued;

type C<'a> = Context<'a, WingsWorkspace>;

const OFFLINE_TOAST: &str = "Connect to a Hermes server to send messages";
const PREPARING_TITLE: &str = "Preparing attachments";
const PREPARING_BODY: &str = "Wait for attachments to finish loading.";

/// Returns `true` when `action` is handled by the composer queue dispatcher.
pub(crate) fn is_queue_action(action: &ComposerAction) -> bool {
    matches!(
        action,
        ComposerAction::ToggleQueueSection
            | ComposerAction::QueueDraft
            | ComposerAction::SteerDraft
            | ComposerAction::RemoveQueuedMessage(_)
            | ComposerAction::EditQueuedMessage(_)
            | ComposerAction::SaveQueuedEdit
            | ComposerAction::CancelQueuedEdit
            | ComposerAction::ToggleQueuedExpand(_)
            | ComposerAction::ResumeQueue
            | ComposerAction::SteerQueuedMessage(_)
            | ComposerAction::SendQueuedNow(_)
            | ComposerAction::DeliverNextQueued
            | ComposerAction::DrainNextQueued
    ) || hold::decode(action).is_some()
}

/// Projects canonical server-owned rows, optimistic submissions, and local FIFO entries.
pub(crate) fn project_queued_messages(tab: &Tab) -> Vec<QueuedMessageItem> {
    let editing_id = tab.queue.editing_id();
    let waiting = tab.secret_waiting || !tab.chat.questions.is_empty();
    let steer_ready = tab.chat.busy && !tab.chat.id.is_empty() && !waiting;
    let mut out = Vec::with_capacity(tab.queue.total_visible_len());
    for row in tab.queue.canonical.visible_rows() {
        let is_editing = editing_id == Some(row.admission_id.as_str());
        let is_steering = row.steering
            || tab
                .queue
                .steering_ids
                .iter()
                .any(|x| x == &row.admission_id);
        let is_lost = row.is_lost();
        let is_hidden = tab.queue.is_hidden_row(row);
        let preview = if is_hidden {
            s::COMPOSER_HIDDEN_QUEUED.to_owned()
        } else {
            row.preview().to_owned()
        };
        let can_expand = !is_hidden && (preview.len() > 140 || preview.contains('\n'));
        out.push(QueuedMessageItem {
            id: row.admission_id.clone(),
            preview,
            attachment_count: 0,
            can_steer: steer_ready && !is_lost && row.can_steer && !is_editing && !is_steering,
            is_editing,
            is_steering,
            expanded: row.expanded,
            can_expand,
            is_server_owned: true,
            can_replace: !is_lost && !is_hidden && row.can_replace,
            is_lost,
            is_optimistic: false,
            automatic: row.automatic,
            detached_hold: tab.queue.detached_hold_view(&row.admission_id, !tab.retry),
        });
    }
    for opt in &tab.queue.canonical.optimistic {
        let is_hidden = tab.queue.is_hidden_optimistic(opt);
        let preview = if is_hidden {
            s::COMPOSER_HIDDEN_QUEUED.to_owned()
        } else {
            opt.preview().to_owned()
        };
        let can_expand = !is_hidden && (preview.len() > 140 || preview.contains('\n'));
        out.push(QueuedMessageItem {
            id: opt.submission_id.clone(),
            preview,
            attachment_count: opt.attachment_count,
            expanded: opt.expanded,
            can_expand,
            is_server_owned: true,
            is_optimistic: true,
            ..QueuedMessageItem::default()
        });
    }
    out.extend(tab.queue.held.sends.iter().map(|held| {
        let text = held.preview();
        QueuedMessageItem {
            id: held.id.clone(),
            preview: text.unwrap_or(s::COMPOSER_HIDDEN_QUEUED).to_owned(),
            attachment_count: held.attachment_count(),
            ..QueuedMessageItem::default()
        }
    }));
    for entry in &tab.queue.entries {
        let is_editing = editing_id == Some(entry.id.as_str());
        let is_steering = tab.queue.steering_ids.iter().any(|x| x == &entry.id);
        out.push(QueuedMessageItem {
            id: entry.id.clone(),
            preview: entry.preview().to_owned(),
            attachment_count: entry.attachments.len(),
            can_steer: steer_ready && entry.is_steerable() && !is_editing && !is_steering,
            is_editing,
            is_steering,
            expanded: entry.expanded,
            can_expand: entry.can_expand(),
            ..QueuedMessageItem::default()
        });
    }
    out
}

/// Rows that wait for plugins before they are sent.
fn waiting_ids(tab: &Tab) -> Vec<String> {
    let held = &tab.queue.held;
    let entries = tab.queue.entries.iter().map(|e| &e.id);
    let asking = entries.filter(|id| held.is_asking(id));
    let sends = held.sends.iter().map(|h| &h.id);
    sends.chain(asking).cloned().collect()
}

/// Returns `true` when the ghost `Steer` button should be mounted for `tab` (including offline
/// so it renders disabled without shifting layout, matching Desktop `portal-actions.tsx:94`).
pub(crate) fn can_steer_ui(client: &Client, tab: &Tab) -> bool {
    hold::can_steer_ui(client, tab, tab.pending_reply().is_some())
}

/// Projects active-tab queue interaction flags (`editing_id`, `parked`, `paused`, steer, cap).
pub(crate) fn project_queue_ui(client: &Client, tab: &Tab) -> QueueUiState {
    let parked = tab.queue.parked || tab.chat.queue_held;
    QueueUiState {
        editing_id: tab.queue.editing_id().map(str::to_owned),
        parked,
        paused: parked || tab.queue.has_detached_hold() || tab.queue.has_unknown_admission(),
        can_steer_draft: hold::can_steer_ui(client, tab, tab.pending_reply().is_some()),
        card_waiting: tab.secret_waiting || !tab.chat.questions.is_empty(),
        full: hold::queue_blocked(client, tab),
        waiting: waiting_ids(tab),
    }
}

/// Syncs `composer.queue_expanded` when switching between live tab views and updates `queue_ui`.
pub(crate) fn sync_queue_projection(
    client: &Client,
    tab: &Tab,
    polls: &mut SubagentPollState,
    composer: &mut ComposerState,
) {
    if polls.queue_expanded_by_view.len() > 64 {
        polls
            .queue_expanded_by_view
            .retain(|vid, _| client.tabs.iter().any(|t| t.view_id == *vid));
    }
    if polls.last_queue_view != Some(tab.view_id) {
        polls.last_queue_view = Some(tab.view_id);
        composer.queue_expanded = polls
            .queue_expanded_by_view
            .get(&tab.view_id)
            .copied()
            .unwrap_or(false);
    }
    let ui = project_queue_ui(client, tab);
    if composer.queue_ui != ui {
        composer.queue_ui = ui;
    }
}

/// Records the active tab's current `queue_expanded` flag after a user toggle.
pub(crate) fn record_queue_expanded(ws: &mut WingsWorkspace, cx: &Context<WingsWorkspace>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let displayed = displayed_view_id(ws);
    let g = &cx.global::<Pcg>().0;
    if let Some(tab) = displayed_tab(g, displayed) {
        let expanded = ws.workspace.composer.queue_expanded;
        ws.live.subagent_polls.last_queue_view = Some(tab.view_id);
        ws.live
            .subagent_polls
            .queue_expanded_by_view
            .insert(tab.view_id, expanded);
    }
}

/// Promotes the oldest held failed submission into the active live composer when
/// empty and idle, returning `true` when restored (never auto-submits).
pub(crate) fn promote_failed_submission_if_empty(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> bool {
    if !ws.is_live_mode()
        || !cx.has_global::<Pcg>()
        || !ws.workspace.composer.text.is_empty()
        || !ws.workspace.composer.attachments.is_empty()
        || ws.workspace.composer.pending_reply.is_some()
        || ws.workspace.composer.editing_message.is_some()
        || ws.workspace.composer.queue_ui.editing_id.is_some()
    {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let has_failed = cx
        .try_global::<Pcg>()
        .and_then(|g| displayed_tab(&g.0, displayed))
        .is_some_and(Tab::has_failed_submissions);
    if !has_failed {
        return false;
    }
    let restored = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let tab = c.tabs.get_mut(idx)?;
        if tab.promote_failed_submission() {
            Some((prev, tab.view_id, tab.draft.clone()))
        } else {
            restore_view_guard(c, prev);
            None
        }
    });
    let Some((prev, vid, draft)) = restored else {
        return false;
    };
    sync_after_swap(ws, vid, draft, cx);
    restore_guard(prev, cx);
    true
}

pub(crate) fn sync_after_cancel_reply(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    if !ws.is_live_mode() {
        return;
    }
    let prev = if cx.has_global::<Pcg>() {
        let displayed = displayed_view_id(ws);
        let Some(prev) = cx.update_global::<Pcg, _>(|g, _| {
            focus_displayed_view_guard(&mut g.0, displayed).map(|(_, p)| p)
        }) else {
            return;
        };
        prev
    } else {
        None
    };
    if !promote_failed_submission_if_empty(ws, cx) {
        ws.project_client_now(cx);
        reply_glue::sync_active(ws, cx);
    }
    restore_guard(prev, cx);
}

/// Refreshes `queue_ui.can_steer_draft` immediately after a busy-turn composer keystroke,
/// and promotes a held failed submission if the composer just became empty.
pub(crate) fn refresh_busy_steer_flag(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let _ = promote_failed_submission_if_empty(ws, cx);
    if !ws.workspace.composer.busy || !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let displayed = displayed_view_id(ws);
    let c = &cx.global::<Pcg>().0;
    let Some(tab) = displayed_tab(c, displayed) else {
        return;
    };
    let has_reply = ws.workspace.composer.pending_reply.is_some() || tab.pending_reply().is_some();
    let blocked = hold::queue_blocked(c, tab);
    ws.workspace.composer.queue_ui.can_steer_draft = hold::can_steer_ui(c, tab, has_reply);
    ws.workspace.composer.queue_ui.full = blocked;
}

/// Records a non-empty, non-edit submitted/queued/steered prompt in both local and shared history.
pub(crate) fn record_input_history(ws: &mut WingsWorkspace, text: &str, cx: &mut C<'_>) {
    if text.trim().is_empty() {
        return;
    }
    ws.composer_input.update(cx, |input, _| {
        if !input.is_single_line() && !input.is_masked() {
            input.prompt_history_mut().push(text);
        }
    });
    prompt_history_glue::record_submitted(ws, text, cx);
}

/// Surfaces a queue-related protocol error string as a sanitized toast.
pub(crate) fn toast_queue_error(ws: &mut WingsWorkspace, err: &str, cx: &mut C<'_>) {
    let trimmed = err.trim();
    if trimmed.is_empty() {
        return;
    }
    if is_queue_stuck_error(trimmed) {
        ws.push_toast(
            s::COMPOSER_QUEUE_STUCK_TITLE,
            Some(s::COMPOSER_QUEUE_STUCK_BODY.into()),
            ToastTone::Danger,
        );
    } else if let Some(msg) = ws.sanitize_toast_err(trimmed, cx) {
        ws.push_toast(&msg, None, ToastTone::Neutral);
    }
    cx.notify();
}

fn attachments_loading(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> bool {
    let displayed = displayed_view_id(ws);
    cx.try_global::<Pcg>()
        .and_then(|g| displayed_tab(&g.0, displayed))
        .is_some_and(|t| t.files.reading() || t.files.is_sending())
}

fn sync_composer_text_from_input(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> String {
    // A queue swap can run before GPUI delivers the last committed change.
    ws.flush_pending_input(cx);
    let input_text = ws.composer_input.read(cx).text().to_owned();
    if ws.workspace.composer.text.is_empty() && !input_text.is_empty() {
        ws.workspace.composer.text = input_text;
    }
    ws.workspace.composer.text.clone()
}

fn dismiss_popovers(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    ws.workspace
        .composer
        .apply_action(ComposerAction::DismissMenu);
    if ws.workspace.composer.dismiss_completions() {
        sync_composer_input_suggestion(ws, cx);
    }
}

fn sync_after_swap(ws: &mut WingsWorkspace, view_id: u64, draft: String, cx: &mut C<'_>) {
    ws.set_live_draft_snapshot(Some(view_id), draft, cx);
    ws.live.last_timeline_rev = None;
    ws.project_client_now(cx);
    let reply = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.tabs.get(g.0.selected))
        .and_then(|t| t.pending_reply().cloned());
    ws.workspace.composer.pending_reply = reply;
    reply_glue::sync_active(ws, cx);
    hold::notify_shared(view_id, cx);
    cx.notify();
}

fn restore_guard(prev: Option<u64>, cx: &mut C<'_>) {
    if prev.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
}

/// Sends `session.stop` against this window's displayed view, keeping the guard
/// active across immediate projection before restoring `client.selected`.
pub(crate) fn stop_live_turn(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    let displayed = displayed_view_id(ws);
    let Some((view, prev, waits)) = cx.update_global::<Pcg, _>(|g, _| {
        let (idx, prev) = focus_displayed_view_guard(&mut g.0, displayed)?;
        let view = g.0.tabs.get(idx)?.view_id;
        g.0.stop();
        let c = &g.0;
        Some((view, prev, c.stop_waits() && c.phase != Phase::Online))
    }) else {
        return;
    };
    if waits {
        ws.toast(wings_i18n::stop::WAITS, None, ToastTone::Neutral, cx);
    }
    ws.project_client_now(cx);
    restore_guard(prev, cx);
    hold::notify_shared(view, cx);
}

/// Sends or steers a queued entry immediately against this window's displayed view.
pub(crate) fn run_queued_now(ws: &mut WingsWorkspace, id: &str, steer: bool, cx: &mut C<'_>) {
    let displayed = displayed_view_id(ws);
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let view = c.tabs.get(idx)?.view_id;
        let ok = c
            .tabs
            .get(idx)
            .is_some_and(|t| c.phase_for(t) == Phase::Online)
            && if steer {
                c.steer_queued_now(id)
            } else {
                c.send_queued_now(id)
            };
        Some((view, prev, ok))
    });
    if let Some((view, prev, ok)) = outcome {
        if ok {
            ws.live.last_timeline_rev = None;
            ws.project_client_now(cx);
            hold::notify_shared(view, cx);
            cx.notify();
        }
        restore_guard(prev, cx);
    }
}

fn require_ready_to_send(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() || ws.workspace.composer.send_disabled {
        return false;
    }
    if !ws.is_active_tab_online(cx) && !ws.is_active_tab_restarting(cx) {
        ws.push_toast(OFFLINE_TOAST, None, ToastTone::Neutral);
        cx.notify();
        return false;
    }
    if attachments_loading(ws, cx) {
        ws.push_toast(
            PREPARING_TITLE,
            Some(PREPARING_BODY.into()),
            ToastTone::Neutral,
        );
        cx.notify();
        return false;
    }
    true
}

/// Explicitly queues the current live draft (used by `Cmd/Ctrl+Enter` and the `Queue` button).
pub(crate) fn queue_live_draft(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    dismiss_popovers(ws, cx);
    if ws.workspace.composer.queue_ui.editing_id.is_some() || !require_ready_to_send(ws, cx) {
        return;
    }
    let raw = sync_composer_text_from_input(ws, cx);
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() && ws.workspace.composer.attachments.is_empty() {
        return;
    }
    let displayed = displayed_view_id(ws);
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let Some(tab) = c.tabs.get_mut(idx) else {
            restore_view_guard(c, prev);
            return None;
        };
        let vid = tab.view_id;
        tab.draft = trimmed.clone();
        let res = if c.queue_current_draft() {
            let next = c
                .tabs
                .get(c.selected)
                .map(|t| t.draft.clone())
                .unwrap_or_default();
            Ok((vid, trimmed, next))
        } else {
            let err = c
                .tabs
                .get(c.selected)
                .map(|t| t.error.clone())
                .unwrap_or_default();
            if let Some(tab) = c.tabs.get_mut(c.selected) {
                tab.draft = raw;
            }
            Err(err)
        };
        Some((prev, res))
    });
    if let Some((prev, res)) = outcome {
        match res {
            Ok((vid, sent, next)) => {
                record_input_history(ws, &sent, cx);
                sync_after_swap(ws, vid, next, cx);
            }
            Err(err) => {
                ws.project_client_now(cx);
                toast_queue_error(ws, &err, cx);
            }
        }
        restore_guard(prev, cx);
    }
}

/// Explicitly steers the active turn with the current live draft (`session.steer`).
pub(crate) fn steer_live_draft(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    dismiss_popovers(ws, cx);
    if ws.workspace.composer.queue_ui.editing_id.is_some() || !require_ready_to_send(ws, cx) {
        return;
    }
    let raw = sync_composer_text_from_input(ws, cx);
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    let displayed = displayed_view_id(ws);
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let tab = c.tabs.get_mut(idx)?;
        let vid = tab.view_id;
        tab.draft = trimmed.clone();
        let res = if c.steer_draft(BusyInputMode::Steer) {
            let next = c
                .tabs
                .get(c.selected)
                .map(|t| t.draft.clone())
                .unwrap_or_default();
            Ok((vid, trimmed, next))
        } else {
            let err = c
                .tabs
                .get(c.selected)
                .map(|t| t.error.clone())
                .unwrap_or_default();
            if let Some(tab) = c.tabs.get_mut(c.selected) {
                tab.draft = raw;
            }
            Err(err)
        };
        Some((prev, res))
    });
    if let Some((prev, res)) = outcome {
        match res {
            Ok((vid, sent, next)) => {
                record_input_history(ws, &sent, cx);
                sync_after_swap(ws, vid, next, cx);
            }
            Err(err) => {
                ws.project_client_now(cx);
                toast_queue_error(ws, &err, cx);
            }
        }
        restore_guard(prev, cx);
    }
}

/// Loads queued entry `id` into the composer for inline editing without clobbering persisted drafts.
pub(crate) fn edit_queued_message(ws: &mut WingsWorkspace, id: &str, cx: &mut C<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    if ws.workspace.composer.editing_message.is_some() {
        ws.cancel_edit_message(cx);
    }
    let displayed = displayed_view_id(ws);
    let current = sync_composer_text_from_input(ws, cx);
    let reply = ws.workspace.composer.pending_reply.clone();
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let tab = displayed_tab(c, displayed)?;
        if matches!(c.phase_for(tab), Phase::Lost | Phase::Connecting) {
            return None;
        }
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let tab = &mut c.tabs[idx];
        let vid = tab.view_id;
        if tab.queue.editing.is_none() {
            tab.draft = current;
            if reply.is_some() && tab.pending_reply().is_none() {
                tab.set_pending_reply(reply);
            }
        }
        let opened = c
            .begin_queued_edit(id)
            .then(|| c.tabs.get(c.selected).map(|t| (vid, t.draft.clone())))
            .flatten();
        Some((prev, opened))
    });
    if let Some((prev, opened)) = outcome {
        if let Some((vid, draft)) = opened {
            dismiss_popovers(ws, cx);
            sync_after_swap(ws, vid, draft, cx);
        }
        restore_guard(prev, cx);
    }
}

/// Cancels an active queued-turn edit if one is open, returning `true` when canceled.
pub(crate) fn cancel_queued_edit_if_active(ws: &mut WingsWorkspace, cx: &mut C<'_>) -> bool {
    ws.workspace.composer.queue_ui.editing_id.is_some() && exit_queued_edit(ws, false, cx)
}

/// Saves (`save == true`) or cancels (`save == false`) the active inline queued-turn edit.
pub(crate) fn exit_queued_edit(ws: &mut WingsWorkspace, save: bool, cx: &mut C<'_>) -> bool {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let (raw, reply) = if save {
        (
            sync_composer_text_from_input(ws, cx),
            ws.workspace.composer.pending_reply.clone(),
        )
    } else {
        (String::new(), None)
    };
    enum EditExit {
        Loading,
        Saved(u64, String),
        Failed(String),
    }
    let outcome = cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let tab = displayed_tab(c, displayed)?;
        if save && (tab.files.reading() || tab.files.uploading()) {
            return Some((None, EditExit::Loading));
        }
        tab.queue.editing.as_ref()?;
        let (idx, prev) = focus_displayed_view_guard(c, displayed)?;
        let vid = c.tabs[idx].view_id;
        if save {
            c.tabs[idx].draft = raw;
            c.tabs[idx].set_pending_reply(reply);
        }
        let res = if c.exit_queued_edit(save) {
            let draft = c
                .tabs
                .get(c.selected)
                .map(|t| t.draft.clone())
                .unwrap_or_default();
            EditExit::Saved(vid, draft)
        } else {
            let err = c
                .tabs
                .get(c.selected)
                .map(|t| t.error.clone())
                .unwrap_or_default();
            EditExit::Failed(err)
        };
        Some((prev, res))
    });
    match outcome {
        Some((prev, EditExit::Saved(vid, restored))) => {
            sync_after_swap(ws, vid, restored, cx);
            restore_guard(prev, cx);
            true
        }
        Some((prev, EditExit::Failed(err))) => {
            ws.project_client_now(cx);
            toast_queue_error(ws, &err, cx);
            restore_guard(prev, cx);
            false
        }
        Some((_, EditExit::Loading)) => {
            ws.push_toast(
                PREPARING_TITLE,
                Some(PREPARING_BODY.into()),
                ToastTone::Neutral,
            );
            cx.notify();
            false
        }
        None => false,
    }
}

/// Handles `Cmd/Ctrl+Shift+K`: drains the next queued entry only when idle and not opening.
pub(crate) fn drain_next_queued_shortcut(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    if ws.shell.active_nav != NavDestination::Chats {
        return;
    }
    let _ = hold::with_displayed_if(ws, cx, true, |c| {
        let Some(tab) = c.tabs.get(c.selected) else {
            return false;
        };
        if c.phase_for(tab) != Phase::Online || tab.chat.busy || c.opening() {
            return false;
        }
        let server_held = tab.chat.hold_supported
            && !tab.chat.id.is_empty()
            && !tab.queue.has_unknown_admission()
            && (tab.chat.queue_held || tab.queue.parked)
            && (tab.chat.queued > 0
                || tab.chat.queue_held
                || tab.queue.canonical.has_visible_queued());
        if server_held {
            c.release_queue_hold();
            true
        } else {
            c.drain_next_queued()
        }
    });
}

/// Dispatches Phase 1 extended queue actions delegated from [`crate::status_stack_glue`].
pub(crate) fn handle_extended_queue_action(
    ws: &mut WingsWorkspace,
    action: ComposerAction,
    cx: &mut C<'_>,
) -> bool {
    use ComposerAction as CA;
    if let Some(act) = hold::decode(&action) {
        hold::handle(ws, act, cx);
        return true;
    }
    let live = ws.is_live_mode() && cx.has_global::<Pcg>();
    match action {
        CA::QueueDraft => queue_live_draft(ws, cx),
        CA::SteerDraft => steer_live_draft(ws, cx),
        CA::EditQueuedMessage(id) => edit_queued_message(ws, &id, cx),
        CA::SaveQueuedEdit => {
            let _ = exit_queued_edit(ws, true, cx);
        }
        CA::CancelQueuedEdit => {
            let _ = exit_queued_edit(ws, false, cx);
        }
        CA::ToggleQueuedExpand(id) if live => {
            let id = hold::decode_queue_row_id(&id);
            let _ = hold::with_displayed(ws, cx, |c| c.toggle_queued_expand(id));
        }
        CA::ToggleQueuedExpand(id) => {
            let id = hold::decode_queue_row_id(&id);
            if let Some(item) = ws
                .workspace
                .composer
                .queued_messages
                .iter_mut()
                .find(|e| e.id == id)
            {
                item.expanded = !item.expanded;
                cx.notify();
            }
        }
        CA::ResumeQueue if live => {
            let _ = hold::with_displayed_if(ws, cx, true, |c| {
                let ok = c
                    .tabs
                    .get(c.selected)
                    .is_some_and(|t| !matches!(c.phase_for(t), Phase::Lost | Phase::Connecting));
                if ok {
                    c.resume_queue();
                }
                ok
            });
        }
        CA::DeliverNextQueued if live => {
            let _ = hold::with_displayed_if(ws, cx, true, Client::deliver_next_queued);
        }
        CA::DrainNextQueued => drain_next_queued_shortcut(ws, cx),
        CA::ResumeQueue | CA::DeliverNextQueued => {}
        _ => return false,
    }
    true
}

/// Runs post-`Client::send` draft, history, error-toast, and reply reconciliation for live submit.
pub(crate) fn finish_live_submit(
    ws: &mut WingsWorkspace,
    view_id: u64,
    next_draft: String,
    record_text: Option<String>,
    err: Option<String>,
    sync_reply: bool,
    cx: &mut C<'_>,
) {
    crate::unsent_glue::before_clearing(cx);
    ws.set_live_draft_snapshot(Some(view_id), next_draft, cx);
    ws.live.last_timeline_rev = None;
    ws.project_client_now(cx);
    let reply = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.tabs.get(g.0.selected))
        .and_then(|t| t.pending_reply().cloned());
    if sync_reply || (reply.is_some() && ws.workspace.composer.pending_reply != reply) {
        ws.workspace.composer.pending_reply = reply;
        reply_glue::sync_active(ws, cx);
    }
    if let Some(text) = record_text {
        record_input_history(ws, &text, cx);
    }
    if let Some(err) = err {
        toast_queue_error(ws, &err, cx);
    }
    cx.notify();
}

#[cfg(test)]
#[path = "detached_hold_tests.rs"]
mod detached_hold_tests;
#[cfg(test)]
#[path = "queue_displayed_tab_tests.rs"]
mod displayed_tab_tests;
#[cfg(test)]
#[path = "queue_glue_fix_tests.rs"]
mod fix_tests;
#[cfg(test)]
#[path = "queue_shortcut_tests.rs"]
mod shortcut_tests;
#[cfg(test)]
#[path = "queue_glue_tests.rs"]
mod tests;
