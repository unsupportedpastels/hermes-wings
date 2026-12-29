//! Warm-cache persistence, concurrent (eager) tail prefetch alongside
//! `session.resume`, clean-reconnect tail reuse, and push-covered settlement.
use super::cache::{ReconnectTail, TranscriptVersion};
use super::{History, Kind, Page, media};
use crate::core::chat::{Chat, Row};
use crate::core::{Action, Client, Phase, Tab, field, reactions};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

pub(super) const MAX_REACTION_EPOCHS: usize = 8_192;
/// Automatic `session.resume` attempts after a timeout: with the first one, the
/// chat is given as long as the general RPC limit before the user must act.
const MAX_RESUME_RETRIES: u8 = 3;
type ReactionKey = (reactions::ReactionScope, u64);

#[derive(Default)]
pub(super) struct ReactionEpochs {
    pub(super) epoch: u64,
    pub(super) floor: u64,
    pub(super) by_row: HashMap<ReactionKey, u64>,
}

impl ReactionEpochs {
    pub(super) fn bump(&mut self, key: ReactionKey) {
        if self.by_row.len() >= MAX_REACTION_EPOCHS
            && !self.by_row.contains_key(&key)
            && let Some((oldest, seq)) = self
                .by_row
                .iter()
                .min_by_key(|&(_, &s)| s)
                .map(|(k, &s)| (k.clone(), s))
        {
            self.by_row.remove(&oldest);
            self.floor = self.floor.max(seq);
        }
        self.epoch = self.epoch.saturating_add(1);
        self.by_row.insert(key, self.epoch);
    }
    pub(super) fn get(&self, scope: &reactions::ReactionScope, row_id: u64) -> u64 {
        *self
            .by_row
            .get(&(scope.clone(), row_id))
            .unwrap_or(&self.floor)
    }
}

static REACTION_EPOCHS: OnceLock<Mutex<ReactionEpochs>> = OnceLock::new();

/// Records live `message.reaction` updates so in-flight REST pages cannot overwrite them.
pub fn note_live_reaction_events(events: &[reactions::ReactionEvent]) {
    if events.is_empty() {
        return;
    }
    let mut g = REACTION_EPOCHS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for ev in events {
        g.bump((ev.scope.clone(), ev.row_id));
    }
}

pub(super) fn current_reaction_epoch() -> u64 {
    REACTION_EPOCHS.get().map_or(0, |m| {
        m.lock().unwrap_or_else(PoisonError::into_inner).epoch
    })
}

pub(super) fn filter_fresh_reactions(events: &mut Vec<reactions::ReactionEvent>, started: u64) {
    if let Some(m) = REACTION_EPOCHS.get() {
        let g = m.lock().unwrap_or_else(PoisonError::into_inner);
        events.retain(|ev| g.get(&ev.scope, ev.row_id) <= started);
    }
}

pub(in crate::core) type WarmRestore = (TranscriptVersion, ReconnectTail);

impl History {
    pub(in crate::core) fn is_cacheable(&self, chat: &Chat) -> bool {
        !chat.stored.is_empty()
            && !chat.rows.is_empty()
            && !chat.busy
            && !chat.epoch.is_empty()
            && !chat.id.is_empty()
            && !self.historical
            && self.pending.is_none()
            && self.failed.is_none()
            && !self.wait_for_settlement
            && !self.refresh_on_settle
            && !self.fresh.is_stale()
            && self.message_count.is_some()
    }

    pub(in crate::core) fn capture_reconnect_tail(&mut self, chat: &Chat) {
        if self.is_cacheable(chat) {
            self.reconnect_snapshot = Some(ReconnectTail::capture(self));
        } else {
            self.reconnect_snapshot = None;
        }
    }

    pub(in crate::core) fn take_reconnect_tail(&mut self) -> Option<ReconnectTail> {
        self.reconnect_snapshot.take()
    }

    pub(in crate::core) fn set_replay_clean(&mut self, pair: WarmRestore) {
        self.replay_clean = Some(pair);
    }

    pub(in crate::core) fn clear_reconnect_tail(&mut self) {
        self.reconnect_snapshot = None;
        self.replay_clean = None;
    }

    pub(super) fn request_eager(&mut self, sid: &str) {
        self.request(Kind::Tail);
        self.begin_eager(sid);
    }

    pub(super) fn begin_eager(&mut self, sid: &str) {
        self.eager = true;
        self.eager_applied = false;
        self.eager_deferred_fallback = false;
        self.eager_sid = sid.to_owned();
        self.prefix = 0;
        self.expected = false;
    }

    pub(super) fn note_inline_message_count(&mut self, v: &Value) {
        self.message_count = v["message_count"]
            .as_u64()
            .or_else(|| v["messages"].as_array().map(|a| a.len() as u64));
    }
}

impl History {
    /// Both counts are the same stored number, one read before the early tail and one after it:
    /// when they agree, nothing was stored in between and the page needs no second look.
    fn listed_vouches(&self, now: Option<u64>) -> bool {
        self.listed.is_some() && self.listed == now
    }

    /// `true` for a tail that may have been read before the resume snapshot and
    /// whose row count does not prove otherwise. Rows stored between the two are
    /// in neither the page nor any later push.
    pub(super) fn may_be_overtaken(
        &self,
        kind: &Kind,
        result: &Result<Page, &'static str>,
    ) -> bool {
        self.predates_snapshot
            && matches!(kind, Kind::Tail)
            && !self.listed_vouches(self.message_count)
            && result
                .as_ref()
                .is_ok_and(|p| p.cursor.is_some() || self.message_count != Some(p.ids.len() as u64))
    }
}

impl Tab {
    pub(super) fn verify_overtaken_tail(&mut self) {
        if self.history.pending.is_some() {
            return; // Already waiting to re-read when the turn settles.
        }
        if self.chat.busy {
            self.history.refresh_on_settle = true;
            self.history.tail_unverified = true;
        } else {
            self.history.request(Kind::Probe);
        }
    }

    /// Keeps the painted tail when its newest row is still the newest stored
    /// one; otherwise (or when that could not be read) loads the tail again.
    pub(super) fn finish_probe(&mut self, result: &Result<Page, &'static str>) {
        let newest = self.history.newest_row;
        if newest.is_some() && result.as_ref().is_ok_and(|p| p.boundary_row_id == newest) {
            return;
        }
        if self.chat.busy {
            self.history.refresh_on_settle = true;
            self.history.tail_unverified = true;
            return;
        }
        self.history.prefix = self.chat.rows.len();
        self.history.expected = true;
        self.history.request(Kind::Tail);
    }
}

impl History {
    pub(in crate::core) fn note_resume_failure(&mut self, message: &str) {
        self.resume_timed_out = !self.full_resume && message == crate::transport::RPC_TIMED_OUT;
    }

    pub(in crate::core) fn retrying_resume(&self) -> bool {
        self.resume_timed_out && self.resume_retries < MAX_RESUME_RETRIES
    }

    pub(in crate::core) fn reset_resume_retries(&mut self) {
        self.resume_timed_out = false;
        self.resume_retries = 0;
    }
}

pub(super) enum ReuseOutcome {
    /// Kept `old` rows intact; skip issuing a `Kind::Tail` request.
    ReusePainted,
    /// An eager `Kind::Tail` for the same canonical session is already in flight;
    /// adopt it instead of issuing a second concurrent GET.
    KeepInFlight,
}

impl Client {
    pub(in crate::core) fn refresh_opened_session(&mut self, id: &str) {
        let warm = self.restore_warm_transcript(id);
        self.refresh_chat();
        self.finish_warm_or_eager_open(warm);
        if self.phase == Phase::Connecting {
            self.start_early_reads();
        } else {
            self.preview_saved(self.routing.unwrap_or(self.selected));
        }
    }

    pub(in crate::core) fn has_streaming_tool(&self) -> bool {
        self.chat
            .rows
            .iter()
            .any(|r| r.tool.is_some() && r.streaming)
    }

    pub(in crate::core) fn on_event_settled(&mut self, params: &Value, had_running_tool: bool) {
        let prompt_missing = std::mem::take(&mut self.chat.prompt_deferred);
        self.history.refresh_on_settle |= prompt_missing;
        self.history_settled_for_event(
            params["type"] == "message.complete"
                && !prompt_missing
                && !had_running_tool
                && ended_normally(&params["payload"]),
        );
        self.refresh_control_after_turn();
    }

    pub(super) fn is_job_retired(
        &self,
        view: u64,
        binding: u64,
        id: u64,
        sid: &str,
        profile: &str,
    ) -> bool {
        let Some(i) = self.index_of(view) else {
            return true;
        };
        if !self.may_read(&self.tabs[i]) || self.tabs[i].profile != profile {
            return true;
        }
        let t = &self.tabs[i];
        t.binding != binding
            || t.chat.stored != sid
            || t.history.running != Some(id)
            || (t.retry && !t.history.eager)
    }

    pub(super) fn poll_tab_order(&self) -> Vec<usize> {
        let len = self.tabs.len();
        if len == 0 {
            return Vec::new();
        }
        let sel = self.selected.min(len - 1);
        std::iter::once(sel)
            .chain((0..len).filter(|&i| i != sel))
            .collect()
    }

    /// If the visible selected tab needs a history read and all 2 slots are held
    /// by background tabs, abort the oldest background job and leave its pending
    /// request queued so the visible chat is never starved.
    pub(super) fn maybe_preempt_for_selected(&mut self, max_jobs: usize) {
        if self.reader.jobs.len() < max_jobs {
            return;
        }
        let Some(sel) = self.tabs.get(self.selected) else {
            return;
        };
        // A read that waits for the turn to settle, or whose gateway is not
        // usable, cannot start: taking a slot for it would only restart the
        // background read on every poll.
        let sel_needs = sel.history.pending.is_some()
            && sel.history.running.is_none()
            && (!sel.retry || sel.history.eager)
            && !(sel.history.wait_for_settlement && sel.chat.busy)
            && self.can_fetch_for(sel);
        if !sel_needs {
            return;
        }
        let sel_view = sel.view_id;
        let Some(pos) = self.reader.jobs.iter().position(|j| j.view != sel_view) else {
            return;
        };
        let victim = self.reader.jobs.remove(pos);
        if let Some(i) = self.index_of(victim.view)
            && self.tabs[i].history.running == Some(victim.id)
        {
            self.tabs[i].history.running = None;
        }
        drop(victim);
    }

    /// Reattaches chats whose `session.resume` got no answer in time, without a
    /// click: the visible chat first, then background chats one at a time. Each
    /// attempt lasts a full RPC timeout, so attempts never overlap for a chat.
    /// After [`MAX_RESUME_RETRIES`] the chat waits for its Retry button.
    pub(super) fn recover_timed_out_resumes(&mut self) {
        let mut background_busy = self.tabs.iter().enumerate().any(|(i, t)| {
            i != self.selected && t.history.resume_retries > 0 && self.opening_tab(t.view_id)
        });
        for i in self.poll_tab_order() {
            let t = &self.tabs[i];
            let background = i != self.selected;
            if !t.history.retrying_resume()
                || !t.retry
                || t.chat.stored.is_empty()
                || self.phase_for(t) != Phase::Online
                || self.opening_tab(t.view_id)
                || (background && background_busy)
            {
                continue;
            }
            background_busy |= background;
            self.tabs[i].history.resume_timed_out = false;
            self.tabs[i].history.resume_retries += 1;
            self.with_tab(i, |c| {
                // A socket can still answer pings after losing the reply. Give
                // the visible chat one fresh connection, but never cut across
                // a write. The new handshake restores the view, not its sends.
                if !background
                    && c.history.resume_retries == 1
                    && c.can_force_reconnect()
                    && !c.tabs.iter().any(|t| {
                        t.slot == c.slot
                            && (c.has_pending_mutation(t.slot, t.view_id)
                                || (t.view_id != c.view_id
                                    && (t.chat.busy || !t.chat.subscription.is_empty())))
                    })
                    && !c.using_voice()
                    && c.remote_calls.is_empty()
                    && !c.pending.values().any(|p| {
                        matches!(
                            p.action,
                            Action::PreAttach { .. }
                                | Action::AgentRpc(..)
                                | Action::AgentRpcChecked(..)
                                | Action::RpcResult(..)
                                | Action::Group(..)
                                | Action::Create
                                | Action::Resume
                                | Action::Resend(_)
                        )
                    })
                {
                    c.retry = false;
                    c.reset_error();
                    c.force_reconnect();
                    return;
                }
                c.refresh_chat();
                c.start_eager_tail();
            });
        }
    }

    fn can_fetch_for(&self, tab: &Tab) -> bool {
        let connection = self
            .parked
            .get(&tab.slot)
            .map_or(&self.connection, |a| &a.connection);
        self.may_read(tab)
            && connection
                .as_ref()
                .is_some_and(|c| c.profile == tab.profile)
    }

    pub(super) fn gateway_url_for_slot(&self, slot: u64) -> Option<String> {
        let conn = if let Some(parked) = self.parked.get(&slot) {
            parked.connection.as_ref()
        } else {
            self.connection.as_ref()
        };
        conn.map(|c| c.url.clone()).filter(|u| !u.trim().is_empty())
    }

    /// Returns the opaque token for `profile`/`stored_id` when currently held in the active
    /// connection's warm transcript cache.
    pub fn cached_transcript_token(&self, profile: &str, stored_id: &str) -> Option<u64> {
        let url = self.gateway_url_for_slot(self.slot)?;
        self.reader.cache.token(&url, profile, stored_id)
    }

    /// Monotonic counter incremented whenever the warm transcript cache changes membership.
    pub fn transcript_cache_generation(&self) -> u64 {
        self.reader.cache.generation()
    }

    /// Returns `(profile, stored_session_id)` for the currently selected tab when cache-keyable.
    pub fn active_tab_cache_key(&self) -> Option<(&str, &str)> {
        let tab = self.tabs.get(self.selected)?;
        (!tab.chat.stored.trim().is_empty())
            .then_some((tab.profile.as_str(), tab.chat.stored.as_str()))
    }

    pub(in crate::core) fn save_tab_transcript(&mut self, tab: &Tab) {
        if tab.retry || tab.retired_replay || !tab.history.is_cacheable(&tab.chat) {
            return;
        }
        let Some(url) = self.gateway_url_for_slot(tab.slot) else {
            return;
        };
        let tail = ReconnectTail::capture(&tab.history);
        let version = TranscriptVersion::from_chat(&tab.chat, tab.history.message_count);
        self.reader.cache.insert(
            &url,
            &tab.profile,
            &tab.chat.stored,
            tab.chat.rows.clone(),
            tail,
            version,
        );
    }

    pub(in crate::core) fn save_tab_transcript_at(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.retry || tab.retired_replay || !tab.history.is_cacheable(&tab.chat) {
            return;
        }
        let slot = tab.slot;
        let profile = tab.profile.clone();
        let stored = tab.chat.stored.clone();
        let rows = tab.chat.rows.clone();
        let tail = ReconnectTail::capture(&tab.history);
        let version = TranscriptVersion::from_chat(&tab.chat, tab.history.message_count);
        let Some(url) = self.gateway_url_for_slot(slot) else {
            return;
        };
        self.reader
            .cache
            .insert(&url, &profile, &stored, rows, tail, version);
    }

    pub(in crate::core) fn restore_warm_transcript(&mut self, id: &str) -> Option<WarmRestore> {
        let url = self.gateway_url_for_slot(self.slot)?;
        let profile = self.profile().to_owned();
        let entry = self.reader.cache.get(&url, &profile, id)?;
        let rows = entry.rows.clone();
        let tail = entry.tail.clone();
        let version = entry.version.clone();
        self.chat.rows = rows;
        tail.clone().restore(&mut self.history);
        self.chat.timeline_revision = self.chat.timeline_revision.wrapping_add(1);
        Some((version, tail))
    }

    pub(in crate::core) fn finish_warm_or_eager_open(&mut self, warm: Option<WarmRestore>) {
        if let Some((ver, tail)) = warm {
            tail.restore(&mut self.history);
            self.history.warm_version = Some(ver);
            return;
        }
        self.start_eager_tail();
    }

    pub(in crate::core) fn start_eager_tail(&mut self) {
        if self.phase == Phase::Online
            && self.opening()
            && !self.history.legacy
            && self.can_read_tail(&self.chat.stored)
            && !self.chat.stored.is_empty()
            && self.chat.rows.is_empty()
            && self.history.pending.is_none()
            && !self.history.eager_applied
        {
            let sid = self.chat.stored.clone();
            self.history.listed = self.listed_count(&sid);
            if !self.open_with_ahead(&sid) {
                self.history.request_eager(&sid);
            }
        }
    }

    pub(super) fn try_reuse_tail_on_resume(
        &mut self,
        next: &mut Chat,
        v: &Value,
        old: &mut Vec<Row>,
    ) -> Option<ReuseOutcome> {
        let msg_count = v["message_count"].as_u64();
        let warm = self.history.warm_version.take();
        let replay = self.history.replay_clean.take();

        if let Some(ver) = warm {
            if ver.matches_snapshot(next, v, false) && !old.is_empty() {
                next.rows = std::mem::take(old);
                self.history.message_count = msg_count;
                self.history.expected = false;
                self.history.prefix = 0;
                self.history.pending = None;
                self.history.running = None;
                self.history.failed = None;
                self.history.error = None;
                return Some(ReuseOutcome::ReusePainted);
            }
            let profile = self.profile().to_owned();
            self.reader.cache.remove_for_session(&profile, &next.stored);
        }

        if let Some((ver, snap)) = replay
            && ver.matches_snapshot(next, v, true)
            && !old.is_empty()
        {
            next.rows = std::mem::take(old);
            snap.restore(&mut self.history);
            self.history.message_count = msg_count;
            self.history.expected = false;
            self.history.prefix = 0;
            self.history.pending = None;
            self.history.running = None;
            self.history.failed = None;
            self.history.error = None;
            return Some(ReuseOutcome::ReusePainted);
        }

        if self.history.eager_deferred_fallback {
            self.history.eager_deferred_fallback = false;
        }

        if self.history.eager_applied {
            self.history.eager_applied = false;
            self.history.eager = false;
            let same_sid = !self.history.eager_sid.is_empty()
                && (next.stored == self.history.eager_sid || next.id == self.history.eager_sid);
            let count_matches = self.history.cursor.is_none()
                && msg_count.is_some_and(|c| c == self.history.ids.len() as u64);
            if same_sid
                && !count_matches
                // Matching stored counts also vouch for a running turn when
                // there is no live row to merge. Keep its older page in flight.
                && (!next.busy || self.history.listed_vouches(msg_count))
                && next.rows.is_empty()
                && !old.is_empty()
                && self.history.newest_row.is_some()
            {
                // More rows than one page, or a count that includes folded rows:
                // the snapshot cannot confirm the early page, but its newest row
                // can, without downloading the whole page again.
                next.rows = std::mem::take(old);
                self.history.message_count = msg_count;
                self.history.expected = false;
                self.history.prefix = 0;
                if !self.history.listed_vouches(msg_count) {
                    self.history.request(Kind::Probe);
                }
                return Some(ReuseOutcome::ReusePainted);
            }
            if same_sid && count_matches {
                if next.rows.is_empty() {
                    next.rows = std::mem::take(old);
                    self.history.message_count = msg_count;
                    self.history.expected = false;
                    self.history.prefix = 0;
                    self.history.pending = None;
                    self.history.running = None;
                    self.history.failed = None;
                    self.history.error = None;
                    return Some(ReuseOutcome::ReusePainted);
                }
                if next.busy
                    && next.active_user == Some(0)
                    && next.rows.len() == 1
                    && let Some(ui) = old.iter().rposition(|r| {
                        r.role == next.rows[0].role
                            && media::user_row_matches_live(r, &next.rows[0])
                    })
                {
                    if old[ui].media.is_empty() && !next.rows[0].media.is_empty() {
                        old[ui].media = std::mem::take(&mut next.rows[0].media);
                    }
                    let rows = std::mem::take(old);
                    let has_mid = ui + 1 < rows.len();
                    next.rows = rows;
                    next.active_user = Some(ui);
                    self.history.message_count = msg_count;
                    self.history.expected = false;
                    self.history.prefix = 0;
                    self.history.pending = None;
                    self.history.running = None;
                    self.history.failed = None;
                    self.history.error = None;
                    self.history.refresh_on_settle = has_mid;
                    return Some(ReuseOutcome::ReusePainted);
                }
            }
            return None;
        }

        if self.history.eager
            && self.history.running.is_some()
            && matches!(self.history.pending, Some(Kind::Tail))
        {
            let same_sid = !self.history.eager_sid.is_empty()
                && (next.stored == self.history.eager_sid || next.id == self.history.eager_sid);
            if same_sid {
                self.history.eager = false;
                self.history.predates_snapshot = true;
                self.history.message_count = msg_count;
                return Some(ReuseOutcome::KeepInFlight);
            }
        }
        None
    }
}

/// A stopped or failed turn carries no full reply text, so a viewer that joined
/// midway holds only the part streamed since then.
fn ended_normally(payload: &Value) -> bool {
    !matches!(
        field(payload, "status"),
        "error" | "failed" | "interrupted" | "aborted" | "cancelled"
    ) && !matches!(field(payload, "outcome"), "cancelled" | "aborted")
        && field(payload, "error").is_empty()
}

/// The first row pushed after joining a running turn may start mid-text. A
/// reply is replaced by its full text when it completes; reasoning never is.
fn joined_mid_reasoning(rows: &[Row]) -> bool {
    let turn = rows
        .iter()
        .rposition(|r| r.role == "user")
        .map_or(0, |i| i + 1);
    rows[turn..]
        .iter()
        .find(|r| r.durable.is_none())
        .is_some_and(|r| r.role == "reasoning")
}

impl Tab {
    pub(in crate::core) fn history_settled_for_event(&mut self, covered_by_push: bool) {
        // A completed turn changes the durable message count; never reuse a
        // pre-turn count on a subsequent switch-back or reconnect check.
        self.history.message_count = None;
        let deferred_refresh = self.history.refresh_on_settle && self.history.pending.is_none();
        let has_terminal_row = self.chat.rows.last().is_some_and(|r| r.role != "user");
        if deferred_refresh
            && covered_by_push
            && !self.history.wait_for_settlement
            && !self.history.settled_by_superseded
            && !self.history.tail_unverified
            && has_terminal_row
            && !joined_mid_reasoning(&self.chat.rows)
        {
            self.history.refresh_on_settle = false;
            return;
        }
        if deferred_refresh {
            self.history.refresh_on_settle = false;
            self.history.settled_by_superseded = false;
        }
        if deferred_refresh
            || matches!(self.history.pending, Some(Kind::Tail))
            || matches!(self.history.failed, Some(Kind::Tail))
        {
            self.history.prefix = self.chat.rows.len();
            self.history.expected = true;
            if deferred_refresh || self.history.pending.is_some() {
                self.history.request(Kind::Tail);
            }
        }
    }
}
