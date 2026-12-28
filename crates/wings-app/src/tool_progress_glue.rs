//! Per-row [`ToolProgressLabel`] entity sync and in-place update fast path for `tool.progress`.
//!
//! When a 250 ms coalesced `Batch::ToolProgress` wake fires and every changed running tool row
//! already has a mounted [`ToolProgressLabel`] entity, [`try_apply_in_place`] updates only those
//! entities instead of calling `sync_from_client_inner` or bumping `messages.revision()` (skipping
//! re-projection, sidebar, and status-bar rebuilds; stock GPUI `0.3.0` still re-runs the cached
//! chat pane's visible windowed rows once per 250 ms wake). First appearance (`None -> Some`) and
//! removal (`Some -> None`) still flow through the normal sync once so flex gaps never linger on
//! rows without progress.

use std::collections::HashSet;

use gpui::{AppContext, Context};
use wings_transcript::model::{ToolCallStatus, ToolProgressLabel};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

/// Copies formatted live `tool.progress` strings onto running [`ToolCallItem`] rows without
/// re-projecting the transcript, returning the first modified message index for `messages.update`.
pub(crate) fn sync_row_progress(
    tab: &wings_protocol::core::Tab,
    shown: &mut [wings_transcript::model::TranscriptMessage],
) -> Option<usize> {
    let mut changed: Option<usize> = None;
    for (idx, msg) in shown.iter_mut().enumerate() {
        for item in &mut msg.tool_calls {
            let next = (item.status == ToolCallStatus::Running)
                .then(|| {
                    tab.chat
                        .tool_progress
                        .format_for(&item.id, &item.tool_call_id)
                })
                .flatten();
            if item.progress != next {
                item.progress = next;
                changed = Some(changed.map_or(idx, |row| row.min(idx)));
            }
        }
    }
    changed
}

/// Creates, updates, and prunes per-row [`ToolProgressLabel`] entities to match
/// `ws.workspace.transcript.messages` and `ws.theme`.
///
/// Pass `record_rev = true` only when `messages` has just been synced against `tab.chat.tool_progress`;
/// painting the cached chat pane while a `tool.progress` update is still waiting in `stream_gate`
/// must pass `false` so it does not stamp the unread protocol revision.
pub(crate) fn sync_slots(
    ws: &mut WingsWorkspace,
    record_rev: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    let theme = ws.theme;
    let slots = &mut ws.workspace.transcript.tool_progress_slots;
    let mut keep = HashSet::new();
    for msg in ws.workspace.transcript.messages.iter() {
        for item in &msg.tool_calls {
            if item.status != ToolCallStatus::Running {
                continue;
            }
            let Some(text) = item.progress.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            keep.insert(item.id.clone());
            if let Some(slot) = slots.get(&item.id) {
                if record_rev {
                    let text = text.to_owned();
                    slot.update(cx, |label, cx| {
                        label.set(text, theme, cx);
                    });
                } else {
                    slot.update(cx, |label, cx| {
                        label.set_theme(theme, cx);
                    });
                }
            } else {
                let id = item.id.clone();
                let text = text.to_owned();
                slots.insert(
                    item.id.clone(),
                    cx.new(|_| ToolProgressLabel::new(id, text, theme)),
                );
            }
        }
    }
    slots.retain(|id, _| keep.contains(id));
    if record_rev && cx.has_global::<Pcg>() {
        let c = &cx.global::<Pcg>().0;
        let view = crate::workspace::draft_store::displayed_view_id(ws);
        if let Some(tab) = super::helpers::displayed_tab(c, view) {
            ws.live.stream.last_tool_progress = Some((tab.view_id, tab.chat.tool_progress.rev()));
        } else {
            ws.live.stream.last_tool_progress = None;
        }
    }
}

/// Applies `tool.progress` updates directly to existing per-row [`ToolProgressLabel`] entities
/// without rebuilding the cached chat pane.
///
/// Returns `true` when fully handled in place (including duplicate readings and other-tab events).
/// Returns `false` when a slot must be mounted/unmounted or phase/profile/timeline state drifted.
pub(crate) fn try_apply_in_place(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let c = &cx.global::<Pcg>().0;
    if ws.live.last_phase != Some(c.phase)
        || crate::workspace_mutations::norm_profile(&ws.workspace.active_profile)
            != crate::workspace_mutations::norm_profile(c.profile())
    {
        return false;
    }
    let view = crate::workspace::draft_store::displayed_view_id(ws);
    let Some(tab) = super::helpers::displayed_tab(c, view) else {
        return true;
    };
    let rev_key = (tab.view_id, tab.chat.timeline_revision, c.approval_revision);
    if ws.live.last_timeline_rev != Some(rev_key) {
        return false;
    }
    let stamp = (tab.view_id, tab.chat.tool_progress.rev());
    if ws.live.stream.last_tool_progress == Some(stamp) {
        return true;
    }
    let mut updates: Vec<(String, String)> = Vec::new();
    let slots = &ws.workspace.transcript.tool_progress_slots;
    for msg in ws.workspace.transcript.messages.iter() {
        for item in &msg.tool_calls {
            let next = (item.status == ToolCallStatus::Running)
                .then(|| {
                    tab.chat
                        .tool_progress
                        .format_for(&item.id, &item.tool_call_id)
                })
                .flatten();
            match (next, slots.get(&item.id)) {
                (Some(text), Some(_)) => updates.push((item.id.clone(), text)),
                (Some(_), None) | (None, Some(_)) => return false,
                (None, None) => {}
            }
        }
    }
    let theme = ws.theme;
    for (id, text) in updates {
        if let Some(slot) = ws.workspace.transcript.tool_progress_slots.get(&id) {
            slot.update(cx, |label, cx| {
                label.set(text, theme, cx);
            });
        }
    }
    ws.live.stream.last_tool_progress = Some(stamp);
    true
}
