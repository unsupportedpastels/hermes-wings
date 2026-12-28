//! Reads back what a Steer reached when its answer never arrived. It never sends the text again.
use super::canonical::{AdmissionLifecycle, CanonicalRpc};
use super::*;
use std::time::{Duration, Instant};

const PROMPT_RECEIPT_METHOD: &str = "prompt.receipt";
/// Receipt reads per lost answer.
const MAX_READS: u8 = 8;
/// How long one lost answer stays open.
pub(in crate::core) const RECHECK_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Refusals the gateway answers before the Steer takes effect.
const REFUSALS: [&str; 10] = [
    "admission_started",
    "not_found",
    "permission_denied",
    "profile_mismatch",
    "runtime_draining",
    "runtime_retired",
    "session_idle",
    "stale_epoch",
    "steer_unavailable",
    "unsupported_control",
];

/// Where a Steer went after its answer was lost. None of these says the correction was applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LostSteerOutcome {
    /// The turn it was steered into ended, and the model replied after it.
    Consumed,
    /// The turn it was steered into ended without a reply after it.
    NeedsConfirmation,
    /// The queue ran it as its own turn.
    RanSeparately,
    /// The queue ran it as its own turn, which failed.
    RanSeparatelyFailed,
    /// Nothing proves where it went.
    Unknown,
}

/// A finished check, ready to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LostSteerNotice {
    pub admission_id: String,
    pub outcome: LostSteerOutcome,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    online: bool,
    busy: bool,
    /// The queued row, while the gateway still lists it.
    row: Option<AdmissionLifecycle>,
}

pub(in crate::core) struct LostSteer {
    admission_id: String,
    stored: String,
    /// Something changed since the last read, so its answer may differ now.
    due: bool,
    reads: u8,
    since: Instant,
    seen: Seen,
}

enum Verdict {
    Landed,
    NotSent,
    Open,
    Report(LostSteerOutcome),
}

fn classify(receipt: &Value) -> Verdict {
    use LostSteerOutcome::{
        Consumed, NeedsConfirmation, RanSeparately, RanSeparatelyFailed, Unknown,
    };
    let outcome = match (field(receipt, "status"), field(receipt, "outcome")) {
        ("queued" | "started", _) => return Verdict::Open,
        ("terminal", "steered") => return Verdict::Landed,
        ("terminal", "cancelled") => return Verdict::NotSent,
        ("terminal", "completed") => RanSeparately,
        ("terminal", "failed") => RanSeparatelyFailed,
        ("terminal", "interrupted") => match field(receipt, "steer_evidence") {
            "consumed" => Consumed,
            "needs_confirmation" => NeedsConfirmation,
            _ => Unknown,
        },
        _ => Unknown,
    };
    Verdict::Report(outcome)
}

/// Whether a failed Steer may still have reached the turn. A refusal answers that itself.
pub(super) fn is_ambiguous(message: &str) -> bool {
    !REFUSALS.iter().any(|r| message.contains(r))
}

impl Queue {
    pub(super) fn is_lost_steer(&self, admission_id: &str) -> bool {
        self.lost_steers
            .iter()
            .any(|l| l.admission_id == admission_id)
    }
}

impl Client {
    /// Finished checks since the last call.
    pub fn take_steer_notices(&mut self) -> Vec<LostSteerNotice> {
        self.recheck_lost_steers();
        std::mem::take(&mut self.steer_notices)
    }

    fn steer_seen(&self, admission_id: &str) -> Seen {
        Seen {
            online: self.phase == Phase::Online && !self.opening() && !self.chat.id.is_empty(),
            busy: self.chat.busy,
            row: self
                .queue
                .canonical
                .find_row(admission_id)
                .map(|r| r.status),
        }
    }

    pub(super) fn track_lost_steer(&mut self, admission_id: String) {
        if self.queue.is_lost_steer(&admission_id) {
            return;
        }
        let seen = self.steer_seen(&admission_id);
        let stored = self.chat.stored.clone();
        self.queue.lost_steers.push(LostSteer {
            stored,
            // A running turn has not settled the message yet: wait for it instead of asking.
            due: !(seen.online && seen.busy && seen.row.is_some()),
            reads: 0,
            since: Instant::now(),
            seen,
            admission_id,
        });
    }

    /// Call before pending requests are dropped: a Steer among them has lost its answer.
    pub(in crate::core) fn keep_lost_steers(&mut self, view: Option<u64>) {
        self.keep_pending_sends(view);
        let dropped: Vec<(u64, String, bool)> = self
            .pending
            .values()
            .filter(|p| view.is_none() || p.owner == view)
            .filter_map(|p| match &p.action {
                Action::Steer(s) => match s.canonical.as_deref()? {
                    CanonicalRpc::SteerQueued { admission_id, .. } => {
                        Some((p.owner?, admission_id.clone(), false))
                    }
                    CanonicalRpc::SteerReceipt { admission_id } => {
                        Some((p.owner?, admission_id.clone(), true))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        for (owner, admission_id, reading) in dropped {
            let Some(index) = self.index_of(owner) else {
                continue;
            };
            self.with_tab(index, |c| {
                if !reading {
                    c.track_lost_steer(admission_id.clone());
                }
                let lost = &mut c.queue.lost_steers;
                if let Some(l) = lost.iter_mut().find(|l| l.admission_id == admission_id) {
                    l.due = true;
                }
            });
        }
    }

    /// Reads a receipt only when the turn settled, the gateway came back or the queued row changed.
    pub(in crate::core) fn recheck_lost_steers(&mut self) {
        self.advance_held_enters();
        for index in 0..self.tabs.len() {
            if self
                .tabs
                .get(index)
                .is_some_and(|t| !t.queue.lost_steers.is_empty())
            {
                self.with_tab(index, Self::recheck_tab_steers);
            }
        }
    }

    fn recheck_tab_steers(&mut self) {
        let ids: Vec<String> = self
            .queue
            .lost_steers
            .iter()
            .map(|l| l.admission_id.clone())
            .collect();
        for id in ids {
            let now = self.steer_seen(&id);
            let stored = self.chat.stored.clone();
            let Some(lost) = self
                .queue
                .lost_steers
                .iter_mut()
                .find(|l| l.admission_id == id)
            else {
                continue;
            };
            let old = std::mem::replace(&mut lost.seen, now);
            lost.due |= (old.busy && !now.busy)
                || (!old.online && now.online)
                || (now.online && old.row != now.row);
            if lost.since.elapsed() >= RECHECK_WINDOW || lost.stored != stored {
                self.settle_lost_steer(&id, LostSteerOutcome::Unknown);
            } else if lost.due && now.online && !self.reading_steer(&id) {
                self.read_steer_receipt(&id);
            }
        }
    }

    fn reading_steer(&self, id: &str) -> bool {
        self.pending.values().any(|p| {
            matches!(&p.action, Action::Steer(s) if matches!(
                s.canonical.as_deref(),
                Some(CanonicalRpc::SteerReceipt { admission_id }) if admission_id == id
            ))
        })
    }

    fn read_steer_receipt(&mut self, id: &str) {
        let Some(lost) = self
            .queue
            .lost_steers
            .iter_mut()
            .find(|l| l.admission_id == id)
        else {
            return;
        };
        if lost.reads >= MAX_READS {
            return self.settle_lost_steer(id, LostSteerOutcome::Unknown);
        }
        (lost.due, lost.reads) = (false, lost.reads + 1);
        let params = json!({"session_id": self.chat.id, "admission_id": id});
        let rpc = CanonicalRpc::SteerReceipt {
            admission_id: id.to_owned(),
        };
        self.send_canonical_rpc(PROMPT_RECEIPT_METHOD, params, None, rpc);
    }

    pub(super) fn steer_receipt_read(&mut self, id: &str, receipt: &Value) {
        if field(receipt, "admission_id") != id {
            return self.settle_lost_steer(id, LostSteerOutcome::Unknown);
        }
        match classify(receipt) {
            Verdict::Open => {}
            Verdict::Report(outcome) => self.settle_lost_steer(id, outcome),
            Verdict::Landed => self.queue.lost_steers.retain(|l| l.admission_id != id),
            Verdict::NotSent => {
                self.queue.lost_steers.retain(|l| l.admission_id != id);
                self.error = "Could not steer queued turn: it was withdrawn".into();
            }
        }
    }

    /// A gateway that cannot answer never will; any other failure waits for the next change.
    pub(super) fn steer_receipt_failed(&mut self, id: &str, message: &str) {
        let lower = message.to_ascii_lowercase();
        if ["not_found", "not found", "unknown method", "unsupported"]
            .iter()
            .any(|m| lower.contains(m))
        {
            self.settle_lost_steer(id, LostSteerOutcome::Unknown);
        }
    }

    fn settle_lost_steer(&mut self, id: &str, outcome: LostSteerOutcome) {
        self.queue.lost_steers.retain(|l| l.admission_id != id);
        self.steer_notices.push(LostSteerNotice {
            admission_id: id.to_owned(),
            outcome,
        });
    }

    #[cfg(test)]
    pub(super) fn age_lost_steers(&mut self, by: Duration) {
        for lost in &mut self.queue.lost_steers {
            lost.since = lost.since.checked_sub(by).unwrap();
        }
    }
}

#[cfg(test)]
#[path = "lost_steer_tests.rs"]
mod tests;
