//! One ladder per workspace, never per tab. Only a validated stable open resets it.
use super::*;
use crate::transport::{GatewayFailureKind, gateway_failure_kind};
use std::time::{Duration, Instant};
#[cfg(test)]
#[path = "replay_priority_tests.rs"]
mod replay_priority_tests;
#[cfg(test)]
mod restart_tests;
#[cfg(test)]
mod tests;

/// So long a gateway may need to start again. Hermes Desktop asks it every half second whether it
/// is back; here the next try is never further away than that takes on average.
const RESTART_TAKES: Duration = Duration::from_secs(60);
pub const RECONNECT_ESCALATE_AFTER: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Recovery {
    opened_at: Option<Instant>,
    pub(super) failing_since: Option<Instant>,
    attempt: u32,
    /// How long the outage lasts.
    gone: Option<Duration>,
    /// How often it was open for a moment only.
    flaps: u32,
    pub timer: Option<(u64, Duration)>,
    pub retryable: bool,
    pub escalated: bool,
    pub reason: String,
    pub(super) presence_caps: presence::PresenceCapabilities,
}

impl Recovery {
    pub(super) fn opened(&mut self, now: Instant) {
        self.opened_at = Some(now);
        self.failing_since = None;
        self.timer = None;
        self.reason.clear();
        self.retryable = false;
        self.escalated = false;
        self.presence_caps.reset();
    }
    pub fn escalate(&mut self) {
        self.escalated = true;
    }
    pub fn reset_backoff(&mut self) {
        self.attempt = 0;
        self.presence_caps.reset();
    }
    pub fn reset_for_retry(&mut self) {
        self.reset_backoff();
        self.escalated = false;
        self.failing_since = None;
    }
    /// A retry within the first step of the ladder.
    pub(super) fn retry_soon(&mut self, id: u64) {
        let delay = rand::random_range(1..self.ceiling() * 1000);
        self.timer = Some((id, Duration::from_micros(delay)));
    }
    fn ceiling(&self) -> u64 {
        let most = match self.gone {
            _ if self.flaps > 2 => 15_000, // Opens and drops again and again: ill, not restarting.
            Some(gone) if gone < RESTART_TAKES => 600,
            Some(gone) if gone < RECONNECT_ESCALATE_AFTER => 2_000,
            _ => 15_000,
        };
        (300u64 << self.attempt.min(6)).min(most)
    }
    pub(super) fn lost(&mut self, id: u64, retryable: bool, reason: String, now: Instant) {
        if let Some(t) = self.opened_at.take() {
            self.flaps += 1;
            if now.saturating_duration_since(t) >= Duration::from_secs(5) {
                self.flaps = 0;
                self.reset_backoff();
            }
        }
        self.reason = reason;
        self.retryable = retryable;
        self.presence_caps.reset();
        if retryable {
            let since = *self.failing_since.get_or_insert(now);
            let gone = now.saturating_duration_since(since);
            self.gone = Some(gone);
            if gone >= RECONNECT_ESCALATE_AFTER {
                self.escalated = true;
            }
        } else {
            self.failing_since = None;
            self.escalated = true;
        }
        // Full jitter. A sustained outage stays on the capped rung; it never
        // requires the user to come back and press a button to recover.
        // Draw in microseconds and never zero: a whole-millisecond draw is 0
        // on 1 in `ceiling` first retries, and a zero-length executor timer
        // completes at once, so the redial would skip the backoff entirely and
        // go out in the same turn as the disconnect. Desktop's float jitter
        // always goes through a real timer; keep that guarantee.
        self.timer = retryable.then(|| {
            let delay = rand::random_range(1..self.ceiling() * 1000);
            self.attempt = self.attempt.saturating_add(1);
            (id, Duration::from_micros(delay))
        });
    }
}

impl Client {
    pub(super) fn publish_approval(&mut self, value: &str) {
        self.approval_mode = match value {
            "manual" => Some("Manual"),
            "smart" => Some("Smart"),
            "off" => Some("Off"),
            _ => None,
        };
        self.approval_revision += 1;
    }
    /// Read `display.{timestamps,tool_progress,message_reactions}` via `config.get { "key": "full" }`
    /// (supported by both `gateway/session_config.py` and `tui_gateway/methods_config.py`).
    pub fn refresh_display_prefs(&mut self) {
        if self.phase != Phase::Online {
            return;
        }
        self.kept_answers.forget();
        self.rpc(Action::DisplayPrefs, "config.get", json!({"key":"full"}));
    }

    /// The approval mode last read from the agent that owns `t`.
    pub fn approval_mode_for(&self, t: &Tab) -> Option<&'static str> {
        let parked = self.parked.get(&t.slot);
        parked.map_or(self.approval_mode, |a| a.approval_mode)
    }

    pub fn apply_display_status(&mut self, profile: &str, v: &Value) {
        let screens = &mut self.agent_screens;
        self.display_state.apply_status(screens, profile, v);
    }

    pub(in crate::core) fn routed_on_slot(&self) -> bool {
        self.tabs
            .get(self.routing.unwrap_or(self.selected))
            .is_some_and(|t| t.slot == self.slot)
    }

    pub fn recovery_for(&self, tab: &Tab) -> &Recovery {
        self.parked
            .get(&tab.slot)
            .map_or(&self.recovery, |a| &a.recovery)
    }

    pub fn gateway_url_for(&self, tab: &Tab) -> Option<&str> {
        let conn = self
            .parked
            .get(&tab.slot)
            .map_or(self.connection.as_ref(), |a| a.connection.as_ref());
        conn.map(|c| c.url.as_str())
            .filter(|url| !url.contains(['?', '#', '@']))
    }

    pub fn tab_recovery_retryable(&self, tab: &Tab) -> bool {
        self.parked.get(&tab.slot).map_or_else(
            || !self.one_use && self.recovery.retryable,
            |a| !a.one_use && a.recovery.retryable,
        )
    }

    pub fn tab_can_manual_retry(&self, tab: &Tab) -> bool {
        self.parked.get(&tab.slot).map_or_else(
            || !self.one_use && self.connection.is_some(),
            |a| !a.one_use && a.connection.is_some(),
        )
    }

    pub fn can_force_reconnect(&self) -> bool {
        !self.one_use && self.connection.is_some()
    }

    pub fn tab_recovery_restarting(&self, tab: &Tab) -> bool {
        let reason = self.recovery_for(tab).reason.trim();
        !reason.is_empty()
            && (gateway_failure_kind(reason) == Some(GatewayFailureKind::Restarting)
                || reason.eq_ignore_ascii_case("restarting"))
    }

    pub fn retry_tab_connection(&mut self, view: u64) -> bool {
        let Some(idx) = self.index_of(view) else {
            return false;
        };
        let (slot, retry) = (self.tabs[idx].slot, self.tabs[idx].retry);
        let phase = self.phase_for(&self.tabs[idx]);
        if phase == Phase::Online && retry {
            let can_resume = !self.opening_tab(view) && !self.tabs[idx].chat.stored.is_empty();
            if can_resume {
                self.tabs[idx].history.reset_resume_retries();
                self.with_tab(idx, |c| {
                    c.refresh_chat();
                    c.start_eager_tail();
                });
            }
            return can_resume;
        }
        if phase == Phase::Online
            && self.tabs[idx].history.tail_failed()
            && !self.tabs[idx].history.is_loading()
        {
            let binding = self.tabs[idx].binding;
            self.history_click(view, binding);
            return self
                .index_of(view)
                .is_some_and(|i| self.tabs[i].history.is_loading());
        }
        if phase != Phase::Lost {
            return false;
        }
        let old = self.slot;
        if !self.activate(slot) {
            return false;
        }
        if self.can_force_reconnect() {
            self.recovery.reset_for_retry();
        }
        self.dial();
        let started = self.phase == Phase::Connecting;
        self.activate(old);
        started
    }

    pub fn retry_due(&mut self, id: u64) -> bool {
        if let Some((&slot, _)) = self
            .parked
            .iter()
            .find(|(_, a)| a.phase == Phase::Lost && a.recovery.timer.is_some_and(|t| t.0 == id))
        {
            let old = self.slot;
            self.activate(slot);
            self.dial();
            self.activate(old);
            return true;
        }
        if self.phase != Phase::Lost
            || !matches!(self.recovery.timer, Some((current, _)) if current == id)
        {
            return false;
        }
        self.dial();
        true
    }

    /// Visit only this connection's tabs. `routing` can point at a temporary
    /// background owner; `selected` is the chat on screen. Leave the strip
    /// and the relative order of every other chat alone.
    pub(super) fn for_each_restoring_tab(&mut self, slot: u64, restore: fn(&mut Self)) {
        let shown = self.selected;
        let rest = (0..self.tabs.len()).filter(|&i| i != shown);
        for i in std::iter::once(shown).chain(rest) {
            if self.tabs.get(i).is_some_and(|tab| tab.slot == slot) {
                self.with_tab(i, restore);
            }
        }
    }

    pub(super) fn restore_chat(&mut self) {
        if self.is_asleep() {
            return;
        }
        // Drop any stale per-tab state left over from a prior socket (including
        // in-place redials that transition straight to Connecting without `lost`).
        let view = self.view_id;
        self.keep_lost_steers(Some(view));
        self.pending.retain(|_, p| p.owner != Some(view));
        self.slash = Default::default();
        self.mentions.loading = false;
        self.busy_input_mode = None;
        self.reset_busy_mode_read();
        self.queue.steering_ids.clear();
        self.chat.status_stack.control.drop_in_flight();
        self.hold_running_background_current();
        self.chat.status_stack.background.clear();
        self.chat.status_stack.dismissed_background.clear();
        self.snoozed = None;
        self.chat.questions.clear();
        self.chat.cards.theme_pick = None;
        self.chat.cards.setup_beat = None;
        self.chat.subscription.clear();
        self.chat.provider_wait.clear();
        self.chat.subagent_controls.clear_pending();
        self.chat.clear_drafting_tool();
        self.chat.metrics = Default::default();
        let tab_idx = self.routing.unwrap_or(self.selected);
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.history.capture_reconnect_tail(&tab.chat);
        }
        let opening = self.history.take_opening();
        self.history.invalidate();
        self.restore_unsent();
        // A reclaimed or refused tab needs an explicit Reopen, not a takeover.
        if self.retry || self.chat.stored.is_empty() {
            self.history.clear_reconnect_tail();
            self.chat.finish();
            return;
        }
        if self.chat.epoch.is_empty() || self.chat.id.is_empty() {
            self.history.clear_reconnect_tail();
            self.refresh_chat();
            return self.carry_opening(opening);
        }
        // Establish the retained cursor *before* reattaching. The gateway
        // bridges events published between this response and the snapshot.
        self.rpc(
            Action::Replay,
            "session.events.since",
            json!({
                "session_id":self.chat.id, "replay_epoch":self.chat.epoch, "last_seen":self.chat.seq
            }),
        );
    }

    pub(super) fn resume_after_replay(&mut self, reply: Option<&Value>) {
        let mut replay_ok = false;
        let mut replay_changed_durable = false;
        if let Some(v) = reply.filter(|v| {
            self.in_scope(v)
                && v.get("session_id")
                    .filter(|s| !s.is_null())
                    .is_none_or(|s| s == &self.chat.id)
                && v["snapshot_required"] == false
                && v["replay_epoch"] == self.chat.epoch
        }) {
            replay_ok = true;
            for frame in array(&v["events"]) {
                if matches!(
                    field(frame, "type"),
                    "message.complete" | "session.compacted" | "session.reset" | "session.rewound"
                ) {
                    replay_changed_durable = true;
                }
                if self.in_scope(frame)
                    && self.in_scope(&frame["payload"])
                    && self.in_scope(&frame["payload"]["usage"])
                {
                    stream_frame(&mut self.chat, frame, u64::MAX);
                }
            }
        }
        let clean_replay = self.history.take_reconnect_tail().and_then(|snap| {
            (replay_ok && !replay_changed_durable && !self.chat.busy).then(|| {
                let ver =
                    history::cache::TranscriptVersion::from_chat(&self.chat, snap.message_count);
                (ver, snap)
            })
        });
        // Keep a single new binding across both RPCs: requests restored by
        // the first reply are already buffered against its opening ID.
        let binding = self.binding;
        self.refresh_chat();
        if let Some(pair) = clean_replay {
            self.history.set_replay_clean(pair);
        }
        self.binding = binding;
    }

    pub(super) fn catch_up_stream(&mut self, next: &Chat) {
        let index = self.routing.unwrap_or(self.selected);
        let binding = self.tabs[index].binding;
        for (through, event) in &self.early {
            if let Event::Notification { method, params } = event
                && method == "event"
                && *through >= binding
                && self.in_scope(params)
                && self.in_scope(&params["payload"])
                && self.in_scope(&params["payload"]["usage"])
                && params
                    .get("subscription_id")
                    .filter(|s| !s.is_null() && s.as_str() != Some(""))
                    .is_none_or(|s| s == &next.subscription)
            {
                stream_frame(&mut self.tabs[index].chat, params, next.seq);
            }
        }
    }
}

// Replay only live turn-stream frames (text, reasoning, and tool lifecycle) absent
// from canonical resume history; decisions, queue ownership and completed turns
// come from the new snapshot, never replay.
fn stream_frame(chat: &mut Chat, frame: &Value, through: u64) {
    let kind = field(frame, "type");
    if !chat.id.is_empty()
        && !chat.epoch.is_empty()
        && frame["replay_epoch"] == chat.epoch
        && frame["session_id"] == chat.id
        && frame["seq"]
            .as_u64()
            .is_some_and(|n| n > chat.seq && n <= through)
        && matches!(
            kind,
            "message.start"
                | "message.delta"
                | "message.interim"
                | "message.complete"
                | "reasoning.delta"
                | "reasoning.available"
                | "tool.start"
                | "tool.complete"
        )
    {
        let payload = &frame["payload"];
        let g = frame["execution_generation"]
            .as_u64()
            .or_else(|| payload["execution_generation"].as_u64())
            .unwrap_or(chat.generation);
        let arm_busy = match kind {
            "reasoning.delta" | "reasoning.available" => !field(payload, "text").is_empty(),
            "tool.start" => true,
            _ => false,
        };
        if arm_busy && g >= chat.generation && !chat.busy {
            chat.metrics.start();
            chat.watched_since
                .get_or_insert_with(std::time::Instant::now);
            chat.busy = true;
            chat.queued_submission = false;
        }
        chat.receive(frame);
    }
}
