//! A remote start is an epoch timestamp. Translate it once, then time the wait
//! on the same monotonic clock used for local submissions.
use super::Chat;
use serde_json::Value;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub(super) struct ReportedStart {
    instant: Instant,
    generation: u64,
    admission: String,
}

fn start_at(value: &Value, wall: SystemTime, now: Instant) -> Option<Instant> {
    let start = Duration::try_from_secs_f64(value.as_f64()?).ok()?;
    let age = wall.duration_since(UNIX_EPOCH).ok()?.checked_sub(start)?;
    // Small positive values such as relative seconds would otherwise time a
    // wait from 1970, even on systems where Instant can represent that.
    if start.is_zero() || age > Duration::from_secs(30 * 24 * 60 * 60) {
        return None;
    }
    now.checked_sub(age)
}

impl Chat {
    /// When this turn began, preferring the locally observed submission.
    pub fn turn_started(&self) -> Option<Instant> {
        self.turn_started.or_else(|| {
            let start = self.reported_start.as_ref()?;
            let same_admission = start.admission.is_empty()
                || self.admission.is_empty()
                || start.admission == self.admission;
            (same_admission && start.generation == self.generation).then_some(start.instant)
        })
    }

    /// Only called after the info generation and revision have been accepted.
    pub(super) fn apply_running(&mut self, p: &Value, read_clock: bool) {
        if p["running"] == true {
            self.metrics.start();
            self.busy = true;
            self.queued_submission = false;
            if read_clock && self.turn_started().is_none() {
                self.reported_start = self.reported_start_from(p);
            }
        } else if p["running"] == false {
            self.reported_start = None;
            if self.queued == 0 && self.submission.is_empty() && self.busy {
                self.finish();
            }
            if p["queue_held"] == true {
                self.finish();
            }
        }
    }

    fn reported_start_from(&self, p: &Value) -> Option<ReportedStart> {
        let value = p.get("turn_started_at").or_else(|| {
            let info = &p["info"];
            let start = info.get("turn_started_at")?;
            let current = info["running"] != false
                && info["execution_generation"]
                    .as_u64()
                    .is_none_or(|g| g == self.generation)
                && info["revision"].as_u64().is_none_or(|r| r == self.revision);
            current.then_some(start)
        })?;
        Some(ReportedStart {
            instant: start_at(value, SystemTime::now(), Instant::now())?,
            generation: self.generation,
            admission: self.admission.clone(),
        })
    }

    pub(super) fn resume_clock(&mut self, previous: &Self) {
        if previous.turn_started().is_some() {
            self.turn_started = previous.turn_started;
            self.reported_start.clone_from(&previous.reported_start);
        }
    }
}

#[cfg(test)]
#[path = "turn_clock_tests.rs"]
mod tests;
