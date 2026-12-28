//! Failed-turn settlement: one error row per turn, and streamed text that is never rewritten.
use super::Chat;
use super::news::ChatNews;
use crate::core::error_surface::{self, ErrorSurface};
use crate::core::{Value, field};

#[cfg(test)]
#[path = "failure_tests.rs"]
mod tests;

fn first<'a>(candidates: impl IntoIterator<Item = &'a str>) -> &'a str {
    candidates
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

/// Whether a terminal frame reports a failed turn.
pub(super) fn is_failure(p: &Value) -> bool {
    p["status"] == "error" || !field(p, "error").is_empty()
}

/// Whether the frame's `text` is reply text to keep rather than the error sentence.
fn keeps_text(p: &Value) -> bool {
    p["partial"] == true || p["status"] != "error"
}

impl Chat {
    /// Settles the visible reply of a failed turn. The frame carries the whole retained reply, so
    /// it may extend what is on screen but never replaces it.
    pub(super) fn settle_failed_text(&mut self, p: &Value, text: &str) {
        self.seal("");
        if !keeps_text(p) {
            return;
        }
        let shown = self.turn_assistant_rows();
        let mut rest = text.trim();
        for &i in &shown {
            match rest.trim_start().strip_prefix(self.rows[i].text.trim()) {
                Some(tail) => rest = tail,
                None => return,
            }
        }
        if rest.trim().is_empty() {
            return;
        }
        match shown.last() {
            Some(&i) if self.rows[i + 1..].iter().all(|r| r.role == "error") => {
                let joined = format!("{}{rest}", self.rows[i].text.trim_end());
                self.rows[i].text = joined;
                self.changed();
            }
            _ => {
                self.push_turn_row("assistant", rest.trim_start().to_owned());
            }
        }
    }

    /// Draws the failure carried by a terminal `message.complete` frame.
    pub(super) fn record_turn_failure(&mut self, p: &Value, text: &str) {
        let sentence = if keeps_text(p) { "" } else { text };
        let problem = first([
            field(p, "error"),
            field(&p["error_surface"], "message"),
            sentence,
            field(p, "failure_reason"),
            "The turn failed.",
        ]);
        let surface = ErrorSurface::parse(&p["error_surface"], problem);
        self.put_failure(problem, surface, true);
    }

    /// Draws a bare `error` event and returns its failure code.
    pub(super) fn record_error_event<'a>(&mut self, p: &'a Value, problem: &str) -> &'a str {
        let code = first([
            field(&p["error_surface"], "code"),
            field(p, "code"),
            field(p, "error_code"),
        ]);
        // A failed manual compression uses the same channel but is not a turn.
        let owns_turn = self.busy || !problem.starts_with("compression failed:");
        // An older gateway sends no descriptor; its text can still carry a refusal code.
        let surface = ErrorSurface::recover(&p["error_surface"], problem);
        self.put_failure(problem, surface, owns_turn);
        code
    }

    /// The gateway may report one failed turn as both an `error` event and a failed completion.
    /// Both land on the same row, which keeps the fuller sentence.
    fn put_failure(&mut self, problem: &str, surface: Option<ErrorSurface>, owns_turn: bool) {
        let slot = self
            .failed_row
            .filter(|_| owns_turn)
            .and_then(|key| self.rows.iter().rposition(|r| r.key == key));
        let code = surface.as_ref().map(|s| s.code.as_str());
        let disk_full = code == Some("disk_full");
        let Some(i) = slot else {
            let i = self.push_error_card(problem, surface);
            if owns_turn {
                self.failed_row = Some(self.rows[i].key);
            }
            let disk_full = disk_full || error_surface::is_disk_full_message(problem);
            let error = problem.to_owned();
            self.news.tell(ChatNews::Failed { error, disk_full });
            return;
        };
        let mut card = self.rows[i].error_card.take().unwrap_or_default();
        card.surface = merge_surfaces(card.surface, surface);
        if problem.len() >= card.error.len() {
            card.error = problem.to_owned();
        }
        self.rows[i].text.clone_from(&card.error);
        self.rows[i].error_card = Some(card);
        self.changed();
    }

    /// Whether the newest turn ended in an error and nothing has been sent since.
    pub fn last_turn_failed(&self) -> bool {
        let mut spoken = self.rows.iter().rev();
        let last = spoken.find(|r| matches!(r.role, "user" | "assistant" | "error"));
        !self.busy && last.is_some_and(|r| r.role == "error" && r.error_card.is_some())
    }

    /// Whether the turn opened by the prompt at `user_index` failed after a tool may have run, so
    /// resending the prompt could repeat what the tool did.
    pub(in crate::core) fn retry_is_unsafe(&self, user_index: usize) -> bool {
        self.rows
            .iter()
            .skip(user_index + 1)
            .take_while(|r| !Self::is_turn_start(r))
            .filter_map(|r| r.error_card.as_ref()?.surface.as_ref())
            .any(|s| s.tools_may_have_run)
    }

    /// Assistant rows of the current turn, oldest first.
    fn turn_assistant_rows(&self) -> Vec<usize> {
        if self.boundary.opens(&self.rows) {
            return Vec::new();
        }
        let mut found = Vec::new();
        for (i, row) in self.rows.iter().enumerate().rev() {
            if row.role == "user" || row.display_kind.is_some() {
                break;
            }
            if row.role == "assistant" {
                found.push(i);
            }
            if row.after_hidden_prompt {
                break;
            }
        }
        found.reverse();
        found
    }
}

/// Folds a second report of the same failure into the first: the later descriptor describes it
/// better, but a tool that may have run stays so.
fn merge_surfaces(old: Option<ErrorSurface>, new: Option<ErrorSurface>) -> Option<ErrorSurface> {
    let ran = [&old, &new].map(|s| s.as_ref().is_some_and(|s| s.tools_may_have_run));
    let mut kept = new.or(old)?;
    kept.tools_may_have_run = ran.contains(&true);
    Some(kept)
}
