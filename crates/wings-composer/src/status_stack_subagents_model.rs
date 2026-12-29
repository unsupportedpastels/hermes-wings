//! State model, actions, formatting, and keyboard-editing helpers for the
//! collapsible subagents section in the above-composer status stack.

use std::collections::HashMap;

use wings_i18n::generated::{format_plural, strings as s};
use wings_protocol::core::subagents::controls::{
    SubagentDetail, SubagentStreamEntry, SubagentStreamKind,
};
use wings_protocol::core::subagents::{
    RosterTask, SubagentControlFeedback, SubagentControlStatus, SubagentProgress, SubagentStatus,
    SubagentTail,
};

use gpui::SharedString;
use wings_ui::{folded, one_line};

use crate::status_stack::fmt_i18n;

/// Maximum trailing live stream entries shown in the expanded `LiveSubagentDetailRow`
/// (`apps/desktop/src/app/agents/index.tsx:359`).
pub(crate) const MAX_VISIBLE_STREAM_LINES: usize = 10;

/// Maximum file lines shown in the expanded `LiveSubagentDetailRow` files block
/// (`apps/desktop/src/app/agents/index.tsx:414`).
pub(crate) const MAX_VISIBLE_FILES: usize = 8;

/// Static GPUI hover-group name shared across subagent rows so `GroupHitboxes`
/// never retains per-row dynamic keys.
pub(crate) const SUBAGENT_ROW_GROUP: &str = "composer-subagent-row";

/// State backing the collapsible subagents section and inline detail panel
/// inside the above-composer status stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentStackState {
    /// Live subagent snapshots for the active routed session.
    pub live: Vec<SubagentProgress>,
    /// Durable roster active subagent count shown while `live` has no active rows.
    pub seed_count: usize,
    /// Durable roster tasks paired with `seed_count` while `live` has no active rows.
    pub seed_tasks: Vec<RosterTask>,
    /// Whether the subagents section body is expanded (defaults to `false`).
    pub expanded: bool,
    /// Currently selected live subagent identifier, if any.
    pub selected_id: Option<String>,
    /// Per-subagent draft steer instructions keyed by subagent identifier.
    pub drafts: HashMap<String, String>,
    /// Latest per-subagent steer or interrupt feedback keyed by subagent identifier.
    pub feedback: HashMap<String, SubagentControlFeedback>,
    /// Latest per-subagent transcript tail keyed by subagent identifier.
    pub tails: HashMap<String, SubagentTail>,
    /// Latest redacted `subagent.tail` RPC error keyed by subagent identifier.
    pub tail_errors: HashMap<String, String>,
    /// Rich per-subagent detail metadata and typed stream entries keyed by identifier.
    pub details: HashMap<String, SubagentDetail>,
    /// Current wall-clock timestamp in Unix milliseconds used for elapsed timers.
    pub now_ms: i64,
    /// `true` when the routed chat has a bound live runtime session owning the subagents.
    pub has_runtime: bool,
    /// The branch each subagent works on, keyed by identifier (`session.worktrees`).
    pub branches: HashMap<String, SharedString>,
    /// What the rows of `live` and the seeds show, in their order. [`Self::fold_rows`] fills it.
    pub lines: Vec<RowLines>,
}

/// The texts of one subagent row, folded to a line each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowLines {
    pub(crate) task: SharedString,
    /// The task without a cut, for the tooltip.
    pub(crate) whole_task: SharedString,
    pub(crate) activity: SharedString,
}

impl RowLines {
    fn new(task: &str, activity: &str) -> Self {
        let whole_task = folded(task.to_owned());
        Self {
            task: one_line(whole_task.clone()),
            whole_task,
            activity: one_line(activity.to_owned()),
        }
    }

    pub(crate) fn of_live(item: &SubagentProgress) -> Self {
        let task = item.goal.trim();
        let task = if task.is_empty() {
            s::STATUS_STACK_SUBAGENT
        } else {
            task
        };
        Self::new(task, live_subtitle(item))
    }

    pub(crate) fn of_seed(seed: &SeedRow) -> Self {
        let activity = if seed.queued {
            s::AGENTS_QUEUED
        } else {
            s::AGENTS_WAITING_ACTIVITY
        };
        Self::new(&seed.goal, activity)
    }
}

impl SubagentStackState {
    /// Whether a time on screen reads differently at `now_ms`. The rows show whole seconds; an
    /// open detail also shows ages, so any later moment counts for it.
    pub fn clock_moves(&self, now_ms: i64) -> bool {
        let moves = |start: i64| {
            let seconds = |at: i64| at.saturating_sub(start).max(0) / 1_000;
            seconds(self.now_ms) != seconds(now_ms)
        };
        if self.selected_id.is_some() {
            self.now_ms != now_ms
        } else if self.live_count() > 0 {
            self.live_rows()
                .any(|row| row.status != SubagentStatus::Queued && moves(row.started_at_ms))
        } else {
            self.seed_tasks.iter().any(|seed| moves(seed.started_at_ms))
        }
    }

    /// Folds the row texts. Call it when `live` or the seeds change, so a frame only draws them.
    pub fn fold_rows(&mut self) {
        self.lines = if self.live_count() > 0 {
            self.live_rows().map(RowLines::of_live).collect()
        } else {
            seed_rows(self.seed_count, &self.seed_tasks)
                .iter()
                .map(RowLines::of_seed)
                .collect()
        };
    }

    /// Iterates over live (`Queued` or `Running`) subagent snapshots in slice order.
    pub(crate) fn live_rows(&self) -> impl Iterator<Item = &SubagentProgress> {
        self.live.iter().filter(|item| item.status.is_live())
    }

    /// Returns the number of live (`Queued` or `Running`) subagents.
    pub fn live_count(&self) -> usize {
        self.live_rows().count()
    }

    /// Returns the visible subagent count: live active count when non-zero,
    /// otherwise `seed_count`.
    pub fn count(&self) -> usize {
        let live = self.live_count();
        if live > 0 { live } else { self.seed_count }
    }

    /// Returns `true` when either a live (`Queued`/`Running`) subagent or a
    /// non-zero roster seed count is present.
    pub fn has_items(&self) -> bool {
        self.count() > 0
    }

    /// Returns the selected live (`Queued` or `Running`) subagent, if any.
    pub(crate) fn selected_live(&self) -> Option<&SubagentProgress> {
        let selected = self.selected_id.as_deref()?;
        self.live_rows().find(|item| item.id == selected)
    }

    /// Applies a pure UI transition for `action`, returning `true` when mutated.
    ///
    /// Host-owned RPC side effects ([`SubagentAction::Steer`] and
    /// [`SubagentAction::Interrupt`]) leave draft and feedback state to the caller.
    pub fn apply_action(&mut self, action: SubagentAction) -> bool {
        match action {
            SubagentAction::ToggleSection => {
                self.expanded = !self.expanded;
                true
            }
            SubagentAction::Select(next) => {
                if self.selected_id == next {
                    false
                } else {
                    self.selected_id = next;
                    true
                }
            }
            SubagentAction::SetDraft(id, text) => {
                if text.is_empty() {
                    self.drafts.remove(&id).is_some()
                } else if self.drafts.get(&id).is_some_and(|cur| cur == &text) {
                    false
                } else {
                    self.drafts.insert(id, text);
                    true
                }
            }
            SubagentAction::Steer(_) | SubagentAction::Interrupt(_) => false,
        }
    }
}

/// Interactive events emitted by the collapsible subagents status-stack section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentAction {
    /// Toggles whether the subagents section body is expanded.
    ToggleSection,
    /// Selects a live subagent row, or clears selection when `None`.
    Select(Option<String>),
    /// Updates the steer instruction draft text for `(subagent_id, text)`.
    SetDraft(String, String),
    /// Requests steering the given live subagent with its current draft text.
    Steer(String),
    /// Requests interrupting (stopping) the given live subagent.
    Interrupt(String),
}

/// Seeded (non-interactive) row derived from `RosterTask` padded up to `seed_count`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SeedRow {
    pub(crate) goal: String,
    pub(crate) queued: bool,
    pub(crate) started_at_ms: i64,
}

/// Builds `seed_count` roster placeholder rows matching `subagent-section.tsx:37-59`.
pub(crate) fn seed_rows(seed_count: usize, seed_tasks: &[RosterTask]) -> Vec<SeedRow> {
    let mut rows: Vec<SeedRow> = seed_tasks
        .iter()
        .take(seed_count)
        .map(|task| {
            let trimmed = task.goal.trim();
            let goal = if trimmed.is_empty() {
                s::STATUS_STACK_SUBAGENT
            } else {
                trimmed
            };
            SeedRow {
                goal: goal.to_owned(),
                queued: task.status == SubagentStatus::Queued,
                started_at_ms: task.started_at_ms,
            }
        })
        .collect();
    while rows.len() < seed_count {
        rows.push(SeedRow {
            goal: s::STATUS_STACK_SUBAGENT.to_owned(),
            queued: false,
            started_at_ms: 0,
        });
    }
    rows
}

/// Formats `statusStack.subagents` via `wings_i18n::generated::format_plural`.
pub(crate) fn subagents_count_label(count: usize) -> String {
    format_plural("statusStack.subagents", count)
        .unwrap_or_else(|| format!("{count} {}", s::STATUS_STACK_SUBAGENT))
}

/// Formats an elapsed duration in whole seconds (`"0s"`, `"17s"`, `"1:05"`),
/// matching Desktop `activity-timer.ts:29-35`.
pub(crate) fn format_elapsed(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// Formats `max(0, (now_ms - started_at_ms) / 1000)` using [`format_elapsed`].
pub(crate) fn format_elapsed_ms(now_ms: i64, started_at_ms: i64) -> String {
    let secs = now_ms.saturating_sub(started_at_ms).max(0) as u64 / 1_000;
    format_elapsed(secs)
}

/// How long `item` has been running. One that waits has not started, so it shows no time.
pub(crate) fn live_elapsed(item: &SubagentProgress, now_ms: i64) -> Option<String> {
    (item.status != SubagentStatus::Queued).then(|| format_elapsed_ms(now_ms, item.started_at_ms))
}

/// Formats a non-negative integer using Desktop's compact-number scale
/// (`apps/shared/src/format.ts:7-28`): `999`, `1k`, `1.2k`, `1.5M`.
pub(crate) fn compact_number(value: u64) -> String {
    let scaled = |v: f64, suffix: &str| {
        let raw = format!("{v:.1}");
        format!("{}{suffix}", raw.strip_suffix(".0").unwrap_or(&raw))
    };
    if value >= 999_950 {
        scaled(value as f64 / 1_000_000.0, "M")
    } else if value >= 1_000 {
        scaled(value as f64 / 1_000.0, "k")
    } else {
        value.to_string()
    }
}

/// Returns the rounded duration in whole seconds for `LiveSubagentDetailRow`
/// (`apps/desktop/src/app/agents/index.tsx:347-348`).
pub(crate) fn detail_duration_secs(item: &SubagentProgress, now_ms: i64) -> u64 {
    item.duration_ms.map_or_else(
        || now_ms.saturating_sub(item.started_at_ms).max(0) as u64 / 1_000,
        |ms| ms.saturating_add(500) / 1_000,
    )
}

/// Formats a subagent detail duration via `agents.durationSeconds` / `agents.durationMinutes`
/// (`apps/desktop/src/app/agents/index.tsx:113-126`).
pub(crate) fn format_detail_duration(seconds: u64) -> Option<String> {
    if seconds == 0 {
        return None;
    }
    if seconds < 60 {
        let formatted = format!("{seconds}.0");
        Some(fmt_i18n(
            "agents.durationSeconds",
            &[("{seconds}", &formatted)],
        ))
    } else {
        let m = (seconds / 60).to_string();
        let s = (seconds % 60).to_string();
        Some(fmt_i18n(
            "agents.durationMinutes",
            &[("{minutes}", &m), ("{seconds}", &s)],
        ))
    }
}

/// Formats a non-zero tool count via `agents.toolsCount`.
pub(crate) fn format_tools_count(count: u64) -> Option<String> {
    if count == 0 {
        return None;
    }
    format_plural(
        "agents.toolsCount",
        usize::try_from(count).unwrap_or(usize::MAX),
    )
}

/// Formats a non-zero token total via `agents.tokens` and [`compact_number`].
pub(crate) fn format_tokens(total: u64) -> Option<String> {
    if total == 0 {
        return None;
    }
    let compact = compact_number(total);
    Some(fmt_i18n("agents.tokens", &[("{value}", &compact)]))
}

/// Formats `max(0, round((now_ms - updated_at_ms) / 1000))` via `agents.age*`
/// (`apps/desktop/src/app/agents/index.tsx:133-147`).
pub(crate) fn format_age(updated_at_ms: i64, now_ms: i64) -> String {
    let secs = now_ms.saturating_sub(updated_at_ms).max(0) as u64;
    let rounded = secs.saturating_add(500) / 1_000;
    if rounded < 2 {
        s::AGENTS_AGE_NOW.to_owned()
    } else if rounded < 60 {
        let v = rounded.to_string();
        fmt_i18n("agents.ageSeconds", &[("{seconds}", &v)])
    } else {
        let mins = rounded / 60;
        if mins < 60 {
            let v = mins.to_string();
            fmt_i18n("agents.ageMinutes", &[("{minutes}", &v)])
        } else {
            let v = (mins / 60).to_string();
            fmt_i18n("agents.ageHours", &[("{hours}", &v)])
        }
    }
}

/// Formats `agents.moreFiles` for overflow entries beyond [`MAX_VISIBLE_FILES`].
pub(crate) fn format_more_files(remaining: usize) -> String {
    let v = remaining.to_string();
    fmt_i18n("agents.moreFiles", &[("{count}", &v)])
}

/// Builds the ` · `-joined metadata subtitle line for `LiveSubagentDetailRow`
/// (`apps/desktop/src/app/agents/index.tsx:362-368,385`).
pub(crate) fn build_detail_subtitle(
    item: &SubagentProgress,
    detail: Option<&SubagentDetail>,
    now_ms: i64,
    duration_secs: u64,
) -> String {
    let mut parts = Vec::with_capacity(5);
    if let Some(model) = item
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        parts.push(model.to_owned());
    }
    // A child that waits has not run for any time yet.
    if item.status == SubagentStatus::Queued {
        parts.push(s::AGENTS_QUEUED.to_owned());
    } else if let Some(dur) = format_detail_duration(duration_secs) {
        parts.push(dur);
    }
    if let Some(tools) = detail
        .and_then(|d| d.tool_count)
        .and_then(format_tools_count)
    {
        parts.push(tools);
    }
    let total_tokens = detail.map_or(0, |d| {
        d.input_tokens
            .unwrap_or(0)
            .saturating_add(d.output_tokens.unwrap_or(0))
    });
    if let Some(tokens) = format_tokens(total_tokens) {
        parts.push(tokens);
    }
    let updated_at = item
        .updated_at_ms
        .max(detail.map_or(0, |d| d.updated_at_ms));
    let age = format_age(updated_at, now_ms);
    let updated = fmt_i18n("agents.updatedAgo", &[("{age}", &age)]);
    if !updated.is_empty() {
        parts.push(updated);
    }
    parts.join(" · ")
}

/// Heuristic fallback stream-line classifier used only when plain `item.stream`
/// entries exist without a matching structured [`SubagentStreamEntry`].
pub(crate) fn classify_stream_line(line: &str) -> SubagentStreamKind {
    if let Some(rest) = line.strip_suffix("\")")
        && let Some((head, _)) = rest.split_once("(\"")
        && !head.is_empty()
        && head
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-')
    {
        SubagentStreamKind::Tool
    } else {
        SubagentStreamKind::Progress
    }
}

/// Returns up to the last [`MAX_VISIBLE_STREAM_LINES`] stream entries, preferring
/// structured entries from `detail` when present and at least as current as `item.stream`.
pub(crate) fn visible_stream_entries(
    item: &SubagentProgress,
    detail: Option<&SubagentDetail>,
) -> Vec<SubagentStreamEntry> {
    if let Some(typed) = detail.map(|d| d.stream.as_slice())
        && !typed.is_empty()
        && typed.len() >= item.stream.len()
    {
        let start = typed.len().saturating_sub(MAX_VISIBLE_STREAM_LINES);
        return typed[start..].to_vec();
    }
    let start = item.stream.len().saturating_sub(MAX_VISIBLE_STREAM_LINES);
    let typed = detail.map_or(&[][..], |d| d.stream.as_slice());
    item.stream[start..]
        .iter()
        .map(|line| {
            if let Some(matched) = typed.iter().rev().find(|entry| entry.text == *line) {
                matched.clone()
            } else {
                SubagentStreamEntry {
                    at_ms: item.updated_at_ms,
                    kind: classify_stream_line(line),
                    is_error: false,
                    text: line.clone(),
                }
            }
        })
        .collect()
}

/// Builds the formatted file lines (`+ <written>`, `· <read>`) truncated to
/// [`MAX_VISIBLE_FILES`], along with the omitted remainder count.
pub(crate) fn detail_file_lines(detail: Option<&SubagentDetail>) -> (Vec<String>, usize) {
    let Some(detail) = detail else {
        return (Vec::new(), 0);
    };
    let total = detail.files_written.len() + detail.files_read.len();
    let lines = detail
        .files_written
        .iter()
        .map(|p| format!("+ {p}"))
        .chain(detail.files_read.iter().map(|p| format!("· {p}")))
        .take(MAX_VISIBLE_FILES)
        .collect();
    (lines, total.saturating_sub(MAX_VISIBLE_FILES))
}

/// Resolves the secondary status line for a live subagent row.
pub(crate) fn live_subtitle(item: &SubagentProgress) -> &str {
    item.stream
        .last()
        .map(String::as_str)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or(if item.status == SubagentStatus::Queued {
            s::AGENTS_QUEUED
        } else {
            s::AGENTS_WAITING_ACTIVITY
        })
}

/// Maps a [`SubagentControlFeedback`] status to localized status copy.
pub(crate) const fn feedback_copy(feedback: &SubagentControlFeedback) -> Option<&'static str> {
    match feedback.status {
        SubagentControlStatus::Pending => None,
        SubagentControlStatus::Queued => Some(s::AGENTS_STEER_QUEUED),
        SubagentControlStatus::StopRequested => Some(s::AGENTS_STOP_REQUESTED),
        SubagentControlStatus::Rejected => Some(s::AGENTS_REQUEST_REJECTED),
    }
}
