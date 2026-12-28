//! Cross-window poll-interval and timestamp synchronization helpers for
//! [`super`] (`subagent_glue`), keeping `subagent_glue.rs` under the 800-LOC cap.

use std::time::{Duration, Instant};

use gpui::{Context, Window};
use wings_protocol::core::Client;
use wings_protocol::core::status_stack::ROSTER_POLL;

use crate::live_client::sync::{
    ROSTER_ACTIVE_BACKSTOP, ROSTER_IDLE_BACKSTOP, SUBAGENT_LIST_BACKSTOP, SUBAGENT_TAIL_PUSH_POLL,
    record_window_visibility, revalidate_if_due_at, sync_subagent_timestamps_in,
    sync_subagent_timestamps_out,
};
use crate::system_power::gap_on as repair_gap;
use crate::workspace::WingsWorkspace;

use super::{SUBAGENT_LIST_POLL, SUBAGENT_TAIL_POLL};

pub(super) fn roster_interval(client: &Client, battery: bool) -> Duration {
    if !client.mail.pushes {
        return ROSTER_POLL;
    }
    let active = client
        .tabs
        .iter()
        .any(|t| t.chat.busy || t.chat.subagents.iter().any(|s| s.status.is_live()))
        || client.live_work_roster.values().any(|e| e.subagents > 0);
    let gap = if active {
        ROSTER_ACTIVE_BACKSTOP
    } else {
        ROSTER_IDLE_BACKSTOP
    };
    repair_gap(gap, true, battery)
}

pub(super) fn list_interval(client: &Client, battery: bool) -> Duration {
    if client.mail.pushes {
        repair_gap(SUBAGENT_LIST_BACKSTOP, true, battery)
    } else {
        SUBAGENT_LIST_POLL
    }
}

pub(super) const fn tail_interval(client: &Client) -> Duration {
    if client.mail.pushes {
        SUBAGENT_TAIL_PUSH_POLL
    } else {
        SUBAGENT_TAIL_POLL
    }
}

pub(super) fn handle_visibility_transition(
    ws: &mut WingsWorkspace,
    visible: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let now = Instant::now();
    let revalidate = record_window_visibility(ws, cx.entity_id(), visible, now, cx);
    if visible {
        super::on_sync(ws, window, cx);
        crate::live_project::live_project_glue::drain_dirty_changes_at(ws, false, now, window, cx);
        if revalidate {
            let _ = revalidate_if_due_at(ws, true, now, None, window, cx);
        }
    }
}

pub(super) fn pull_shared_timestamps(
    ws: &mut WingsWorkspace,
    active_view: Option<u64>,
    selected_id: Option<&str>,
    cx: &Context<WingsWorkspace>,
) {
    let (sh_roster, sh_list, sh_tail) =
        sync_subagent_timestamps_in(ws, active_view, selected_id, cx);
    let polls = &mut ws.live.subagent_polls;
    if sh_roster.is_some_and(|t| polls.last_roster_poll.is_none_or(|p| t > p)) {
        polls.last_roster_poll = sh_roster;
    }
    if sh_list.is_some_and(|t| polls.last_list_poll.is_none_or(|p| t > p)) {
        polls.last_list_poll = sh_list;
    }
    if let (Some(id), Some(t)) = (selected_id, sh_tail)
        && polls
            .tail_poll
            .as_ref()
            .is_none_or(|(cid, p)| cid != id || t > *p)
    {
        polls.tail_poll = Some((id.to_owned(), t));
    }
}

pub(super) fn push_shared_timestamps(
    ws: &WingsWorkspace,
    active_view: Option<u64>,
    cx: &mut Context<WingsWorkspace>,
) {
    let polls = &ws.live.subagent_polls;
    let out_roster = polls.last_roster_poll;
    let out_list = active_view.zip(polls.last_list_poll);
    let out_tail =
        active_view.and_then(|v| polls.tail_poll.as_ref().map(|(id, t)| (v, id.clone(), *t)));
    sync_subagent_timestamps_out(ws, out_roster, out_list, out_tail, cx);
}
