//! Walk scheduler and tiered pagination for [`super::LibraryIndex`].
//!
//! Tier 0: incremental tail reads (`<= 500` new messages since last marker).
//! Tier 1: small chats (`<= 500` messages), newest first.
//! Tier 2: large chats (`> 500` messages) and large tails, fewest remaining messages first,
//! pipelining up to 4 overlapping pages per round trip with 1-row continuity checks.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinSet;
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{HttpProxyClient, MAX_PROXY_BODY_BYTES, ProxyRequest};

use super::fetch::{
    FetchErr, PAGE_LIMIT_DEFAULT, PageQuery, Throttle, fetch_messages_page,
    fetch_messages_page_standalone, resolve_row_client, send_json,
};
use super::store::{
    ChatEntry, IndexData, SessionRow, StoredItem, WalkCheckpoint, cap_items,
    extract_saved_chat_items, merge_items, now_ms,
};
use super::{LibraryIndex, lock, reply_running};
use crate::upstream::GatewayPortalUpstream;

const MAX_CONCURRENCY: usize = 2;
const LARGE_PREVIEW_THRESHOLD: u64 = 1_000;

fn effective_concurrency(throttle: &Throttle) -> usize {
    if reply_running() {
        1
    } else {
        throttle.window().min(MAX_CONCURRENCY)
    }
}

impl LibraryIndex {
    pub(super) async fn run_sync(
        self: Arc<Self>,
        up: GatewayPortalUpstream,
        client: HttpProxyClient,
        epoch: u64,
        limit: u64,
        min_messages: u64,
        dir: Option<PathBuf>,
    ) {
        let conn = client.connection().clone();
        let list_req = ProxyRequest {
            method: "GET".into(),
            path: "/api/profiles/sessions".into(),
            query: Some(format!(
                "limit={limit}&offset=0&min_messages={min_messages}&archived=exclude&order=recent&profile=all"
            )),
            ..Default::default()
        };
        let list_val = match send_json(&client, &list_req, MAX_PROXY_BODY_BYTES, &self, epoch).await
        {
            Ok(v) => v,
            Err((status, msg)) => {
                self.fail_sync(epoch, status, msg);
                return;
            }
        };
        if !self.is_live(epoch) {
            return;
        }
        let Some((mut jobs, had_any_items)) = self.reconcile_list(epoch, list_val) else {
            return;
        };
        if !self.should_continue(epoch) {
            self.pause_sync(epoch, &conn, dir.as_deref()).await;
            return;
        }

        // Reuse Wings' already-saved chat pages before issuing network requests.
        if !jobs.is_empty() {
            let mut remaining = Vec::with_capacity(jobs.len());
            for mut job in jobs.drain(..) {
                if let Some(seed) = extract_saved_chat_items(&conn, &job.row, dir.as_deref()) {
                    let key = job.row.key();
                    if seed.complete {
                        self.commit_chat(epoch, &key, |d| {
                            upsert_complete(
                                d,
                                &job.row,
                                seed.items,
                                seed.indexed_count,
                                seed.last_row_id,
                            );
                        });
                        continue;
                    }
                    if !seed.items.is_empty() && !job.has_items {
                        job.has_items = true;
                        self.commit_chat(epoch, &key, |d| {
                            upsert_provisional(d, &job.row, seed.items);
                        });
                    }
                }
                remaining.push(job);
            }
            jobs = remaining;
        }

        if jobs.is_empty() {
            self.finish_sync(epoch, &conn, dir.as_deref(), Vec::new(), false)
                .await;
            return;
        }

        jobs.sort_by_key(Job::sort_key);
        let all_large = jobs.iter().all(|j| j.tier == 2);
        let stale_total = jobs.len();
        let (small_jobs, large_jobs): (Vec<Job>, Vec<Job>) =
            jobs.into_iter().partition(|j| j.tier < 2);

        let throttle = Arc::new(Throttle::new(MAX_CONCURRENCY));
        let failures = Arc::new(Mutex::new(Vec::<(String, u16, String)>::new()));
        let succeeded = Arc::new(AtomicUsize::new(0));

        // If every stale chat is huge and the page has nothing to paint yet, fetch one newest page
        // of the most recent chat first so its latest items paint after 1 RTT.
        if !had_any_items
            && all_large
            && let Some(first) = large_jobs.iter().max_by_key(|j| j.row.last_active_ms)
            && first.row.message_count > LARGE_PREVIEW_THRESHOLD
            && !first.has_items
        {
            let row_client = resolve_row_client(&up, &client, &first.row);
            if let Ok(page) = fetch_messages_page(
                &row_client,
                &first.row,
                PageQuery {
                    offset: 0,
                    limit: PAGE_LIMIT_DEFAULT,
                    order: "latest",
                },
                &throttle,
                &self,
                epoch,
            )
            .await
                && !page.items.is_empty()
            {
                let key = first.row.key();
                self.commit_chat(epoch, &key, |d| {
                    upsert_provisional(d, &first.row, page.items)
                });
            }
        }

        // Phase 1: Tier 0 tail reads and Tier 1 small chats (concurrency <= 2, 1 while replying).
        let deferred_large = Arc::new(Mutex::new(large_jobs));
        let queue = Arc::new(AsyncMutex::new(VecDeque::from(small_jobs)));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let mut workers = JoinSet::new();
        for _ in 0..MAX_CONCURRENCY {
            let (idx, up_c, cli_c, q, def, thr, fail, ok_n, act, dir_c, conn_c) = (
                Arc::clone(&self),
                up.clone(),
                client.clone(),
                Arc::clone(&queue),
                Arc::clone(&deferred_large),
                Arc::clone(&throttle),
                Arc::clone(&failures),
                Arc::clone(&succeeded),
                Arc::clone(&active_workers),
                dir.clone(),
                conn.clone(),
            );
            workers.spawn(async move {
                while idx.should_continue(epoch) {
                    let job = {
                        let mut qg = q.lock().await;
                        if act.load(Ordering::Acquire) >= effective_concurrency(&thr) {
                            break;
                        }
                        let Some(job) = qg.pop_front() else {
                            break;
                        };
                        act.fetch_add(1, Ordering::AcqRel);
                        job
                    };
                    let row_client = resolve_row_client(&up_c, &cli_c, &job.row);
                    let outcome = idx.run_single_page_job(&row_client, job, &thr, epoch).await;
                    act.fetch_sub(1, Ordering::AcqRel);
                    match outcome {
                        SingleOutcome::Done => {
                            ok_n.fetch_add(1, Ordering::Relaxed);
                            idx.maybe_persist(epoch, &conn_c, dir_c.as_deref(), false);
                        }
                        SingleOutcome::NeedsFull(next) => lock(&def).push(*next),
                        SingleOutcome::Failed(id, code, msg) => lock(&fail).push((id, code, msg)),
                        SingleOutcome::Cancelled => break,
                    }
                }
            });
        }
        while workers.join_next().await.is_some() {}

        if !self.is_live(epoch) {
            return;
        }
        if !self.should_continue(epoch) {
            self.pause_sync(epoch, &conn, dir.as_deref()).await;
            return;
        }

        // Phase 2: Tier 2 large chats, pipelining up to 2 overlapping pages (1 while replying).
        let mut large = std::mem::take(&mut *lock(&deferred_large));
        large.sort_by_key(Job::sort_key);
        for job in large {
            if !self.is_live(epoch) {
                return;
            }
            if !self.should_continue(epoch) {
                self.pause_sync(epoch, &conn, dir.as_deref()).await;
                return;
            }
            let row_client = resolve_row_client(&up, &client, &job.row);
            match self
                .run_large_job(&row_client, &conn, dir.as_deref(), job, &throttle, epoch)
                .await
            {
                LargeOutcome::Done => {
                    succeeded.fetch_add(1, Ordering::Relaxed);
                    self.maybe_persist(epoch, &conn, dir.as_deref(), false);
                }
                LargeOutcome::Paused => {
                    self.pause_sync(epoch, &conn, dir.as_deref()).await;
                    return;
                }
                LargeOutcome::Failed(id, code, msg) => lock(&failures).push((id, code, msg)),
                LargeOutcome::Cancelled => return,
            }
        }

        let fail_list = std::mem::take(&mut *lock(&failures));
        let ok_count = succeeded.load(Ordering::Relaxed);
        let all_failed = stale_total > 0 && ok_count == 0 && !fail_list.is_empty();
        self.finish_sync(epoch, &conn, dir.as_deref(), fail_list, all_failed)
            .await;
    }

    fn reconcile_list(&self, epoch: u64, list_val: Value) -> Option<(Vec<Job>, bool)> {
        let now = now_ms();
        let rows: Vec<SessionRow> = list_val
            .get("sessions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| SessionRow::parse(r, now))
            .collect();
        let failed_profiles: HashSet<String> = list_val
            .get("errors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|e| e.get("profile").and_then(Value::as_str))
            .map(|p| if p.is_empty() { "default" } else { p }.to_owned())
            .collect();

        let mut g = lock(&self.inner);
        if g.epoch != epoch {
            return None;
        }
        g.data.prune_removed(now);
        let listed: HashSet<String> = rows.iter().map(SessionRow::key).collect();
        let mut changed = false;
        let doomed: Vec<(String, i64)> = g
            .data
            .chats
            .iter()
            .filter(|(k, c)| !listed.contains(*k) && !failed_profiles.contains(&c.profile))
            .map(|(k, c)| (k.clone(), c.updated_at))
            .collect();
        for (k, prev_u) in doomed {
            g.data.chats.remove(&k);
            g.data.removed.insert(k, now.max(prev_u + 1));
            changed = true;
        }
        let mut jobs = Vec::new();
        for row in &rows {
            let key = row.key();
            if let Some(held) = g.data.chats.get_mut(&key)
                && (held.title != row.title || held.last_active_ms != row.last_active_ms)
            {
                held.title.clone_from(&row.title);
                held.last_active_ms = row.last_active_ms;
                held.updated_at = now.max(held.updated_at + 1);
                changed = true;
            }
            let held = g.data.chats.get(&key);
            if held.and_then(|c| c.marker.as_deref()) != Some(row.marker.as_str()) {
                jobs.push(build_job(row.clone(), held));
            }
        }
        g.last_list = Some(list_val);
        if changed {
            g.dirty = true;
            g.revision = g.revision.wrapping_add(1);
            self.notify.notify_all();
        }
        let any = g.data.chats.values().any(|c| !c.items.is_empty());
        Some((jobs, any))
    }

    async fn run_single_page_job(
        &self,
        client: &HttpProxyClient,
        job: Job,
        throttle: &Throttle,
        epoch: u64,
    ) -> SingleOutcome {
        let key = job.row.key();
        if let Some((indexed_count, last_row_id, base_items)) = job.tail {
            let offset = indexed_count.saturating_sub(1);
            let page = match fetch_messages_page(
                client,
                &job.row,
                PageQuery {
                    offset,
                    limit: PAGE_LIMIT_DEFAULT,
                    order: "oldest",
                },
                throttle,
                self,
                epoch,
            )
            .await
            {
                Ok(p) => p,
                Err(FetchErr::NotFound) => {
                    self.mark_deleted(epoch, &key);
                    return SingleOutcome::Done;
                }
                Err(FetchErr::Cancelled) => return SingleOutcome::Cancelled,
                Err(FetchErr::Other(c, m)) => return SingleOutcome::Failed(job.row.id, c, m),
            };
            if !page.paginated || page.first_row_id != Some(last_row_id) {
                return SingleOutcome::NeedsFull(Box::new(Job::full(job.row, job.has_items, None)));
            }
            let merged = merge_items(&base_items, page.items);
            let next_offset = offset + page.count;
            let new_last = page.last_row_id.unwrap_or(last_row_id);
            if page.count < page.limit || page.count == 0 {
                self.commit_chat(epoch, &key, |d| {
                    upsert_complete(d, &job.row, merged, Some(next_offset), Some(new_last));
                });
                return SingleOutcome::Done;
            }
            let cp = WalkCheckpoint {
                source_marker: job.row.marker.clone(),
                next_offset,
                last_row_id: new_last,
                items: merged,
            };
            return SingleOutcome::NeedsFull(Box::new(Job::full(job.row, true, Some(cp))));
        }

        let page = match fetch_messages_page(
            client,
            &job.row,
            PageQuery {
                offset: 0,
                limit: PAGE_LIMIT_DEFAULT,
                order: "oldest",
            },
            throttle,
            self,
            epoch,
        )
        .await
        {
            Ok(p) => p,
            Err(FetchErr::NotFound) => {
                self.mark_deleted(epoch, &key);
                return SingleOutcome::Done;
            }
            Err(FetchErr::Cancelled) => return SingleOutcome::Cancelled,
            Err(FetchErr::Other(c, m)) => return SingleOutcome::Failed(job.row.id, c, m),
        };
        if !page.paginated || page.count == 0 || page.count < page.limit {
            let ic = page.paginated.then_some(page.count);
            self.commit_chat(epoch, &key, |d| {
                upsert_complete(d, &job.row, page.items, ic, page.last_row_id);
            });
            return SingleOutcome::Done;
        }
        let cp = page.last_row_id.map(|r| WalkCheckpoint {
            source_marker: job.row.marker.clone(),
            next_offset: page.count,
            last_row_id: r,
            items: page.items,
        });
        SingleOutcome::NeedsFull(Box::new(Job::full(job.row, true, cp)))
    }

    async fn run_large_job(
        self: &Arc<Self>,
        client: &HttpProxyClient,
        conn: &Connection,
        dir: Option<&Path>,
        job: Job,
        throttle: &Arc<Throttle>,
        epoch: u64,
    ) -> LargeOutcome {
        let key = job.row.key();
        let mut checkpoint = job.checkpoint;
        let mut restarted = false;

        'walk: loop {
            let (mut cursor, mut last_id, mut items) = match checkpoint.take() {
                Some(cp) if cp.next_offset > 0 => (cp.next_offset, Some(cp.last_row_id), cp.items),
                _ => (0, None, Vec::new()),
            };
            let first_offset = if cursor > 0 && last_id.is_some() {
                cursor - 1
            } else {
                0
            };
            let probe = match fetch_messages_page(
                client,
                &job.row,
                PageQuery {
                    offset: first_offset,
                    limit: PAGE_LIMIT_DEFAULT,
                    order: "oldest",
                },
                throttle,
                self,
                epoch,
            )
            .await
            {
                Ok(p) => p,
                Err(FetchErr::NotFound) => {
                    self.mark_deleted(epoch, &key);
                    return LargeOutcome::Done;
                }
                Err(FetchErr::Cancelled) => return LargeOutcome::Cancelled,
                Err(FetchErr::Other(c, m)) => return LargeOutcome::Failed(job.row.id, c, m),
            };
            if first_offset > 0 && (!probe.paginated || probe.first_row_id != last_id) {
                if restarted {
                    return LargeOutcome::Failed(
                        job.row.id,
                        409,
                        "transcript changed during scan".into(),
                    );
                }
                restarted = true;
                checkpoint = None;
                continue 'walk;
            }
            items = merge_items(&items, probe.items);
            cursor = first_offset + probe.count;
            last_id = probe.last_row_id.or(last_id);
            if !probe.paginated || probe.count == 0 || probe.count < probe.limit {
                let ic = probe.paginated.then_some(cursor);
                self.commit_chat(epoch, &key, |d| {
                    upsert_complete(d, &job.row, items, ic, last_id);
                });
                return LargeOutcome::Done;
            }
            let page_limit = probe.limit.max(1);
            let stride = if last_id.is_some() && page_limit > 1 {
                page_limit - 1
            } else {
                page_limit
            };
            self.save_checkpoint(epoch, &key, &job.row, cursor, last_id, &items);
            self.maybe_persist(epoch, conn, dir, false);

            let mut use_pipeline = !restarted && last_id.is_some() && page_limit > 1;
            loop {
                if !self.is_live(epoch) {
                    return LargeOutcome::Cancelled;
                }
                if !self.should_continue(epoch) {
                    return LargeOutcome::Paused;
                }
                let window = if use_pipeline {
                    effective_concurrency(throttle)
                } else {
                    1
                };
                let remaining = job.row.message_count.saturating_sub(cursor);
                // When compacted lineage exceeds `message_count`, keep pipelining up to `window`
                // (at most 1 extra empty EOF request when `window == 2`).
                let batch = if remaining == 0 {
                    window
                } else {
                    (remaining.div_ceil(stride) as usize).clamp(1, window)
                };
                let mut set = JoinSet::new();
                for k in 0..batch {
                    let off = if last_id.is_some() && page_limit > 1 {
                        cursor - 1 + (k as u64) * stride
                    } else {
                        cursor + (k as u64) * page_limit
                    };
                    let (cli, row, thr) = (client.clone(), job.row.clone(), Arc::clone(throttle));
                    set.spawn(async move {
                        let res =
                            fetch_messages_page_standalone(&cli, &row, off, page_limit, &thr).await;
                        (k, off, res)
                    });
                }
                let mut results = HashMap::with_capacity(batch);
                while let Some(joined) = set.join_next().await {
                    if let Ok((k, off, res)) = joined {
                        results.insert(k, (off, res));
                    }
                }
                if !self.is_live(epoch) {
                    return LargeOutcome::Cancelled;
                }
                for k in 0..batch {
                    let Some((off, res)) = results.remove(&k) else {
                        return LargeOutcome::Failed(job.row.id, 500, "worker cancelled".into());
                    };
                    let page = match res {
                        Ok(p) => p,
                        Err(FetchErr::NotFound) => {
                            self.mark_deleted(epoch, &key);
                            return LargeOutcome::Done;
                        }
                        Err(FetchErr::Cancelled) => return LargeOutcome::Cancelled,
                        Err(FetchErr::Other(c, m)) => {
                            self.save_checkpoint(epoch, &key, &job.row, cursor, last_id, &items);
                            self.maybe_persist(epoch, conn, dir, true);
                            return LargeOutcome::Failed(job.row.id, c, m);
                        }
                    };
                    if let Some(expected) = last_id
                        && page_limit > 1
                        && (!page.paginated || page.first_row_id != Some(expected))
                    {
                        if !restarted {
                            restarted = true;
                            checkpoint = None;
                            continue 'walk;
                        }
                        use_pipeline = false;
                        break;
                    }
                    items = merge_items(&items, page.items);
                    cursor = off + page.count;
                    last_id = page.last_row_id.or(last_id);
                    if !page.paginated || page.count == 0 || page.count < page.limit {
                        let ic = page.paginated.then_some(cursor);
                        self.commit_chat(epoch, &key, |d| {
                            upsert_complete(d, &job.row, items, ic, last_id);
                        });
                        return LargeOutcome::Done;
                    }
                }
                self.save_checkpoint(epoch, &key, &job.row, cursor, last_id, &items);
                self.maybe_persist(epoch, conn, dir, false);
            }
        }
    }
}

struct Job {
    row: SessionRow,
    tier: u8,
    has_items: bool,
    remaining: u64,
    tail: Option<(u64, i64, Vec<StoredItem>)>,
    checkpoint: Option<WalkCheckpoint>,
}

impl Job {
    fn full(row: SessionRow, has_items: bool, checkpoint: Option<WalkCheckpoint>) -> Self {
        let done = checkpoint.as_ref().map_or(0, |c| c.next_offset);
        Self {
            remaining: row.message_count.saturating_sub(done),
            tier: 2,
            has_items,
            tail: None,
            checkpoint,
            row,
        }
    }

    fn tail_large(row: SessionRow, delta: u64, checkpoint: WalkCheckpoint) -> Self {
        Self {
            remaining: delta.max(1),
            tier: 2,
            has_items: true,
            tail: None,
            checkpoint: Some(checkpoint),
            row,
        }
    }

    fn sort_key(&self) -> (u8, u64, i64) {
        if self.tier < 2 {
            (self.tier, 0, -self.row.last_active_ms)
        } else {
            (self.tier, self.remaining, -self.row.last_active_ms)
        }
    }
}

fn marker_msg_count(marker: &str) -> Option<u64> {
    marker.rsplit_once(':')?.1.parse::<u64>().ok()
}

fn build_job(row: SessionRow, held: Option<&ChatEntry>) -> Job {
    let has_items = held.is_some_and(|c| !c.items.is_empty());
    if let Some(c) = held
        && let Some(marker) = c.marker.as_deref()
        && let (Some(ic), Some(lr)) = (c.indexed_count, c.last_row_id)
        && ic >= 1
    {
        // Compare against the previous marker's `message_count` rather than `indexed_count`
        // because `indexed_count` includes compacted display-lineage rows (`include_compacted=true`).
        let prev_mc = marker_msg_count(marker).unwrap_or(ic);
        if row.message_count >= prev_mc {
            let delta = row.message_count - prev_mc;
            if delta <= PAGE_LIMIT_DEFAULT {
                return Job {
                    remaining: delta + 1,
                    tier: 0,
                    has_items,
                    tail: Some((ic, lr, c.items.clone())),
                    checkpoint: None,
                    row,
                };
            }
            let cp = WalkCheckpoint {
                source_marker: row.marker.clone(),
                next_offset: ic,
                last_row_id: lr,
                items: c.items.clone(),
            };
            return Job::tail_large(row, delta, cp);
        }
    }
    if row.message_count <= PAGE_LIMIT_DEFAULT {
        return Job {
            remaining: row.message_count,
            tier: 1,
            has_items,
            tail: None,
            checkpoint: None,
            row,
        };
    }
    let cp = held.and_then(|c| c.checkpoint.clone());
    Job::full(row, has_items, cp)
}

enum SingleOutcome {
    Done,
    NeedsFull(Box<Job>),
    Failed(String, u16, String),
    Cancelled,
}

enum LargeOutcome {
    Done,
    Paused,
    Failed(String, u16, String),
    Cancelled,
}

fn upsert_complete(
    data: &mut IndexData,
    row: &SessionRow,
    items: Vec<StoredItem>,
    indexed_count: Option<u64>,
    last_row_id: Option<i64>,
) {
    let key = row.key();
    data.removed.remove(&key);
    data.chats.insert(
        key,
        ChatEntry {
            session_id: row.id.clone(),
            profile: row.profile.clone(),
            row_connection_id: row.row_connection_id.clone(),
            title: row.title.clone(),
            last_active_ms: row.last_active_ms,
            marker: Some(row.marker.clone()),
            indexed_count,
            last_row_id,
            updated_at: 0,
            items: cap_items(items),
            checkpoint: None,
        },
    );
}

fn upsert_provisional(data: &mut IndexData, row: &SessionRow, items: Vec<StoredItem>) {
    let key = row.key();
    if data.chats.get(&key).is_some_and(|c| c.marker.is_some()) {
        return;
    }
    data.chats.insert(
        key,
        ChatEntry {
            session_id: row.id.clone(),
            profile: row.profile.clone(),
            row_connection_id: row.row_connection_id.clone(),
            title: row.title.clone(),
            last_active_ms: row.last_active_ms,
            marker: None,
            indexed_count: None,
            last_row_id: None,
            updated_at: 0,
            items: cap_items(items),
            checkpoint: None,
        },
    );
}
