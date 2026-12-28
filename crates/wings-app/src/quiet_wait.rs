//! Visibility checks that keep invisible `WaitRowModel` second ticks from
//! scheduling empty chat redraws while keeping `TranscriptState::wait` current.

use gpui::Context;
use wings_protocol::core::Phase;
use wings_transcript::WaitRowModel;
use wings_ui::scale::design;

use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;
use crate::workspace::cached_panes::redraw_chat;

use super::{SubagentPollState, project_wait_row};

/// Visibility snapshot captured before mutating workspace state in a poll tick.
#[derive(Clone, Copy)]
pub(super) struct Visibility {
    pane: bool,
    a11y: bool,
    empty: bool,
    offscreen: bool,
}

/// Captures wait-row visibility before mutating workspace state.
///
/// The offscreen check matches `offscreen_stream.rs` and requires an active
/// windowed `WindowMetrics` snapshot whose measured rows and live scroll offset
/// both place the last message strictly below the viewport, with no visible row
/// still streaming. Short (non-windowed) transcripts conservatively return `false`
/// here while still suppressing `elapsed_s`-only ticks whenever `settling` hides
/// the wait row.
pub(super) fn snapshot(ws: &WingsWorkspace, pane: bool, a11y: bool) -> Visibility {
    let empty = ws.workspace.transcript.messages.is_empty();
    let offscreen = !empty && tail_wait_offscreen(ws);
    Visibility {
        pane,
        a11y,
        empty,
        offscreen,
    }
}

fn tail_wait_offscreen(ws: &WingsWorkspace) -> bool {
    let (tr, follow, scroll) = (
        &ws.workspace.transcript,
        &ws.transcript_follow,
        &ws.transcript_scroll,
    );
    if follow.is_following_bottom()
        || follow.is_pending_bottom()
        || follow.is_historical()
        || !ws.transcript_pill.is_visible()
    {
        return false;
    }
    let bounds = scroll.bounds();
    let height = design(bounds.size.height);
    let scroll_top = -design(scroll.offset().y);
    let count = tr.messages.len();
    let tops = tr.message_tops.borrow();
    let (Some(last), Some(metrics)) = (tr.messages.last(), follow.window_metrics.active()) else {
        return false;
    };
    let (Some(top), Some(slice)) = (tops.get(&last.id), metrics.last_slice()) else {
        return false;
    };
    height.is_finite()
        && height > 0.0
        && scroll_top.is_finite()
        && top.is_finite()
        && top > height
        && tops.is_complete()
        && slice.count == count
        && slice.known >= count.saturating_sub(1)
        && slice.visible_start <= slice.visible_end
        && slice.visible_end <= count
        && metrics.measured_len() == count
        && metrics.measured_width() == bounds.size.width
        && metrics.row_top_offset(count - 1) > scroll_top + height
        && tr.messages[slice.visible_start..slice.visible_end]
            .iter()
            .all(|msg| !msg.streaming)
}

/// Returns `true` when replacing `prev` with `next` can change anything currently
/// rendered, recording a deferred redraw when suppressed only because the chat
/// pane is hidden (minimized/occluded window or non-native nav).
///
/// The caller always stores `next` into `TranscriptState::wait` first so any
/// reader (reconnect checks, `scroll_y` or resize cache invalidation, or the
/// first frame after the row becomes visible) observes the exact elapsed time
/// without waiting for another tick or token.
pub(super) fn needs_redraw(
    prev: &WaitRowModel,
    next: &WaitRowModel,
    vis: Visibility,
    polls: &mut SubagentPollState,
) -> bool {
    let timers_only = *prev
        == WaitRowModel {
            elapsed_s: prev.elapsed_s,
            thinking_elapsed_s: prev.thinking_elapsed_s,
            ..next.clone()
        };
    let elapsed_only = timers_only && prev.thinking_elapsed_s == next.thinking_elapsed_s;
    let hidden =
        vis.empty || (elapsed_only && next.settling) || (timers_only && !vis.a11y && vis.offscreen);
    if vis.pane {
        polls.wait_redraw_deferred = false;
        !hidden
    } else {
        if !hidden {
            polls.wait_redraw_deferred = true;
        }
        false
    }
}

/// Refreshes and redraws the chat once when a window returns to visibility after
/// a wait-row redraw was deferred while hidden.
pub(super) fn flush_deferred(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !std::mem::take(&mut ws.live.subagent_polls.wait_redraw_deferred) {
        return;
    }
    if ws.is_live_mode()
        && ws.live.last_phase == Some(Phase::Online)
        && cx.has_global::<ProtocolClientGlobal>()
    {
        let client = &cx.global::<ProtocolClientGlobal>().0;
        let pinned = ws
            .live
            .multi_window_pinned
            .then(|| ws.live.last_timeline_rev.map(|(v, _, _)| v))
            .flatten();
        let tab = pinned
            .and_then(|v| client.tabs.iter().find(|t| t.view_id == v))
            .or_else(|| client.tabs.get(client.selected));
        if let Some(tab) = tab
            && (ws.workspace.transcript.busy || tab.chat.busy || tab.chat.compacting())
        {
            project_wait_row(
                client,
                tab,
                &mut ws.live.subagent_polls,
                &mut ws.workspace.transcript.wait,
            );
        }
    }
    if ws.shell.active_nav.is_native() {
        redraw_chat(ws, cx);
    }
}

#[cfg(test)]
#[path = "quiet_wait_tests.rs"]
mod tests;
