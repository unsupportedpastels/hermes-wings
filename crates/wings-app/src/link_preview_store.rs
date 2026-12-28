//! Pure, deterministic cache and bounded scheduler for GitHub PR and Linear issue previews.
//!
//! Enforces owner isolation (`connection_id`, `gateway_url`, `auth_digest`, `profile`),
//! Hermes Desktop `e4ff9836cc7c` TTLs (5m active, 30m settled, 2m error), global concurrency
//! cap (`4`), reading-order dispatch, fast-scroll queue drop + settle delay, single-probe
//! unsupported-gateway latching, and stale revalidation only when a link becomes visible
//! again or is hovered (never on a timer).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use wings_protocol::api::Connection;
use wings_protocol::http_proxy::connection_identity_digest;
use wings_protocol::link_previews::{
    GitHubPrPreview, LinearIssuePreview, MAX_CONCURRENT, TTL_ACTIVE, TTL_ERROR, TTL_SETTLED,
};
use wings_transcript::{LinkKey, LinkKind, VisibleLink};

pub(crate) const SCROLL_SETTLE_DELAY: Duration = Duration::from_millis(120);
const MAX_CACHE_ENTRIES: usize = 512;
const MAX_WAITING_ENTRIES: usize = 128;
const MAX_GATEWAYS: usize = 64;

static CLIENT_CLEAR_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Records that the process-wide HTTP link-preview cache was cleared (e.g. background OAuth logout).
pub(crate) fn note_client_cleared() {
    CLIENT_CLEAR_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// Returns the current clear epoch of the process-wide HTTP link-preview cache.
pub(crate) fn client_clear_epoch() -> u64 {
    CLIENT_CLEAR_EPOCH.load(Ordering::Relaxed)
}

/// Identifies one authenticated gateway endpoint (shared across profiles on the same account).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GatewayKey {
    pub(crate) gateway_url: String,
    pub(crate) auth_digest: [u8; 32],
}

/// Identifies the full owner scope for cached link previews and in-flight deduplication.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PreviewOwner {
    pub(crate) connection_id: String,
    pub(crate) gateway: GatewayKey,
    pub(crate) profile: String,
}

impl PreviewOwner {
    pub(crate) fn from_connection(connection_id: &str, conn: &Connection) -> Self {
        let gateway_url = normalize_gateway_key_url(&conn.url);
        let auth_digest = connection_identity_digest(conn);
        let profile = normalize_profile(&conn.profile);
        let conn_id = match connection_id.trim() {
            "" => "local".to_owned(),
            other => other.to_owned(),
        };
        Self {
            connection_id: conn_id,
            gateway: GatewayKey {
                gateway_url,
                auth_digest,
            },
            profile,
        }
    }
}

pub(crate) fn normalize_profile(raw: &str) -> String {
    match raw.trim() {
        "" => "default".to_owned(),
        other => other.to_owned(),
    }
}

fn normalize_gateway_key_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    if let Some((scheme, rest)) = without_query.split_once("://") {
        let (auth, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let host_port = auth.rsplit('@').next().unwrap_or(auth);
        let clean_path = path.trim_end_matches('/');
        return format!(
            "{}://{}{clean_path}",
            scheme.to_ascii_lowercase(),
            host_port.to_ascii_lowercase()
        );
    }
    without_query.trim_end_matches('/').to_owned()
}

/// Unique key for one link preview belonging to one [`PreviewOwner`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RequestKey {
    pub(crate) owner: PreviewOwner,
    pub(crate) link: LinkKey,
}

/// Raw (unformatted-timestamp) preview payload stored in the shared cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewData {
    GitHubPr(GitHubPrPreview),
    LinearIssue(LinearIssuePreview),
}

impl PreviewData {
    pub(crate) fn is_settled(&self) -> bool {
        match self {
            Self::GitHubPr(p) => p.state.is_settled(),
            Self::LinearIssue(i) => i.state_type.is_settled(),
        }
    }
}

/// One cached preview outcome (retaining last good payload across expiry and transient errors).
#[derive(Clone, Debug)]
pub(crate) struct CachedEntry {
    pub(crate) data: Option<PreviewData>,
    pub(crate) expires_at: Instant,
    pub(crate) retryable_error: bool,
    seq: u64,
}

impl CachedEntry {
    pub(crate) fn is_fresh(&self, now: Instant) -> bool {
        now < self.expires_at
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndpointSupport {
    Unknown,
    Supported,
    Unsupported,
}

/// Result of a single network preview fetch handed back to [`LinkPreviewStore::complete`].
#[derive(Clone, Debug)]
pub(crate) enum FetchOutcome {
    Ready(Box<PreviewData>),
    RetryableError,
    DefinitiveError { confirms_route: bool },
    Unsupported,
    Cancelled,
}

/// One request ready to spawn onto the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Dispatch {
    pub(crate) epoch: u64,
    pub(crate) key: RequestKey,
    pub(crate) url: String,
    pub(crate) bypass_client_cache: bool,
}

/// Output of [`LinkPreviewStore::update_window`] or [`LinkPreviewStore::flush_settled`].
#[derive(Clone, Debug, Default)]
pub(crate) struct SyncPlan {
    pub(crate) dispatch: Vec<Dispatch>,
    pub(crate) next_settle_at: Option<Instant>,
}

/// Output of [`LinkPreviewStore::complete`].
#[derive(Clone, Debug)]
pub(crate) struct CompleteResult {
    pub(crate) accepted: bool,
    pub(crate) visual_changed: bool,
    pub(crate) next: Vec<Dispatch>,
}

#[derive(Clone, Debug)]
struct QueuedItem {
    key: RequestKey,
    url: String,
    bypass_client_cache: bool,
    priority: bool,
}

#[derive(Clone, Debug)]
struct WindowWant {
    owner: PreviewOwner,
    surface_id: String,
    links: Vec<VisibleLink>,
    seen_keys: HashSet<RequestKey>,
    stale_pending: HashSet<RequestKey>,
    settle_until: Option<Instant>,
}

/// Pure, clock-injected scheduler and cache shared across all workspace windows.
#[derive(Default)]
pub(crate) struct LinkPreviewStore {
    epoch: u64,
    next_seq: u64,
    entries: HashMap<RequestKey, CachedEntry>,
    support: HashMap<(GatewayKey, LinkKind), EndpointSupport>,
    in_flight: HashMap<RequestKey, (GatewayKey, LinkKind)>,
    waiting: VecDeque<QueuedItem>,
    windows: HashMap<u64, WindowWant>,
    hover_priority: HashMap<RequestKey, String>,
    #[cfg(test)]
    peak_in_flight: usize,
}

impl LinkPreviewStore {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn clear_all(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.entries.clear();
        self.support.clear();
        self.in_flight.clear();
        self.waiting.clear();
        self.windows.clear();
        self.hover_priority.clear();
    }

    pub(crate) fn get(&self, key: &RequestKey) -> Option<&CachedEntry> {
        self.entries.get(key)
    }

    pub(crate) fn entries_for_owner<'a>(
        &'a self,
        owner: &'a PreviewOwner,
    ) -> impl Iterator<Item = (&'a LinkKey, &'a PreviewData)> {
        self.entries.iter().filter_map(move |(k, e)| {
            (k.owner == *owner)
                .then(|| e.data.as_ref().map(|d| (&k.link, d)))
                .flatten()
        })
    }

    #[cfg(test)]
    pub(crate) fn is_in_flight(&self, key: &RequestKey) -> bool {
        self.in_flight.contains_key(key)
    }

    pub(crate) fn support_for(&self, gateway: &GatewayKey, kind: LinkKind) -> EndpointSupport {
        self.support
            .get(&(gateway.clone(), kind))
            .copied()
            .unwrap_or(EndpointSupport::Unknown)
    }

    /// Removes a window's desired links (e.g. when switching to an offline or unsupported view).
    pub(crate) fn clear_window(&mut self, win_id: u64) {
        if self.windows.remove(&win_id).is_some() {
            self.rebuild_waiting(Instant::now());
        }
    }

    /// Drops pending wants for `owner` when its connection is offline or resting.
    pub(crate) fn clear_owner_wants(&mut self, owner: &PreviewOwner) {
        self.windows.retain(|_, w| w.owner != *owner);
        self.hover_priority.retain(|k, _| k.owner != *owner);
        self.waiting.retain(|q| q.key.owner != *owner);
    }

    /// Updates the near-viewport links for `win_id` and returns any requests ready to start.
    pub(crate) fn update_window(
        &mut self,
        win_id: u64,
        owner: PreviewOwner,
        surface_id: String,
        links: Vec<VisibleLink>,
        scroll_moved: bool,
        now: Instant,
    ) -> SyncPlan {
        let new_keys: HashSet<RequestKey> = links
            .iter()
            .map(|l| RequestKey {
                owner: owner.clone(),
                link: l.key(),
            })
            .collect();
        let prev = self.windows.get(&win_id);
        let context_changed = prev
            .map(|p| p.owner != owner || p.surface_id != surface_id)
            .unwrap_or(true);
        let mut stale_pending: HashSet<RequestKey> = if context_changed {
            HashSet::new()
        } else {
            prev.map(|p| {
                p.stale_pending
                    .iter()
                    .filter(|k| new_keys.contains(*k))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
        };
        for l in &links {
            let rk = RequestKey {
                owner: owner.clone(),
                link: l.key(),
            };
            let newly_visible = context_changed || prev.is_none_or(|p| !p.seen_keys.contains(&rk));
            if newly_visible
                && let Some(entry) = self.entries.get(&rk)
                && !entry.is_fresh(now)
            {
                stale_pending.insert(rk);
            }
        }
        let settle_until = if scroll_moved && !context_changed {
            Some(now + SCROLL_SETTLE_DELAY)
        } else {
            None
        };
        self.windows.insert(
            win_id,
            WindowWant {
                owner,
                surface_id,
                links,
                seen_keys: new_keys,
                stale_pending,
                settle_until,
            },
        );
        self.rebuild_waiting(now);
        let dispatch = self.drain_ready(now);
        SyncPlan {
            dispatch,
            next_settle_at: self.earliest_settle(now),
        }
    }

    /// Re-evaluates settled scroll windows and starts any queued requests whose settle expired.
    pub(crate) fn flush_settled(&mut self, now: Instant) -> SyncPlan {
        for want in self.windows.values_mut() {
            if want.settle_until.is_some_and(|t| now >= t) {
                want.settle_until = None;
            }
        }
        self.rebuild_waiting(now);
        let dispatch = self.drain_ready(now);
        SyncPlan {
            dispatch,
            next_settle_at: self.earliest_settle(now),
        }
    }

    /// Requests a hovered link.
    ///
    /// - When `allow_recheck` is `false` (immediate pointer enter): dispatches only if missing.
    /// - When `allow_recheck` is `true` (after 240ms dwell): also rechecks stale entries or
    ///   retryable errors, never fresh ready entries or fresh definitive errors.
    pub(crate) fn request_hover(
        &mut self,
        owner: PreviewOwner,
        link: LinkKey,
        url: String,
        allow_recheck: bool,
        now: Instant,
    ) -> Vec<Dispatch> {
        if self.support_for(&owner.gateway, link.kind) == EndpointSupport::Unsupported {
            return Vec::new();
        }
        let rk = RequestKey {
            owner: owner.clone(),
            link,
        };
        if self.in_flight.contains_key(&rk) {
            return Vec::new();
        }
        let bypass = match self.entries.get(&rk) {
            None => false,
            Some(_) if !allow_recheck => return Vec::new(),
            Some(entry) if !entry.is_fresh(now) || entry.retryable_error => true,
            Some(_) => return Vec::new(),
        };
        self.waiting.retain(|q| q.key != rk);
        self.waiting.push_front(QueuedItem {
            key: rk.clone(),
            url: url.clone(),
            bypass_client_cache: bypass,
            priority: true,
        });
        if self.waiting.len() > MAX_WAITING_ENTRIES {
            self.waiting.pop_back();
        }
        self.hover_priority.insert(rk, url);
        self.drain_ready(now)
    }

    /// Returns `true` when hovering `key` at `now` should schedule a delayed recheck.
    pub(crate) fn needs_hover_recheck(&self, key: &RequestKey, now: Instant) -> bool {
        if self.support_for(&key.owner.gateway, key.link.kind) == EndpointSupport::Unsupported
            || self.in_flight.contains_key(key)
        {
            return false;
        }
        self.entries
            .get(key)
            .is_some_and(|e| !e.is_fresh(now) || e.retryable_error)
    }

    /// Records the completion of a dispatched fetch and starts any waiting requests that now fit.
    pub(crate) fn complete(
        &mut self,
        epoch: u64,
        key: RequestKey,
        outcome: FetchOutcome,
        now: Instant,
    ) -> CompleteResult {
        if self.epoch != epoch {
            return CompleteResult {
                accepted: false,
                visual_changed: false,
                next: Vec::new(),
            };
        }
        self.in_flight.remove(&key);
        self.hover_priority.remove(&key);
        for want in self.windows.values_mut() {
            want.stale_pending.remove(&key);
        }
        let ep = (key.owner.gateway.clone(), key.link.kind);
        let cur_support = self
            .support
            .get(&ep)
            .copied()
            .unwrap_or(EndpointSupport::Unknown);
        let effective = match outcome {
            FetchOutcome::Unsupported if cur_support == EndpointSupport::Supported => {
                FetchOutcome::DefinitiveError {
                    confirms_route: true,
                }
            }
            other => other,
        };
        let visual_changed = match effective {
            FetchOutcome::Ready(data) => {
                let data = *data;
                self.set_support(ep, EndpointSupport::Supported);
                let ttl = if data.is_settled() {
                    TTL_SETTLED
                } else {
                    TTL_ACTIVE
                };
                let changed = self.entries.get(&key).and_then(|e| e.data.as_ref()) != Some(&data);
                self.insert_entry(key, Some(data), now + ttl, false);
                changed
            }
            FetchOutcome::RetryableError => {
                let prev = self.entries.get(&key).and_then(|e| e.data.clone());
                self.insert_entry(key, prev, now + TTL_ERROR, true);
                false
            }
            FetchOutcome::DefinitiveError { confirms_route } => {
                if confirms_route {
                    self.set_support(ep, EndpointSupport::Supported);
                }
                let changed = self.entries.get(&key).is_some_and(|e| e.data.is_some());
                self.insert_entry(key, None, now + TTL_ERROR, false);
                changed
            }
            FetchOutcome::Unsupported => {
                self.set_support(ep, EndpointSupport::Unsupported);
                self.entries.remove(&key).is_some_and(|e| e.data.is_some())
            }
            FetchOutcome::Cancelled => false,
        };
        self.rebuild_waiting(now);
        let next = self.drain_ready(now);
        CompleteResult {
            accepted: true,
            visual_changed,
            next,
        }
    }

    fn set_support(&mut self, ep: (GatewayKey, LinkKind), state: EndpointSupport) {
        if self.support.len() >= MAX_GATEWAYS && !self.support.contains_key(&ep) {
            self.support.clear();
        }
        self.support.insert(ep, state);
    }

    fn insert_entry(
        &mut self,
        key: RequestKey,
        data: Option<PreviewData>,
        expires_at: Instant,
        retryable_error: bool,
    ) {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        if self.entries.len() >= MAX_CACHE_ENTRIES
            && !self.entries.contains_key(&key)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key,
            CachedEntry {
                data,
                expires_at,
                retryable_error,
                seq,
            },
        );
    }

    fn earliest_settle(&self, now: Instant) -> Option<Instant> {
        self.windows
            .values()
            .filter_map(|w| w.settle_until)
            .filter(|t| *t > now)
            .min()
    }

    fn rebuild_waiting(&mut self, now: Instant) {
        let mut next: VecDeque<QueuedItem> = VecDeque::new();
        let mut seen: HashSet<RequestKey> = HashSet::new();
        // Retain explicit hover-priority items that are still allowed and not in flight.
        let prev_waiting = std::mem::take(&mut self.waiting);
        for item in prev_waiting {
            if !item.priority || !self.hover_priority.contains_key(&item.key) {
                continue;
            }
            if self.in_flight.contains_key(&item.key)
                || self.support_for(&item.key.owner.gateway, item.key.link.kind)
                    == EndpointSupport::Unsupported
            {
                continue;
            }
            if seen.insert(item.key.clone()) {
                next.push_back(item);
            }
        }
        let mut win_ids: Vec<u64> = self.windows.keys().copied().collect();
        win_ids.sort_unstable();
        for wid in win_ids {
            let Some(want) = self.windows.get(&wid) else {
                continue;
            };
            if want.settle_until.is_some_and(|t| now < t) {
                continue;
            }
            for link in &want.links {
                if next.len() >= MAX_WAITING_ENTRIES {
                    break;
                }
                if self.support_for(&want.owner.gateway, link.kind) == EndpointSupport::Unsupported
                {
                    continue;
                }
                let rk = RequestKey {
                    owner: want.owner.clone(),
                    link: link.key(),
                };
                if self.in_flight.contains_key(&rk) || seen.contains(&rk) {
                    continue;
                }
                let (should_fetch, bypass) = match self.entries.get(&rk) {
                    None => (true, false),
                    Some(e) if !e.is_fresh(now) && want.stale_pending.contains(&rk) => (true, true),
                    Some(_) => (false, false),
                };
                if should_fetch {
                    seen.insert(rk.clone());
                    next.push_back(QueuedItem {
                        key: rk,
                        url: link.url.clone(),
                        bypass_client_cache: bypass,
                        priority: false,
                    });
                }
            }
        }
        self.waiting = next;
    }

    fn drain_ready(&mut self, _now: Instant) -> Vec<Dispatch> {
        let mut out = Vec::new();
        while self.in_flight.len() < MAX_CONCURRENT {
            let pick = self.waiting.iter().position(|item| {
                match self.support_for(&item.key.owner.gateway, item.key.link.kind) {
                    EndpointSupport::Unsupported => false,
                    EndpointSupport::Supported => true,
                    EndpointSupport::Unknown => !self
                        .in_flight
                        .values()
                        .any(|(gw, k)| *gw == item.key.owner.gateway && *k == item.key.link.kind),
                }
            });
            let Some(idx) = pick else { break };
            let Some(item) = self.waiting.remove(idx) else {
                break;
            };
            self.in_flight.insert(
                item.key.clone(),
                (item.key.owner.gateway.clone(), item.key.link.kind),
            );
            #[cfg(test)]
            {
                self.peak_in_flight = self.peak_in_flight.max(self.in_flight.len());
            }
            out.push(Dispatch {
                epoch: self.epoch,
                key: item.key,
                url: item.url,
                bypass_client_cache: item.bypass_client_cache,
            });
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn peak_in_flight(&self) -> usize {
        self.peak_in_flight
    }

    #[cfg(test)]
    pub(crate) fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    #[cfg(test)]
    pub(crate) fn waiting_len(&self) -> usize {
        self.waiting.len()
    }
}

#[cfg(test)]
#[path = "link_preview_store_tests.rs"]
mod tests;
