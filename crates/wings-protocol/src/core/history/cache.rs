//! Bounded, scope-keyed in-memory warm transcript cache and snapshot-version
//! checks matching Desktop's `SessionStateCache` (`session-state-cache.ts:3-4`:
//! 24 sessions / 32 MiB). Never shared across gateways, profiles, or accounts.
use super::History;
use super::freshness::Freshness;
use super::painted::Painted;
use crate::core::chat::{Chat, Row, RowContent};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) const MAX_WARM_ENTRIES: usize = 24;
pub(super) const MAX_WARM_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    gateway_url: String,
    profile: String,
    stored_id: String,
}

impl CacheKey {
    fn new(gateway_url: &str, profile: &str, stored_id: &str) -> Self {
        Self {
            gateway_url: gateway_url.trim().trim_end_matches('/').to_owned(),
            profile: profile.trim().to_ascii_lowercase(),
            stored_id: stored_id.trim().to_owned(),
        }
    }
}

/// Server-reported snapshot identity used to confirm a cached or cleanly
/// replayed transcript without re-downloading `/api/sessions/{id}/messages`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct TranscriptVersion {
    pub(in crate::core) runtime_id: String,
    pub(in crate::core) epoch: String,
    pub(in crate::core) seq: u64,
    pub(in crate::core) generation: u64,
    pub(in crate::core) revision: u64,
    pub(in crate::core) message_count: Option<u64>,
}

impl TranscriptVersion {
    pub(in crate::core) fn from_chat(chat: &Chat, message_count: Option<u64>) -> Self {
        Self {
            runtime_id: chat.id.clone(),
            epoch: chat.epoch.clone(),
            seq: chat.seq,
            generation: chat.generation,
            revision: chat.revision,
            message_count,
        }
    }

    pub(super) fn matches_snapshot(&self, next: &Chat, v: &Value, allow_seq_le: bool) -> bool {
        let Some(expected_count) = self.message_count else {
            return false;
        };
        if v["message_count"].as_u64() != Some(expected_count) {
            return false;
        }
        if self.epoch.is_empty()
            || next.epoch != self.epoch
            || self.runtime_id.is_empty()
            || next.id != self.runtime_id
            || next.busy
            || next.generation != self.generation
            || next.revision != self.revision
        {
            return false;
        }
        if allow_seq_le {
            next.seq <= self.seq
        } else {
            next.seq == self.seq
        }
    }
}

/// Pagination metadata preserved across a clean reconnect or warm-cache hit.
#[derive(Clone)]
pub(in crate::core) struct ReconnectTail {
    pub(super) ids: HashSet<u64>,
    pub(super) edge: HashSet<u64>,
    pub(super) cursor: Option<String>,
    pub(in crate::core) message_count: Option<u64>,
    pub(super) fresh: Freshness,
    painted: Option<Painted>,
}

impl ReconnectTail {
    pub(super) fn capture(history: &History) -> Self {
        Self {
            ids: history.ids.clone(),
            edge: history.edge.clone(),
            cursor: history.cursor.clone(),
            message_count: history.message_count,
            fresh: history.fresh.clone(),
            painted: history.painted,
        }
    }

    pub(super) fn restore(self, history: &mut History) {
        history.ids = self.ids;
        history.edge = self.edge;
        history.cursor = self.cursor;
        history.message_count = self.message_count;
        history.fresh = self.fresh;
        history.painted = self.painted;
    }
}

/// Approximate heap size of `rows`, including tool arguments, results and
/// diffs, which usually outweigh the visible text.
fn retained_bytes(rows: &[Row]) -> usize {
    fn opt(s: &Option<String>) -> usize {
        s.as_ref().map_or(0, String::len)
    }
    rows.iter()
        .map(|r| {
            let media: usize = r.media.iter().map(|m| m.src.len() + m.alt.len()).sum();
            let tool = r.tool.as_ref().map_or(0, |t| {
                let hits: usize = t
                    .search_hits
                    .iter()
                    .map(|h| h.title.len() + h.url.len() + h.snippet.len())
                    .sum();
                let owned = t.name.len() + t.summary.len() + t.detail.len() + t.context.len();
                let optional: usize = [
                    &t.command,
                    &t.stdout,
                    &t.stderr,
                    &t.inline_diff,
                    &t.delegate_args,
                    &t.code,
                    &t.url,
                    &t.args_json,
                    &t.result_json,
                    &t.image_url,
                ]
                .into_iter()
                .map(opt)
                .sum();
                hits + owned + optional + size_of_val(t.delegate_rows.as_slice())
            });
            let error = r
                .error_card
                .as_ref()
                .map_or(0, |e| e.error.len() + e.model.len() + e.provider.len());
            size_of::<Row>()
                + size_of::<RowContent>()
                + r.text.len()
                + opt(&r.notice_detail)
                + media
                + tool
                + error
        })
        .fold(0, usize::saturating_add)
}

pub(super) struct CachedTranscript {
    pub(super) rows: Vec<Row>,
    pub(super) tail: ReconnectTail,
    pub(super) version: TranscriptVersion,
    bytes: usize,
    last_used: u64,
    token: u64,
}

#[derive(Default)]
pub(in crate::core) struct TranscriptCache {
    entries: HashMap<CacheKey, CachedTranscript>,
    total_bytes: usize,
    tick: u64,
    next_token: u64,
    generation: u64,
}

impl TranscriptCache {
    pub(super) fn insert(
        &mut self,
        gateway_url: &str,
        profile: &str,
        stored_id: &str,
        rows: Vec<Row>,
        tail: ReconnectTail,
        version: TranscriptVersion,
    ) {
        if gateway_url.trim().is_empty() || stored_id.trim().is_empty() || rows.is_empty() {
            return;
        }
        let bytes = retained_bytes(&rows);
        if bytes > MAX_WARM_BYTES {
            return;
        }
        let key = CacheKey::new(gateway_url, profile, stored_id);
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_WARM_ENTRIES
                || self.total_bytes.saturating_add(bytes) > MAX_WARM_BYTES)
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
            }
        }
        self.tick = self.tick.saturating_add(1);
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = 1;
        }
        self.generation = self.generation.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(
            key,
            CachedTranscript {
                rows,
                tail,
                version,
                bytes,
                last_used: self.tick,
                token: self.next_token,
            },
        );
    }

    pub(super) fn get(
        &mut self,
        gateway_url: &str,
        profile: &str,
        stored_id: &str,
    ) -> Option<&CachedTranscript> {
        let key = CacheKey::new(gateway_url, profile, stored_id);
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = tick;
        Some(entry)
    }

    /// Runs `moved` on every cached transcript of the chat `ids` names. One that moved stays
    /// paintable, but no snapshot can confirm it any more, so opening it reads it once.
    pub(super) fn judge(
        &mut self,
        gateway_url: &str,
        profile: &str,
        ids: &[String],
        mut moved: impl FnMut(&mut Freshness, Option<u64>) -> bool,
    ) {
        for id in ids {
            let key = CacheKey::new(gateway_url, profile, id);
            if let Some(entry) = self.entries.get_mut(&key)
                && moved(&mut entry.tail.fresh, entry.version.message_count)
            {
                entry.version.message_count = None;
            }
        }
    }

    pub(super) fn contains(&self, gateway_url: &str, profile: &str, stored_id: &str) -> bool {
        let key = CacheKey::new(gateway_url, profile, stored_id);
        self.entries.contains_key(&key)
    }

    pub(super) fn token(&self, gateway_url: &str, profile: &str, stored_id: &str) -> Option<u64> {
        let key = CacheKey::new(gateway_url, profile, stored_id);
        self.entries.get(&key).map(|e| e.token)
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(in crate::core) fn remove_for_session(&mut self, profile: &str, stored_id: &str) {
        let norm_profile = profile.trim().to_ascii_lowercase();
        let norm_id = stored_id.trim();
        let before = self.entries.len();
        let mut dropped = 0usize;
        self.entries.retain(|k, v| {
            let remove = k.profile == norm_profile && k.stored_id == norm_id;
            if remove {
                dropped = dropped.saturating_add(v.bytes);
            }
            !remove
        });
        self.total_bytes = self.total_bytes.saturating_sub(dropped);
        if self.entries.len() != before {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub(in crate::core) fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        self.entries.clear();
        self.total_bytes = 0;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}
