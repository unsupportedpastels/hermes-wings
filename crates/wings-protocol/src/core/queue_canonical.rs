//! Canonical server-owned queue FIFO reconciliation and RPC dispatch (`6ecdb1f`).
//!
//! When connected to a canonical gateway (`Client.reader.modern`: `session_authority &&
//! resumed_handshake`) and online, not restarting, and not paused for a reply continuation,
//! queued prompts admit via `prompt.submit { queued: true, submission_id }`. Streamed `pending`
//! arrays and `queue_held` flags merge monotonically under `(replay_epoch, seq)` fencing so
//! stale or replayed frames never regress status or resurrect retired admissions.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use super::detached_hold::{DetachedHold, PendingAdmission};
use super::reply_wire::ReplyRetry;
use crate::core::attachments::Local;
use crate::core::chat::field;
use crate::core::{Action, Client, Phase, ReplyTo, Tab};

pub const PROMPT_CANCEL_METHOD: &str = "prompt.cancel";
pub const PROMPT_STEER_QUEUED_METHOD: &str = "prompt.steer_queued";
pub const PROMPT_RESUME_QUEUE_METHOD: &str = "prompt.resume_queue";
pub const PROMPT_RESOLVE_UNKNOWN_METHOD: &str = "prompt.resolve_unknown";

const RETIRED_MEMORY: usize = 200;
pub(super) const STARTED_EDIT_ERROR: &str =
    "That queued turn already started. Your edited text was kept in the composer.";

/// Event-stream coordinate fencing absence-based retirement and `queue_held` updates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotFence {
    pub epoch: String,
    pub seq: u64,
}

impl SnapshotFence {
    pub fn from_parts(epoch: &str, seq: Option<u64>) -> Option<Self> {
        let (epoch, seq) = (epoch.trim(), seq?);
        (!epoch.is_empty()).then(|| Self {
            epoch: epoch.to_owned(),
            seq,
        })
    }

    /// True when `self` and `other` share an epoch and `self.seq < other.seq`.
    /// Different epochs cannot be ordered; the incoming owner epoch is authoritative.
    pub fn predates(&self, other: &Self) -> bool {
        self.epoch == other.epoch && self.seq < other.seq
    }
}

fn later_fence(a: Option<SnapshotFence>, b: Option<SnapshotFence>) -> Option<SnapshotFence> {
    match (a, b) {
        (Some(a), Some(b)) if a.epoch == b.epoch => Some(if b.seq > a.seq { b } else { a }),
        (Some(_), Some(b)) => Some(b),
        (a, b) => a.or(b),
    }
}

fn predates_opt(fence: Option<&SnapshotFence>, seen: Option<&SnapshotFence>) -> bool {
    matches!((fence, seen), (Some(f), Some(s)) if f.predates(s))
}

/// Monotonic lifecycle state (`queued -> started -> unknown -> retired`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionLifecycle {
    Queued,
    Started,
    Unknown,
    Retired,
}

impl AdmissionLifecycle {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "started" => Some(Self::Started),
            "unknown" => Some(Self::Unknown),
            "terminal" | "retired" => Some(Self::Retired),
            _ => None,
        }
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Started => 1,
            Self::Unknown => 2,
            Self::Retired => 3,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Started => "started",
            Self::Unknown => "unknown",
            Self::Retired => "terminal",
        }
    }
}

/// Reconciled server-owned pending admission mirrored from `CanonicalPendingAdmission`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalPendingRow {
    pub admission_id: String,
    pub input_id: String,
    pub sequence: u64,
    pub status: AdmissionLifecycle,
    /// Monotonic floor blocking regressions; `steering == true` displays `Started` without
    /// raising the floor past `Queued` so an unconsumed steer can return to `Queued`.
    pub(crate) status_floor: AdmissionLifecycle,
    pub execution_generation: Option<u64>,
    pub text: String,
    pub can_steer: bool,
    pub can_replace: bool,
    pub steering: bool,
    pub automatic: bool,
    pub display_kind: Option<String>,
    pub seen: Option<SnapshotFence>,
    pub expanded: bool,
}

impl CanonicalPendingRow {
    pub fn is_visible(&self) -> bool {
        matches!(
            self.status,
            AdmissionLifecycle::Queued | AdmissionLifecycle::Unknown
        ) || (self.status == AdmissionLifecycle::Started && self.steering)
    }

    pub fn is_lost(&self) -> bool {
        self.status == AdmissionLifecycle::Unknown
    }

    pub fn preview(&self) -> &str {
        let trimmed = self.text.trim();
        if trimmed.is_empty() {
            "Empty turn"
        } else {
            trimmed
        }
    }
}

/// Unconfirmed in-flight canonical `prompt.submit { queued: true }` placeholder (never replayed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptimisticQueued {
    pub submission_id: String,
    pub text: String,
    pub attachment_count: usize,
    pub reply_to: Option<ReplyTo>,
    pub display_kind: Option<String>,
    pub expanded: bool,
}

impl OptimisticQueued {
    pub fn preview(&self) -> &str {
        let trimmed = self.text.trim();
        if !trimmed.is_empty() {
            trimmed
        } else if self.attachment_count > 0 {
            "Attachment-only turn"
        } else {
            "Empty turn"
        }
    }
}

/// Per-tab reconciled canonical queue state attached to [`super::Queue`].
#[derive(Default)]
pub struct CanonicalQueue {
    pub rows: Vec<CanonicalPendingRow>,
    pub optimistic: Vec<OptimisticQueued>,
    pub reply_paused: bool,
    retired: VecDeque<String>,
    retired_set: HashSet<String>,
    hold_fence: Option<SnapshotFence>,
    latest_fence: Option<SnapshotFence>,
    pub(super) synced_once: bool,
    retained_files: HashMap<String, Vec<Local>>,
    pending_cancels: HashSet<String>,
    ready_cancels: Vec<String>,
    pub(crate) owner_held: bool,
}

impl CanonicalQueue {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.optimistic.clear();
        self.retired.clear();
        self.retired_set.clear();
        self.retained_files.clear();
        self.pending_cancels.clear();
        self.ready_cancels.clear();
        (
            self.hold_fence,
            self.latest_fence,
            self.synced_once,
            self.owner_held,
        ) = (None, None, false, false);
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.optimistic.is_empty()
    }

    /// Returns `true` when `fence` shares an epoch with the latest reconciled fence and
    /// strictly precedes its sequence number.
    pub fn is_stale_fence(&self, fence: Option<&SnapshotFence>) -> bool {
        predates_opt(fence, self.latest_fence.as_ref())
    }

    pub fn has_pending_cancel(&self, submission_id: &str) -> bool {
        self.pending_cancels.contains(submission_id)
    }

    pub(super) fn retain_files(&mut self, submission_id: &str, files: Vec<Local>) {
        if !submission_id.is_empty() && !files.is_empty() {
            self.retained_files.insert(submission_id.to_owned(), files);
        }
    }

    pub(super) fn take_retained_files(&mut self, submission_id: &str) -> Vec<Local> {
        self.retained_files
            .remove(submission_id)
            .unwrap_or_default()
    }

    pub(in crate::core) fn retained_files(&self, submission_id: &str) -> &[Local] {
        let files = self.retained_files.get(submission_id);
        files.map_or(&[], Vec::as_slice)
    }

    pub(super) fn clear_retained_files(&mut self) {
        self.retained_files.clear();
    }

    pub(super) fn request_pending_cancel(&mut self, submission_id: &str) {
        if !submission_id.is_empty() {
            self.pending_cancels.insert(submission_id.to_owned());
        }
    }

    pub(super) fn take_pending_cancel(&mut self, submission_id: &str) -> bool {
        !submission_id.is_empty() && self.pending_cancels.remove(submission_id)
    }

    pub(super) fn drain_ready_cancels(&mut self) -> Vec<String> {
        std::mem::take(&mut self.ready_cancels)
    }

    pub(super) fn prune_optimistic_and_retained(&mut self, inflight: &HashSet<String>) {
        self.optimistic
            .retain(|o| inflight.contains(&o.submission_id));
        self.retained_files.retain(|id, _| inflight.contains(id));
        self.pending_cancels.retain(|id| inflight.contains(id));
    }

    pub fn is_retired(&self, admission_id: &str) -> bool {
        self.retired_set.contains(admission_id)
    }

    pub fn find_row(&self, admission_id: &str) -> Option<&CanonicalPendingRow> {
        self.rows.iter().find(|r| r.admission_id == admission_id)
    }

    pub fn visible_rows(&self) -> impl Iterator<Item = &CanonicalPendingRow> {
        self.rows.iter().filter(|r| r.is_visible())
    }

    pub fn has_visible(&self) -> bool {
        self.rows.iter().any(CanonicalPendingRow::is_visible) || !self.optimistic.is_empty()
    }

    pub fn has_visible_queued(&self) -> bool {
        self.rows.iter().any(|r| r.is_visible() && !r.is_lost()) || !self.optimistic.is_empty()
    }

    pub fn has_unknown(&self) -> bool {
        self.rows.iter().any(CanonicalPendingRow::is_lost)
    }

    pub fn visible_len(&self) -> usize {
        self.visible_rows()
            .count()
            .saturating_add(self.optimistic.len())
    }

    pub fn queued_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.status == AdmissionLifecycle::Queued)
            .count()
            .saturating_add(self.optimistic.len())
    }

    pub fn toggle_expand(&mut self, id: &str) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.admission_id == id) {
            row.expanded = !row.expanded;
        } else if let Some(opt) = self.optimistic.iter_mut().find(|o| o.submission_id == id) {
            opt.expanded = !opt.expanded;
        }
    }

    pub(crate) fn mark_retired(&mut self, admission_id: &str) {
        if admission_id.is_empty() || !self.retired_set.insert(admission_id.to_owned()) {
            return;
        }
        self.retired.push_back(admission_id.to_owned());
        while self.retired.len() > RETIRED_MEMORY {
            if let Some(old) = self.retired.pop_front() {
                self.retired_set.remove(&old);
            }
        }
    }

    pub fn retire(&mut self, admission_id: &str) {
        self.rows.retain(|r| r.admission_id != admission_id);
        self.mark_retired(admission_id);
    }

    pub(super) fn drop_optimistic(&mut self, id: &str) {
        if !id.is_empty() {
            self.optimistic.retain(|o| o.submission_id != id);
            self.retained_files.remove(id);
        }
    }

    /// Applies an `AdmissionStatus` RPC receipt monotonically without regressing status.
    pub(super) fn observe_receipt(
        &mut self,
        v: &Value,
        submission_id: &str,
        fallback_text: &str,
        fence: Option<SnapshotFence>,
        mark_steering: bool,
    ) {
        let admission_id = field(v, "admission_id");
        if admission_id.is_empty() {
            return;
        }
        self.drop_optimistic(submission_id);
        self.drop_optimistic(admission_id);
        let Some(status) = v
            .get("status")
            .and_then(Value::as_str)
            .and_then(AdmissionLifecycle::parse)
        else {
            return;
        };
        if status == AdmissionLifecycle::Retired {
            self.retire(admission_id);
            return;
        }
        if self.is_retired(admission_id) {
            return;
        }
        let (sequence, generation) = (
            v["sequence"].as_u64().unwrap_or(0),
            v["execution_generation"].as_u64(),
        );
        let steering = mark_steering && status == AdmissionLifecycle::Started;
        if let Some(existing) = self
            .rows
            .iter_mut()
            .find(|r| r.admission_id == admission_id)
        {
            if mark_steering && predates_opt(fence.as_ref(), existing.seen.as_ref()) {
                return;
            }
            if status.rank() >= existing.status_floor.rank() {
                (existing.status, existing.steering) = (status, steering);
                if !steering && status.rank() > existing.status_floor.rank() {
                    existing.status_floor = status;
                }
                existing.execution_generation = generation.or(existing.execution_generation);
                if sequence > 0 {
                    existing.sequence = sequence;
                }
                if existing.text.is_empty() && !fallback_text.is_empty() {
                    existing.text = fallback_text.to_owned();
                }
                if let Some(auto) = v.get("automation").and_then(Value::as_bool) {
                    existing.automatic = auto;
                }
            }
            existing.seen = later_fence(existing.seen.take(), fence);
            return;
        }
        if mark_steering && predates_opt(fence.as_ref(), self.latest_fence.as_ref()) {
            return;
        }
        let status_floor = if steering {
            AdmissionLifecycle::Queued
        } else {
            status
        };
        self.rows.push(CanonicalPendingRow {
            admission_id: admission_id.to_owned(),
            input_id: submission_id.to_owned(),
            sequence,
            status,
            status_floor,
            execution_generation: generation,
            text: fallback_text.to_owned(),
            can_steer: false,
            can_replace: false,
            steering,
            automatic: v["automation"] == true,
            display_kind: None,
            seen: fence,
            expanded: false,
        });
    }

    /// Reconciles a `pending` array and optional `queue_held` flag under `fence`.
    pub fn reconcile(
        &mut self,
        raw_pending: Option<&Value>,
        fence: Option<SnapshotFence>,
        held: Option<bool>,
        prior_holds: &[PendingAdmission],
    ) -> (Option<bool>, Option<Vec<PendingAdmission>>) {
        if predates_opt(fence.as_ref(), self.latest_fence.as_ref()) {
            return (None, None);
        }
        let mut holds: HashMap<&str, DetachedHold> = prior_holds
            .iter()
            .filter_map(|p| p.detached_hold.map(|h| (p.admission_id.as_str(), h)))
            .collect();
        let synced = match raw_pending {
            Some(Value::Array(items)) => {
                self.synced_once = true;
                Some(self.reconcile_rows(items, fence.as_ref(), &mut holds))
            }
            _ => None,
        };
        if let Some(f) = fence.as_ref()
            && self
                .latest_fence
                .as_ref()
                .is_none_or(|cur| !f.predates(cur))
        {
            self.latest_fence = Some(f.clone());
        }
        let parked = held.and_then(|is_held| {
            if predates_opt(fence.as_ref(), self.hold_fence.as_ref()) {
                return None;
            }
            if let Some(f) = fence {
                self.hold_fence = Some(f);
            }
            if is_held {
                self.owner_held = true;
                Some(true)
            } else if self.owner_held {
                self.owner_held = false;
                Some(false)
            } else {
                None
            }
        });
        (parked, synced)
    }

    fn reconcile_rows<'a>(
        &mut self,
        items: &'a [Value],
        fence: Option<&SnapshotFence>,
        holds: &mut HashMap<&'a str, DetachedHold>,
    ) -> Vec<PendingAdmission> {
        let mut known: HashMap<String, CanonicalPendingRow> = self
            .rows
            .drain(..)
            .map(|r| (r.admission_id.clone(), r))
            .collect();
        let mut next = Vec::with_capacity(items.len());
        let mut batch_idx: HashMap<String, usize> = HashMap::new();
        for raw in items {
            let aid = field(raw, "admission_id");
            let Some(status) = (!aid.is_empty())
                .then(|| {
                    raw.get("status")
                        .and_then(Value::as_str)
                        .and_then(AdmissionLifecycle::parse)
                })
                .flatten()
            else {
                continue;
            };
            let iid = field(raw, "input_id");
            let cancel_requested = self.take_pending_cancel(aid) | self.take_pending_cancel(iid);
            self.drop_optimistic(aid);
            self.drop_optimistic(iid);
            if status == AdmissionLifecycle::Retired {
                known.remove(aid);
                self.mark_retired(aid);
                continue;
            }
            if cancel_requested && status != AdmissionLifecycle::Unknown {
                self.ready_cancels.push(aid.to_owned());
            }
            if self.is_retired(aid) {
                continue;
            }
            match raw.get("detached_hold") {
                Some(v) if v.is_object() => {
                    if let Ok(h) = serde_json::from_value::<DetachedHold>(v.clone()) {
                        holds.insert(aid, h);
                    }
                }
                Some(v) if v.is_null() => {
                    holds.remove(aid);
                }
                _ => {}
            }
            let merged = merge_pending_row(known.remove(aid), raw, aid, iid, status, fence);
            if let Some(&pos) = batch_idx.get(aid) {
                next[pos] = merged;
            } else {
                batch_idx.insert(aid.to_owned(), next.len());
                next.push(merged);
            }
        }
        for (id, prev) in known {
            if predates_opt(fence, prev.seen.as_ref()) {
                next.push(prev);
            } else {
                self.mark_retired(&id);
            }
        }
        self.rows = next;
        self.rows
            .iter()
            .map(|r| PendingAdmission {
                admission_id: r.admission_id.clone(),
                sequence: r.sequence,
                status: r.status.as_str().to_owned(),
                execution_generation: r.execution_generation,
                detached_hold: holds.get(r.admission_id.as_str()).copied(),
                text: r.text.clone(),
                display_kind: r.display_kind.clone(),
            })
            .collect()
    }
}

fn merge_pending_row(
    prev: Option<CanonicalPendingRow>,
    raw: &Value,
    aid: &str,
    iid: &str,
    status: AdmissionLifecycle,
    fence: Option<&SnapshotFence>,
) -> CanonicalPendingRow {
    let text = raw["text"].as_str().unwrap_or_default();
    let sequence = raw["sequence"].as_u64().unwrap_or(0);
    let execution_generation = raw["execution_generation"].as_u64();
    let steering = raw["steering"] == true;
    let automatic = raw["automation"] == true;
    let display_kind = raw["display_kind"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let controls = raw.get("controls").and_then(Value::as_array);
    let can_steer = controls.is_some_and(|a| a.iter().any(|c| c == "steer"));
    let can_replace = controls.is_some_and(|a| a.iter().any(|c| c == "replace"));
    let Some(mut prev) = prev else {
        let floor = if steering && status == AdmissionLifecycle::Started {
            AdmissionLifecycle::Queued
        } else {
            status
        };
        return CanonicalPendingRow {
            admission_id: aid.to_owned(),
            input_id: iid.to_owned(),
            sequence,
            status,
            status_floor: floor,
            execution_generation,
            text: text.to_owned(),
            can_steer,
            can_replace,
            steering,
            automatic,
            display_kind,
            seen: fence.cloned(),
            expanded: false,
        };
    };
    if predates_opt(fence, prev.seen.as_ref()) {
        return prev;
    }
    prev.seen = later_fence(prev.seen.take(), fence.cloned());
    prev.automatic = automatic;
    if status.rank() < prev.status_floor.rank() {
        if prev.text.is_empty() && !text.is_empty() {
            prev.text = text.to_owned();
        }
        return prev;
    }
    if !steering && status.rank() > prev.status_floor.rank() {
        prev.status_floor = status;
    }
    (prev.status, prev.steering, prev.can_steer, prev.can_replace) =
        (status, steering, can_steer, can_replace);
    if !iid.is_empty() {
        prev.input_id = iid.to_owned();
    }
    if sequence > 0 {
        prev.sequence = sequence;
    }
    prev.execution_generation = execution_generation.or(prev.execution_generation);
    if !text.is_empty() {
        prev.text = text.to_owned();
    }
    prev.display_kind = display_kind.or(prev.display_kind);
    prev
}

/// In-flight canonical queue RPC payload carried inside `Action::Steer(SteerPending)`.
pub(super) enum CanonicalRpc {
    SubmitQueued {
        submission_id: String,
        text: String,
        reply_to: Option<ReplyTo>,
        reply_retry: Option<ReplyRetry>,
    },
    Cancel {
        admission_id: String,
    },
    SteerQueued {
        admission_id: String,
        observed_fence: Option<SnapshotFence>,
    },
    SteerReceipt {
        admission_id: String,
    },
    ReplaceQueued {
        admission_id: String,
        submission_id: String,
        text: String,
        reply_to: Option<ReplyTo>,
        reply_retry: Option<ReplyRetry>,
    },
    ResumeQueue {
        was_owner_held: bool,
    },
    ResolveUnknown {
        admission_id: String,
    },
}

impl Client {
    /// Returns `true` when the active slot negotiated the canonical session wire.
    pub fn is_canonical_gateway(&self) -> bool {
        self.reader.modern
    }

    /// Returns `true` when `tab` should enqueue directly into the server-owned FIFO.
    pub fn server_owns_queue_tab(&self, tab: &Tab) -> bool {
        tab.slot == self.slot
            && self.reader.modern
            && self.phase_for(tab) == Phase::Online
            && !self.tab_recovery_restarting(tab)
            && !tab.retry
            && tab.queue.attaching.is_none()
            && !self.opening_tab(tab.view_id)
            && !tab.chat.id.is_empty()
            && !tab.queue.canonical.reply_paused
    }

    /// Returns `true` when the active/routed tab should enqueue into the server-owned FIFO.
    pub fn server_owns_queue(&self) -> bool {
        self.active_tab()
            .is_some_and(|t| self.server_owns_queue_tab(t))
    }

    /// Marks the active tab's reply paused for continuation (holding queued input locally).
    pub fn set_reply_paused(&mut self, paused: bool) {
        self.queue.canonical.reply_paused = paused;
    }

    pub(super) fn current_queue_fence(&self) -> Option<SnapshotFence> {
        let chat = SnapshotFence::from_parts(&self.chat.epoch, Some(self.chat.seq));
        later_fence(self.queue.canonical.latest_fence.clone(), chat)
    }

    /// Returns `true` when a snapshot `(epoch, seq)` strictly predates the active tab's
    /// replay cursor or latest reconciled canonical queue fence within the same epoch.
    pub fn is_stale_snapshot_sequence(&self, epoch: &str, seq: Option<u64>) -> bool {
        let incoming = SnapshotFence::from_parts(epoch, seq);
        let current = self.current_queue_fence();
        predates_opt(incoming.as_ref(), current.as_ref())
    }

    pub(in crate::core) fn reconcile_canonical_queue(
        &mut self,
        raw_pending: Option<&Value>,
        fence: Option<SnapshotFence>,
        held: Option<bool>,
        is_snapshot: bool,
    ) {
        let stale = self.queue.canonical.is_stale_fence(fence.as_ref());
        let prior = self.queue.pending_entries.clone();
        let (parked, synced) = self
            .queue
            .canonical
            .reconcile(raw_pending, fence, held, &prior);
        if is_snapshot && !stale {
            let view = self.view_id;
            let inflight: HashSet<String> = self
                .pending
                .values()
                .filter(|p| p.owner == Some(view))
                .filter_map(|p| match &p.action {
                    Action::Steer(s) => match s.canonical.as_deref() {
                        Some(
                            CanonicalRpc::SubmitQueued { submission_id, .. }
                            | CanonicalRpc::ReplaceQueued { submission_id, .. },
                        ) => Some(submission_id.clone()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            self.queue
                .canonical
                .prune_optimistic_and_retained(&inflight);
        }
        if let Some(p) = parked {
            self.queue.parked = p;
        }
        if held.is_some() || self.queue.canonical.hold_fence.is_some() {
            self.chat.hold_supported = true;
            self.chat.queue_held = self.queue.canonical.owner_held;
        }
        self.sync_canonical_chat_counts(synced);
        for aid in self.queue.canonical.drain_ready_cancels() {
            let _ = self.cancel_queued_admission(&aid);
        }
    }

    pub(in crate::core) fn reconcile_canonical_event(&mut self, params: &Value, prev_seq: u64) {
        let payload = &params["payload"];
        if payload.get("pending").is_none() && payload.get("queue_held").is_none() {
            return;
        }
        let seq = params.get("seq").and_then(Value::as_u64);
        if seq.is_some_and(|n| n != 0 && n <= prev_seq) {
            return;
        }
        let g = params["execution_generation"]
            .as_u64()
            .or_else(|| payload["execution_generation"].as_u64());
        if g.is_some_and(|g| g < self.chat.generation)
            || payload["revision"]
                .as_u64()
                .is_some_and(|r| r < self.chat.revision)
        {
            return;
        }
        let raw_epoch = field(params, "replay_epoch");
        let epoch = if raw_epoch.is_empty() {
            self.chat.epoch.as_str()
        } else {
            raw_epoch
        };
        let fence = SnapshotFence::from_parts(epoch, seq.filter(|&n| n != 0));
        self.reconcile_canonical_queue(
            payload.get("pending"),
            fence,
            payload.get("queue_held").and_then(Value::as_bool),
            false,
        );
    }
}

#[cfg(test)]
#[path = "queue_canonical_auto_tests.rs"]
mod auto_tests;
#[cfg(test)]
#[path = "queue_canonical_fix_tests.rs"]
mod fix_tests;
#[cfg(test)]
#[path = "queue_canonical_tests.rs"]
mod tests;
