//! Bounded LRU cache, in-flight deduplication, and stale-result dropping for rendered diagrams.
//!
//! Keyed by `(FenceKind, exact source, Theme, quantized scale)` with at most
//! [`MAX_CACHE_ENTRIES`] (`32`, matching Hermes Desktop) entries and [`MAX_CACHE_BYTES`]
//! (`64 MiB`) estimated decoded BGRA + PNG weight.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use gpui::RenderImage;
use wings_ui::Theme;

use super::model::FenceKind;

/// Maximum cached diagram entries (matches Hermes Desktop `mermaid-render-cache.ts:142`).
pub const MAX_CACHE_ENTRIES: usize = 32;
/// Maximum retained byte weight across all cached diagrams (`64 MiB`).
pub const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum tracked per-slot generation records before pruning oldest.
const MAX_SLOT_RECORDS: usize = 512;
/// Maximum queued evicted `RenderImage` handles awaiting GPU atlas release.
const MAX_EVICTED_QUEUE: usize = 64;
/// Maximum concurrent in-flight keys.
const MAX_IN_FLIGHT: usize = 64;
/// Diagrams drawn at the same time; each may hold up to about 170 MiB while it is drawn.
const MAX_ACTIVE: usize = 2;
/// Tries before a diagram that keeps running out of time is shown as code.
pub(crate) const MAX_TIMEOUTS: u32 = 3;
/// Wait before the first retry; it doubles each time.
pub(crate) const RETRY_DELAY: Duration = Duration::from_secs(1);
/// Rest for a diagram pushed out of the cache, so a chat with more diagrams on screen than the
/// cache holds does not redraw them without end.
const EVICTED_REST: Duration = Duration::from_secs(10);
const MAX_RESTS: usize = 128;
/// Nominal byte weight for negative (failed) cache entries.
const NEGATIVE_WEIGHT: usize = 256;

/// Quantizes a display scale factor (clamped to `1.0..=3.0`) into quarter-step units (`4..=12`).
pub(crate) fn quantize_scale(scale: f32) -> u8 {
    let clamped = if scale.is_finite() {
        scale.clamp(1.0, 3.0)
    } else {
        1.0
    };
    (clamped * 4.0).round() as u8
}

/// Converts a quantized scale back to a floating-point factor.
pub(crate) fn dequantize_scale(scale_q4: u8) -> f32 {
    f32::from(scale_q4.clamp(4, 12)) * 0.25
}

/// Collision-free cache key for a single rendered diagram variant.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DiagramCacheKey {
    pub(crate) kind: FenceKind,
    pub(crate) source: Arc<str>,
    pub(crate) theme: Theme,
    pub(crate) scale_q4: u8,
}

impl DiagramCacheKey {
    pub(crate) fn new(kind: FenceKind, source: &str, theme: Theme, scale_q4: u8) -> Self {
        Self {
            kind,
            source: Arc::from(source),
            theme,
            scale_q4: scale_q4.clamp(4, 12),
        }
    }
}

/// Successfully rasterized and decoded diagram ready for GPU painting and PNG copy.
#[derive(Clone)]
pub(crate) struct RenderedDiagram {
    pub(crate) image: Arc<RenderImage>,
    pub(crate) png_bytes: Arc<[u8]>,
    pub(crate) logical_width: f32,
    pub(crate) logical_height: f32,
    pub(crate) pixel_width: u32,
    pub(crate) pixel_height: u32,
    pub(crate) scale_q4: u8,
}

impl RenderedDiagram {
    pub(crate) fn byte_weight(&self) -> usize {
        let rgba = (self.pixel_width as usize)
            .saturating_mul(self.pixel_height as usize)
            .saturating_mul(4);
        rgba.saturating_add(self.png_bytes.len())
            .max(NEGATIVE_WEIGHT)
    }
}

/// Outcome cached for a [`DiagramCacheKey`].
#[derive(Clone)]
pub(crate) enum CacheEntry {
    Ready(Arc<RenderedDiagram>),
    Failed,
    /// Ran out of time. Never stored: the diagram is tried again later.
    TimedOut,
}

/// When a diagram may be drawn again, and how often it ran out of time.
struct Rest {
    until: Instant,
    timeouts: u32,
    /// A wake-up for `until` is already scheduled.
    waking: bool,
}

struct StoredEntry {
    entry: CacheEntry,
    weight: usize,
}

#[derive(Clone)]
struct SlotRecord {
    key: DiagramCacheKey,
    generation: u64,
}

/// Ticket returned when a new off-thread render should be spawned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RenderTicket {
    pub(crate) slot_key: String,
    pub(crate) key: DiagramCacheKey,
    pub(crate) generation: u64,
    /// How often this diagram ran out of time before.
    pub(crate) timeouts: u32,
    /// Counts as a running render until every copy of the ticket is gone.
    _permit: Arc<()>,
}

/// Outcome of querying [`DiagramCache::begin_slot`].
pub(crate) enum SlotLookup {
    Hit,
    Pending,
    /// Ask again after this long; returned once per wait.
    Wait(Duration),
    Spawn(Box<RenderTicket>),
}

/// Bounded LRU cache paired with per-slot generation tracking for stale-result suppression.
pub(crate) struct DiagramCache {
    max_entries: usize,
    max_bytes: usize,
    entries: HashMap<DiagramCacheKey, StoredEntry>,
    order: VecDeque<DiagramCacheKey>,
    total_bytes: usize,
    next_gen: u64,
    slots: HashMap<String, SlotRecord>,
    slot_order: VecDeque<String>,
    in_flight: HashMap<DiagramCacheKey, u64>,
    evicted: Vec<Arc<RenderImage>>,
    rests: HashMap<DiagramCacheKey, Rest>,
    active: Vec<Weak<()>>,
}

impl DiagramCache {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            next_gen: 1,
            slots: HashMap::new(),
            slot_order: VecDeque::new(),
            in_flight: HashMap::new(),
            evicted: Vec::new(),
            rests: HashMap::new(),
            active: Vec::new(),
        }
    }

    /// Looks up `key` without updating LRU recency (for synchronous render-pass peek).
    pub(crate) fn peek(&self, key: &DiagramCacheKey) -> Option<CacheEntry> {
        self.entries.get(key).map(|s| s.entry.clone())
    }

    /// Looks up `key` and promotes it to most-recently-used.
    pub(crate) fn get(&mut self, key: &DiagramCacheKey) -> Option<CacheEntry> {
        let entry = self.entries.get(key)?.entry.clone();
        self.touch(key);
        Some(entry)
    }

    /// Records `slot_key` as currently requesting `key`.
    ///
    /// Returns [`SlotLookup::Hit`] on cache hit, [`SlotLookup::Pending`] when an identical
    /// key is already in flight (or the in-flight queue is saturated), or [`SlotLookup::Spawn`]
    /// with a monotonic generation ticket to execute off the UI thread.
    pub(crate) fn begin_slot(&mut self, slot_key: &str, key: DiagramCacheKey) -> SlotLookup {
        self.begin_slot_at(slot_key, key, Instant::now())
    }

    pub(crate) fn begin_slot_at(
        &mut self,
        slot_key: &str,
        key: DiagramCacheKey,
        now: Instant,
    ) -> SlotLookup {
        if self.get(&key).is_some() {
            self.slots.remove(slot_key);
            return SlotLookup::Hit;
        }
        if let Some(&active_gen) = self.in_flight.get(&key) {
            self.record_slot(slot_key, key, active_gen);
            return SlotLookup::Pending;
        }
        if let Some(rest) = self.rests.get_mut(&key)
            && now < rest.until
        {
            if std::mem::replace(&mut rest.waking, true) {
                return SlotLookup::Pending;
            }
            return SlotLookup::Wait(rest.until - now);
        }
        self.active.retain(|p| p.strong_count() > 0);
        if self.in_flight.len() >= MAX_IN_FLIGHT || self.active.len() >= MAX_ACTIVE {
            return SlotLookup::Pending;
        }
        let permit = Arc::new(());
        self.active.push(Arc::downgrade(&permit));
        let timeouts = self.rests.get(&key).map_or(0, |r| r.timeouts);
        let generation = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        self.record_slot(slot_key, key.clone(), generation);
        self.in_flight.insert(key.clone(), generation);
        SlotLookup::Spawn(Box::new(RenderTicket {
            slot_key: slot_key.to_owned(),
            key,
            generation,
            timeouts,
            _permit: permit,
        }))
    }

    fn rest(&mut self, key: DiagramCacheKey, until: Instant, timeouts: u32) {
        while self.rests.len() >= MAX_RESTS && !self.rests.contains_key(&key) {
            let first = self.rests.iter().min_by_key(|(_, r)| r.until);
            let Some(first) = first.map(|(k, _)| k.clone()) else {
                break;
            };
            self.rests.remove(&first);
        }
        let rest = Rest {
            until,
            timeouts,
            waking: false,
        };
        self.rests.insert(key, rest);
    }

    /// Commits a completed off-thread render if its generation is still current.
    ///
    /// Returns `true` if the result was accepted and the UI should refresh, or `false` if
    /// it was stale (superseded by a newer request for the same slot or key) and dropped.
    pub(crate) fn complete(&mut self, ticket: &RenderTicket, outcome: CacheEntry) -> bool {
        self.complete_at(ticket, outcome, Instant::now())
    }

    pub(crate) fn complete_at(
        &mut self,
        ticket: &RenderTicket,
        outcome: CacheEntry,
        now: Instant,
    ) -> bool {
        let active_key = self.in_flight.get(&ticket.key).copied() == Some(ticket.generation);
        if active_key {
            self.in_flight.remove(&ticket.key);
        }
        let slot_matches = self
            .slots
            .get(&ticket.slot_key)
            .is_some_and(|rec| rec.generation == ticket.generation && rec.key == ticket.key);
        let any_slot_wants = self
            .slots
            .values()
            .any(|rec| rec.key == ticket.key && rec.generation == ticket.generation);
        if !active_key || (!slot_matches && !any_slot_wants) {
            if let CacheEntry::Ready(diag) = outcome {
                self.push_evicted(diag.image.clone());
            }
            return false;
        }
        let outcome = match outcome {
            CacheEntry::TimedOut => {
                let timeouts = ticket.timeouts + 1;
                if timeouts < MAX_TIMEOUTS {
                    let delay = RETRY_DELAY * 2u32.pow(ticket.timeouts);
                    self.rest(ticket.key.clone(), now + delay, timeouts);
                    return true;
                }
                CacheEntry::Failed
            }
            done => done,
        };
        self.rests.remove(&ticket.key);
        self.insert(ticket.key.clone(), outcome);
        true
    }

    /// Inserts an entry directly into the bounded LRU cache.
    pub(crate) fn insert(&mut self, key: DiagramCacheKey, entry: CacheEntry) {
        if self.max_entries == 0 || self.max_bytes == 0 {
            return;
        }
        let weight = match &entry {
            CacheEntry::Ready(diag) => diag.byte_weight().saturating_add(key.source.len()),
            CacheEntry::Failed => NEGATIVE_WEIGHT.saturating_add(key.source.len()),
            CacheEntry::TimedOut => return,
        };
        if weight > self.max_bytes {
            if let CacheEntry::Ready(diag) = entry {
                self.push_evicted(diag.image.clone());
            }
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.weight);
            if let CacheEntry::Ready(diag) = prev.entry {
                self.push_evicted(diag.image.clone());
            }
            self.order.retain(|k| k != &key);
        }
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(weight) > self.max_bytes
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.weight);
                if let CacheEntry::Ready(diag) = removed.entry {
                    self.push_evicted(diag.image.clone());
                    self.rest(oldest, Instant::now() + EVICTED_REST, 0);
                }
            }
        }
        self.entries
            .insert(key.clone(), StoredEntry { entry, weight });
        self.order.push_back(key);
        self.total_bytes = self.total_bytes.saturating_add(weight);
    }

    /// Drains recently evicted `RenderImage` handles so the caller can release GPU atlas slots.
    pub(crate) fn drain_evicted(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.evicted)
    }

    fn touch(&mut self, key: &DiagramCacheKey) {
        if self.order.back() == Some(key) {
            return;
        }
        self.order.retain(|k| k != key);
        self.order.push_back(key.clone());
    }

    fn record_slot(&mut self, slot_key: &str, key: DiagramCacheKey, generation: u64) {
        if let Some(prev) = self.slots.get(slot_key)
            && prev.key != key
        {
            let old_key = prev.key.clone();
            let old_gen = prev.generation;
            self.slots.insert(
                slot_key.to_owned(),
                SlotRecord {
                    key: key.clone(),
                    generation,
                },
            );
            let still_wanted = self
                .slots
                .values()
                .any(|r| r.key == old_key && r.generation == old_gen);
            if !still_wanted && self.in_flight.get(&old_key).copied() == Some(old_gen) {
                self.in_flight.remove(&old_key);
            }
            return;
        }
        if !self.slots.contains_key(slot_key) {
            while self.slots.len() >= MAX_SLOT_RECORDS {
                let Some(oldest) = self.slot_order.pop_front() else {
                    break;
                };
                self.slots.remove(&oldest);
            }
            self.slot_order.push_back(slot_key.to_owned());
        }
        self.slots
            .insert(slot_key.to_owned(), SlotRecord { key, generation });
    }

    fn push_evicted(&mut self, image: Arc<RenderImage>) {
        if self.evicted.len() >= MAX_EVICTED_QUEUE {
            self.evicted.remove(0);
        }
        self.evicted.push(image);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
        self.slots.clear();
        self.slot_order.clear();
        self.in_flight.clear();
        self.evicted.clear();
        self.rests.clear();
        self.active.clear();
    }
}

/// Returns the shared bounded diagram cache.
pub(crate) fn global_cache() -> &'static Mutex<DiagramCache> {
    static CACHE: OnceLock<Mutex<DiagramCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DiagramCache::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)))
}

#[cfg(test)]
pub(crate) fn clear_global_cache() {
    global_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
