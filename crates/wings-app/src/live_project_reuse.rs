//! Keeps the finished part of the open chat while its running turn is written.
//!
//! A streamed token changes one row, so only the rows after the last finished one are projected
//! again. The finished rows are compared by their shared content, which any edit replaces.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use wings_protocol::chat_items::{ChatItemsSummary, extend_chat_items};
use wings_protocol::core::{Client, Row, RowContent, Tab};
use wings_transcript::cards::{ToolDrawerPrefs, tool_drawer_prefs};
use wings_transcript::model::{TranscriptMessage, TranscriptState};
use wings_transcript::{Messages, RowUiState};

use crate::live_project_rows::project_rows_onto;
use crate::prompt_glue::{Cuts, mark};
use crate::workspace_actions::overview_actions::tab_rows_for_items;

#[path = "saved_projection.rs"]
pub(crate) mod saved_projection;

/// What the look of a finished row depends on, besides the row.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Look {
    pub(super) view: u64,
    pub(super) session: Option<String>,
    /// Ages are written in minutes.
    pub(super) minute: i64,
    pub(super) settings: u64,
    pub(super) drawer: Option<ToolDrawerPrefs>,
    pub(super) has_older: bool,
}

/// The rows projected once, and what they gave.
#[derive(Default)]
pub(crate) struct Finished {
    pub(crate) display:
        Option<Box<crate::workspace::workspace_scroll::timeline_glue::display::Display>>,
    pub(super) look: Look,
    /// A prepend must belong to the same confirmed incarnation of the stored chat.
    pub(super) scope: Option<wings_protocol::core::history::timeline::Scope>,
    /// None for mixed ages after a partial advance.
    pub(super) ages_at: Option<i64>,
    pub(super) rows: Vec<(u64, Arc<RowContent>)>,
    pub(super) durable: HashMap<u64, String>,
    messages: usize,
    last_id: Option<String>,
    items: ChatItemsSummary,
    /// What the rows after the finished ones added to the items on show.
    added: Option<ChatItemsSummary>,
    /// Those rows held a finished reply with code, which can be an artifact.
    fenced_tail: bool,
    pub(super) cuts: Cuts,
}

/// Parses `"row-<key>"` or `"row-<key>-msg"` (coalesced work message).
fn parse_row_key(id: &str) -> Option<(u64, bool)> {
    let rest = id.strip_prefix("row-")?;
    if let Some(base) = rest.strip_suffix("-msg") {
        Some((base.parse().ok()?, true))
    } else {
        Some((rest.parse().ok()?, false))
    }
}

/// The rows that are finished: all before the running turn, or, while it runs, before the text
/// being written. Each cut falls on a row that starts its own message.
fn finished_len(rows: &[Row], busy: bool) -> usize {
    let last = rows.len().saturating_sub(1);
    let settled = rows.iter().position(|r| r.streaming).unwrap_or(last);
    let turn = rows.iter().rposition(|r| r.role == "user").unwrap_or(0);
    if !busy || rows[turn..].iter().any(|r| r.error_card.is_some()) {
        return turn.min(settled);
    }
    let starts = |r: &Row| r.role == "user" || r.role == "assistant";
    (0..rows.len().min(settled + 1))
        .rev()
        .find(|&i| starts(&rows[i]))
        .unwrap_or(0)
}

/// How much of a projection was done, for [`show`].
pub(crate) struct Projected {
    /// Messages of the finished part, first in the list.
    kept: usize,
    messages: Vec<TranscriptMessage>,
    advanced: bool,
    rows_from: usize,
}

impl Projected {
    /// The messages after the finished part.
    pub(crate) fn tail(&mut self) -> &mut Vec<TranscriptMessage> {
        &mut self.messages
    }
}

impl Finished {
    /// Eviction also drops a parked projection. Do not mistake a detached page
    /// for a reusable live tail when the protocol revision has not changed.
    pub(super) fn initialized(&self) -> bool {
        self.look.drawer.is_some()
    }

    fn holds(&self, look: &Look, rows: &[Row], shown: &[TranscriptMessage]) -> bool {
        self.look == *look
            && !self.rows.is_empty()
            && self.rows.len() < rows.len()
            && self.last_id.as_deref()
                == (self.messages.checked_sub(1))
                    .and_then(|i| shown.get(i))
                    .map(|m| m.id.as_str())
            && (self.rows.iter().zip(rows))
                .all(|((key, was), row)| *key == row.key && Arc::ptr_eq(was, row.snapshot()))
    }

    /// Projects `tab`, leaving the messages of its finished rows in `shown` as they are.
    pub(crate) fn project(
        &mut self,
        client: &Client,
        tab: &Tab,
        session: Option<&str>,
        now_epoch_s: i64,
        reuse: bool,
        shown: &mut Messages,
    ) -> Projected {
        let rows = tab.rows();
        let look = Look {
            view: tab.view_id,
            session: session.map(str::to_owned),
            minute: now_epoch_s.div_euclid(60),
            settings: crate::approval_glue::display::key(client),
            drawer: Some(tool_drawer_prefs()),
            has_older: tab.history.has_older(),
        };
        let cards = &tab.chat.cards;
        let plain = cards.connection.is_none()
            && cards.kept.is_empty()
            && tab.voice_lines.of(&tab.chat.stored).is_empty();
        let cut = if plain {
            finished_len(rows, tab.chat.busy)
        } else {
            0
        };
        let mut prepended = false;
        if !(reuse && cut >= self.rows.len() && self.holds(&look, rows, shown)) {
            let scope = client.timeline_scope(tab.view_id);
            prepended = reuse
                && !tab.chat.busy
                && look == self.look
                && scope.is_some()
                && self.scope == scope
                && self.prepend(client, &rows[..cut], now_epoch_s, shown);
            if !prepended {
                *self = Self {
                    look,
                    scope,
                    ages_at: Some(now_epoch_s),
                    ..Self::default()
                };
            }
        }
        let shown = shown.edit_from(self.messages);
        let state = RowUiState::capture(&shown[self.messages.min(shown.len())..]);
        shown.truncate(self.messages);
        let (from, advanced) = (self.rows.len(), cut > self.rows.len());
        if advanced {
            self.ages_at = self.ages_at.filter(|&at| at == now_epoch_s);
            self.advance(client, tab, cut, now_epoch_s, &state, shown);
        }
        let kept = shown.len();
        // Only a user quote reads prior targets. Other tails can record their own
        // IDs in scratch; advance indexes them for real when they settle.
        let quoted = rows[cut..]
            .iter()
            .any(|r| r.role == "user" && r.reply_to.is_some());
        let mut durable = if quoted {
            self.durable.clone()
        } else {
            HashMap::new()
        };
        wings_ui::work::count(|w| w.reply_targets_copied += durable.len() as u64);
        project_rows_onto(rows, cut, now_epoch_s, shown, &mut durable);
        let mut messages = shown.split_off(kept);
        crate::error_card_glue::finish_tab(client, tab, &rows[cut..], &mut messages);
        state.restore(&mut messages);
        Projected {
            kept,
            messages,
            advanced: advanced || prepended || from == 0,
            rows_from: cut,
        }
    }

    /// Finds `(boundary, old_join, join_msg, boundary_did)` when `rows` prepends older
    /// finished history before `self.rows` and we can splice cleanly at the first `"user"` prompt
    /// `self.rows[old_join]`. Allows `graft.rs` to replace or merge leading incomplete-turn rows
    /// strictly before `old_join` (such as pairing a leading `tool_result` with an incoming
    /// `tool_call`), supports folded tool/reasoning rows, and falls back whenever anything at or
    /// after `old_join` changed, a quote could resolve across the seam, chat items overlap in
    /// reading order, or any row/display check fails.
    fn prepend_plan(
        &self,
        client: &Client,
        rows: &[Row],
        shown: &[TranscriptMessage],
    ) -> Option<(usize, usize, usize, u64)> {
        let count = self.rows.len();
        if count == 0 || self.messages == 0 || self.messages > shown.len() {
            return None;
        }
        let suffix_len = self
            .rows
            .iter()
            .rev()
            .zip(rows.iter().rev())
            .take_while(|((key, was), row)| *key == row.key && Arc::ptr_eq(was, row.snapshot()))
            .count();
        let old_start = count - suffix_len;
        let new_start = rows.len() - suffix_len;
        if suffix_len == 0 || new_start == 0 {
            return None;
        }
        let join_msg = shown[..self.messages]
            .iter()
            .position(|m| m.role == wings_transcript::model::MessageRole::User)?;
        let (join_key, false) = parse_row_key(&shown[join_msg].id)? else {
            return None;
        };
        let old_join = self.rows.iter().position(|(k, _)| *k == join_key)?;
        // Only rows strictly before the first user prompt may have changed at the page seam.
        if old_start > old_join {
            return None;
        }
        let boundary = new_start + (old_join - old_start);
        let boundary_did = rows[boundary].durable_id?;
        if rows[boundary].role != "user"
            || self.durable.get(&boundary_did) != Some(&shown[join_msg].id)
        {
            return None;
        }
        let mut previous = 0u64;
        let mut keys = std::collections::HashSet::with_capacity(rows.len());
        let mut head_calls = client
            .display_timestamps
            .then(std::collections::HashSet::<&str>::new);
        for (idx, row) in rows.iter().enumerate() {
            let id = row.durable_id?;
            let must_increase = idx == 0
                || idx == boundary
                || (old_start == 0 && idx == new_start)
                || row.role == "user";
            if id < previous
                || (must_increase && id <= previous)
                || !keys.insert(row.key)
                || !matches!(
                    row.role,
                    "user"
                        | "assistant"
                        | "tool"
                        | "tool_call"
                        | "function"
                        | "reasoning"
                        | "thinking"
                        | "system"
                        | "status"
                        | "divider"
                )
                || row.streaming
                || row.reply_to.is_some()
                || !row.media.is_empty()
            {
                return None;
            }
            if let Some(calls) = head_calls.as_mut()
                && let Some(cid) = row
                    .tool
                    .as_ref()
                    .map(|t| t.tool_call_id.trim())
                    .filter(|s| !s.is_empty())
            {
                if idx < boundary {
                    calls.insert(cid);
                } else if calls.contains(cid) {
                    return None;
                }
            }
            previous = id;
        }
        let kept_rows = &rows[boundary..];
        let mut ri = 0usize;
        for msg in &shown[join_msg..self.messages] {
            let (key, _) = parse_row_key(&msg.id)?;
            ri += kept_rows[ri..].iter().position(|r| r.key == key)?;
            let did = kept_rows[ri].durable_id?;
            let same_as_next = kept_rows
                .get(ri + 1)
                .is_some_and(|n| n.durable_id == Some(did));
            if !same_as_next && self.durable.get(&did) != Some(&msg.id) {
                return None;
            }
            ri += 1;
        }
        if !self.items.items.is_empty() {
            let session = self.look.session.as_deref().unwrap_or("draft");
            let mut head_items = ChatItemsSummary::default();
            extend_chat_items(
                &mut head_items,
                session,
                &tab_rows_for_items(&rows[..boundary]),
            );
            if !head_items.items.is_empty() {
                return None;
            }
        }
        Some((boundary, old_join, join_msg, boundary_did))
    }

    /// Start reuse at a prompt, never partway through the turn spanning the join.
    /// Keep the old index: IDs are disjoint, and the new head has no quotes to
    /// resolve against it. Mark the edit at zero for Find, row plans and heights.
    fn prepend(&mut self, client: &Client, rows: &[Row], now: i64, shown: &mut Messages) -> bool {
        let Some((boundary, old_join, join_msg, boundary_did)) =
            self.prepend_plan(client, rows, shown)
        else {
            return false;
        };
        if old_join > 0 {
            self.durable.retain(|&did, _| did >= boundary_did);
        }
        let head = &rows[..boundary];
        let mut messages = Vec::with_capacity(head.len());
        project_rows_onto(head, 0, now, &mut messages, &mut self.durable);
        let state = RowUiState::capture(&shown[..join_msg]);
        let had_items = !self.items.items.is_empty();
        self.finish_added(client, head, &state, &mut messages, !had_items);
        let new_head_len = messages.len();
        let kept_old_msgs = self.messages - join_msg;
        shown.replace_head(join_msg, messages);
        self.rows.splice(
            ..old_join,
            rows[..boundary]
                .iter()
                .map(|r| (r.key, Arc::clone(r.snapshot()))),
        );
        self.messages = new_head_len + kept_old_msgs;
        // Ages can roll over within the same wall-clock minute. Reactions are
        // written by the view after projection, not part of the stored message.
        let kept_rows = &rows[boundary..];
        let need_age = self.ages_at != Some(now);
        let end_msg = self.messages;
        shown.update_rows(|shown, changed| {
            let mut ri = 0usize;
            for (i, msg) in shown
                .iter_mut()
                .enumerate()
                .take(end_msg)
                .skip(new_head_len)
            {
                if std::mem::take(&mut msg.reactions) != Default::default() {
                    changed(i);
                }
                if need_age
                    && let Some((key, is_work)) = parse_row_key(&msg.id)
                    && let Some(off) = kept_rows[ri..].iter().position(|r| r.key == key)
                {
                    ri += off;
                    let age = if is_work {
                        None
                    } else {
                        let row = &kept_rows[ri];
                        let completed_ms = row
                            .completed_at_ms
                            .or_else(|| row.completed_at.map(|s| s.saturating_mul(1_000)));
                        let created_ms = row
                            .created_at_ms
                            .or_else(|| row.created_at.map(|s| s.saturating_mul(1_000)));
                        crate::fixture_parse::format_msg_hover_time(
                            completed_ms.or(created_ms),
                            now,
                        )
                    };
                    if msg.timestamp != age {
                        msg.timestamp = age;
                        changed(i);
                    }
                    ri += 1;
                }
            }
        });
        self.ages_at = Some(now);
        true
    }

    /// Moves the rows up to `cut` into the finished part.
    fn advance(
        &mut self,
        client: &Client,
        tab: &Tab,
        cut: usize,
        now_epoch_s: i64,
        state: &RowUiState,
        shown: &mut Vec<TranscriptMessage>,
    ) {
        let (from, rows) = (self.rows.len(), &tab.rows()[..cut]);
        project_rows_onto(rows, from, now_epoch_s, shown, &mut self.durable);
        let rows = &rows[from..];
        let mut added = shown.split_off(self.messages);
        self.finish_added(client, rows, state, &mut added, true);
        shown.append(&mut added);
        self.messages = shown.len();
        self.last_id = shown.last().map(|m| m.id.clone());
        let kept = rows.iter().map(|r| (r.key, Arc::clone(r.snapshot())));
        self.rows.extend(kept);
    }

    fn finish_added(
        &mut self,
        client: &Client,
        rows: &[Row],
        state: &RowUiState,
        added: &mut Vec<TranscriptMessage>,
        scan_items: bool,
    ) {
        mark(rows, added);
        // Only the last turn keeps an error card, and it is never cut.
        added.retain(|m| m.error_card.is_none());
        crate::approval_glue::display::apply(client, rows, added);
        wings_transcript::chat_cards::fold_review_notes(added);
        state.restore(added);
        crate::workspace::workspace_scroll::older::open_unloaded_replies(
            added,
            self.look.has_older,
        );
        if scan_items {
            let session = self.look.session.as_deref().unwrap_or("draft");
            extend_chat_items(&mut self.items, session, &tab_rows_for_items(rows));
        }
    }

    /// Shows a projection, with the files, links and artifacts of the chat.
    pub(crate) fn show(
        &mut self,
        client: &Client,
        tab: &Tab,
        mut projected: Projected,
        transcript: &mut TranscriptState,
        items: &mut ChatItemsSummary,
    ) {
        let session = self.look.session.as_deref().unwrap_or("draft");
        let raw = tab_rows_for_items(&tab.rows()[projected.rows_from..]);
        let mut added = ChatItemsSummary::default();
        extend_chat_items(&mut added, session, &raw);
        let fenced = |m: &TranscriptMessage| !m.streaming && m.content.contains("```");
        let fenced = projected.messages.iter().any(fenced);
        debug_assert_eq!(transcript.messages.len(), projected.kept);
        crate::workspace::workspace_scroll::older::open_unloaded_replies(
            &mut projected.messages,
            self.look.has_older,
        );
        let shown = transcript.messages.edit_from(projected.kept);
        shown.append(&mut projected.messages);
        let cuts = Cuts::of(client, tab);
        let all = projected.advanced || cuts.has_fork() || cuts != self.cuts;
        let (row, at) = if all {
            (0, 0)
        } else {
            (projected.rows_from, projected.kept)
        };
        let rows = &tab.rows()[row..];
        transcript
            .messages
            .update_rows(|m, changed| cuts.mark(rows, m, at, changed));
        self.cuts = cuts;
        if projected.advanced || self.added.as_ref() != Some(&added) {
            items.clone_from(&self.items);
            extend_chat_items(items, session, &raw);
            self.added = Some(added);
        }
        if projected.advanced || fenced || self.fenced_tail {
            transcript.artifacts = wings_transcript::artifact::index(&transcript.messages);
            self.fenced_tail = fenced;
        }
    }
}

#[cfg(test)]
thread_local! {
    static PINNED_EPOCH_S: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// Restores the previous test epoch override on drop.
#[cfg(test)]
pub(crate) struct EpochPin(Option<i64>);

#[cfg(test)]
impl Drop for EpochPin {
    fn drop(&mut self) {
        PINNED_EPOCH_S.with(|c| c.set(self.0));
    }
}

/// Pins projection's wall-clock epoch on the current thread so tests do not cross a minute boundary.
#[cfg(test)]
pub(crate) fn pin_epoch_s(epoch_s: i64) -> EpochPin {
    EpochPin(PINNED_EPOCH_S.with(|c| c.replace(Some(epoch_s))))
}

/// Current wall-clock Unix epoch in seconds (or the thread-local test pin when active).
pub(crate) fn current_epoch_s() -> i64 {
    #[cfg(test)]
    if let Some(pinned) = PINNED_EPOCH_S.with(std::cell::Cell::get) {
        return pinned;
    }
    let d = SystemTime::now().duration_since(UNIX_EPOCH);
    d.map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
#[path = "live_project_reuse_tests.rs"]
mod tests;
