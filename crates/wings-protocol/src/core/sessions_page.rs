//! Older chats loaded page by page, and how they survive a refresh of the first page.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::super::{Client, Session, SessionExtras, field};
use super::MAX_SESSIONS;
use crate::core::types::is_excluded_sidebar_source;

/// Rows taken out of a list that is being replaced by a fresh first page.
pub(super) struct LoadedOlder {
    sessions: Vec<Session>,
    extras: HashMap<String, SessionExtras>,
    /// The reply holds only live chats, so it says nothing about where page one ends.
    unbounded: bool,
}

/// What one page of older chats changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageOutcome {
    /// Rows the list did not have yet.
    pub added: usize,
    /// Rows the list had that the server no longer returns in this stretch.
    pub removed: usize,
    /// Rows the list had whose title, activity or details changed.
    pub updated: usize,
    /// The page starts at a chat the list already had, so no chat was skipped in between.
    pub joined: bool,
}

fn row_id(row: &Value) -> &str {
    let s = field(row, "session_id");
    if s.is_empty() { field(row, "id") } else { s }.trim()
}

fn is_set(row: &Value, key: &str) -> bool {
    row[key] == true || row[key] == 1
}

impl Client {
    /// Listed chats a page offset counts: everything the server lists except routine runs.
    pub fn listed_for_paging(&self) -> usize {
        self.sessions
            .iter()
            .filter(|s| {
                self.session_extras
                    .get(&s.id)
                    .is_none_or(|e| e.source != "cron")
            })
            .count()
    }

    /// Chats loaded below the first page.
    pub fn paged_sessions(&self) -> usize {
        self.session_extras.values().filter(|e| e.paged).count()
    }

    /// Merges one contiguous page of `GET /api/sessions?order=recent` into the active list.
    ///
    /// `rows` is the page itself, without the pinned chats the server appends to it. Rows the
    /// list already has keep their live state; a paged row the server no longer has in this
    /// stretch was deleted or archived elsewhere and goes away.
    pub fn apply_session_page(&mut self, rows: &[Value]) -> PageOutcome {
        let known: HashSet<String> = self.sessions.iter().map(|s| s.id.clone()).collect();
        let mut out = PageOutcome {
            joined: rows.first().is_none_or(|r| known.contains(row_id(r))),
            ..PageOutcome::default()
        };
        let mut seen = HashSet::with_capacity(rows.len());
        let (mut newest, mut oldest) = (f64::NEG_INFINITY, f64::INFINITY);
        for row in rows {
            let id = row_id(row);
            if id.is_empty() || !self.in_scope(row) || !seen.insert(id.to_owned()) {
                continue;
            }
            let (session, mut extras) = self.build_session_pair(row, id);
            newest = newest.max(session.active_at);
            oldest = oldest.min(session.active_at);
            let src = field(row, "source");
            let excluded = is_excluded_sidebar_source(src) && !src.eq_ignore_ascii_case("subagent");
            if is_set(row, "archived")
                || is_set(row, "hidden")
                || excluded
                || !self.keeps_sidebar_row_with_subagents(row, id, true)
            {
                continue;
            }
            if known.contains(id) {
                if extras.paged
                    && let Some(slot) = self.sessions.iter_mut().find(|s| s.id == id)
                    && (slot.title != session.title || slot.active_at < session.active_at)
                {
                    let busy = slot.busy;
                    *slot = Session { busy, ..session };
                    self.session_extras.insert(id.to_owned(), extras);
                    out.updated += 1;
                }
            } else if self.sessions.len() < MAX_SESSIONS {
                extras.paged = true;
                self.session_extras.insert(id.to_owned(), extras);
                self.sessions.push(session);
                out.added += 1;
            }
        }
        let before = self.sessions.len();
        let extras = &mut self.session_extras;
        self.sessions.retain(|s| {
            let gone = s.active_at > oldest
                && s.active_at < newest
                && !s.busy
                && !seen.contains(&s.id)
                && extras.get(&s.id).is_some_and(|e| e.paged);
            if gone {
                extras.remove(&s.id);
            }
            !gone
        });
        out.removed = before - self.sessions.len();
        self.sessions
            .sort_by(|a, b| b.active_at.total_cmp(&a.active_at));
        out
    }

    /// Drops paged rows after the first `keep` rows of the list, so they can be loaded again.
    pub fn drop_paged_after(&mut self, keep: usize) -> usize {
        let before = self.sessions.len();
        let extras = &mut self.session_extras;
        let mut at = 0;
        self.sessions.retain(|s| {
            at += 1;
            let gone = at > keep && !s.busy && extras.get(&s.id).is_some_and(|e| e.paged);
            if gone {
                extras.remove(&s.id);
            }
            !gone
        });
        before - self.sessions.len()
    }

    /// Empties the list for a fresh first page, handing back its rows if older pages were loaded.
    pub(super) fn take_loaded_older(&mut self, live: bool) -> Option<LoadedOlder> {
        let sessions = std::mem::take(&mut self.sessions);
        let extras = std::mem::take(&mut self.session_extras);
        (self.query.is_empty() && extras.values().any(|e| e.paged)).then_some(LoadedOlder {
            sessions,
            extras,
            unbounded: live,
        })
    }

    /// Puts back the older pages, and first-page rows that newer chats pushed below the fresh
    /// one. A first-page row missing from its own stretch was deleted or archived, and stays out.
    pub(super) fn restore_loaded_older(&mut self, older: Option<LoadedOlder>) {
        let Some(mut older) = older.filter(|o| o.unbounded || !self.sessions.is_empty()) else {
            return;
        };
        let fresh: HashSet<String> = self.sessions.iter().map(|s| s.id.clone()).collect();
        let edge = if older.unbounded {
            f64::INFINITY
        } else {
            self.sessions
                .iter()
                .map(|s| s.active_at)
                .fold(f64::INFINITY, f64::min)
        };
        for s in older.sessions {
            if fresh.contains(&s.id) || self.sessions.len() >= MAX_SESSIONS {
                continue;
            }
            if let Some(mut extras) = older.extras.remove(&s.id)
                && (extras.paged || s.active_at <= edge)
            {
                extras.paged = true;
                self.session_extras.insert(s.id.clone(), extras);
                self.sessions.push(s);
            }
        }
    }
}

#[cfg(test)]
#[path = "sessions_page_tests.rs"]
mod tests;
