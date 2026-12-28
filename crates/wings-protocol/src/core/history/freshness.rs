//! Re-reads a transcript that another device changed without streaming it here.
//!
//! A rewind, reset or compression made elsewhere is pushed to every attached chat as
//! `session.updated`: that alone starts the read. Changes nothing pushes (an `/undo` typed in
//! a messaging app, an in-place rewrite, a chat in the warm cache, an older gateway) are found
//! from the row a `sessions.changed` read or a list already downloaded, never from a poll.
//! Turns that streamed here move the row too, so they are told apart by their own events.
use super::*;
use crate::core::sessions::RowReadMark;

const MAX_STAMPS: usize = 2_048;

/// What a session row says about its transcript. A rewind moves `rewind_count` and an in-place
/// rewrite `transcript_revision`; older gateways send neither.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RowStamp {
    row: String,
    revision: Option<u64>,
    rewinds: Option<u64>,
    pub(super) count: Option<u64>,
}

impl RowStamp {
    fn read(row: &Value) -> Option<Self> {
        let id = field(row, "id").trim();
        // A compacted segment is history: its continuation's row speaks for the chat.
        (!id.is_empty() && row["end_reason"] != "compression").then(|| Self {
            row: id.to_owned(),
            revision: row["transcript_revision"].as_u64(),
            rewinds: row["rewind_count"].as_u64(),
            count: row["message_count"].as_u64(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reread {
    /// One row: enough to see that the newest message is still the painted one.
    Probe,
    Tail,
}

/// How current the painted transcript is. Ids are the client's own request counter.
#[derive(Clone, Default)]
pub(in crate::core) struct Freshness {
    stamp: Option<RowStamp>,
    /// The newest row or page read taken into account.
    read_at: u64,
    /// The newest event that changed the transcript here, until a later row covers it.
    pushed_at: Option<u64>,
    rewind_pushed: bool,
    /// A whole tail read after those events: the next row reports nothing new.
    covered: bool,
    want: Option<Reread>,
}

impl Freshness {
    pub(super) const fn is_stale(&self) -> bool {
        self.want.is_some()
    }

    /// An event changed the transcript here since the newest read.
    pub(super) const fn is_pushed(&self) -> bool {
        self.pushed_at.is_some()
    }

    /// A whole tail requested at `at` was applied.
    pub(super) fn synced(&mut self, at: u64) {
        if self.read_at <= at {
            (self.stamp, self.want, self.read_at) = (None, None, at);
        }
        if self.pushed_at.is_some_and(|p| p <= at) {
            (self.pushed_at, self.rewind_pushed) = (None, false);
            self.covered = true;
        }
    }

    /// Compares a row read at `at` with the painted transcript. `known` is the row's previous
    /// stamp, which may be older than the transcript; `shown` is its stored message count.
    pub(super) fn judge(
        &mut self,
        row: &RowStamp,
        known: Option<&RowStamp>,
        at: u64,
        busy: bool,
        shown: Option<u64>,
    ) -> Option<Reread> {
        if at <= self.read_at {
            return None;
        }
        self.read_at = at;
        let pushed = busy || self.pushed_at.is_some();
        let rewind_pushed = self.rewind_pushed;
        if !busy && self.pushed_at.is_none_or(|p| p < at) {
            (self.pushed_at, self.rewind_pushed) = (None, false);
        }
        let own = self.stamp.replace(row.clone());
        let firm = own.is_some();
        if std::mem::take(&mut self.covered) && !firm {
            return None;
        }
        let Some(prev) = own.as_ref().or(known) else {
            let moved = shown.is_some() && row.count.is_some() && shown != row.count;
            return (!pushed && moved).then_some(Reread::Probe);
        };
        let rewound = prev.rewinds != row.rewinds && !rewind_pushed;
        if prev == row || (pushed && !rewound) {
            return None;
        }
        let rewritten = rewound || prev.revision != row.revision || prev.row != row.row;
        // Only the page shows a rewrite; when it holds none, a `304` says so without a byte.
        Some(if rewritten {
            Reread::Tail
        } else {
            Reread::Probe
        })
    }
}

/// The last stamp seen for each `(gateway, profile, row)`, with the read that brought it.
#[derive(Default)]
pub(in crate::core) struct RowStamps(HashMap<(String, String, String), (u64, RowStamp)>);

impl RowStamps {
    pub(in crate::core) fn clear(&mut self) {
        self.0.clear();
    }

    fn get(&self, url: &str, profile: &str, row: &str) -> Option<&RowStamp> {
        let key = (url.to_owned(), profile.to_owned(), row.to_owned());
        self.0.get(&key).map(|(_, stamp)| stamp)
    }

    fn swap(&mut self, url: &str, profile: &str, at: u64, stamp: &RowStamp) -> Option<RowStamp> {
        let key = (url.to_owned(), profile.to_owned(), stamp.row.clone());
        if self.0.len() >= MAX_STAMPS && !self.0.contains_key(&key) {
            self.0.clear();
        }
        match self.0.get(&key) {
            Some((seen, old)) if *seen >= at => return Some(old.clone()),
            _ => {}
        }
        self.0.insert(key, (at, stamp.clone())).map(|(_, old)| old)
    }
}

/// Events that change what the transcript shows.
fn changes_transcript(kind: &str) -> bool {
    kind.starts_with("message.")
        || kind.starts_with("tool.")
        || matches!(
            kind,
            "session.updated"
                | "plugin.card"
                | "review.summary"
                | "background.complete"
                | "btw.complete"
        )
}

impl Tab {
    fn reread_tail(&mut self) {
        self.history.fresh.want = None;
        self.history.prefix = self.chat.rows.len();
        // A rewind to the first message leaves nothing: an empty page is a real answer.
        self.history.expected = false;
        self.history.message_count = None;
        self.history.request(Kind::Tail);
    }
}

impl Client {
    /// Notes the session rows of a list or single-row read of `profile` that started at `mark`.
    /// An open chat whose transcript changed elsewhere is read again once; a cached one is
    /// read when it is next opened.
    pub fn note_session_rows(&mut self, profile: &str, rows: &[Value], mark: RowReadMark) {
        let norm = |p: &str| match p.trim() {
            "" => "default".to_owned(),
            p => p.to_owned(),
        };
        let prof = norm(profile);
        if prof != norm(self.profile()) {
            return;
        }
        let at = mark.id();
        let url = self.gateway_url_for_slot(self.slot).unwrap_or_default();
        for row in rows {
            let Some(stamp) = RowStamp::read(row) else {
                continue;
            };
            let known = self.reader.stamps.swap(&url, &prof, at, &stamp);
            let lineage = array(&row["_lineage_ids"]).iter().filter_map(Value::as_str);
            let ids: Vec<String> = [field(row, "id"), field(row, "_lineage_root_id")]
                .into_iter()
                .chain([field(row, "chat_id"), self.listed_alias(field(row, "id"))])
                .chain(lineage)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect();
            let ended = !row["ended_at"].is_null();
            self.reader.cache.judge(&url, &prof, &ids, |f, shown| {
                f.speaks_for(&stamp, ended)
                    && f.judge(&stamp, known.as_ref(), at, false, shown).is_some()
            });
            let slot = self.slot;
            for tab in self.tabs.iter_mut().filter(|t| t.slot == slot) {
                if !ids.iter().any(|id| tab.owns_session(id))
                    || !tab.history.fresh.speaks_for(&stamp, ended)
                {
                    continue;
                }
                let (busy, shown) = (tab.chat.busy, tab.history.message_count);
                let fresh = &mut tab.history.fresh;
                if let Some(want) = fresh.judge(&stamp, known.as_ref(), at, busy, shown) {
                    let keep_tail = fresh.want == Some(Reread::Tail);
                    fresh.want = Some(if keep_tail { Reread::Tail } else { want });
                }
            }
        }
    }

    /// Stored messages of `sid` by the newest list row of it, if one was read.
    pub(super) fn listed_count(&self, sid: &str) -> Option<u64> {
        self.listed_row(sid)?.count
    }

    pub(super) fn listed_row(&self, sid: &str) -> Option<RowStamp> {
        self.listed_in(self.slot, self.profile(), sid)
    }

    pub(super) fn listed_in(&self, slot: u64, profile: &str, sid: &str) -> Option<RowStamp> {
        let url = self.gateway_url_for_slot(slot)?;
        let profile = match profile.trim() {
            "" => "default",
            p => p,
        };
        self.reader.stamps.get(&url, profile, sid).cloned()
    }

    /// The rewind made here is already painted: a row that reports it asks for nothing.
    pub(in crate::core) fn note_own_rewind(&mut self) {
        let at = self.next_id;
        let fresh = &mut self.history.fresh;
        (fresh.pushed_at, fresh.rewind_pushed) = (Some(at), true);
    }

    /// Follows one accepted event of the routed chat; `prev` is its sequence and revision
    /// before the event. A rewrite made on another device starts the read at once, so a turn
    /// that follows it is not mixed with the replaced rows.
    pub(in crate::core) fn note_pushed_change(&mut self, params: &Value, prev: (u64, u64)) {
        let kind = field(params, "type");
        let stale_frame = params["seq"].as_u64().is_some_and(|s| s > 0) && self.chat.seq == prev.0;
        if stale_frame || !changes_transcript(kind) {
            return;
        }
        self.history.fresh.pushed_at = Some(self.next_id);
        let operation = field(&params["payload"], "operation");
        if kind != "session.updated" || !matches!(operation, "rewind" | "reset" | "compress") {
            return;
        }
        self.history.fresh.rewind_pushed = true;
        let view = Some(self.view_id);
        let ours = self.chat.revision <= prev.1
            || self.pending.values().any(|p| {
                p.owner == view
                    && matches!(
                        p.action,
                        Action::RewindInterrupt(_)
                            | Action::SlashExec(_)
                            | Action::Compact(_)
                            | Action::CompactResume(_)
                    )
            });
        if ours {
            return;
        }
        let reading = matches!(
            self.history.pending,
            Some(Kind::Older(_) | Kind::Newer { .. } | Kind::Around(_) | Kind::Detail(_))
        );
        if self.chat.busy || self.history.historical || reading || !self.request_paging() {
            self.history.fresh.want = Some(Reread::Tail);
        } else {
            self.reread_tail();
        }
    }

    /// Starts the reads that [`Self::note_session_rows`] asked for. A streaming chat waits for
    /// its turn to end, and a chat scrolled to an old message for its return to the newest.
    pub(super) fn start_wanted_rereads(&mut self) {
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            let Some(want) = t.history.fresh.want else {
                continue;
            };
            if t.chat.busy
                || t.chat.stored.is_empty()
                || t.is_asleep()
                || t.retry
                || t.history.historical
                || t.history.pending.is_some()
                || t.history.failed.is_some()
                || self.phase_for(t) != Phase::Online
                || self.opening_tab(t.view_id)
            {
                continue;
            }
            self.with_tab(i, |c| {
                if !c.request_paging() {
                    c.history.fresh.want = None;
                    c.refresh_chat();
                } else if want == Reread::Probe && c.history.newest_row.is_some() {
                    c.history.fresh.want = None;
                    c.history.request(Kind::Probe);
                } else {
                    c.reread_tail();
                }
            });
        }
    }
}

impl Freshness {
    /// An ended segment of a chat that has moved on says nothing about the one shown.
    fn speaks_for(&self, row: &RowStamp, ended: bool) -> bool {
        !ended || self.stamp.as_ref().is_none_or(|s| s.row == row.row)
    }
}
