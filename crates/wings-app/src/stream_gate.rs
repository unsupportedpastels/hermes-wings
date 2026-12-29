//! Gathers streamed text, and does not draw it while nobody can see it.
//!
//! Only the text of a running reply and the progress of subagents wait. The client takes
//! every event as it comes. A hidden conversation follows the client on the normal text
//! clock without waiting for a redraw.

use std::time::{Duration, Instant};

use gpui::{Context, Task, Window};
use wings_protocol::api::Event;

use super::live_pump;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;

/// Text shows 25 times a second at most, like Hermes Desktop.
const TEXT: Duration = Duration::from_millis(40);
/// A hidden, continuing reply still polls occasionally, even if the last token was quiet.
const HIDDEN_TEXT: Duration = Duration::from_millis(250);

/// Events are taken in once per frame of a 60 Hz screen while text streams.
pub(super) const FRAME: Duration = Duration::from_millis(16);

/// How long the progress of subagents is gathered. Twenty of them report twenty times a second,
/// and hardly any of it is on screen. Aligned to the shared animation clock (`250 ms` = 5 x 50 ms
/// on 60 Hz, 6 x 41.67 ms on 120 Hz).
const PROGRESS: Duration = Duration::from_millis(250);

/// What a batch of events holds, if it holds nothing else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Batch {
    #[default]
    Mixed,
    /// Text of running replies.
    Text,
    /// Subagents telling what they are doing.
    Progress,
    /// Only `tool.progress` events (eligible for in-place per-row label repaint).
    ToolProgress,
    TextAndProgress,
}

impl Batch {
    pub(crate) fn of(events: &[Event]) -> Self {
        if !events.is_empty() && events.iter().all(is_tool_progress) {
            return Self::ToolProgress;
        }
        if !events.iter().all(|e| is_text(e) || is_progress(e)) {
            return Self::Mixed;
        }
        match (events.iter().any(is_text), events.iter().any(is_progress)) {
            (true, true) => Self::TextAndProgress,
            (true, false) => Self::Text,
            (false, true) => Self::Progress,
            (false, false) => Self::Mixed,
        }
    }

    pub(super) fn has_text(self) -> bool {
        matches!(self, Self::Text | Self::TextAndProgress)
    }

    pub(super) fn is_progress_only(self) -> bool {
        matches!(self, Self::Progress | Self::ToolProgress)
    }
}

/// How far a window is with the streamed text.
#[derive(Debug, Default)]
pub(crate) struct StreamGate {
    /// What the batch being applied holds.
    pub(crate) batch: Batch,
    deadline: Option<Deadline>,
    /// Progress of subagents or tools is part of what waits.
    progress: bool,
    /// True while every event coalesced into the current deadline is `tool.progress`.
    pub(super) tool_progress_only: bool,
    /// Last `(view_id, tool_progress_rev)` applied to per-row label entities in this window.
    pub(super) last_tool_progress: Option<(u64, u64)>,
    /// Reasoning and events for other owners may share the text deadline.
    other_text: bool,
    /// Only present during the pump's own projection, never during a later sync.
    pub(crate) offscreen: Option<crate::workspace::cached_panes::Offscreen>,
    /// When text was last shown.
    text_at: Option<Instant>,
    /// Another chat's text does not count as the first token in this view.
    run: TextRun,
    /// Projection following a mixed usage batch, valid for one wake only.
    pub(super) after_sample: Option<(u64, u64, u64)>,
    /// Text arrived that the window has not taken over.
    behind: bool,
    #[cfg(test)]
    pub(super) arms: usize,
    #[cfg(test)]
    pub(super) wakes: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum TextRun {
    #[default]
    Idle,
    Elsewhere,
    Here(u64),
}

#[derive(Debug)]
struct Deadline {
    at: Instant,
    /// Only a slow text deadline is known not to carry an independent worker wake.
    slow: bool,
    /// Dropping the task cancels the wake itself.
    _timer: Task<()>,
}

impl StreamGate {
    fn due(&self) -> Option<Instant> {
        self.deadline.as_ref().map(|d| d.at)
    }

    pub(super) fn take_due_tool_progress(&mut self) -> bool {
        self.deadline.is_none() && std::mem::take(&mut self.tool_progress_only)
    }

    pub(super) fn cancel(&mut self) {
        self.deadline = None;
        self.progress = false;
        self.tool_progress_only = false;
        self.other_text = false;
    }

    pub(super) fn continuing(&self, last: Option<(u64, u64, u64)>) -> bool {
        self.batch == Batch::Text
            && !self.other_text
            && !self.behind
            && last.is_some_and(|(view, _, _)| {
                self.run == TextRun::Here(view) || self.after_sample == last
            })
    }
}

fn kind(mut event: &Event) -> Option<&str> {
    while let Event::Agent { event: inner, .. } = event {
        event = inner;
    }
    match event {
        Event::Notification { method, params } if method == "event" => params["type"].as_str(),
        _ => None,
    }
}

/// True for the text of a running reply.
fn is_text(event: &Event) -> bool {
    matches!(kind(event), Some("message.delta" | "reasoning.delta"))
}

/// Do not extend the redraw shortcut to reasoning, progress or a second chat.
pub(super) fn only_prose(events: &[Event], cx: &gpui::App) -> bool {
    let client = &cx.global::<Pcg>().0;
    let [tab] = client.tabs.as_slice() else {
        return false;
    };
    events.iter().all(|e| {
        matches!(e, Event::Notification { params, .. }
        if params["type"] == "message.delta"
            && params["session_id"].as_str().is_some_and(|id| tab.owns_session(id))
            && params["payload"]["text"].as_str().is_some_and(|s| !s.is_empty()))
    })
}

/// Only an unwrapped text delta and its usage sample on the same chat.
pub(super) fn sampled_prose(events: &[Event], cx: &gpui::App) -> bool {
    use Event::Notification;
    matches!(events, [Notification { method, params }, Notification { method: other, params: usage }]
        if method == "event" && other == "event" && usage["type"] == "session.usage"
            && usage["session_id"] == params["session_id"]
            && only_prose(&events[..1], cx))
}

fn is_tool_progress(event: &Event) -> bool {
    kind(event) == Some("tool.progress")
}

/// True for what a running subagent or tool does. Starting and finishing are told at once.
fn is_progress(event: &Event) -> bool {
    let progress = [
        "subagent.tool",
        "subagent.thinking",
        "subagent.progress",
        "tool.progress",
    ];
    kind(event).is_some_and(|kind| progress.contains(&kind))
}

/// File and history workers use the same coalescing wake as streamed events.
fn worker_pending(cx: &Context<WingsWorkspace>) -> bool {
    cx.global::<Pcg>()
        .0
        .tabs
        .iter()
        .any(|t| t.files.reading() || t.history.is_loading())
}

/// Do not mark a window behind solely because *another* window received text.
fn note_pending(ws: &mut WingsWorkspace, cx: &Context<WingsWorkspace>) {
    let gate = &mut ws.live.stream;
    if gate.behind {
        return;
    }
    let c = &cx.global::<Pcg>().0;
    gate.behind = gate.progress
        || ws.live.last_timeline_rev.is_none_or(|(id, rev, approval)| {
            super::helpers::displayed_tab(c, Some(id)).is_none_or(|t| {
                t.chat.timeline_revision != rev || c.approval_revision_for(t) != Some(approval)
            })
        });
}

/// Only slow down work that would already skip projection in `can_wait`.
fn hidden_text(ws: &WingsWorkspace, window: &Window, cx: &Context<WingsWorkspace>) -> bool {
    use crate::workspace_mutations::norm_profile;
    use wings_protocol::core::Phase;
    let gate = &ws.live.stream;
    if window.is_visible()
        || crate::hud::owns(cx)
        || gate.batch != Batch::Text
        || gate.progress
        || !ws.live.status_pump_started
        || ws.live.last_phase != Some(Phase::Online)
        || crate::prompt_suggestion_glue::has_blocking_overlay(ws)
        || !cx
            .try_global::<live_pump::LivePumpGlobal>()
            .is_some_and(|g| g.auto_speak == Some(false))
        || crate::speech_glue::manual::state(ws, cx.entity_id(), cx).0
    {
        return false;
    }
    let c = &cx.global::<Pcg>().0;
    let Some((view, _, approval)) = ws.live.last_timeline_rev else {
        return false;
    };
    let Some(t) = super::helpers::displayed_tab(c, Some(view)) else {
        return false;
    };
    gate.run == TextRun::Here(view)
        && c.phase_for(t) == Phase::Online
        && c.home_phase() == Phase::Online
        && norm_profile(&t.profile) == norm_profile(&ws.workspace.active_profile)
        && c.approval_revision_for(t) == Some(approval)
        && t.chat.busy
        && !worker_pending(cx)
}

/// Puts off a batch until it is the turn of what it holds. Whatever cannot wait takes along what
/// does.
pub(super) fn gather(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let phase = cx.global::<Pcg>().0.phase;
    let now = cx.background_executor().now();
    let seen = is_seen(ws, window) || crate::hud::owns(cx);
    let gate = &mut ws.live.stream;
    gate.other_text |= !cx
        .try_global::<live_pump::LivePumpGlobal>()
        .is_some_and(|p| p.plain);
    if (gate.batch.is_progress_only() || gate.batch == Batch::TextAndProgress)
        && ws.live.last_phase == Some(phase)
        && !seen
    {
        gate.behind = true;
        if gate.batch.has_text() && ws.voice.talk.is_some() {
            // Progress stays hidden, but the voice still needs the words on the text clock.
            gate.batch = Batch::Text;
        } else {
            // A projection can cancel the slow timer without polling the worker.
            // Only an imminent ordinary wake can take its place.
            let soon = gate
                .deadline
                .as_ref()
                .is_some_and(|d| !d.slow && d.at <= now + TEXT);
            return soon || !worker_pending(cx);
        }
    }
    let progress_due = if gate.batch.is_progress_only() && ws.live.last_phase == Some(phase) {
        let min_gap = PROGRESS.saturating_sub(Duration::from_millis(50));
        Some(wings_ui::anim::snap_delay_to_slot(
            window, cx, PROGRESS, min_gap,
        ))
    } else {
        None
    };
    let slow = hidden_text(ws, window, cx);
    let gap = if slow { HIDDEN_TEXT } else { TEXT };
    let gate = &mut ws.live.stream;
    let turn = match gate.batch {
        _ if ws.live.last_phase != Some(phase) => None,
        Batch::Mixed => None,
        Batch::Progress | Batch::ToolProgress => progress_due.or(Some(now + PROGRESS)),
        Batch::Text | Batch::TextAndProgress => Some(gate.text_at.map_or(now, |at| at + gap)),
    };
    let Some(turn) = turn else {
        gate.cancel();
        gate.run = TextRun::Idle;
        return false;
    };
    let is_tp = gate.batch == Batch::ToolProgress;
    if gate.deadline.is_none() {
        gate.tool_progress_only = is_tp;
    } else {
        gate.tool_progress_only &= is_tp;
    }
    gate.progress |= gate.batch != Batch::Text;
    let due = gate.due().map_or(turn, |waiting| waiting.min(turn));
    if due <= now {
        show_now(gate, now);
        return false;
    }
    if gate.due() != Some(due) {
        #[cfg(test)]
        {
            gate.arms += 1;
        }
        let task = cx.spawn_in(window, async move |ws, cx| {
            cx.background_executor().timer(due - now).await;
            let _ = ws.update_in(cx, |ws, window, cx| {
                #[cfg(test)]
                {
                    ws.live.stream.wakes += 1;
                }
                if ws.live.stream.due() == Some(due) {
                    show_now(&mut ws.live.stream, due);
                    live_pump::take_over(ws, true, window, cx);
                }
            });
        });
        gate.deadline = Some(Deadline {
            at: due,
            slow,
            _timer: task,
        });
    }
    // A reveal may be the next and only signal after this token.
    if !window.is_visible() {
        note_pending(ws, cx);
    }
    true
}

/// Everything that waited is shown. Text on its own may still wait for the chat to be seen.
fn show_now(gate: &mut StreamGate, now: Instant) {
    let progress = std::mem::take(&mut gate.progress);
    gate.batch = if progress { Batch::Mixed } else { Batch::Text };
    (gate.deadline, gate.text_at) = (None, Some(now));
}

fn is_seen(ws: &WingsWorkspace, window: &Window) -> bool {
    window.is_visible() && ws.shell.active_nav.is_native()
}

/// Whether the batch being applied may wait until something else happens or the chat is seen.
pub(super) fn can_wait(
    ws: &mut WingsWorkspace,
    window: &Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    let gate = &mut ws.live.stream;
    let client = &cx.global::<Pcg>().0;
    if gate.batch != Batch::Text || ws.live.last_phase != Some(client.phase) {
        gate.run = TextRun::Idle;
        return false;
    }
    let Some(tab) = client.tabs.get(client.selected) else {
        return false;
    };
    let shown = (
        tab.view_id,
        tab.chat.timeline_revision,
        client.approval_revision,
    );
    if ws.live.last_timeline_rev == Some(shown) {
        if gate.run == TextRun::Idle {
            gate.run = TextRun::Elsewhere;
            return false;
        }
        return true;
    }
    if gate.run != TextRun::Here(tab.view_id) {
        gate.run = TextRun::Here(tab.view_id);
        return false;
    }
    let wait = !is_seen(ws, window) && !crate::hud::owns(cx);
    if wait {
        ws.live.stream.behind = true;
        // The conversation reads the pinned client's growing reply, not the painted rows.
        if ws.voice.talk.is_some() {
            crate::voice_conv::on_sync(ws, cx);
        }
    }
    wait
}

/// Notes that the window shows all there is.
pub(super) fn caught_up(ws: &mut WingsWorkspace) {
    let gate = &mut ws.live.stream;
    gate.behind = false;
    // A projection without housekeeping cannot consume a coalesced worker wake.
    if gate.deadline.as_ref().is_some_and(|d| d.slow) {
        gate.cancel();
    }
}

/// Takes over the text that waited, once the chat can be seen again.
pub(crate) fn catch_up(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.live.stream.behind && is_seen(ws, window) {
        ws.live.stream.behind = false;
        cx.defer_in(window, |ws, window, cx| {
            if cx.has_global::<Pcg>() {
                if ws.live.stream.deadline.is_some() {
                    ws.live.stream.cancel();
                    ws.poll_live_housekeeping(window, cx);
                }
                live_pump::sync_for_window(ws, window, cx, false);
            }
        });
    }
}

/// Catches up as soon as a covered window comes back, and refreshes cached panes so
/// ambient animations stop when hidden and resume when shown again.
pub(crate) fn follow_visibility(window: &mut Window, cx: &mut Context<WingsWorkspace>) {
    // The window toggling read-aloud can close before its peers have synced the setting.
    cx.on_release(|ws, cx| {
        if ws.workspace.composer.speak_replies && cx.has_global::<live_pump::LivePumpGlobal>() {
            cx.global_mut::<live_pump::LivePumpGlobal>().auto_speak = None;
        }
    })
    .detach();
    cx.observe_window_visibility(window, |ws, visibility, window, cx| {
        if !visibility.is_visible() && ws.live.stream.deadline.is_some() && cx.has_global::<Pcg>() {
            note_pending(ws, cx);
        }
        catch_up(ws, window, cx);
        crate::workspace::cached_panes::redraw_chrome(ws, cx);
    })
    .detach();
}
