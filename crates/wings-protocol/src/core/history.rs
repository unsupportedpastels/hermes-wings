//! REST pages own persisted rows only. The socket remains authoritative for
//! subscription, prompts and the live tail, even while reads are outstanding.
use super::*;
pub use output::OutputState;
use std::collections::HashSet;
use std::sync::{Arc, mpsc};
mod ahead;
mod apply;
pub(super) mod cache;
mod early;
mod fit;
mod freshness;
mod graft;
mod http;
mod http_fallback;
pub(in crate::core) mod internal_notification;
pub(super) mod lifecycle;
mod live_page;
pub(super) mod machine_notice;
mod media;
mod merge;
pub(super) mod normalize;
mod older;
pub(super) mod opening;
mod page;
pub(super) mod peer_prompt;
mod saved;
mod saved_list;
pub mod timeline;
pub(crate) use saved::forget_gateway;
pub use saved::{
    forget_saved_gateway_in, forget_saved_library, load_saved_chat_body, load_saved_library,
    reconcile_saved_gateways, save_saved_library, set_saved_chats_dir,
};
pub use saved_list::{ListImage, Written};
#[cfg(test)]
mod internal_notification_tests;
mod painted;
mod submission_dedup;
#[cfg(test)]
mod submission_dedup_tests;
#[cfg(test)]
mod tests_row12_audit;
pub use lifecycle::note_live_reaction_events;
use lifecycle::{current_reaction_epoch, filter_fresh_reactions};
#[cfg(test)]
mod ahead_tests;
#[cfg(test)]
mod early_tests;
#[cfg(test)]
mod fit_tests;
#[cfg(test)]
mod freshness_tests;
#[cfg(test)]
mod held_turn_tests;
#[cfg(test)]
mod older_tests;
mod output;
pub mod scheduled_report;
#[cfg(test)]
mod slow_load_review_tests;
#[cfg(test)]
mod slow_load_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_audit;
#[cfg(test)]
mod tests_clean_diff;
#[cfg(test)]
mod tests_graft;
#[cfg(test)]
mod tests_media;
#[cfg(test)]
mod tests_reactions;
#[derive(Default)]
struct Page {
    rows: Vec<Row>,
    ids: HashSet<u64>,
    cursor: Option<String>,
    detail: Option<String>,
    edge: HashSet<u64>,
    repaired: Vec<Row>,
    reactions: Vec<Value>,
    /// Ids of the sends its user messages hold.
    sends: HashSet<String>,
    has_older: bool,
    has_newer: bool,
    end_offset: usize,
    boundary_row_id: Option<u64>,
    suppressed_reasoning: bool,
    /// The stored reply this page came from.
    reply: Option<u64>,
    /// That reply is the one already painted: nothing was parsed.
    unchanged: bool,
    /// It was on disk, and the gateway has not been heard yet.
    saved: bool,
    /// It has fewer messages than asked for: more were too large.
    fits: Option<usize>,
    load: fit::Load,
}
fn push_page_reaction(out: &mut Vec<Value>, row_id: u64, display_metadata: &Value) {
    if let Some(mut meta) = normalize::parse_display_metadata(display_metadata)
        && let Value::Array(reactions) = meta["reactions"].take()
        && !reactions.is_empty()
    {
        out.push(json!({"row_id": row_id, "display_metadata": {"reactions": reactions}}));
    }
}
fn retain_new_reactions(reactions: &mut Vec<Value>, seen: &HashSet<u64>) {
    reactions.retain(|m| m["row_id"].as_u64().is_some_and(|id| !seen.contains(&id)));
}
fn row_bytes(rows: &[Row]) -> usize {
    rows.iter().fold(0, |n, r| n.saturating_add(r.text.len()))
}
fn check_window(ids: usize, rows: usize, bytes: usize) -> Result<(), &'static str> {
    (ids <= 12000 && rows <= 12000 && bytes <= 16 * 1024 * 1024)
        .then_some(())
        .ok_or("History window full")
}
#[derive(Clone, PartialEq)]
enum Kind {
    Tail,
    /// One-row read confirming that an early tail is still the newest.
    Probe,
    Older(String),
    Detail(u64),
    Around(u64),
    Newer {
        offset: usize,
        boundary_row_id: Option<u64>,
    },
}
#[derive(Default)]
pub struct History {
    timeline_lifetime: timeline::Lifetime,
    pub(super) legacy: bool,
    #[cfg(test)]
    omitted: bool,

    ids: HashSet<u64>,
    // Only unmatched output rows at the oldest loaded page boundary.
    edge: HashSet<u64>,
    cursors: HashSet<String>,
    cursor: Option<String>,
    pub(super) prefix: usize,
    pub(super) expected: bool,
    wait_for_settlement: bool,
    refresh_on_settle: bool,
    settled_by_superseded: bool,
    eager: bool,
    eager_applied: bool,
    eager_deferred_fallback: bool,
    eager_sid: String,
    /// The pending tail read started before the resume snapshot was taken.
    predates_snapshot: bool,
    /// Rows may be missing from the running turn; re-read when it settles.
    tail_unverified: bool,
    newest_row: Option<u64>,
    /// Stored messages by the chat's list row, read before the early tail was asked for.
    listed: Option<u64>,
    redirect: Option<opening::Check>,
    pub(super) full_resume: bool,
    resume_timed_out: bool,
    resume_retries: u8,
    pub(super) message_count: Option<u64>,
    warm_version: Option<cache::TranscriptVersion>,
    reconnect_snapshot: Option<cache::ReconnectTail>,
    replay_clean: Option<lifecycle::WarmRestore>,
    fresh: freshness::Freshness,
    painted: Option<painted::Painted>,
    /// Every older page is wanted, not only the next one.
    whole: bool,
    /// The next tail takes the place of every row on screen.
    replace: bool,
    /// The next tail is a full page.
    wide: bool,
    /// Each edge moves independently. A refresh must not borrow either edge's probe width.
    fits: Option<fit::Fit>,
    newer_fits: Option<fit::Fit>,
    tail_fit: Option<usize>,
    early: early::Early,
    /// The copy on disk was looked at.
    saved_seen: bool,
    preview_etag: Option<String>,
    failed_at: Option<std::time::Instant>,
    pending: Option<Kind>,
    running: Option<u64>,
    failed: Option<Kind>,
    surfaced_error: Option<&'static str>,
    pub error: Option<&'static str>,
    pub historical: bool,
    pub newer_available: bool,
    pub window_end_offset: usize,
    pub window_boundary_row_id: Option<u64>,
}
impl History {
    #[cfg(test)]
    pub fn paged_tail_ready(&self) -> bool {
        self.omitted && self.pending.is_none() && self.error.is_none() && self.failed.is_none()
    }
    pub(super) fn loading_tail(&self) -> bool {
        matches!(self.pending, Some(Kind::Tail))
    }
    pub fn tail_failed(&self) -> bool {
        matches!(self.failed, Some(Kind::Tail))
    }
    pub fn is_loading(&self) -> bool {
        self.pending.is_some()
    }
    pub fn has_older(&self) -> bool {
        self.cursor.is_some()
    }
    pub fn loading_older(&self) -> bool {
        matches!(self.pending, Some(Kind::Older(_)))
    }
    pub fn loading_newer(&self) -> bool {
        matches!(self.pending, Some(Kind::Newer { .. }))
    }
    pub fn is_historical(&self) -> bool {
        self.historical
    }
    pub fn button(&self) -> Option<&'static str> {
        if self.pending.is_some() {
            Some("Loading history…")
        } else if self.error == Some(http::LEGACY) {
            Some("Use basic history")
        } else if self.failed.is_some() {
            Some("Retry history")
        } else if self.cursor.is_some() {
            Some("Show earlier messages")
        } else {
            None
        }
    }
    pub(super) fn invalidate(&mut self) {
        self.redirect = None;
        self.timeline_lifetime = timeline::Lifetime::default();
        #[cfg(test)]
        {
            self.omitted = false;
        }
        // The rows are not a complete, current tail while a read is
        // outstanding. Forget the count so neither the warm cache nor a clean
        // reconnect can later vouch for them.
        if self.pending.is_some()
            || self.failed.is_some()
            || self.historical
            || self.refresh_on_settle
        {
            self.message_count = None;
        }
        self.wait_for_settlement = false;
        self.refresh_on_settle = false;
        self.settled_by_superseded = false;
        self.eager = false;
        self.eager_applied = false;
        self.eager_deferred_fallback = false;
        self.eager_sid.clear();
        self.predates_snapshot = false;
        self.tail_unverified = false;
        self.warm_version = None;
        self.replay_clean = None;
        self.pending = None;
        self.running = None;
        self.failed = None;
        self.error = None;
        self.historical = false;
        self.newer_available = false;
        self.window_end_offset = 0;
        self.window_boundary_row_id = None;
        self.wide = false;
        self.fits = None;
        self.newer_fits = None;
        self.tail_fit = None;
    }
    fn request(&mut self, k: Kind) {
        // Rereading an unknown or rewritten transcript retires all outstanding jumps.
        if matches!(k, Kind::Tail) && (self.replace || self.message_count.is_none()) {
            self.timeline_lifetime = timeline::Lifetime::default();
        }
        self.wait_for_settlement = false;
        self.refresh_on_settle = false;
        self.settled_by_superseded = false;
        self.predates_snapshot = false;
        self.tail_unverified = false;
        self.pending = Some(k);
        self.running = None;
        self.failed = None;
        self.error = None;
    }
}
struct Job {
    view: u64,
    binding: u64,
    id: u64,
    started_reaction_epoch: u64,
    /// The client's request counter when the read was sent.
    sent_at: u64,
    started: std::time::Instant,
    limit: usize,
    sid: String,
    profile: String,
    rx: mpsc::Receiver<Result<Page, &'static str>>,
    _handle: http::FetchHandle,
}
#[derive(Default)]
pub(super) struct Reader {
    pub(super) modern: bool,
    next: u64,
    jobs: Vec<Job>,
    pub(super) cache: cache::TranscriptCache,
    pub(super) stamps: freshness::RowStamps,
    view_height: f32,
    saved: Option<Arc<saved::SavedChats>>,
    omit_refused: bool,
    ahead: ahead::Ahead,
}
impl Client {
    pub(super) fn request_paging(&self) -> bool {
        // No transcript-paging capability bit exists. Fold support is only
        // a version hint. Check the omission marker, then validate the REST
        // order, cursor and ownership before accepting any page.
        !self.history.legacy && self.may_omit_messages(&self.chat.stored)
    }
    pub(super) fn retain_history(&mut self, next: &mut Chat, v: &Value) {
        let active = self.routing.unwrap_or(self.selected);
        if active >= self.tabs.len() {
            return;
        }
        self.history.reset_resume_retries();
        let only_live_pending = next.rows.len()
            <= usize::from(next.active_user.is_some()) + usize::from(next.stream.is_some());
        let unexpected_empty = self.request_paging()
            && array(&v["messages"]).is_empty()
            && array(&v["display_messages"]).is_empty()
            && only_live_pending
            && (!self.chat.rows.is_empty() || v["message_count"].as_u64().unwrap_or_default() > 0);
        if !unexpected_empty && (v["messages_omitted"] != true || !array(&v["messages"]).is_empty())
        {
            merge::preserve_snapshot_turn_rows(&self.chat, next, v);
            let legacy = self.history.legacy;
            self.clear_surfaced_history_error();
            let mut fresh = History {
                legacy,
                ..Default::default()
            };
            fresh.note_inline_message_count(v);
            self.history = fresh;
            return;
        }
        // Never publish an empty replacement while waiting for the REST barrier.
        let mut old = std::mem::take(&mut self.chat.rows);
        let reuse = self.try_reuse_tail_on_resume(next, v, &mut old);
        if matches!(reuse, Some(lifecycle::ReuseOutcome::ReusePainted)) {
            #[cfg(test)]
            {
                self.history.omitted =
                    v["messages_omitted"] == true && array(&v["messages"]).is_empty();
            }
            return;
        }
        let keep_in_flight = matches!(reuse, Some(lifecycle::ReuseOutcome::KeepInFlight));
        self.history.message_count = v["message_count"].as_u64();
        self.history.expected = v["message_count"].as_u64().unwrap_or(0) > 0 || !old.is_empty();
        // resume_stream and pending already reconstructed the prompt/stream rows; keep any
        // same-turn mid-turn rows after active_user (and preserve optimistic user media).
        self.history.prefix = merge::retain_live_rows(&self.chat, next, old);
        // Paint-first wake (`sdk/index.ts:415-418`): when history is expected and already painted
        // while the active profile gate is still unsatisfied, raise the syncing pill.
        let history_painted = !next.rows.is_empty();
        let tab = self.tabs.get(active);
        let target = tab.map_or_default(|t| t.profile.trim().to_owned());
        let profile_matches =
            self.phase == Phase::Online && self.profile().trim().eq_ignore_ascii_case(&target);
        if self.history.expected && history_painted && !target.is_empty() && !profile_matches {
            self.profile_switch.pending_sync = Some(target);
        }
        #[cfg(test)]
        {
            self.history.omitted =
                v["messages_omitted"] == true && array(&v["messages"]).is_empty();
        }
        if !keep_in_flight {
            self.history.eager = false;
            self.history.request(Kind::Tail);
        }
    }
    pub fn history_around(&mut self, view: u64, row_id: u64) {
        if let Some(i) = self.index_of(view) {
            self.with_tab(i, |c| {
                if c.phase != Phase::Online || c.chat.stored.is_empty() || c.opening() || c.retry {
                    return;
                }
                c.history.request(Kind::Around(row_id));
            });
        }
    }
    pub fn history_newer_click(&mut self, view: u64, binding: u64) {
        if let Some(i) = self.index_of(view) {
            self.with_tab(i, |c| {
                if c.phase != Phase::Online
                    || c.binding != binding
                    || c.opening()
                    || c.history.pending.is_some()
                    || c.retry
                    || !c.history.historical
                {
                    return;
                }
                if c.history.newer_available {
                    let offset = c.history.window_end_offset.saturating_sub(1);
                    let boundary_row_id = c.history.window_boundary_row_id;
                    c.history.request(Kind::Newer {
                        offset,
                        boundary_row_id,
                    });
                } else {
                    c.history.historical = false;
                    c.history.request(Kind::Tail);
                }
            });
        }
    }
    pub(in crate::core) fn retry_failed_tail(&mut self) {
        let (view, binding) = (self.view_id, self.binding);
        self.history_click(view, binding);
    }
    pub fn history_click(&mut self, view: u64, binding: u64) {
        if let Some(i) = self.index_of(view) {
            self.with_tab(i, |c| {
                let retry_opening_tail =
                    c.opening() && c.history.tail_failed() && !c.chat.stored.is_empty();
                if c.phase != Phase::Online
                    || c.binding != binding
                    || (c.opening() && !retry_opening_tail)
                    || c.history.pending.is_some()
                    || c.retry
                {
                    return;
                }
                if c.history.error == Some(http::LEGACY) && !c.opening() {
                    c.clear_surfaced_history_error();
                    c.history.legacy = true;
                    c.refresh_chat();
                    return;
                }
                if let Some(k) = c
                    .history
                    .failed
                    .take()
                    .or_else(|| c.history.cursor.clone().map(Kind::Older))
                {
                    c.clear_surfaced_history_error();
                    if retry_opening_tail && matches!(k, Kind::Tail) {
                        let sid = c.chat.stored.clone();
                        c.history.request_eager(&sid);
                    } else {
                        c.history.request(k);
                    }
                }
            });
        }
    }
    pub fn expand_history(&mut self, view: u64, row: &Arc<RowContent>) {
        if self.opening_tab(view) {
            return;
        }
        if let Some(i) = self.index_of(view) {
            if self.phase_for(&self.tabs[i]) != Phase::Online {
                return;
            }
            let t = &mut self.tabs[i];
            if t.history.pending.is_none()
                && !matches!(t.history.failed, Some(Kind::Tail))
                && !t.retry
                && let Some(id) = t
                    .chat
                    .rows
                    .iter()
                    .find(|r| r.preview.is_some() && Arc::ptr_eq(r.snapshot(), row))
                    .and_then(|r| r.durable)
            {
                t.history.request(Kind::Detail(id));
            }
        }
    }
    // Run at most two active reads, prioritizing the visible tab and aborting
    // retired jobs immediately so stale fetches neither occupy slots nor publish.
    pub fn poll_history(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        let wake = Arc::new(wake);
        self.poll_redirects(wake.clone());
        self.recover_timed_out_resumes();
        self.start_wanted_rereads();
        self.flush_deferred_bot_refreshes();
        self.poll_read_ahead();
        self.start_early_reads();
        let mut fallback_views = Vec::new();
        for job in std::mem::take(&mut self.reader.jobs) {
            if self.is_job_retired(job.view, job.binding, job.id, &job.sid, &job.profile) {
                continue;
            }
            let result = match job.rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    self.reader.jobs.push(job);
                    continue;
                }
                Err(_) => Err("History worker stopped"),
            };

            let Some(i) = self.index_of(job.view) else {
                continue;
            };
            let result = match result {
                Ok(page) if page.saved => {
                    self.show_saved(i, page, job.started_reaction_epoch);
                    self.reader.jobs.push(job);
                    continue;
                }
                heard => heard,
            };
            self.reader.ahead.last_read = result.is_ok().then(|| job.started.elapsed());
            let opening = self.opening_tab(job.view);
            let t = &mut self.tabs[i];
            t.history.running = None;
            let Some(kind) = t.history.pending.take() else {
                continue;
            };
            if matches!(kind, Kind::Probe) {
                t.finish_probe(&result);
                continue;
            }
            let was_eager = t.history.eager && matches!(kind, Kind::Tail);
            let early = was_eager && t.history.end_early();
            if early && result.is_err() {
                t.history.eager = false;
                t.history.pending = (!opening && !t.chat.id.is_empty()).then_some(kind);
                continue;
            }
            let overtaken = t.history.may_be_overtaken(&kind, &result);
            if let Ok(page) = &result
                && !page.unchanged
                && t.widen_tail(&kind, page, job.limit)
            {
                continue;
            }
            let mut painted = t.painted_reply();
            if let Ok(page) = &result
                && page.unchanged
                && (page.reply != painted || (page.reply.is_none() && !t.history.replace))
            {
                // The rows changed while this was on its way: read again, and parse.
                t.history.pending = Some(kind);
                continue;
            }
            let applied = result.and_then(|mut page| {
                if page.unchanged {
                    t.history.replace_all(false);
                    return Ok(Vec::new());
                }
                if matches!(kind, Kind::Tail) {
                    painted = page.reply;
                }
                let sends = std::mem::take(&mut page.sends);
                let reactions = t.apply_page(&kind, page)?;
                t.sends_landed(&sends);
                if matches!(kind, Kind::Tail | Kind::Older(_) | Kind::Detail(_)) {
                    t.note_painted(painted);
                }
                Ok(reactions)
            });
            match applied {
                Ok(reactions) => {
                    if t.history.whole && matches!(kind, Kind::Older(_)) {
                        t.history.request_older();
                    }
                    if matches!(kind, Kind::Tail) {
                        t.history.fresh.synced(job.sent_at);
                        t.clear_surfaced_history_error();
                        if was_eager && (opening || (early && t.chat.id.is_empty())) {
                            t.history.eager_applied = true;
                        }
                        if overtaken {
                            t.verify_overtaken_tail();
                        }
                    }
                    self.publish_reactions(i, reactions, job.started_reaction_epoch);
                }
                Err(e) => {
                    let gone = matches!(kind, Kind::Tail) && e == http::NOT_FOUND;
                    if gone && self.missing_says_at(i, super::gone_chat::Witness::History) {
                        continue;
                    }
                    let t = &mut self.tabs[i];
                    if matches!(kind, Kind::Tail) && matches!(e, http::NOT_FOUND | http::INVALID) {
                        if was_eager && opening {
                            t.history.eager_deferred_fallback = true;
                            t.history.eager = false;
                            continue;
                        }
                        if !t.history.legacy {
                            t.history.legacy = true;
                            fallback_views.push(t.view_id);
                            continue;
                        }
                    }
                    let msg = match e {
                        http::LEGACY | http::NOT_FOUND if !matches!(kind, Kind::Tail) => {
                            "History item unavailable"
                        }
                        http::NOT_FOUND => http::LEGACY,
                        _ => e,
                    };
                    t.set_history_error(msg, kind);
                }
            }
        }
        for view in fallback_views {
            if let Some(i) = self.index_of(view) {
                self.with_tab(i, |c| {
                    c.clear_surfaced_history_error();
                    c.refresh_chat();
                });
            }
        }
        self.maybe_preempt_for_selected(2);
        let first_page = self.reader.first_page();
        let saved = self.reader.saved_chats();
        for i in self.poll_tab_order() {
            if self.reader.jobs.len() >= 2 {
                break;
            }
            let (early, slot, profile, view_id, binding, sid, lookup) = {
                let t = &mut self.tabs[i];
                if t.history.wait_for_settlement {
                    if t.chat.busy {
                        continue;
                    }
                    // Also cover an idle session.info without a message.complete.
                    t.history_settled();
                } else if t.history.refresh_on_settle && !t.chat.busy && t.history.pending.is_none()
                {
                    t.history_settled();
                }
                if t.history.pending.is_none()
                    || t.history.running.is_some()
                    || (t.retry && !t.history.eager)
                {
                    continue;
                }
                (
                    t.history.may_read_early(),
                    t.slot,
                    t.profile.clone(),
                    t.view_id,
                    t.binding,
                    t.chat.stored.clone(),
                    t.lookup_id().to_owned(),
                )
            };
            let (phase, account, extras, one_use) = if let Some(other) = self.parked.get(&slot) {
                (
                    other.phase,
                    &other.connection,
                    &other.session_extras,
                    other.one_use,
                )
            } else {
                (
                    self.phase,
                    &self.connection,
                    &self.session_extras,
                    self.one_use,
                )
            };
            let Some(a) = account
                .as_ref()
                .filter(|c| {
                    (phase == Phase::Online || (early && phase == Phase::Connecting))
                        && c.profile == profile
                })
                .cloned()
            else {
                continue;
            };
            let mut a = a;
            a.profile = crate::remote_owner::wire_profile(&profile).to_owned();
            let allowed_sids = http::collect_allowed_sids(&sid, &lookup, extras);
            let t = &mut self.tabs[i];
            let Some(kind) = t.history.pending.clone() else {
                continue;
            };
            let painted = matches!(kind, Kind::Tail)
                .then(|| t.painted_reply())
                .flatten();
            let edge = if matches!(kind, Kind::Older(_)) {
                t.chat
                    .rows
                    .iter()
                    .filter(|r| r.durable.is_some_and(|id| t.history.edge.contains(&id)))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            let limit = t.page_limit(&kind, first_page);
            let target_saved = (!one_use).then(|| saved.clone()).flatten();
            let copy = t.saved_copy(&kind, limit <= first_page, target_saved, &a, &sid);
            self.reader.next += 1;
            let id = self.reader.next;
            let (tx, rx) = mpsc::sync_channel(2);
            let started_reaction_epoch = current_reaction_epoch();
            let Ok(_handle) = http::spawn_fetch(
                a.clone(),
                sid.clone(),
                allowed_sids,
                kind,
                painted::Base {
                    edge,
                    painted,
                    limit,
                    copy,
                    ..Default::default()
                },
                tx,
                wake.clone(),
            ) else {
                if let Some(failed) = t.history.pending.take() {
                    t.set_history_error("Could not start history reader", failed);
                }
                continue;
            };
            t.history.running = Some(id);
            self.reader.jobs.push(Job {
                view: view_id,
                binding,
                id,
                started_reaction_epoch,
                sent_at: self.next_id,
                started: std::time::Instant::now(),
                limit,
                profile,
                sid,
                rx,
                _handle,
            });
        }
    }
}
