//! Async per-agent search fetch, adaptive short-query debounce, refinement carry-over, and
//! stable-order slot assembly for [`super`].

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use serde_json::Value;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest};
use wings_sidebar::model::ChatRowModel;

use super::{
    Answer, KEEP_ANSWERS, MAX_PARALLEL, Place, SEARCH_DEBOUNCE, now_epoch_s, palette_query,
    row_from_hit, show_with_pending,
};
use crate::live_client::sync::{ConnKey, removed};
use crate::live_rest::percent_encode;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

/// Debounce after a single-character query so brief hesitations do not launch wide FTS scans,
/// while pausing on a one-character query still runs and returns full results.
pub(crate) const SHORT_DEBOUNCE_1: Duration = Duration::from_millis(800);
/// Debounce after a two-character query.
pub(crate) const SHORT_DEBOUNCE_2: Duration = Duration::from_millis(500);
/// Debounce when a multi-word query ends in a one-character token (e.g. `"agent m"` while typing
/// `"agent mark"`).
pub(crate) const SHORT_TAIL_DEBOUNCE: Duration = Duration::from_millis(400);
/// Maximum number of `(query, profile)` replies kept in memory across search boxes.
const MAX_PROFILE_ANSWERS: usize = 128;

pub(crate) type HitRows = Vec<(ChatRowModel, String)>;

/// Returns the pause before hitting the server for `query`.
/// Queries of 3+ characters without a dangling single-character token use [`SEARCH_DEBOUNCE`].
pub(crate) fn debounce_for(query: &str) -> Duration {
    let trimmed = query.trim();
    match trimmed.chars().count() {
        0 => Duration::ZERO,
        1 => SHORT_DEBOUNCE_1,
        2 => SHORT_DEBOUNCE_2,
        _ if trimmed
            .split_whitespace()
            .last()
            .is_some_and(|tok| tok.chars().count() == 1) =>
        {
            SHORT_TAIL_DEBOUNCE
        }
        _ => SEARCH_DEBOUNCE,
    }
}

/// Returns `true` when `next` narrows/extends `prev` (case-insensitively, collapsing repeated
/// whitespace), so still-matching rows from `prev` can stay visible while `next` is in flight.
pub(crate) fn is_refinement(prev: &str, next: &str) -> bool {
    let norm = |s: &str| {
        s.to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (p, n) = (norm(prev), norm(next));
    !p.is_empty() && n.len() >= p.len() && n.contains(&p)
}

/// Returns `true` when `row` matches `query` or every whitespace-separated token in `query`
/// matches `row` metadata or its search snippet.
pub(crate) fn row_matches_query(row: &ChatRowModel, snippet: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return false;
    }
    if row.matches_query(trimmed) {
        return true;
    }
    let folded_query = trimmed.to_lowercase();
    let title = row.title.to_lowercase();
    let id = row.id.to_lowercase();
    let root = row.lineage_root_id.as_deref().unwrap_or("").to_lowercase();
    let preview = row.preview.as_deref().unwrap_or("").to_lowercase();
    let cwd = row.cwd.as_deref().unwrap_or("").to_lowercase();
    let branch = row.git_branch.as_deref().unwrap_or("").to_lowercase();
    let profile = row.profile.as_deref().unwrap_or("default").to_lowercase();
    let snip = snippet.to_lowercase();
    folded_query.split_whitespace().all(|tok| {
        title.contains(tok)
            || id.contains(tok)
            || root.contains(tok)
            || preview.contains(tok)
            || cwd.contains(tok)
            || branch.contains(tok)
            || profile.contains(tok)
            || snip.contains(tok)
    })
}

/// Bounded TTL cache of individual `(query, profile)` search replies so partial progress from an
/// interrupted or concurrent search is reused immediately.
#[derive(Default)]
pub(crate) struct ProfileCache {
    entries: VecDeque<((String, String), Instant, HitRows)>,
}

impl ProfileCache {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn prune(&mut self) {
        self.entries
            .retain(|(_, at, _)| at.elapsed() < KEEP_ANSWERS);
    }

    pub(crate) fn get(&mut self, query: &str, profile: &str) -> Option<HitRows> {
        self.prune();
        let prof = norm_profile(profile);
        self.entries
            .iter()
            .find(|((q, p), ..)| q == query && p == prof)
            .map(|(_, _, rows)| rows.clone())
    }

    pub(crate) fn insert(&mut self, query: String, profile: &str, rows: &HitRows) {
        self.prune();
        let key = (query, norm_profile(profile).to_owned());
        self.entries.retain(|(k, ..)| *k != key);
        if self.entries.len() == MAX_PROFILE_ANSWERS {
            self.entries.pop_front();
        }
        self.entries.push_back((key, Instant::now(), rows.clone()));
    }
}

/// Per-agent slot state for a single in-flight search, indexed in `visible_agents()` order.
pub(crate) enum ProfileSlot {
    /// Waiting on the server; `carried` holds still-matching provisional rows from the prior query.
    Pending(HitRows),
    /// Authoritative rows from cache or server for this agent.
    Ready(HitRows),
    /// This agent's request failed.
    Failed,
}

impl ProfileSlot {
    fn rows(&self) -> &[(ChatRowModel, String)] {
        match self {
            Self::Pending(r) | Self::Ready(r) => r,
            Self::Failed => &[],
        }
    }
}

/// Returns pending `(slot, profile)` entries with `active_profile` dispatched first while keeping
/// the rest in original `profiles` order.
pub(crate) fn dispatch_order(
    profiles: &[String],
    slots: &[ProfileSlot],
    active_profile: &str,
) -> Vec<(usize, String)> {
    let mut order: Vec<(usize, String)> = profiles
        .iter()
        .enumerate()
        .filter(|(i, _)| matches!(slots[*i], ProfileSlot::Pending(_)))
        .map(|(i, p)| (i, p.clone()))
        .collect();
    let active = norm_profile(active_profile);
    if let Some(pos) = order.iter().position(|(_, p)| norm_profile(p) == active)
        && pos > 0
    {
        let item = order.remove(pos);
        order.insert(0, item);
    }
    order
}

/// Assembles displayed rows in strict `0..slots.len()` order, preserving each agent's ranked
/// order and deduplicating by `(profile, id)` regardless of reply arrival order.
pub(crate) fn assemble(slots: &[ProfileSlot], done: bool) -> Answer {
    let failed =
        done && !slots.is_empty() && slots.iter().all(|s| matches!(s, ProfileSlot::Failed));
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for slot in slots {
        for found in slot.rows() {
            if seen.insert((found.0.profile.clone(), found.0.id.clone())) {
                rows.push(found.clone());
            }
        }
    }
    Answer { rows, failed }
}

/// Queries one agent asynchronously via [`HttpProxyClient::forward_async`].
/// Dropping the returned future aborts the underlying HTTP task on `wings-http-proxy` immediately.
pub(crate) async fn fetch_profile(
    http: &HttpProxyClient,
    query: &str,
    profile: &str,
    connection: &str,
) -> Result<HitRows, ()> {
    let req = ProxyRequest {
        method: "GET".into(),
        path: "/api/sessions/search".into(),
        query: Some(format!(
            "q={}&profile={}",
            percent_encode(query),
            percent_encode(profile)
        )),
        ..Default::default()
    };
    let resp = http.forward_async(&req).await.map_err(|_| ())?;
    if !(200..=299).contains(&resp.status) {
        return Err(());
    }
    let value: Value = serde_json::from_slice(&resp.body).map_err(|_| ())?;
    let now = now_epoch_s();
    let rows = value["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|hit| row_from_hit(hit, profile, connection, now))
        .collect();
    Ok(rows)
}

pub(crate) fn build_slots(
    cache: &mut ProfileCache,
    profiles: &[String],
    query: &str,
    prev: (String, HitRows),
) -> Vec<ProfileSlot> {
    let carried: HitRows = if is_refinement(&prev.0, query) {
        prev.1
            .into_iter()
            .filter(|(row, snip)| row_matches_query(row, snip, query))
            .collect()
    } else {
        Vec::new()
    };
    profiles
        .iter()
        .map(|profile| {
            if let Some(rows) = cache.get(query, profile) {
                ProfileSlot::Ready(rows)
            } else {
                let target = norm_profile(profile);
                let kept = carried
                    .iter()
                    .filter(|(r, _)| {
                        r.profile
                            .as_deref()
                            .is_some_and(|p| norm_profile(p) == target)
                    })
                    .cloned()
                    .collect();
                ProfileSlot::Pending(kept)
            }
        })
        .collect()
}

pub(crate) struct SearchJob {
    pub(crate) place: Place,
    pub(crate) query: String,
    pub(crate) profiles: Vec<String>,
    pub(crate) pending_order: Vec<(usize, String)>,
    pub(crate) slots: Vec<ProfileSlot>,
    pub(crate) http: HttpProxyClient,
    pub(crate) key: ConnKey,
    pub(crate) connection: String,
    pub(crate) generation: u64,
    pub(crate) cancel: Arc<AtomicBool>,
}

fn is_active_search(
    ws: &WingsWorkspace,
    place: Place,
    generation: u64,
    cancel: &AtomicBool,
    query: &str,
) -> bool {
    let current_query = match place {
        Place::Sidebar => ws.workspace.sidebar.search_query.trim(),
        Place::Palette => palette_query(ws),
    };
    !cancel.load(Ordering::Relaxed)
        && generation == ws.live.connection_generation
        && ws.live.chat_searches.current(ws)
        && current_query == query
}

fn notify_place(ws: &WingsWorkspace, place: Place, cx: &mut Context<WingsWorkspace>) {
    match place {
        Place::Sidebar => crate::workspace::cached_panes::notify_sidebar_change(ws, cx),
        Place::Palette => cx.notify(),
    }
}

pub(crate) fn spawn_search(job: SearchJob, cx: &mut Context<WingsWorkspace>) -> Task<()> {
    let SearchJob {
        place,
        query,
        profiles,
        pending_order,
        mut slots,
        http,
        key,
        connection,
        generation,
        cancel,
    } = job;
    let delay = debounce_for(&query);
    cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(delay).await;
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let sent = cx.update(|cx| removed::mark(cx));
        let mut remaining = pending_order.len();
        let (work_tx, work_rx) = async_channel::bounded(remaining);
        for item in pending_order {
            let _ = work_tx.try_send(item);
        }
        work_tx.close();
        let (res_tx, res_rx) = async_channel::bounded(remaining);
        // Dropping this task on cancellation drops every worker task, aborting in-flight HTTP
        // requests on `wings-http-proxy` so an abandoned search cannot delay the next one.
        let _workers: Vec<Task<()>> = (0..remaining.min(MAX_PARALLEL))
            .map(|_| {
                let (work_rx, res_tx, http) = (work_rx.clone(), res_tx.clone(), http.clone());
                let (query, connection, cancel) =
                    (query.clone(), connection.clone(), Arc::clone(&cancel));
                cx.background_executor().spawn(async move {
                    while !cancel.load(Ordering::Relaxed) {
                        let Ok((slot, profile)) = work_rx.recv().await else {
                            break;
                        };
                        let res = fetch_profile(&http, &query, &profile, &connection).await;
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let _ = res_tx.send((slot, profile, res)).await;
                    }
                })
            })
            .collect();
        drop(res_tx);

        let mut any_removed = false;
        while let Ok((slot, profile, res)) = res_rx.recv().await {
            remaining = remaining.saturating_sub(1);
            let keep_going = weak
                .update(cx, |ws, cx| {
                    if !is_active_search(ws, place, generation, &cancel, &query) {
                        return false;
                    }
                    match res {
                        Ok(mut rows) => {
                            let orig = rows.len();
                            removed::retain_present(&mut rows, &key, sent, cx, |(r, _)| {
                                (r.profile.clone().unwrap_or_default(), r.id.clone())
                            });
                            // An answer older than a removal is not cached: Undo may restore it.
                            if rows.len() == orig {
                                ws.live.chat_searches.profile_answers.insert(
                                    query.clone(),
                                    &profile,
                                    &rows,
                                );
                            } else {
                                any_removed = true;
                            }
                            slots[slot] = ProfileSlot::Ready(rows);
                        }
                        Err(()) => slots[slot] = ProfileSlot::Failed,
                    }
                    let done = remaining == 0;
                    let answer = assemble(&slots, done);
                    if done && !any_removed && !answer.failed {
                        ws.live
                            .chat_searches
                            .remember_for(query.clone(), &profiles, &answer);
                    }
                    show_with_pending(ws, place, &query, answer, !done, cx);
                    notify_place(ws, place, cx);
                    true
                })
                .unwrap_or(false);
            if !keep_going {
                return;
            }
        }
        if remaining > 0 && !cancel.load(Ordering::Relaxed) {
            let _ = weak.update(cx, |ws, cx| {
                if !is_active_search(ws, place, generation, &cancel, &query) {
                    return;
                }
                for slot in &mut slots {
                    if matches!(slot, ProfileSlot::Pending(_)) {
                        *slot = ProfileSlot::Failed;
                    }
                }
                let answer = assemble(&slots, true);
                show_with_pending(ws, place, &query, answer, false, cx);
                notify_place(ws, place, cx);
            });
        }
    })
}
