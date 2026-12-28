//! Viewer-clock check windows, pause-row state, and progress projection for held
//! detached workers, reconciled after every canonical `pending` frame.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::Queue;
use super::super::canonical::{
    AdmissionLifecycle, CanonicalPendingRow, OptimisticQueued, SnapshotFence,
};
use super::{DetachedHold, DetachedHoldStatus, HIDDEN_DISPLAY_KIND, RecheckDetachedHoldResult};
use crate::core::Tab;
use crate::core::chat::{Chat, field};

/// Longest automatic-check window honored from the wire.
const MAX_WINDOW_S: f64 = 86_400.0;
const ACTION_PREFIX: &str = "\0detached-hold:";
const ROW_ESCAPE_PREFIX: &str = "\0row:";
const MAX_HIDDEN_INTENTS: usize = 64;
pub(in crate::core) const MAX_CHAT_HIDDEN_IDS: usize = 128;

/// Pause-row copy not yet present in the generated catalog.
pub mod copy {
    pub const CHECKING: &str = "Checking the previous run";
    pub const PAUSED: &str = "Chat paused. The previous run may still be working.";
    pub const STILL_PAUSED: &str = "Still paused. The previous run may still be working.";
    pub const CHECK_AGAIN: &str = "Check again";
    pub const INSPECT: &str = "Inspect progress";
    pub const LEAVE_PAUSED: &str = "Leave paused";
    pub const CHECK_FAILED: &str = "Could not check the previous run. This chat is still paused.";
    pub const NO_PROGRESS: &str = "No progress saved yet.";
    pub const READ_FAILED: &str = "Could not read saved progress.";
}

/// Outcome of the most recent manual recheck.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HoldCheck {
    #[default]
    Idle,
    Checking,
    Unverified,
    Failed,
}

impl HoldCheck {
    /// Status line shown beside the pause controls after automatic checks end.
    pub const fn message(self) -> &'static str {
        match self {
            Self::Idle => copy::PAUSED,
            Self::Checking => copy::CHECKING,
            Self::Unverified => copy::STILL_PAUSED,
            Self::Failed => copy::CHECK_FAILED,
        }
    }
}

/// One read-only line of saved progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldProgressLine {
    User(String),
    Assistant(String),
    Tool { name: String, failed: bool },
}

/// Saved-progress dialog state; `None` on the view means the dialog is closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldProgress {
    Loading { request_id: u64 },
    Failed,
    Ready(Arc<[HoldProgressLine]>),
}

impl HoldProgress {
    /// Projects a stored message page, dropping hidden rows and model-only reasoning.
    pub fn from_page(page: &Value) -> Self {
        if !page["messages"].is_array() {
            return Self::Failed;
        }
        let chat = Chat::snapshot(&serde_json::json!({ "messages": page["messages"] }));
        let lines = chat.rows.iter().filter_map(|row| {
            let text = row.text.trim();
            match row.role {
                "user" if !text.is_empty() => Some(HoldProgressLine::User(text.to_owned())),
                "assistant" if !text.is_empty() => {
                    Some(HoldProgressLine::Assistant(text.to_owned()))
                }
                "tool" => row.tool.as_ref().map(|t| HoldProgressLine::Tool {
                    name: t.name.clone(),
                    failed: t.is_error || t.exit_code.is_some_and(|c| c != 0),
                }),
                _ => None,
            }
        });
        Self::Ready(lines.collect())
    }
}

/// Render-ready pause state for one held admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedHoldView {
    pub admission_id: String,
    /// Full automatic-check window length.
    pub duration: Duration,
    /// Viewer-clock instant when automatic checks end. The hold outlives it.
    pub deadline: Instant,
    pub check: HoldCheck,
    pub compact: bool,
    pub progress: Option<HoldProgress>,
    /// `false` while the owning chat is still reopening.
    pub enabled: bool,
}

impl DetachedHoldView {
    /// Time left in the automatic-check window at `now`.
    pub fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    /// Elapsed share of the automatic-check window in `0.0..=1.0`.
    pub fn elapsed_fraction(&self, now: Instant) -> f32 {
        let total = self.duration.as_secs_f32();
        if total <= 0.0 {
            return 1.0;
        }
        (1.0 - self.remaining(now).as_secs_f32() / total).clamp(0.0, 1.0)
    }
}

/// Pause-row control pressed by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachedHoldVerb {
    CheckAgain,
    Inspect,
    CloseInspect,
    Collapse,
    Expand,
}

impl DetachedHoldVerb {
    const ALL: [(Self, &'static str); 5] = [
        (Self::CheckAgain, "check"),
        (Self::Inspect, "inspect"),
        (Self::CloseInspect, "close"),
        (Self::Collapse, "collapse"),
        (Self::Expand, "expand"),
    ];
}

/// A pause-row control bound to one held admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedHoldAction {
    pub verb: DetachedHoldVerb,
    pub admission_id: String,
}

impl DetachedHoldAction {
    pub fn new(verb: DetachedHoldVerb, admission_id: impl Into<String>) -> Self {
        Self {
            verb,
            admission_id: admission_id.into(),
        }
    }

    /// Encodes this action as a reserved row id for string-only action channels.
    pub fn to_row_id(&self) -> String {
        let tag = DetachedHoldVerb::ALL
            .iter()
            .find(|(verb, _)| *verb == self.verb)
            .map_or("", |(_, tag)| tag);
        format!("{ACTION_PREFIX}{tag}:{}", self.admission_id)
    }

    /// Decodes [`Self::to_row_id`], returning `None` for ordinary row ids.
    pub fn from_row_id(id: &str) -> Option<Self> {
        let (tag, admission_id) = id.strip_prefix(ACTION_PREFIX)?.split_once(':')?;
        let (verb, _) = DetachedHoldVerb::ALL.iter().find(|(_, t)| *t == tag)?;
        Some(Self::new(*verb, admission_id))
    }

    /// Escapes an ordinary queued-row id so no opaque id can collide with [`Self::to_row_id`].
    pub fn encode_queue_row_id(id: &str) -> String {
        if id.starts_with('\0') {
            format!("{ROW_ESCAPE_PREFIX}{id}")
        } else {
            id.to_owned()
        }
    }

    /// Reverses [`Self::encode_queue_row_id`] (leaving unescaped ordinary ids unchanged).
    pub fn decode_queue_row_id(id: &str) -> &str {
        id.strip_prefix(ROW_ESCAPE_PREFIX).unwrap_or(id)
    }
}

struct HiddenIntent {
    submission_id: String,
    admission_id: Option<String>,
}

struct HoldWindow {
    admission_id: String,
    wire: DetachedHold,
    duration: Duration,
    deadline: Instant,
    /// Row watermark when the owner last listed this hold.
    seen: Option<SnapshotFence>,
    check: HoldCheck,
    compact: bool,
    progress: Option<HoldProgress>,
}

fn window_secs(raw: f64) -> Duration {
    if raw.is_finite() {
        Duration::from_secs_f64(raw.clamp(0.0, MAX_WINDOW_S))
    } else {
        Duration::ZERO
    }
}

impl HoldWindow {
    /// Translates owner-clock `remaining_s` once; a repeated listing may only shorten it.
    fn observe(prior: Option<Self>, admission_id: &str, wire: DetachedHold, now: Instant) -> Self {
        let deadline = now + window_secs(wire.remaining_s);
        let duration = window_secs(wire.check_deadline_at - wire.first_detected_at);
        match prior.filter(|p| p.wire.first_detected_at == wire.first_detected_at) {
            Some(p) => Self {
                wire,
                duration,
                deadline: p.deadline.min(deadline),
                ..p
            },
            None => Self {
                admission_id: admission_id.to_owned(),
                wire,
                duration,
                deadline,
                seen: None,
                check: HoldCheck::Idle,
                compact: false,
                progress: None,
            },
        }
    }
}

/// Per-tab detached-hold windows and hidden-submit intents attached to [`Queue`].
#[derive(Default)]
pub struct DetachedHolds {
    session_id: String,
    windows: Vec<HoldWindow>,
    hidden: VecDeque<HiddenIntent>,
    next_progress_id: u64,
}

impl DetachedHolds {
    fn matches_and_bind(&mut self, input_id: &str, admission_id: &str) -> bool {
        for intent in &mut self.hidden {
            if !input_id.is_empty() && intent.submission_id == input_id {
                if !admission_id.is_empty() && intent.admission_id.is_none() {
                    intent.admission_id = Some(admission_id.to_owned());
                }
                return true;
            }
            if !admission_id.is_empty() && intent.admission_id.as_deref() == Some(admission_id) {
                return true;
            }
        }
        false
    }
}

fn is_newer_fence(incoming: &SnapshotFence, seen: Option<&SnapshotFence>) -> bool {
    match seen {
        Some(prev) if incoming.epoch == prev.epoch => incoming.seq > prev.seq,
        Some(_) => true,
        None => incoming.seq > 0,
    }
}

/// Extracts non-steering `started` pending rows from an explicitly fenced snapshot.
/// When an `admission_id` appears multiple times, only its final status counts.
pub(in crate::core) fn collect_snapshot_started(v: &Value) -> Option<(SnapshotFence, Vec<Value>)> {
    let fence = SnapshotFence::from_parts(
        field(v, "replay_epoch"),
        v.get("last_sequence").and_then(Value::as_u64),
    )?;
    let items = v.get("pending").and_then(Value::as_array)?;
    let mut order: Vec<&str> = Vec::new();
    let mut latest: HashMap<&str, Option<&Value>> = HashMap::new();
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
        if !latest.contains_key(aid) {
            order.push(aid);
        }
        let started =
            (status == AdmissionLifecycle::Started && raw["steering"] != true).then_some(raw);
        latest.insert(aid, started);
    }
    let rows: Vec<Value> = order
        .into_iter()
        .filter_map(|aid| latest.remove(aid).flatten().cloned())
        .collect();
    (!rows.is_empty()).then_some((fence, rows))
}

impl Queue {
    fn sync_hold_session(&mut self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        if !self.holds.session_id.is_empty() && self.holds.session_id != session_id {
            self.holds.windows.clear();
            self.holds.hidden.clear();
        }
        if self.holds.session_id != session_id {
            self.holds.session_id.clear();
            self.holds.session_id.push_str(session_id);
        }
    }

    /// Returns `true` when a canonical row is marked hidden by the server or local intent.
    pub fn is_hidden_row(&self, row: &CanonicalPendingRow) -> bool {
        row.display_kind.as_deref() == Some(HIDDEN_DISPLAY_KIND)
            || self.is_hidden_identity(&row.input_id, &row.admission_id)
    }

    /// Returns `true` when an optimistic row is marked hidden by the server or local intent.
    pub fn is_hidden_optimistic(&self, opt: &OptimisticQueued) -> bool {
        opt.display_kind.as_deref() == Some(HIDDEN_DISPLAY_KIND)
            || self.is_hidden_identity(&opt.submission_id, "")
    }

    pub(super) fn has_hidden_intents(&self) -> bool {
        !self.holds.hidden.is_empty()
    }

    pub(super) fn is_hidden_admission(&self, admission_id: &str) -> bool {
        !admission_id.is_empty() && self.is_hidden_identity("", admission_id)
    }

    fn is_hidden_identity(&self, input_id: &str, admission_id: &str) -> bool {
        self.holds.hidden.iter().any(|h| {
            (!input_id.is_empty() && h.submission_id == input_id)
                || (!admission_id.is_empty() && h.admission_id.as_deref() == Some(admission_id))
        })
    }

    pub(super) fn record_hidden_intent(&mut self, session_id: &str, submission_id: &str) {
        if submission_id.is_empty() {
            return;
        }
        self.sync_hold_session(session_id);
        if self
            .holds
            .hidden
            .iter()
            .any(|h| h.submission_id == submission_id)
        {
            return;
        }
        if self.holds.hidden.len() >= MAX_HIDDEN_INTENTS {
            self.holds.hidden.pop_front();
        }
        self.holds.hidden.push_back(HiddenIntent {
            submission_id: submission_id.to_owned(),
            admission_id: None,
        });
    }

    pub(super) fn bind_hidden_admission(&mut self, submission_id: &str, admission_id: &str) {
        if submission_id.is_empty() || admission_id.is_empty() {
            return;
        }
        if let Some(intent) = self
            .holds
            .hidden
            .iter_mut()
            .find(|h| h.submission_id == submission_id)
            && intent.admission_id.is_none()
        {
            intent.admission_id = Some(admission_id.to_owned());
        }
    }

    pub(super) fn bind_hidden_raw_pending(&mut self, raw_pending: Option<&Value>) {
        let Some(items) = raw_pending.and_then(Value::as_array) else {
            return;
        };
        for raw in items {
            let aid = field(raw, "admission_id");
            if aid.is_empty() {
                continue;
            }
            for key in ["input_id", "submission_id", "client_turn_id"] {
                self.bind_hidden_admission(field(raw, key), aid);
            }
        }
    }

    pub(super) fn sync_hidden_rows(
        &mut self,
        session_id: &str,
        active_sub: &str,
        active_adm: &str,
        inflight: &HashSet<String>,
    ) {
        self.sync_hold_session(session_id);
        for row in &mut self.canonical.rows {
            if self
                .holds
                .matches_and_bind(&row.input_id, &row.admission_id)
            {
                row.display_kind = Some(HIDDEN_DISPLAY_KIND.to_owned());
            }
        }
        let holds = &self.holds;
        for entry in &mut self.pending_entries {
            if entry.display_kind.as_deref() != Some(HIDDEN_DISPLAY_KIND)
                && !entry.admission_id.is_empty()
                && holds
                    .hidden
                    .iter()
                    .any(|h| h.admission_id.as_deref() == Some(entry.admission_id.as_str()))
            {
                entry.display_kind = Some(HIDDEN_DISPLAY_KIND.to_owned());
            }
        }
        let canonical = &self.canonical;
        self.holds.hidden.retain(|h| {
            let sub = h.submission_id.as_str();
            let adm = h.admission_id.as_deref().unwrap_or("");
            (!active_sub.is_empty() && active_sub == sub)
                || (!active_adm.is_empty() && !adm.is_empty() && active_adm == adm)
                || inflight.contains(sub)
                || canonical.optimistic.iter().any(|o| o.submission_id == sub)
                || canonical
                    .rows
                    .iter()
                    .any(|r| r.input_id == sub || (!adm.is_empty() && r.admission_id == adm))
        });
    }

    pub(super) fn hidden_id_snapshot(&self) -> VecDeque<String> {
        let mut dst = VecDeque::with_capacity(self.holds.hidden.len().saturating_mul(2));
        for intent in &self.holds.hidden {
            if dst.len() < MAX_CHAT_HIDDEN_IDS {
                dst.push_back(intent.submission_id.clone());
            }
            if let Some(adm) = &intent.admission_id
                && dst.len() < MAX_CHAT_HIDDEN_IDS
            {
                dst.push_back(adm.clone());
            }
        }
        dst
    }
    /// Returns the active detached-hold window for `admission_id`, if present.
    pub fn detached_hold(&self, admission_id: &str) -> Option<&DetachedHold> {
        self.pending_entries
            .iter()
            .find(|e| e.admission_id == admission_id)
            .and_then(|e| e.detached_hold.as_ref())
            .or_else(|| self.hold_window(admission_id).map(|w| &w.wire))
    }

    /// Returns `true` when any pending admission carries an active detached hold.
    pub fn has_detached_hold(&self) -> bool {
        self.pending_entries
            .iter()
            .any(|e| e.detached_hold.is_some())
            || self
                .holds
                .windows
                .iter()
                .any(|w| self.hold_window(&w.admission_id).is_some())
    }

    fn hold_window(&self, admission_id: &str) -> Option<&HoldWindow> {
        self.canonical
            .find_row(admission_id)
            .filter(|r| r.is_lost())?;
        self.holds
            .windows
            .iter()
            .find(|w| w.admission_id == admission_id)
    }

    /// Projects the pause state for `admission_id`, or `None` when it is not held.
    pub fn detached_hold_view(
        &self,
        admission_id: &str,
        enabled: bool,
    ) -> Option<DetachedHoldView> {
        self.hold_window(admission_id).map(|w| DetachedHoldView {
            admission_id: w.admission_id.clone(),
            duration: w.duration,
            deadline: w.deadline,
            check: w.check,
            compact: w.compact,
            progress: w.progress.clone(),
            enabled,
        })
    }

    /// Moves freshly reconciled holds into viewer-clock windows.
    ///
    /// A row whose watermark advanced without listing a hold was released by its
    /// owner; one whose watermark did not move keeps its window. The shared floor
    /// stays [`AdmissionLifecycle::Unknown`] so unfenced snapshots and delayed
    /// receipts cannot unpause a held turn outside an explicit fenced update.
    pub(in crate::core) fn sync_detached_holds(&mut self, session_id: &str, now: Instant) {
        self.sync_hold_session(session_id);
        let mut prior = std::mem::take(&mut self.holds.windows);
        for row in self.canonical.rows.iter_mut().filter(|r| r.is_lost()) {
            let listed = self
                .pending_entries
                .iter_mut()
                .find(|e| e.admission_id == row.admission_id)
                .and_then(|e| e.detached_hold.take());
            let known = prior
                .iter()
                .position(|w| w.admission_id == row.admission_id)
                .map(|i| prior.swap_remove(i));
            let window = match listed {
                Some(wire) => Some(HoldWindow::observe(known, &row.admission_id, wire, now)),
                None => known.filter(|w| row.seen.is_none() || w.seen == row.seen),
            };
            row.status_floor = AdmissionLifecycle::Unknown;
            if let Some(mut window) = window {
                window.seen.clone_from(&row.seen);
                self.holds.windows.push(window);
            }
        }
        // Rows that left `unknown` cannot carry a hold into the next frame.
        for entry in &mut self.pending_entries {
            if self.canonical.find_row(&entry.admission_id).is_some() {
                entry.detached_hold = None;
            }
        }
    }

    /// Temporarily lowers `status_floor` to `Started` only for held `unknown` rows
    /// strictly older than `fence`. Callers must run [`Self::sync_detached_holds`]
    /// immediately after reconciling so the floor never stays lowered.
    pub(crate) fn unlock_held_rows_for_fence(&mut self, fence: &SnapshotFence) {
        for row in self.canonical.rows.iter_mut().filter(|r| r.is_lost()) {
            let held = self
                .holds
                .windows
                .iter()
                .any(|w| w.admission_id == row.admission_id);
            if held && is_newer_fence(fence, row.seen.as_ref()) {
                row.status_floor = AdmissionLifecycle::Started;
            }
        }
    }

    /// Applies `unknown -> started` reattachment for held rows carried in an
    /// explicitly fenced, strictly newer snapshot right after `reconcile_canonical_queue`.
    pub(super) fn apply_snapshot_reattach(
        &mut self,
        session_id: &str,
        fence: &SnapshotFence,
        started: &[Value],
    ) {
        self.sync_hold_session(session_id);
        if self.holds.windows.is_empty() || self.canonical.is_stale_fence(Some(fence)) {
            return;
        }
        for raw in started {
            let aid = field(raw, "admission_id");
            let Some(w) = self.holds.windows.iter().find(|w| w.admission_id == aid) else {
                continue;
            };
            if !is_newer_fence(fence, w.seen.as_ref()) {
                continue;
            }
            let Some(row) = self
                .canonical
                .rows
                .iter_mut()
                .find(|r| r.admission_id == aid && r.is_lost())
            else {
                continue;
            };
            let controls = raw.get("controls").and_then(Value::as_array);
            let iid = field(raw, "input_id");
            let text = raw["text"].as_str().unwrap_or_default();
            let sequence = raw["sequence"].as_u64().unwrap_or(0);
            let execution_generation = raw["execution_generation"].as_u64();
            let display_kind = raw["display_kind"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            row.status = AdmissionLifecycle::Started;
            row.status_floor = AdmissionLifecycle::Started;
            row.steering = false;
            row.can_steer = controls.is_some_and(|a| a.iter().any(|c| c == "steer"));
            row.can_replace = controls.is_some_and(|a| a.iter().any(|c| c == "replace"));
            if !iid.is_empty() {
                row.input_id = iid.to_owned();
            }
            if sequence > 0 {
                row.sequence = sequence;
            }
            row.execution_generation = execution_generation.or(row.execution_generation);
            if !text.is_empty() {
                row.text = text.to_owned();
            }
            row.display_kind = display_kind.or(row.display_kind.take());
            if let Some(entry) = self
                .pending_entries
                .iter_mut()
                .find(|e| e.admission_id == aid)
            {
                entry.status = AdmissionLifecycle::Started.as_str().to_owned();
                entry.detached_hold = None;
                entry.sequence = row.sequence;
                entry.execution_generation = row.execution_generation;
                entry.text.clone_from(&row.text);
                entry.display_kind.clone_from(&row.display_kind);
            }
        }
    }
}

impl Tab {
    fn hold_window_mut(&mut self, admission_id: &str) -> Option<&mut HoldWindow> {
        self.queue
            .holds
            .windows
            .iter_mut()
            .find(|w| w.admission_id == admission_id)
    }

    /// Marks a manual recheck in flight, returning `false` when one already is.
    pub(super) fn begin_hold_check(&mut self, admission_id: &str) -> bool {
        self.hold_window_mut(admission_id).is_some_and(|w| {
            std::mem::replace(&mut w.check, HoldCheck::Checking) != HoldCheck::Checking
        })
    }

    /// Records a recheck reply. Only the owner's next `pending` frame lifts the hold.
    pub fn finish_hold_check(&mut self, admission_id: &str, reply: Result<Value, String>) {
        let status = reply
            .ok()
            .and_then(|v| serde_json::from_value::<RecheckDetachedHoldResult>(v).ok())
            .map(|r| r.status);
        if let Some(w) = self.hold_window_mut(admission_id) {
            w.check = match status {
                Some(DetachedHoldStatus::Unverified) => HoldCheck::Unverified,
                Some(DetachedHoldStatus::Alive | DetachedHoldStatus::Dead) => HoldCheck::Idle,
                None => HoldCheck::Failed,
            };
        }
    }

    /// Collapses (`Leave paused`) or restores the expired pause row.
    pub fn set_hold_compact(&mut self, admission_id: &str, compact: bool) {
        if let Some(w) = self.hold_window_mut(admission_id) {
            w.compact = compact;
        }
    }

    /// Opens the saved-progress dialog, returning the per-open request id or
    /// `None` when the hold is gone.
    pub fn open_hold_progress(&mut self, admission_id: &str) -> Option<u64> {
        let request_id = self.queue.holds.next_progress_id.wrapping_add(1);
        let w = self
            .queue
            .holds
            .windows
            .iter_mut()
            .find(|w| w.admission_id == admission_id)?;
        w.progress = Some(HoldProgress::Loading { request_id });
        self.queue.holds.next_progress_id = request_id;
        Some(request_id)
    }

    /// Closes the saved-progress dialog.
    pub fn close_hold_progress(&mut self, admission_id: &str) {
        if let Some(w) = self.hold_window_mut(admission_id) {
            w.progress = None;
        }
    }

    /// Fills an open, still-loading dialog whose `request_id` matches; a closed
    /// or reopened dialog ignores stale pages.
    pub fn finish_hold_progress(
        &mut self,
        admission_id: &str,
        request_id: u64,
        progress: HoldProgress,
    ) {
        if let Some(w) = self.hold_window_mut(admission_id).filter(|w| {
            matches!(w.progress, Some(HoldProgress::Loading { request_id: id }) if id == request_id)
        }) {
            w.progress = Some(progress);
        }
    }
}
