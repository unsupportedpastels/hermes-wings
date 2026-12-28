//! Bounded, app-wide park-and-restore cache for pristine transcript projections.
//!
//! When an active tab leaves the screen and its raw rows are already saved in
//! `TranscriptCache` (keyed by gateway URL, profile, and stored session ID), this
//! module moves the already-projected `Finished`, `Messages`, `ChatItemsSummary`,
//! and `ArtifactIndex` out of `WingsWorkspace` instead of dropping them, and moves
//! them back on reopen only when every display-affecting input and every raw row's
//! `(key, Arc<RowContent>)` identity still match. All windows of an [`gpui::App`]
//! share one [`SavedProjectionPool`] (enforcing `MAX_SAVED_PROJECTIONS` and
//! `MAX_SAVED_PROJECTION_BYTES` across all windows combined, never a global `static`),
//! while each entry stays owned by its window so closing or clearing a window drops
//! only its own entries. Entries expire after [`MAX_SAVED_PROJECTION_IDLE_SECS`]
//! when pruned piggybacked on existing activity (no background idle timer).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::mem::{size_of, take};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{BorrowAppContext, Global};
use wings_protocol::chat_items::{ChatItem, ChatItemsSummary};
use wings_protocol::core::{Client, Row, RowContent, Tab};
use wings_protocol::remote_owner::is_remote;
use wings_transcript::Messages;
use wings_transcript::artifact::ArtifactIndex;
use wings_transcript::cards::tool_drawer_prefs;
use wings_transcript::model::{
    MessageAttachment, ToolCallItem, TranscriptMessage, TranscriptState,
};

use super::Finished;
use crate::prompt_glue::Cuts;
use crate::workspace_mutations::norm_profile;

/// Maximum number of closed-tab projections retained across all windows combined.
pub(crate) const MAX_SAVED_PROJECTIONS: usize = 8;
/// Maximum retained byte budget across all windows combined (matches `TranscriptCache::MAX_WARM_BYTES`).
pub(crate) const MAX_SAVED_PROJECTION_BYTES: usize = 32 * 1024 * 1024;
/// Idle retention limit (seconds) for an unopened parked projection (5 minutes).
pub(crate) const MAX_SAVED_PROJECTION_IDLE_SECS: i64 = 5 * 60;
const NO_TS: i64 = i64::MIN;

static NEXT_OWNER_ID: AtomicU64 = AtomicU64::new(1);

fn alloc_owner_id() -> u64 {
    NEXT_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

/// Returns current wall-clock epoch seconds (clamped to `0` before the Unix epoch).
pub(crate) fn system_now_epoch_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().min(i64::MAX as u64) as i64)
}

#[derive(Default)]
struct PoolInner {
    entries: VecDeque<SavedProjection>,
    total_bytes: usize,
    last_cache_gen: u64,
    last_url: Option<String>,
}

/// App-scoped shared budget pool of parked projections across all open windows.
#[derive(Clone, Default)]
pub(crate) struct SavedProjectionPool(Rc<RefCell<PoolInner>>);

#[derive(Default)]
struct SavedProjectionPoolGlobal(SavedProjectionPool);
impl Global for SavedProjectionPoolGlobal {}

struct ActiveProjection {
    profile: String,
    stored_id: String,
    messages_rev: u64,
    tail_rows: Vec<(u64, Arc<RowContent>)>,
}

struct SavedProjection {
    owner_id: u64,
    parked_at_s: i64,
    url: String,
    profile: String,
    stored_id: String,
    token: u64,
    finished: Finished,
    messages: Messages,
    tail_rows: Vec<(u64, Arc<RowContent>)>,
    items: ChatItemsSummary,
    artifacts: ArtifactIndex,
    row_ts: Box<[i64]>,
    bytes: usize,
}

fn prune_expired_inner(pool: &mut PoolInner, now_epoch_s: i64) {
    if pool.entries.is_empty() {
        return;
    }
    let mut kept_bytes = 0usize;
    pool.entries.retain_mut(|e| {
        if now_epoch_s < e.parked_at_s {
            e.parked_at_s = now_epoch_s;
        }
        let fresh = now_epoch_s.saturating_sub(e.parked_at_s) < MAX_SAVED_PROJECTION_IDLE_SECS;
        if fresh {
            kept_bytes = kept_bytes.saturating_add(e.bytes);
        }
        fresh
    });
    pool.total_bytes = kept_bytes;
}

/// Per-window handle into the app-wide bounded store of parked projections.
pub(crate) struct SavedProjections {
    owner_id: u64,
    active: Option<ActiveProjection>,
    pool: SavedProjectionPool,
}

impl Default for SavedProjections {
    fn default() -> Self {
        Self {
            owner_id: alloc_owner_id(),
            active: None,
            pool: SavedProjectionPool::default(),
        }
    }
}

impl Drop for SavedProjections {
    fn drop(&mut self) {
        self.clear();
    }
}

impl SavedProjections {
    /// Attaches this window's handle to the shared [`gpui::App`]-wide projection pool.
    pub(crate) fn attach_app<C: BorrowAppContext>(&mut self, cx: &mut C) {
        let pool = cx.update_default_global::<SavedProjectionPoolGlobal, _>(|g, _| g.0.clone());
        self.attach_pool(pool);
    }

    pub(crate) fn attach_pool(&mut self, pool: SavedProjectionPool) {
        if Rc::ptr_eq(&self.pool.0, &pool.0) {
            return;
        }
        self.clear();
        self.pool = pool;
    }

    #[cfg(test)]
    pub(crate) fn pool(&self) -> SavedProjectionPool {
        self.pool.clone()
    }

    /// Drops this window's parked projections and clears its active-projection witness.
    pub(crate) fn clear(&mut self) {
        self.active = None;
        let owner = self.owner_id;
        let mut pool = self.pool.0.borrow_mut();
        if !pool.entries.is_empty() {
            let mut kept_bytes = 0usize;
            pool.entries.retain(|e| {
                let keep = e.owner_id != owner;
                if keep {
                    kept_bytes = kept_bytes.saturating_add(e.bytes);
                }
                keep
            });
            pool.total_bytes = kept_bytes;
        }
        if pool.entries.is_empty() {
            pool.last_cache_gen = 0;
            pool.last_url = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pool
            .0
            .borrow()
            .entries
            .iter()
            .filter(|e| e.owner_id == self.owner_id)
            .count()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.pool
            .0
            .borrow()
            .entries
            .iter()
            .filter(|e| e.owner_id == self.owner_id)
            .fold(0usize, |acc, e| acc.saturating_add(e.bytes))
    }

    #[cfg(test)]
    pub(crate) fn pool_len(&self) -> usize {
        self.pool.0.borrow().entries.len()
    }

    #[cfg(test)]
    pub(crate) fn pool_total_bytes(&self) -> usize {
        self.pool.0.borrow().total_bytes
    }

    #[cfg(test)]
    pub(crate) fn stored_ids(&self) -> Vec<String> {
        self.pool
            .0
            .borrow()
            .entries
            .iter()
            .filter(|e| e.owner_id == self.owner_id)
            .map(|e| e.stored_id.clone())
            .collect()
    }

    /// Drops expired parked projections across the shared pool without touching [`Client`].
    pub(crate) fn prune_expired(&mut self, now_epoch_s: i64) {
        prune_expired_inner(&mut self.pool.0.borrow_mut(), now_epoch_s);
    }

    /// Drops expired parked projections and any entry whose backing `TranscriptCache` entry was
    /// removed or replaced, or whose active gateway URL changed.
    pub(crate) fn prune(&mut self, client: &Client, now_epoch_s: i64) {
        let mut pool = self.pool.0.borrow_mut();
        prune_expired_inner(&mut pool, now_epoch_s);
        let cache_gen = client.transcript_cache_generation();
        let url = client.gateway_url().filter(|u| !u.trim().is_empty());
        let url_changed = pool.last_url.as_deref() != url;
        if cache_gen == pool.last_cache_gen && !url_changed {
            return;
        }
        pool.last_cache_gen = cache_gen;
        if url_changed {
            pool.last_url = url.map(str::to_owned);
        }
        let mut kept_bytes = 0usize;
        pool.entries.retain(|e| {
            let live = url == Some(e.url.as_str())
                && client.cached_transcript_token(&e.profile, &e.stored_id) == Some(e.token);
            if live {
                kept_bytes = kept_bytes.saturating_add(e.bytes);
            }
            live
        });
        pool.total_bytes = kept_bytes;
    }

    /// Records the just-projected tab as pristine if it is eligible for parking on leave.
    pub(crate) fn note_active(
        &mut self,
        tab: &Tab,
        finished: &Finished,
        messages_rev: u64,
        has_card: bool,
    ) {
        let stored = tab.chat.stored.trim();
        let rows = tab.rows();
        let eligible = !tab.chat.busy
            && !has_card
            && !stored.is_empty()
            && !is_remote(&tab.profile)
            && is_plain(tab, rows)
            && !rows.is_empty()
            && finished.rows.len() <= rows.len()
            && messages_rev != 0;
        if !eligible {
            self.active = None;
            return;
        }
        let tail_rows = rows[finished.rows.len()..]
            .iter()
            .map(|r| (r.key, Arc::clone(r.snapshot())))
            .collect();
        self.active = Some(ActiveProjection {
            profile: norm_profile(&tab.profile).to_owned(),
            stored_id: stored.to_owned(),
            messages_rev,
            tail_rows,
        });
    }

    /// Parks the currently displayed projection (moving buffers without cloning) if it is still
    /// pristine and already backed by `TranscriptCache`, then leaves `transcript.messages` empty.
    pub(crate) fn park_and_clear(
        &mut self,
        client: &Client,
        now_epoch_s: i64,
        finished: &mut Finished,
        transcript: &mut TranscriptState,
        items: &mut ChatItemsSummary,
    ) {
        self.prune(client, now_epoch_s);
        let Some(active) = self.active.take() else {
            transcript.messages.clear();
            return;
        };
        let token = if transcript.messages.revision() == active.messages_rev
            && !transcript.messages.is_empty()
        {
            client.cached_transcript_token(&active.profile, &active.stored_id)
        } else {
            None
        };
        let Some(token) = token else {
            transcript.messages.clear();
            return;
        };
        let Some(row_ts) =
            collect_timestamps(&transcript.messages, &finished.rows, &active.tail_rows)
        else {
            transcript.messages.clear();
            return;
        };
        let Some(url) = client
            .gateway_url()
            .filter(|u| !u.trim().is_empty())
            .map(str::to_owned)
        else {
            transcript.messages.clear();
            return;
        };
        let bytes = estimate_bytes(
            &transcript.messages,
            finished,
            &active.tail_rows,
            items,
            &transcript.artifacts,
            &row_ts,
        );
        if bytes > MAX_SAVED_PROJECTION_BYTES {
            transcript.messages.clear();
            return;
        }
        let mut parked_finished = take(finished);
        parked_finished.display = None;
        let entry = SavedProjection {
            owner_id: self.owner_id,
            parked_at_s: now_epoch_s,
            url: url.clone(),
            profile: active.profile,
            stored_id: active.stored_id,
            token,
            finished: parked_finished,
            messages: take(&mut transcript.messages),
            tail_rows: active.tail_rows,
            items: take(items),
            artifacts: take(&mut transcript.artifacts),
            row_ts,
            bytes,
        };
        self.insert(entry, client.transcript_cache_generation(), url);
    }

    fn insert(&mut self, entry: SavedProjection, cache_gen: u64, url: String) {
        if entry.bytes > MAX_SAVED_PROJECTION_BYTES {
            return;
        }
        let mut pool = self.pool.0.borrow_mut();
        // Replace any older projection for the same `(owner_id, profile, stored_id)`.
        if let Some(pos) = pool.entries.iter().position(|e| {
            e.owner_id == entry.owner_id
                && e.profile == entry.profile
                && e.stored_id == entry.stored_id
        }) && let Some(old) = pool.entries.remove(pos)
        {
            pool.total_bytes = pool.total_bytes.saturating_sub(old.bytes);
        }
        while !pool.entries.is_empty()
            && (pool.entries.len() >= MAX_SAVED_PROJECTIONS
                || pool.total_bytes.saturating_add(entry.bytes) > MAX_SAVED_PROJECTION_BYTES)
        {
            if let Some(old) = pool.entries.pop_front() {
                pool.total_bytes = pool.total_bytes.saturating_sub(old.bytes);
            }
        }
        if entry.bytes <= MAX_SAVED_PROJECTION_BYTES {
            pool.total_bytes = pool.total_bytes.saturating_add(entry.bytes);
            pool.entries.push_back(entry);
        }
        pool.last_cache_gen = cache_gen;
        pool.last_url = Some(url);
    }

    /// Moves a verified parked projection into `finished`, `transcript`, and `items` when `tab`
    /// matches every display-affecting key and every raw row's `(key, Arc<RowContent>)` identity.
    pub(crate) fn try_restore(
        &mut self,
        client: &Client,
        tab: &Tab,
        (session, now_epoch_s, has_card): (Option<&str>, i64, bool),
        finished: &mut Finished,
        transcript: &mut TranscriptState,
        items: &mut ChatItemsSummary,
    ) -> bool {
        self.prune(client, now_epoch_s);
        let stored = tab.chat.stored.trim();
        let rows = tab.rows();
        if self.pool.0.borrow().entries.is_empty()
            || tab.chat.busy
            || has_card
            || tab.show_question()
            || stored.is_empty()
            || is_remote(&tab.profile)
            || !is_plain(tab, rows)
        {
            return false;
        }
        let Some(url) = client.gateway_url().filter(|u| !u.trim().is_empty()) else {
            return false;
        };
        let Some(token) = client.cached_transcript_token(&tab.profile, stored) else {
            return false;
        };
        let profile = norm_profile(&tab.profile);
        let settings = crate::approval_glue::display::key(client);
        let drawer = Some(tool_drawer_prefs());
        let has_older = tab.history.has_older();
        let cuts = Cuts::of(client, tab);
        if cuts.has_fork() {
            return false;
        }
        let mut entry = {
            let mut pool = self.pool.0.borrow_mut();
            let Some(pos) = pool.entries.iter().position(|e| {
                e.owner_id == self.owner_id
                    && e.token == token
                    && e.url == url
                    && e.profile == profile
                    && e.stored_id == stored
                    && e.finished.look.session.as_deref() == session
                    && e.finished.look.settings == settings
                    && e.finished.look.drawer == drawer
                    && e.finished.look.has_older == has_older
                    && e.finished.cuts == cuts
                    && rows_match_exact(&e.finished.rows, &e.tail_rows, rows)
            }) else {
                return false;
            };
            let Some(entry) = pool.entries.remove(pos) else {
                return false;
            };
            pool.total_bytes = pool.total_bytes.saturating_sub(entry.bytes);
            entry
        };
        let minute = now_epoch_s.div_euclid(60);
        if entry.finished.look.minute != minute {
            refresh_ages(&mut entry.messages, &entry.row_ts, now_epoch_s);
            entry.finished.look.minute = minute;
            entry.finished.ages_at = entry.finished.ages_at.filter(|&at| at == now_epoch_s);
        }
        entry.finished.look.view = tab.view_id;
        // Rebind prepend scope to this new tab (`None` while resume is still pending).
        entry.finished.scope = client.timeline_scope(tab.view_id);
        entry.finished.display = None;
        *finished = entry.finished;
        transcript.messages = entry.messages;
        transcript.artifacts = entry.artifacts;
        *items = entry.items;
        true
    }
}

fn is_plain(tab: &Tab, rows: &[Row]) -> bool {
    let cards = &tab.chat.cards;
    cards.connection.is_none()
        && cards.kept.is_empty()
        && tab.voice_lines.of(&tab.chat.stored).is_empty()
        && rows.iter().all(|r| r.error_card.is_none())
}

fn rows_match_exact(
    head: &[(u64, Arc<RowContent>)],
    tail: &[(u64, Arc<RowContent>)],
    rows: &[Row],
) -> bool {
    head.len().saturating_add(tail.len()) == rows.len()
        && head
            .iter()
            .chain(tail)
            .zip(rows)
            .all(|((key, snap), row)| *key == row.key && Arc::ptr_eq(snap, row.snapshot()))
}

fn collect_timestamps(
    messages: &[TranscriptMessage],
    head: &[(u64, Arc<RowContent>)],
    tail: &[(u64, Arc<RowContent>)],
) -> Option<Box<[i64]>> {
    let mut out = Vec::with_capacity(messages.len());
    let mut all = head.iter().chain(tail);
    for msg in messages {
        if msg.timestamp.is_none() {
            out.push(NO_TS);
            continue;
        }
        let key: u64 = msg.id.strip_prefix("row-")?.parse().ok()?;
        let (_, snap) = all.find(|(k, _)| *k == key)?;
        let ts = snap
            .completed_at
            .or_else(|| snap.completed_at_ms.map(|m| m / 1000))
            .or(snap.created_at)
            .or_else(|| snap.created_at_ms.map(|m| m / 1000))?;
        if ts == NO_TS {
            return None;
        }
        out.push(ts);
    }
    Some(out.into_boxed_slice())
}

fn refresh_ages(messages: &mut Messages, row_ts: &[i64], now_epoch_s: i64) {
    messages.update_rows(|list, changed| {
        for (i, (msg, &ts)) in list.iter_mut().zip(row_ts).enumerate() {
            if ts == NO_TS {
                continue;
            }
            let age = crate::fixture_parse::format_msg_hover_time(
                Some(ts.saturating_mul(1_000)),
                now_epoch_s,
            );
            if msg.timestamp != age {
                msg.timestamp = age;
                changed(i);
            }
        }
    });
}

fn opt_len(s: &Option<String>) -> usize {
    s.as_ref().map_or(0, String::len)
}

fn tool_bytes(t: &ToolCallItem) -> usize {
    let summary: usize = t
        .summary_lines
        .iter()
        .map(|s| size_of::<String>().saturating_add(s.len()))
        .sum();
    let hits: usize = t
        .search_hits
        .iter()
        .map(|h| h.title.len() + h.url.len() + h.snippet.len())
        .sum();
    size_of::<ToolCallItem>()
        .saturating_add(t.id.len())
        .saturating_add(t.tool_call_id.len())
        .saturating_add(t.name.len())
        .saturating_add(t.title.len())
        .saturating_add(opt_len(&t.subtitle))
        .saturating_add(opt_len(&t.command))
        .saturating_add(opt_len(&t.stdout))
        .saturating_add(opt_len(&t.stderr))
        .saturating_add(opt_len(&t.inline_diff))
        .saturating_add(opt_len(&t.args_json))
        .saturating_add(opt_len(&t.result_json))
        .saturating_add(summary)
        .saturating_add(hits)
}

fn msg_bytes(m: &TranscriptMessage) -> usize {
    let atts: usize = m
        .attachments
        .iter()
        .map(|a| size_of::<MessageAttachment>() + a.id.len() + a.label.len() + opt_len(&a.badge))
        .sum();
    let tools: usize = m.tool_calls.iter().map(tool_bytes).sum();
    size_of::<TranscriptMessage>()
        .saturating_add(m.id.len())
        .saturating_add(m.content.len())
        .saturating_add(opt_len(&m.timestamp))
        .saturating_add(opt_len(&m.clock))
        .saturating_add(opt_len(&m.model_label))
        .saturating_add(opt_len(&m.branch_label))
        .saturating_add(opt_len(&m.reasoning_summary))
        .saturating_add(opt_len(&m.notice_detail))
        .saturating_add(opt_len(&m.notice_kind))
        .saturating_add(m.changed_files.len().saturating_mul(64))
        .saturating_add(atts)
        .saturating_add(tools)
}

fn estimate_bytes(
    messages: &[TranscriptMessage],
    finished: &Finished,
    tail_rows: &[(u64, Arc<RowContent>)],
    items: &ChatItemsSummary,
    artifacts: &ArtifactIndex,
    row_ts: &[i64],
) -> usize {
    let msgs: usize = messages
        .iter()
        .fold(0usize, |acc, m| acc.saturating_add(msg_bytes(m)));
    let handles = finished
        .rows
        .len()
        .saturating_add(tail_rows.len())
        .saturating_mul(size_of::<(u64, Arc<RowContent>)>());
    let durable = finished.durable.len().saturating_mul(40);
    let item_sz: usize = items
        .items
        .iter()
        .map(|it| {
            size_of::<ChatItem>() + it.id.len() + it.label.len() + it.value.len() + it.href.len()
        })
        .sum();
    size_of::<SavedProjection>()
        .saturating_add(msgs)
        .saturating_add(handles)
        .saturating_add(durable)
        .saturating_add(item_sz)
        .saturating_add(artifacts.estimated_bytes())
        .saturating_add(row_ts.len().saturating_mul(size_of::<i64>()))
}

/// Parks the active projection if pristine and warm-cached, then clears `transcript.messages`.
pub(crate) fn park(
    client: &Client,
    now_epoch_s: i64,
    pc: &mut crate::live_project::cache::ProjectCache,
    transcript: &mut TranscriptState,
    items: &mut ChatItemsSummary,
) {
    pc.saved_projections
        .park_and_clear(client, now_epoch_s, &mut pc.finished, transcript, items);
}

/// Restores a verified parked projection and runs post-projection attachment/prompt syncing.
pub(crate) fn restore(
    client: &Client,
    tab: &Tab,
    live: &mut crate::live_client::LiveState,
    ws: &mut crate::fixture_loader::LoadedWorkspace,
    (sid, now_epoch_s, has_card, rev_key, proj_key): (
        Option<&str>,
        i64,
        bool,
        (u64, u64, u64),
        u64,
    ),
) -> bool {
    let pc = &mut live.project_cache;
    let ok = pc.saved_projections.try_restore(
        client,
        tab,
        (sid, now_epoch_s, has_card),
        &mut pc.finished,
        &mut ws.transcript,
        &mut ws.overview.items,
    );
    if !ok {
        return false;
    }
    crate::approval_sync_glue::ack_mounted(client, tab);
    crate::live_client::media_fetch::sync_tab_attachment_images(ws, live, tab);
    crate::prompt_glue::project(client, tab, true, &mut ws.transcript);
    let rev = ws.transcript.messages.revision();
    let pc = &mut live.project_cache;
    pc.saved_projections
        .note_active(tab, &pc.finished, rev, false);
    (live.last_timeline_rev, live.last_projection_key) = (Some(rev_key), Some(proj_key));
    true
}

/// Attaches the active tab's clarify card (if any) to `tail`, returning `true` when attached.
pub(crate) fn attach_clarify(
    tab: &Tab,
    live: &mut crate::live_client::LiveState,
    tail: &mut Vec<TranscriptMessage>,
) -> bool {
    let Some(clarify) = tab.clarify_card() else {
        return false;
    };
    let q_id = tab
        .chat
        .questions
        .iter()
        .find(|q| tab.decision_for(q) == clarify.decision)
        .map_or_else(String::new, |q| q.id.to_string());
    let card_id = format!("clarify-{}-{q_id}", tab.view_id);
    live.clarify_decisions
        .insert(card_id.clone(), clarify.decision);
    let prompt = clarify
        .questions
        .first()
        .map_or_else(|| "Question from agent".to_owned(), |q| q.question.clone());
    let model = wings_transcript::model::ClarifyCardModel {
        id: card_id.clone(),
        prompt,
        questions: clarify.questions,
    };
    crate::live_project::attach_card(
        tail,
        &card_id,
        |m| m.clarify.is_none(),
        |m| m.clarify = Some(model),
    );
    true
}

#[cfg(test)]
#[path = "saved_projection_tests.rs"]
mod tests;
