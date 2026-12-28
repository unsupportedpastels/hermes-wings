//! In-place single-row session patching and removal for scoped `sessions.changed`
//! deltas, avoiding full `session.list` / `GET /api/sessions` refetches.

use std::collections::HashSet;

use serde_json::Value;

use super::super::{Client, Session, SessionExtras, SubagentSummary, Tab, UNTITLED, array, field};
use super::{MAX_LINEAGE_IDS, MAX_SESSIONS, trimmed_str};
use crate::core::types::{is_excluded_sidebar_source, is_placeholder_title, session_title};

/// Outcome of applying a single `GET /api/sessions/{id}` row to [`Client`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionPatchOutcome {
    /// Row updated or inserted in place (no full list refresh required).
    Updated {
        archived_changed: bool,
        is_cron: bool,
    },
    /// Row removed from the active list (archived or hidden or excluded source).
    Removed { archived_changed: bool },
    /// Row was unchanged or belonged to an ignored internal/subagent child.
    Ignored { is_internal_child: bool },
    /// A list read overtook this one, so the row must be read again.
    Superseded,
    /// Row belongs to a different profile or failed scope validation.
    OutOfScope,
    /// Caller should fall back to a full list refresh (e.g. compression rotation
    /// or newly discovered branched child).
    FallbackFullRefresh,
}

/// Marks when a single-row read started, so an older answer never undoes newer state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowReadMark {
    next_id: u64,
    list: u64,
}

impl RowReadMark {
    pub(in crate::core) const fn id(self) -> u64 {
        self.next_id
    }
}

fn flag(row: &Value, key: &str) -> bool {
    row[key].as_bool() == Some(true) || row[key].as_i64().is_some_and(|n| n != 0)
}

fn norm_profile(raw: &str) -> &str {
    let t = raw.trim();
    if t.is_empty() { "default" } else { t }
}

impl Client {
    /// Returns `true` when `session_id` is currently tracked in `self.sessions`.
    pub fn has_session(&self, session_id: &str) -> bool {
        let sid = self.listed_alias(session_id.trim());
        !sid.is_empty() && self.sessions.iter().any(|s| s.id == sid)
    }

    /// Starts a single-row read; pass the mark back with the answer.
    pub const fn row_read_mark(&mut self) -> RowReadMark {
        // Its own id orders the read against titles and edits that carry `next_id`.
        self.next_id += 1;
        RowReadMark {
            next_id: self.next_id,
            list: self.sidebar_revision,
        }
    }

    /// Returns `true` when a tab on this slot shows `session_id`.
    pub fn tab_shows_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        let listed = self.listed_alias(sid);
        self.tabs
            .iter()
            .any(|t| t.slot == self.slot && (t.owns_session(sid) || t.owns_session(listed)))
    }

    /// Returns `true` when a listed chat without a tab here is working, so only a
    /// live-state read can tell when it stops.
    pub fn has_remote_busy_session(&self) -> bool {
        self.sessions
            .iter()
            .any(|s| s.busy && !self.tab_shows_session(&s.id))
    }

    /// The ids of the chats shown as working that no tab here has open.
    pub fn remote_busy_sessions(&self) -> Vec<String> {
        let busy = self.sessions.iter().filter(|s| s.busy);
        let remote = busy.filter(|s| !self.tab_shows_session(&s.id));
        remote.map(|s| s.id.clone()).collect()
    }

    /// Returns `true` when `session_id` is listed as working.
    pub fn is_listed_busy(&self, session_id: &str) -> bool {
        let sid = self.listed_alias(session_id.trim());
        self.sessions.iter().any(|s| s.id == sid && s.busy)
    }

    /// Applies the working state of each chat in a live `session.list` reply that asked for
    /// `limit` rows, or in a `session.active_list` reply, which also names the chats that wait
    /// for an answer. Chats open in a tab keep the state their own event stream reports.
    /// Returns `true` when a row changed.
    pub fn apply_live_states(&mut self, profile: &str, reply: &Value, limit: usize) -> bool {
        let Some(rows) = reply["sessions"].as_array() else {
            return false;
        };
        if norm_profile(profile) != norm_profile(self.profile()) || !self.in_scope(reply) {
            return false;
        }
        let working = |r: &Value| {
            r["running"] == true || matches!(field(r, "status"), "working" | "starting" | "waiting")
        };
        let live: std::collections::HashMap<&str, bool> = rows
            .iter()
            .flat_map(|r| ["session_id", "id", "session_key"].map(|k| (field(r, k), working(r))))
            .filter(|(id, _)| !id.is_empty())
            .collect();
        let complete = rows.len() < limit;
        let next: Vec<Option<bool>> = self
            .sessions
            .iter()
            .map(|s| {
                if self.tab_shows_session(&s.id) {
                    return None;
                }
                let state = live.get(s.id.as_str()).copied();
                state.or(complete.then_some(false))
            })
            .collect();
        let mut changed = complete
            && self
                .elsewhere
                .apply(profile, reply, super::elsewhere::unix_now());
        for (session, busy) in self.sessions.iter_mut().zip(next) {
            if let Some(busy) = busy.filter(|b| *b != session.busy) {
                session.busy = busy;
                changed = true;
            }
        }
        changed
    }

    /// Returns `true` when `session_id` matches a live or retired subagent child
    /// on any tab or in the current live-work roster.
    pub fn is_known_subagent_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        let in_tabs = self.tabs.iter().any(|t| {
            t.chat.retired_subagents.contains(sid)
                || t.chat
                    .subagents
                    .iter()
                    .any(|s| s.session_id.as_deref() == Some(sid) || s.id == sid)
        });
        if in_tabs {
            return true;
        }
        let in_roster = self
            .live_work_roster
            .values()
            .any(|e| e.tasks.iter().any(|t| t.id == sid));
        in_roster
            || self.profile_rosters.values().any(|pr| {
                pr.entries
                    .values()
                    .any(|e| e.tasks.iter().any(|t| t.id == sid))
            })
    }

    /// Returns `true` when `session_id` is actively streaming in a local tab on the
    /// active slot.
    pub fn is_active_busy_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        let listed = self.listed_alias(sid);
        !sid.is_empty()
            && self.tabs.iter().any(|t| {
                t.slot == self.slot
                    && t.chat.busy
                    && (t.owns_session(sid) || t.owns_session(listed))
            })
    }

    /// Updates `busy` in place when push events are enabled and the row exists,
    /// otherwise falls back to a full `session.list`.
    pub(in crate::core) fn note_turn_transition(&mut self, busy: bool) {
        let listed = self
            .sessions
            .iter()
            .find(|s| self.owns_session(&s.id))
            .map(|s| s.id.clone());
        if self.mail.pushes
            && let Some(sid) = listed
        {
            self.set_session_busy_in_place(&sid, busy);
            if !busy && !self.release_busy_changes() {
                self.note_local_session_touched(&sid);
            }
        } else {
            self.list(false);
        }
    }

    /// Updates `busy` in place on the matching row in `self.sessions`, if present.
    pub(super) fn set_session_busy_in_place(&mut self, session_id: &str, busy: bool) {
        let sid = session_id.trim();
        if let Some(row) = self.sessions.iter_mut().find(|s| s.id == sid) {
            row.busy = busy;
        }
    }

    /// Removes `session_id` from the active slot's `sessions` and `session_extras`
    /// when `profile` matches the active slot. Returns `true` if a row was removed.
    pub fn remove_session_row(&mut self, profile: &str, session_id: &str) -> bool {
        if norm_profile(profile) != norm_profile(self.profile()) {
            return false;
        }
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        let before = self.sessions.len();
        self.sessions.retain(|s| s.id != sid);
        let removed_extra = self.session_extras.remove(sid).is_some();
        self.sessions.len() != before || removed_extra
    }

    /// Applies one `GET /api/sessions/{id}` JSON object to `self.sessions` and
    /// `self.session_extras` in place without issuing any list RPC.
    pub fn apply_session_row_patch(&mut self, profile: &str, row: &Value) -> SessionPatchOutcome {
        let mark = self.row_read_mark();
        self.apply_session_row_read(profile, row, mark)
    }

    /// The listed row a store row belongs to: itself, the chat that owns it, or its lineage.
    fn listed_row_for(&self, row: &Value, id: &str) -> Option<String> {
        let has = |sid: &str| self.sessions.iter().any(|s| s.id == sid);
        let root = trimmed_str(&row["_lineage_root_id"]);
        [Some(id), trimmed_str(&row["chat_id"]), root]
            .into_iter()
            .flatten()
            .chain(array(&row["_lineage_ids"]).iter().filter_map(trimmed_str))
            .find(|sid| has(sid))
            .map(str::to_owned)
            .or_else(|| {
                let in_lineage = |s: &&Session| {
                    let extras = self.session_extras.get(&s.id);
                    extras.is_some_and(|e| {
                        e.durable_id == id || e.lineage_ids.iter().any(|sid| sid == id)
                    })
                };
                self.sessions.iter().find(in_lineage).map(|s| s.id.clone())
            })
    }

    pub(super) fn has_listed_subagent(&self) -> bool {
        self.sessions.iter().any(|s| {
            self.session_extras
                .get(&s.id)
                .is_some_and(|e| e.source.eq_ignore_ascii_case("subagent"))
        })
    }

    /// Like [`Self::apply_session_row_patch`] for a read that started at `mark`.
    pub fn apply_session_row_read(
        &mut self,
        profile: &str,
        row: &Value,
        mark: RowReadMark,
    ) -> SessionPatchOutcome {
        if norm_profile(profile) != norm_profile(self.profile()) || !self.in_scope(row) {
            return SessionPatchOutcome::OutOfScope;
        }
        if !row.is_object() {
            return SessionPatchOutcome::FallbackFullRefresh;
        }
        let s = field(row, "session_id");
        let store_id = if s.is_empty() { field(row, "id") } else { s }.trim();
        if store_id.is_empty() {
            return SessionPatchOutcome::FallbackFullRefresh;
        }
        let source_str = field(row, "source");
        let is_cron = source_str == "cron";
        let is_subagent = source_str.eq_ignore_ascii_case("subagent");
        // Honor an explicit boolean from the gateway (`false` wins over any stale cached row);
        // fall back to checking the current list only on older backends that omit `show_subagents`.
        let subagent_visible = is_subagent
            && row["is_internal_child"] != true
            && match row.get("show_subagents").and_then(Value::as_bool) {
                Some(show) => show,
                None => self.has_listed_subagent(),
            };
        if row["is_internal_child"] == true || (is_subagent && !subagent_visible) {
            return SessionPatchOutcome::Ignored {
                is_internal_child: true,
            };
        }
        self.note_session_rows(profile, std::slice::from_ref(row), mark);
        // A list sent, or an edit made here, after this read started is newer than its answer.
        if mark.list != self.sidebar_revision || self.edited_since(store_id, mark.next_id) {
            return SessionPatchOutcome::Superseded;
        }
        let listed = self.listed_row_for(row, store_id);
        let never_listed = is_excluded_sidebar_source(source_str) && !subagent_visible;
        // A tool, board or one-shot run: also its child chats never show in the sidebar.
        if never_listed && listed.is_none() {
            return SessionPatchOutcome::Ignored {
                is_internal_child: !self.tab_shows_session(store_id),
            };
        }
        let continuation = trimmed_str(&row["parent_session_id"]).is_some()
            && trimmed_str(&row["_reset_from"]).is_none();
        if field(row, "end_reason") == "compression"
            || (continuation && listed.is_none() && !subagent_visible)
        {
            return SessionPatchOutcome::FallbackFullRefresh;
        }
        let id = listed.as_deref().unwrap_or(store_id);
        self.learn_alias(store_id, id);
        let prev_archived = self.session_extras.get(id).is_some_and(|e| e.archived);
        let archived_changed = flag(row, "archived") != prev_archived;
        if flag(row, "archived") || flag(row, "hidden") || never_listed {
            self.remove_session_row(profile, id);
            return if is_cron {
                SessionPatchOutcome::Updated {
                    archived_changed,
                    is_cron: true,
                }
            } else {
                SessionPatchOutcome::Removed { archived_changed }
            };
        }
        if !self.keeps_sidebar_row_with_subagents(row, id, subagent_visible) {
            return if self.remove_session_row(profile, id) {
                SessionPatchOutcome::Removed { archived_changed }
            } else {
                SessionPatchOutcome::Ignored {
                    is_internal_child: false,
                }
            };
        }
        // The list never offers API-transport rows, and a search lists only its matches.
        let filtered = {
            let q = self.query.to_lowercase();
            !q.is_empty()
                && !session_title(row).to_lowercase().contains(&q)
                && !id.to_lowercase().contains(&q)
        };
        if listed.is_none() && (source_str == "api_server" || filtered) {
            return SessionPatchOutcome::Updated {
                archived_changed,
                is_cron,
            };
        }
        let (mut session, mut extras) = self.build_session_pair(row, id);
        self.keep_list_only_fields(row, &mut session, &mut extras);
        self.settle_tab_title(row, id, mark, &mut session);
        if let Some(slot) = self.sessions.iter_mut().find(|r| r.id == id) {
            *slot = session;
        } else if self.sessions.len() < MAX_SESSIONS {
            self.sessions.push(session);
        }
        self.session_extras.insert(id.to_owned(), extras);
        self.sessions
            .sort_by(|a, b| b.active_at.total_cmp(&a.active_at));
        SessionPatchOutcome::Updated {
            archived_changed,
            is_cron,
        }
    }

    /// A stored row says nothing about the live turn, and names its compaction parent where
    /// the list names the chat's lineage: keep what the list said.
    fn keep_list_only_fields(
        &self,
        row: &Value,
        session: &mut Session,
        extras: &mut SessionExtras,
    ) {
        let id = session.id.as_str();
        let prev = self.session_extras.get(id);
        if row.get("running").is_none() {
            session.busy = self.sessions.iter().any(|s| s.id == id && s.busy);
        }
        if row.get("active_subagent_count").is_none()
            && row.get("subagents").is_none()
            && let Some(prev) = prev
        {
            extras.delegating = prev.delegating;
            extras.subagents.clone_from(&prev.subagents);
        }
        if row.get("background").is_none() && row.get("background_running").is_none() {
            extras.background = prev.is_some_and(|p| p.background);
        }
        if row.get("_lineage_root_id").is_none()
            && let Some(prev) = prev
        {
            extras.durable_id.clone_from(&prev.durable_id);
            extras.lineage_ids.clone_from(&prev.lineage_ids);
        }
        if trimmed_str(&row["_branched_from"]).is_none() {
            extras.parent_session_id = prev.and_then(|p| p.parent_session_id.clone());
        }
    }

    /// Renames the open tab too, unless the tab was renamed after this read started.
    fn settle_tab_title(&mut self, row: &Value, id: &str, mark: RowReadMark, out: &mut Session) {
        let slot = self.slot;
        for tab in self
            .tabs
            .iter_mut()
            .filter(|t| t.slot == slot && t.owns_session(id))
        {
            if mark.next_id <= tab.title_after && !tab.chat.title.is_empty() {
                out.title.clone_from(&tab.chat.title);
            } else if !is_placeholder_title(&out.title) {
                tab.chat.compaction.title = field(row, "title").trim().to_owned();
                tab.chat.title.clone_from(&out.title);
            }
        }
    }

    pub(super) fn parse_lineage_ids(row: &Value) -> Vec<String> {
        let mut seen = HashSet::new();
        array(&row["_lineage_ids"])
            .iter()
            .filter_map(trimmed_str)
            .filter(|i| seen.insert(*i))
            .take(MAX_LINEAGE_IDS)
            .map(str::to_owned)
            .collect()
    }

    pub(super) fn attach_search_meta(extras: &mut SessionExtras, row: &Value) {
        extras.preview = trimmed_str(&row["preview"]).map(str::to_owned);
        extras.cwd = trimmed_str(&row["cwd"]).map(str::to_owned);
        extras.git_branch = trimmed_str(&row["git_branch"]).map(str::to_owned);
    }

    pub(super) fn build_session_pair(&self, row: &Value, id: &str) -> (Session, SessionExtras) {
        let owns = |t: &Tab| t.slot == self.slot && t.owns_session(id);
        let named = ["title", "root_title", "preview"]
            .iter()
            .any(|k| !field(row, k).trim().is_empty());
        let empty_own =
            !named && row["message_count"].as_u64() == Some(0) && self.tabs.iter().any(owns);
        let mut title = if empty_own {
            UNTITLED.into()
        } else {
            session_title(row)
        };
        if let Some(tab) = self.tabs.iter().find(|t| owns(t))
            && is_placeholder_title(&title)
            && !tab.chat.title.is_empty()
        {
            title.clone_from(&tab.chat.title);
        }
        let pos_f64 = |k| row[k].as_f64().filter(|t| *t > 0.);
        let active_at = ["last_active_at", "last_active", "updated_at", "ended_at"]
            .into_iter()
            .find_map(pos_f64)
            .or_else(|| row["started_at"].as_f64())
            .unwrap_or_default();
        let created_at = pos_f64("started_at")
            .or_else(|| pos_f64("created_at"))
            .unwrap_or(active_at);
        let u64_of = |k| row[k].as_u64().unwrap_or(0);
        let tokens = row["total_tokens"]
            .as_u64()
            .unwrap_or_else(|| u64_of("input_tokens").saturating_add(u64_of("output_tokens")));
        let cost_usd = ["cost_usd", "actual_cost_usd", "estimated_cost_usd"]
            .into_iter()
            .find_map(|k| row[k].as_f64())
            .unwrap_or(0.);
        let d = field(row, "_lineage_root_id");
        let durable_id = if d.is_empty() { id } else { d }.to_owned();
        let subagents: Vec<SubagentSummary> = array(&row["subagents"])
            .iter()
            .filter_map(|item| {
                let sid = item["id"].as_str().or_else(|| item["session_id"].as_str());
                let sid = sid.filter(|s| !s.is_empty())?;
                let label = ["label", "title", "goal"]
                    .into_iter()
                    .find_map(|k| item[k].as_str())
                    .unwrap_or(sid);
                let st = field(item, "status");
                Some(SubagentSummary {
                    id: sid.to_owned(),
                    label: label.to_owned(),
                    running: item["running"] == true || matches!(st, "running" | "queued"),
                    failed: matches!(st, "failed" | "interrupted" | "timeout" | "error"),
                })
            })
            .collect();
        let delegating = row["active_subagent_count"]
            .as_u64()
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
            .unwrap_or_else(|| subagents.iter().filter(|s| s.running).count());
        let source_str = field(row, "source");
        let reset_from = trimmed_str(&row["_reset_from"]).map(str::to_owned);
        let parent_session_id = (source_str != "subagent" && reset_from.is_none())
            .then(|| {
                trimmed_str(&row["_branched_from"])
                    .or_else(|| trimmed_str(&row["parent_session_id"]))
            })
            .flatten()
            .map(str::to_owned);
        let mut seen_lin = HashSet::new();
        let lineage_ids = array(&row["_lineage_ids"])
            .iter()
            .filter_map(trimmed_str)
            .filter(|i| seen_lin.insert(*i))
            .take(MAX_LINEAGE_IDS)
            .map(str::to_owned)
            .collect();
        let p = field(row, "project_id");
        let project_id = (!p.is_empty()).then(|| p.to_owned());
        let (mc, md) = (u64_of("message_count"), field(row, "model"));
        let extras = SessionExtras {
            durable_id,
            unread: row["unread"] == true,
            archived: false,
            source: source_str.to_owned(),
            created_at,
            tokens,
            cost_usd,
            project_id,
            parent_session_id,
            reset_from,
            fork_after: row["fork_after_row_id"].as_u64(),
            is_internal_child: false,
            lineage_ids,
            delegating,
            background: row["background"] == true || row["background_running"] == true,
            subagents,
            paged: self.session_extras.get(id).is_some_and(|e| e.paged),
            titled: crate::core::types::is_titled(row),
            preview: trimmed_str(&row["preview"]).map(str::to_owned),
            cwd: trimmed_str(&row["cwd"]).map(str::to_owned),
            git_branch: trimmed_str(&row["git_branch"]).map(str::to_owned),
        };
        let session = Session {
            id: id.to_owned(),
            busy: row["running"] == true,
            active_at,
            title,
            detail: format!("{mc} messages   ·   {md}"),
        };
        (session, extras)
    }
}
