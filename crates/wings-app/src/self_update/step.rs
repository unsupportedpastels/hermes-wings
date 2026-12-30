//! Plain-language build step parsing, elapsed-minute formatting, and status-bar state helpers.

use std::fs::File;
use std::io::{self, Read};
use std::time::{Duration, Instant};

use wings_shell::model::ClientUpdateState;

pub(super) const DEFAULT_STEP: &str = "Building the update";
const MAX_PENDING_LINE: usize = 4_096;
const READ_CHUNK: usize = 16_384;
const MAX_CHUNKS_PER_POLL: usize = 8;
const MAX_STEP_TOTAL: u32 = 999;

/// Current installer step extracted from real installer output or stage milestones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct BuildStep {
    pub(super) label: String,
    pub(super) step: Option<(u32, u32)>,
}

impl BuildStep {
    pub(super) fn plain(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            step: None,
        }
    }

    pub(super) fn display_label(&self) -> &str {
        let trimmed = self.label.trim();
        if trimmed.is_empty() {
            DEFAULT_STEP
        } else {
            trimmed
        }
    }

    #[cfg(test)]
    pub(super) fn plain_text(&self) -> String {
        match self.step {
            Some((n, m)) => format!("{} · Step {n} of {m}", self.display_label()),
            None => self.display_label().to_owned(),
        }
    }

    /// Formats the optional `Step N of M` and elapsed minute badge beside the status line.
    pub(super) fn meta(&self, elapsed_min: u64) -> Option<String> {
        match (self.step, elapsed_min) {
            (Some((n, m)), 0) => Some(format!("Step {n} of {m}")),
            (Some((n, m)), mins) => Some(format!("Step {n} of {m} · {mins} min")),
            (None, 0) => None,
            (None, mins) => Some(format!("{mins} min")),
        }
    }
}

/// Incrementally parses complete lines from an installer log into the latest [`BuildStep`].
#[derive(Default)]
pub(super) struct StepTracker {
    current: BuildStep,
    pending: Vec<u8>,
}

impl StepTracker {
    pub(super) fn push_bytes(&mut self, bytes: &[u8]) -> Option<BuildStep> {
        let mut changed = false;
        let mut start = 0;
        for (idx, &byte) in bytes.iter().enumerate() {
            if byte == b'\n' {
                if self.pending.is_empty() {
                    let line = String::from_utf8_lossy(&bytes[start..idx]);
                    changed |= self.feed_line(&line);
                } else {
                    self.append_pending(&bytes[start..idx]);
                    let raw = std::mem::take(&mut self.pending);
                    let line = String::from_utf8_lossy(&raw);
                    changed |= self.feed_line(&line);
                }
                start = idx + 1;
            }
        }
        if start < bytes.len() {
            self.append_pending(&bytes[start..]);
        }
        changed.then(|| self.current.clone())
    }

    pub(super) fn flush(&mut self) -> Option<BuildStep> {
        if self.pending.is_empty() {
            return None;
        }
        let raw = std::mem::take(&mut self.pending);
        let line = String::from_utf8_lossy(&raw);
        self.feed_line(&line).then(|| self.current.clone())
    }

    fn append_pending(&mut self, slice: &[u8]) {
        let room = MAX_PENDING_LINE.saturating_sub(self.pending.len());
        if room > 0 {
            self.pending
                .extend_from_slice(&slice[..slice.len().min(room)]);
        }
    }

    fn set_if_changed(&mut self, next: BuildStep) -> bool {
        if self.current == next {
            false
        } else {
            self.current = next;
            true
        }
    }

    pub(super) fn feed_line(&mut self, raw: &str) -> bool {
        let line = raw.trim_end_matches('\r').trim();
        let Some(body) = line.strip_prefix("install: ") else {
            return false;
        };
        let body = body.trim();
        if let Some(rest) = body.strip_prefix('[') {
            return self.feed_numbered(rest);
        }
        if body
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("output: "))
        {
            return self.feed_output_log(body[8..].trim());
        }
        if body.starts_with("Staged:") {
            if self.current.label == "Checking the new version" {
                return false;
            }
            return self.set_if_changed(BuildStep::plain("Checking the new version"));
        }
        if body
            .to_ascii_lowercase()
            .starts_with("finishing an interrupted install")
            && self.current.step.is_none()
        {
            return self.set_if_changed(BuildStep::plain("Cleaning up an earlier update"));
        }
        false
    }

    fn feed_numbered(&mut self, rest: &str) -> bool {
        let Some((nums, tail)) = rest.split_once(']') else {
            return false;
        };
        let Some((num_s, total_s)) = nums.split_once('/') else {
            return false;
        };
        let (Ok(n), Ok(m)) = (num_s.trim().parse::<u32>(), total_s.trim().parse::<u32>()) else {
            return false;
        };
        if n == 0 || n > m || m > MAX_STEP_TOTAL {
            return false;
        }
        let label = classify_step_text(tail.trim());
        self.set_if_changed(BuildStep {
            label: label.to_owned(),
            step: Some((n, m)),
        })
    }

    fn feed_output_log(&mut self, path: &str) -> bool {
        let label = if ends_with_log(path, "download.log") {
            "Downloading"
        } else if ends_with_log(path, "pages.log") || ends_with_log(path, "patch.log") {
            "Building the pages"
        } else if ends_with_log(path, "app.log") {
            "Building the app"
        } else {
            return false;
        };
        // Keep the script's own [N/M] step on macOS and Windows when the log line
        // belongs to the step that was just announced.
        if self.current.label == label {
            return false;
        }
        self.set_if_changed(BuildStep::plain(label))
    }
}

fn classify_step_text(text: &str) -> &'static str {
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("pages: already built") {
        "Pages already built"
    } else if lower.starts_with("downloading node.js") {
        "Downloading build tools"
    } else if lower.starts_with("downloading ") || lower == "downloading" {
        "Downloading"
    } else if lower.starts_with("building the pages") {
        "Building the pages"
    } else if lower.starts_with("building the app") {
        "Building the app"
    } else if lower.starts_with("installing to") || lower.starts_with("checking ") {
        "Checking the new version"
    } else {
        DEFAULT_STEP
    }
}

fn ends_with_log(path: &str, name: &str) -> bool {
    let Some(prefix) = path.strip_suffix(name) else {
        return false;
    };
    prefix.is_empty() || prefix.ends_with('/') || prefix.ends_with('\\')
}

/// Reads newly appended bytes from `log`, coalescing any burst to the latest step.
pub(super) fn read_new_step(
    log: &mut File,
    tracker: &mut StepTracker,
    show: &mut impl FnMut(BuildStep),
) -> io::Result<()> {
    let mut buf = [0_u8; READ_CHUNK];
    let mut latest = None;
    for _ in 0..MAX_CHUNKS_PER_POLL {
        let n = log.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(step) = tracker.push_bytes(&buf[..n]) {
            latest = Some(step);
        }
        if n < READ_CHUNK {
            break;
        }
    }
    if let Some(step) = latest {
        show(step);
    }
    Ok(())
}

pub(super) fn elapsed_minutes(started: Instant, now: Instant) -> u64 {
    now.saturating_duration_since(started).as_secs() / 60
}

pub(super) fn next_minute_delay(started: Instant, now: Instant) -> Duration {
    let elapsed = now.saturating_duration_since(started);
    let next_min = (elapsed.as_secs() / 60).saturating_add(1);
    Duration::from_secs(next_min.saturating_mul(60))
        .saturating_sub(elapsed)
        .max(Duration::from_millis(1))
}

pub(super) fn desired_bar_state(
    actively_building: bool,
    ready: bool,
    view_open: bool,
) -> ClientUpdateState {
    if ready {
        ClientUpdateState::Ready
    } else if actively_building && !view_open {
        ClientUpdateState::Updating
    } else {
        ClientUpdateState::Idle
    }
}
