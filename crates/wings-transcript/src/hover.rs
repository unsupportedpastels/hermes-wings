//! Shared hover-card timing constants, chip bounds capture, and cancelable
//! hide-grace state tracking for GitHub PR and Linear issue previews.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;
use wings_ui::scale::{design, px};

use gpui::{App, Bounds, ElementId, Hsla, MouseDownEvent, Pixels, Point, Window, point, size};
use wings_protocol::link_previews::{parse_github_pr_url, parse_linear_issue_url};
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::hover_card::{HOVER_CARD_HIDE_GRACE_MS, HOVER_CARD_OPEN_DELAY_MS};

use crate::model::{ActionHandler, HoverAnchor, TranscriptAction};
use crate::view::display_text::bounds_intersect;

/// Returns `--portal-conversation-fill` (`PORTAL_RAW_INK_5` dark, `PORTAL_RAW_INK_2` light)
/// matching `519585b` `thread/redesign.css:22,66`.
pub(crate) fn conversation_fill(theme: &Theme) -> Hsla {
    if theme.is_dark() {
        theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5)
    } else {
        theme.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2)
    }
}

/// Pointer hover delay before opening a link preview hover card (`240ms`).
pub const HOVER_OPEN_DELAY_MS: u64 = HOVER_CARD_OPEN_DELAY_MS;
/// Grace period before dismissing when moving the pointer from chip to card (`160ms`).
pub const HOVER_HIDE_GRACE_MS: u64 = HOVER_CARD_HIDE_GRACE_MS;
/// Vertical gap in pixels between a hovered chip and its hover card (`6px`).
pub const HOVER_ANCHOR_GAP_PX: f32 = 6.0;
/// Maximum recorded chip bounds entries retained so a long-lived [`ChipBoundsMap`]
/// stays bounded across threads and sessions (holds up to 512 dual-keyed chips).
pub(crate) const MAX_CHIP_BOUNDS_ENTRIES: usize = 1024;

#[derive(Clone, Debug)]
struct ChipBoundsEntry {
    bounds: Bounds<Pixels>,
    seq: u64,
    frame: u64,
    visible: bool,
    chip_id: Option<String>,
}

impl ChipBoundsEntry {
    fn new(bounds: Bounds<Pixels>, frame: u64, visible: bool, chip_id: Option<&str>) -> Self {
        Self {
            bounds,
            seq: 0,
            frame,
            visible,
            chip_id: chip_id.map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ChipBoundsInner {
    entries: HashMap<String, ChipBoundsEntry>,
    order: VecDeque<(u64, String)>,
    seq: u64,
    instances: HashMap<String, ChipBoundsEntry>,
    inst_order: VecDeque<(u64, String)>,
    inst_seq: u64,
    frame: u64,
    active_chip: Option<HoverSource>,
    hovered_sources: HashSet<String>,
    seen_sources: HashSet<String>,
    track_seen: bool,
    hover_only: bool,
    visibility: crate::link_visibility::LinkVisibility,
}

fn compact_queue(map: &HashMap<String, ChipBoundsEntry>, order: &mut VecDeque<(u64, String)>) {
    if order.len() > MAX_CHIP_BOUNDS_ENTRIES * 2 {
        order.retain(|(seq, k)| map.get(k).is_some_and(|e| e.seq == *seq));
    }
}

fn upsert_bounded(
    map: &mut HashMap<String, ChipBoundsEntry>,
    order: &mut VecDeque<(u64, String)>,
    counter: &mut u64,
    key: String,
    mut entry: ChipBoundsEntry,
) {
    if let Some(slot) = map.get_mut(&key) {
        entry.seq = slot.seq;
        *slot = entry;
        if counter.wrapping_sub(slot.seq) < (MAX_CHIP_BOUNDS_ENTRIES as u64) / 2 {
            return;
        }
        *counter = counter.wrapping_add(1);
        slot.seq = *counter;
        order.push_back((*counter, key));
        return compact_queue(map, order);
    }
    while map.len() >= MAX_CHIP_BOUNDS_ENTRIES {
        let Some((seq, oldest)) = order.pop_front() else {
            break;
        };
        if map.get(&oldest).is_some_and(|e| e.seq == seq) {
            map.remove(&oldest);
        }
    }
    *counter = counter.wrapping_add(1);
    entry.seq = *counter;
    map.insert(key.clone(), entry);
    order.push_back((*counter, key));
    compact_queue(map, order);
}

impl ChipBoundsInner {
    fn active_matches(&self, key: &str, canon: Option<&str>) -> bool {
        let Some(HoverSource::Chip {
            key: ak, canon: ac, ..
        }) = self.active_chip.as_ref()
        else {
            return false;
        };
        ak == key
            || ac.as_deref() == Some(key)
            || canon.is_some_and(|c| ak == c || ac.as_deref() == Some(c))
    }

    fn resolve(&self, key: &str, canon: Option<&str>) -> Option<Bounds<Pixels>> {
        let active = self
            .active_matches(key, canon)
            .then(|| self.active_chip.as_ref().map(HoverSource::source_id))
            .flatten()
            .and_then(|id| self.instances.get(id));
        active
            .or_else(|| self.entries.get(key))
            .or_else(|| canon.and_then(|c| self.entries.get(c)))
            .map(|e| e.bounds)
    }

    fn record_entry(&mut self, key: String, bounds: Bounds<Pixels>, cid: Option<&str>, vis: bool) {
        let keep = self.entries.get(&key).is_some_and(|s| {
            !vis && s.visible
                && s.frame == self.frame
                && cid.is_some_and(|id| s.chip_id.as_deref() != Some(id))
        });
        if !keep {
            let e = ChipBoundsEntry::new(bounds, self.frame, vis, cid);
            upsert_bounded(&mut self.entries, &mut self.order, &mut self.seq, key, e);
        }
    }
}

/// Identifies a hoverable link chip occurrence or deferred hover card.
#[derive(Clone, Debug)]
pub(crate) enum HoverSource {
    Chip {
        id: String,
        key: String,
        canon: Option<String>,
    },
    Card(&'static str),
}

impl HoverSource {
    pub(crate) fn chip(id: String, key: &str, canon: Option<&str>) -> Self {
        Self::Chip {
            id,
            key: key.to_owned(),
            canon: canon.map(str::to_owned),
        }
    }

    fn source_id(&self) -> &str {
        match self {
            Self::Chip { id, .. } => id.as_str(),
            Self::Card(id) => id,
        }
    }
}

/// Stable per-instance source key distinguishing duplicate chips with the same URL.
pub(crate) fn chip_source_key(id: &ElementId) -> String {
    format!("chip:{id:?}")
}

fn is_finite_bounds(bounds: Bounds<Pixels>) -> bool {
    let (x, y) = (design(bounds.origin.x), design(bounds.origin.y));
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    x.is_finite()
        && y.is_finite()
        && w.is_finite()
        && h.is_finite()
        && w >= 0.0
        && h >= 0.0
        && (x + w).is_finite()
        && (y + h).is_finite()
}

fn sanitize_coord(value: Pixels) -> f32 {
    let raw = design(value);
    if raw.is_finite() { raw } else { 0.0 }
}

fn sanitize_extent(origin: f32, extent: Pixels) -> f32 {
    let raw = design(extent);
    let non_neg = if raw.is_finite() { raw.max(0.0) } else { 0.0 };
    if (origin + non_neg).is_finite() {
        non_neg
    } else {
        let rem = (f32::MAX - origin).max(0.0);
        if (origin + rem).is_finite() { rem } else { 0.0 }
    }
}

fn sanitize_bounds(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let x = sanitize_coord(bounds.origin.x);
    let y = sanitize_coord(bounds.origin.y);
    Bounds::new(
        point(px(x), px(y)),
        size(
            px(sanitize_extent(x, bounds.size.width)),
            px(sanitize_extent(y, bounds.size.height)),
        ),
    )
}

/// Cheaply cloneable, bounded map of inline link chip keys/URLs to their last
/// prepainted window-space [`Bounds<Pixels>`].
#[derive(Clone, Debug, Default)]
pub struct ChipBoundsMap(Rc<RefCell<ChipBoundsInner>>);

impl ChipBoundsMap {
    /// Creates an empty [`ChipBoundsMap`].
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn tracks_bounds(&self) -> bool {
        !self.0.borrow().hover_only
    }

    /// Returns the paired near-viewport visibility tracker for this bounds map.
    pub fn visibility(&self) -> crate::link_visibility::LinkVisibility {
        self.0.borrow().visibility.clone()
    }

    /// Stores the latest window-space `bounds` for `key`, ignoring non-finite,
    /// negative-sized, or `f32`-overflowing rectangles and evicting stale entries
    /// once the 1024-entry retention cap is reached.
    pub fn record(&self, key: impl Into<String>, bounds: Bounds<Pixels>) {
        if !is_finite_bounds(bounds) {
            return;
        }
        let key = key.into();
        let mut inner = self.0.borrow_mut();
        if inner.active_matches(&key, None) {
            inner.active_chip = None;
        }
        inner.record_entry(key, bounds, None, true);
    }

    /// Stores bounds for one chip instance, keeping same-frame visible chips over off-screen duplicates.
    pub(crate) fn record_chip(
        &self,
        cid: &str,
        key: &str,
        canon: Option<&str>,
        bounds: Bounds<Pixels>,
        mask: Bounds<Pixels>,
    ) {
        if !is_finite_bounds(bounds) {
            return;
        }
        let vis = bounds_intersect(bounds, mask);
        let mut guard = self.0.borrow_mut();
        let inner = &mut *guard;
        let inst = ChipBoundsEntry::new(bounds, inner.frame, vis, None);
        let (map, ord, seq) = (
            &mut inner.instances,
            &mut inner.inst_order,
            &mut inner.inst_seq,
        );
        upsert_bounded(map, ord, seq, cid.to_owned(), inst);
        inner.record_entry(key.to_owned(), bounds, Some(cid), vis);
        if let Some(c) = canon.filter(|c| *c != key) {
            inner.record_entry(c.to_owned(), bounds, Some(cid), vis);
        }
    }

    pub(crate) fn transition_hover(
        &self,
        hovered: bool,
        source: &HoverSource,
        enter: &TranscriptAction,
    ) -> Option<TranscriptAction> {
        let mut inner = self.0.borrow_mut();
        if hovered {
            inner.hovered_sources.insert(source.source_id().to_owned());
            if matches!(source, HoverSource::Chip { .. }) {
                inner.active_chip = Some(source.clone());
            }
            Some(enter.clone())
        } else {
            inner.hovered_sources.remove(source.source_id());
            inner
                .hovered_sources
                .is_empty()
                .then_some(TranscriptAction::ClearHover)
        }
    }

    /// Returns the recorded bounds for an exact `key`, if measured.
    pub fn get(&self, key: &str) -> Option<Bounds<Pixels>> {
        self.0.borrow().resolve(key, None)
    }

    /// Returns the recorded bounds for a GitHub PR URL or canonical `owner/repo#n` key.
    pub fn get_pr(&self, key_or_url: &str) -> Option<Bounds<Pixels>> {
        let canon = parse_github_pr_url(key_or_url).map(|p| p.key());
        self.0.borrow().resolve(key_or_url, canon.as_deref())
    }

    /// Returns the recorded bounds for a Linear issue URL or canonical `workspace/ID` key.
    pub fn get_linear(&self, key_or_url: &str) -> Option<Bounds<Pixels>> {
        let canon = parse_linear_issue_url(key_or_url).map(|i| i.key());
        self.0.borrow().resolve(key_or_url, canon.as_deref())
    }

    /// Resolves a [`HoverAnchor`] for `key`, returning [`HoverAnchor::Bounds`] when
    /// measured or [`HoverAnchor::InPlace`] otherwise.
    pub fn anchor_for(&self, key: &str) -> HoverAnchor {
        self.get(key)
            .map(HoverAnchor::Bounds)
            .unwrap_or(HoverAnchor::InPlace)
    }

    /// Removes all recorded chip bounds.
    pub fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        let (hover_only, visibility) = (inner.hover_only, inner.visibility.clone());
        visibility.clear();
        *inner = ChipBoundsInner {
            hover_only,
            visibility,
            ..Default::default()
        };
    }

    /// Returns the number of recorded chip bounds entries.
    pub fn len(&self) -> usize {
        self.0.borrow().entries.len()
    }

    /// Returns `true` when no chip bounds have been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().entries.is_empty()
    }
}

/// Computes the top-left window anchor directly below `bounds` with a `6px` gap,
/// sanitizing non-finite, negative-sized, or overflowing inputs.
pub fn anchor_for_chip(bounds: Bounds<Pixels>) -> Point<Pixels> {
    let safe = sanitize_bounds(bounds);
    let bottom = design(safe.origin.y) + design(safe.size.height) + HOVER_ANCHOR_GAP_PX;
    let y = if bottom.is_finite() { bottom } else { f32::MAX };
    point(safe.origin.x, px(y))
}

/// Expands `bounds` vertically by [`HOVER_ANCHOR_GAP_PX`] (`6px`) on both top and
/// bottom so `anchored().attach(...)` keeps the `6px` gap both below the chip and
/// when flipped above it (`519585b` `github-pr-link.tsx:48, 167-168`), keeping all
/// output coordinates and extents finite and non-negative.
pub(crate) fn expand_anchor_bounds_for_gap(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let safe = sanitize_bounds(bounds);
    let gap = HOVER_ANCHOR_GAP_PX;
    let y = design(safe.origin.y);
    let top = if (y - gap).is_finite() {
        y - gap
    } else {
        f32::MIN
    };
    let h = sanitize_extent(top, px(design(safe.size.height) + gap * 2.0));
    Bounds::new(point(safe.origin.x, px(top)), size(safe.size.width, px(h)))
}

/// Generation-counter controller coordinating cancelable open/hide grace timers.
///
/// Hosts pass the token returned by [`Self::on_leave`] into a delayed task sleeping
/// for [`Self::hide_grace`] (`160ms`), then call [`Self::confirm_hide`] when it wakes.
/// Any intervening [`Self::on_enter`] or [`Self::cancel`] invalidates the token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoverController {
    generation: u64,
    hide_pending: bool,
}

impl HoverController {
    /// Creates an idle [`HoverController`].
    pub const fn new() -> Self {
        Self {
            generation: 0,
            hide_pending: false,
        }
    }

    /// Records pointer entry onto a chip or hover card, canceling any pending hide.
    pub fn on_enter(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.hide_pending = false;
        self.generation
    }

    /// Records pointer exit and arms a pending hide, returning the timer token to
    /// validate after [`Self::hide_grace`].
    pub fn on_leave(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.hide_pending = true;
        self.generation
    }

    /// Returns `true` when `token` matches an active (non-leaving) hover session.
    pub const fn is_current(&self, token: u64) -> bool {
        !self.hide_pending && self.generation == token
    }

    /// Returns `true` when `token` still matches the active pending hide request.
    pub const fn should_hide(&self, token: u64) -> bool {
        self.hide_pending && self.generation == token
    }

    /// Consumes a pending hide if `token` is still current, returning `true` if the
    /// caller should dismiss the hover card now.
    pub fn confirm_hide(&mut self, token: u64) -> bool {
        if self.should_hide(token) {
            self.hide_pending = false;
            true
        } else {
            false
        }
    }

    /// Cancels any pending hide and invalidates all outstanding tokens.
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.hide_pending = false;
    }

    /// Returns `true` while waiting for the hide grace period to expire.
    pub const fn is_hide_pending(&self) -> bool {
        self.hide_pending
    }

    /// Returns the open delay duration (`240ms`).
    pub const fn open_delay() -> Duration {
        Duration::from_millis(HOVER_OPEN_DELAY_MS)
    }

    /// Returns the hide grace duration (`160ms`).
    pub const fn hide_grace() -> Duration {
        Duration::from_millis(HOVER_HIDE_GRACE_MS)
    }
}

/// Advances frame tracking on a persistent `sink`, or returns a hover-only tracker when absent.
pub(crate) fn begin_render(sink: Option<&ChipBoundsMap>) -> Option<ChipBoundsMap> {
    if let Some(s) = sink {
        let mut i = s.0.borrow_mut();
        i.frame = i.frame.wrapping_add(1);
        i.seen_sources.clear();
        i.track_seen = !i.hovered_sources.is_empty() || i.active_chip.is_some();
        i.visibility.begin_frame();
        None
    } else {
        Some(ChipBoundsMap(Rc::new(RefCell::new(ChipBoundsInner {
            hover_only: true,
            ..Default::default()
        }))))
    }
}

/// Drops hover sources absent from the current render and clears stale active-chip pins.
pub(crate) fn finish_render(sink: Option<&ChipBoundsMap>, has_active_hover: bool) {
    let Some(s) = sink else { return };
    let mut i = s.0.borrow_mut();
    i.visibility.finish_frame();
    if i.track_seen {
        let seen = std::mem::take(&mut i.seen_sources);
        i.hovered_sources.retain(|src| seen.contains(src));
        let keep = i.active_chip.as_ref().is_some_and(|a| {
            seen.contains(a.source_id()) && (has_active_hover || !i.hovered_sources.is_empty())
        });
        if !keep {
            i.active_chip = None;
        }
        i.track_seen = false;
    }
}

/// Builds an `on_hover` handler suppressing spurious `ClearHover` during bubble-order transitions.
pub(crate) fn bind_hover(
    source: HoverSource,
    sink: Option<&ChipBoundsMap>,
    handler: &ActionHandler,
    enter: TranscriptAction,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    if let Some(s) = sink {
        let mut i = s.0.borrow_mut();
        let id = source.source_id();
        if i.track_seen
            && (i.hovered_sources.contains(id)
                || i.active_chip.as_ref().is_some_and(|a| a.source_id() == id))
        {
            i.seen_sources.insert(id.to_owned());
        }
    }
    let (sink, handler) = (sink.cloned(), Rc::clone(handler));
    move |hovered, window, cx| {
        let act = match sink.as_ref() {
            Some(s) => s.transition_hover(*hovered, &source, &enter),
            None => Some(if *hovered {
                enter.clone()
            } else {
                TranscriptAction::ClearHover
            }),
        };
        if let Some(action) = act {
            handler(action, window, cx);
        }
    }
}

/// Builds an `on_mouse_down_out` handler clearing hovered sources and emitting `ClearHover`.
pub(crate) fn bind_hover_dismiss(
    sink: Option<&ChipBoundsMap>,
    handler: &ActionHandler,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let (sink, handler) = (sink.cloned(), Rc::clone(handler));
    move |_, window, cx| {
        if let Some(s) = sink.as_ref() {
            s.0.borrow_mut().hovered_sources.clear();
        }
        handler(TranscriptAction::ClearHover, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    #[test]
    fn chip_bounds_map_records_and_resolves_canonical_keys() {
        let map = ChipBoundsMap::new();
        assert!(map.is_empty());

        let pr_bounds = Bounds::new(point(px(100.0), px(200.0)), size(px(72.0), px(20.0)));
        map.record("https://github.com/acme/widget/pull/42", pr_bounds);
        map.record("acme/widget#42", pr_bounds);

        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("https://github.com/acme/widget/pull/42"),
            Some(pr_bounds)
        );
        assert_eq!(
            map.get_pr("https://github.com/acme/widget/pull/42/files"),
            Some(pr_bounds)
        );
        assert_eq!(map.get_pr("acme/widget#99"), None);
        assert_eq!(
            map.anchor_for("acme/widget#42"),
            HoverAnchor::Bounds(pr_bounds)
        );
        assert_eq!(map.anchor_for("missing"), HoverAnchor::InPlace);

        let anchor = anchor_for_chip(pr_bounds);
        assert_eq!(anchor, point(px(100.0), px(226.0)));
        let expanded = expand_anchor_bounds_for_gap(pr_bounds);
        assert_eq!(expanded.origin, point(px(100.0), px(194.0)));
        assert_eq!(expanded.size, size(px(72.0), px(32.0)));
        assert_eq!(expanded.bottom(), px(226.0));

        let lin_bounds = Bounds::new(point(px(300.0), px(120.0)), size(px(64.0), px(18.0)));
        map.record("acme/ENG-7", lin_bounds);
        assert_eq!(
            map.get_linear("https://linear.app/acme/issue/ENG-7/title"),
            Some(lin_bounds)
        );

        map.clear();
        assert!(map.is_empty());
    }

    #[test]
    fn hover_controller_cancels_stale_hide_and_honors_grace_token() {
        assert_eq!(HoverController::open_delay(), Duration::from_millis(240));
        assert_eq!(HoverController::hide_grace(), Duration::from_millis(160));

        let mut ctrl = HoverController::new();
        assert!(!ctrl.is_hide_pending());

        let _enter = ctrl.on_enter();
        let leave1 = ctrl.on_leave();
        assert!(ctrl.is_hide_pending());
        assert!(ctrl.should_hide(leave1));

        // Re-entering (e.g. moving onto the hover card) cancels the pending hide.
        let _reenter = ctrl.on_enter();
        assert!(!ctrl.is_hide_pending());
        assert!(!ctrl.confirm_hide(leave1));

        // Leaving again produces a new token; stale leave1 remains ignored.
        let leave2 = ctrl.on_leave();
        assert!(!ctrl.confirm_hide(leave1));
        assert!(ctrl.confirm_hide(leave2));
        assert!(!ctrl.is_hide_pending());
        assert!(!ctrl.confirm_hide(leave2));

        let leave3 = ctrl.on_leave();
        ctrl.cancel();
        assert!(!ctrl.confirm_hide(leave3));
    }

    #[test]
    fn conversation_fill_resolves_through_active_skin() {
        use wings_ui::ThemeSkin;

        let portal_dark = Theme::dark();
        let portal_light = Theme::light();
        assert_eq!(
            conversation_fill(&portal_dark),
            portal_dark.color(colors::PORTAL_RAW_INK_5)
        );
        assert_eq!(
            conversation_fill(&portal_light),
            portal_light.color(colors::PORTAL_RAW_INK_2)
        );
        for skin in [ThemeSkin::Noir, ThemeSkin::Mono] {
            let dark = Theme::dark().with_skin(skin);
            let light = Theme::light().with_skin(skin);
            assert_eq!(
                conversation_fill(&dark),
                dark.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5)
            );
            assert_ne!(conversation_fill(&dark), conversation_fill(&portal_dark));
            assert_eq!(
                conversation_fill(&light),
                light.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2)
            );
            assert_ne!(conversation_fill(&light), conversation_fill(&portal_light));
        }
    }

    #[test]
    fn chip_bounds_map_rejects_non_finite_and_bounds_entries() {
        let map = ChipBoundsMap::new();
        let good = Bounds::new(point(px(-12.0), px(24.0)), size(px(0.0), px(18.0)));
        map.record("k-good", good);
        assert_eq!(map.get("k-good"), Some(good));

        let bad_cases = [
            Bounds::new(point(px(f32::NAN), px(0.0)), size(px(10.0), px(10.0))),
            Bounds::new(point(px(0.0), px(f32::INFINITY)), size(px(10.0), px(10.0))),
            Bounds::new(
                point(px(0.0), px(f32::NEG_INFINITY)),
                size(px(10.0), px(10.0)),
            ),
            Bounds::new(point(px(0.0), px(0.0)), size(px(-1.0), px(10.0))),
            Bounds::new(point(px(0.0), px(0.0)), size(px(10.0), px(-1.0))),
            Bounds::new(point(px(0.0), px(0.0)), size(px(f32::NAN), px(10.0))),
            Bounds::new(point(px(f32::MAX), px(0.0)), size(px(f32::MAX), px(10.0))),
            Bounds::new(point(px(0.0), px(f32::MAX)), size(px(10.0), px(f32::MAX))),
        ];
        for (i, bad) in bad_cases.into_iter().enumerate() {
            let key = format!("k-bad-{i}");
            map.record(&key, bad);
            assert_eq!(map.get(&key), None);
            assert_eq!(map.anchor_for(&key), HoverAnchor::InPlace);
            map.record("k-good", bad);
            assert_eq!(map.get("k-good"), Some(good));
        }
        assert_eq!(map.len(), 1);
        map.clear();

        let rect = Bounds::new(point(px(1.0), px(2.0)), size(px(3.0), px(4.0)));
        for i in 0..MAX_CHIP_BOUNDS_ENTRIES {
            map.record(format!("k-{i}"), rect);
        }
        assert_eq!(map.len(), MAX_CHIP_BOUNDS_ENTRIES);

        // Refreshing the oldest key keeps it alive when a new entry forces eviction.
        let updated = Bounds::new(point(px(9.0), px(8.0)), size(px(7.0), px(6.0)));
        map.record("k-0", updated);
        map.record("k-new", rect);
        assert_eq!(map.len(), MAX_CHIP_BOUNDS_ENTRIES);
        assert_eq!(map.get("k-0"), Some(updated));
        assert_eq!(map.get("k-1"), None);
        assert_eq!(map.get("k-new"), Some(rect));

        // Heavy churn stays strictly bounded in both map and eviction queue.
        for i in 0..(MAX_CHIP_BOUNDS_ENTRIES * 5) {
            map.record(format!("churn-{i}"), rect);
        }
        assert_eq!(map.len(), MAX_CHIP_BOUNDS_ENTRIES);
        assert!(map.0.borrow().order.len() <= MAX_CHIP_BOUNDS_ENTRIES * 2);
    }

    #[test]
    fn anchor_helpers_sanitize_non_finite_negative_and_overflowing_bounds() {
        let cases = [
            Bounds::new(
                point(px(f32::NAN), px(f32::NEG_INFINITY)),
                size(px(f32::INFINITY), px(-20.0)),
            ),
            Bounds::new(
                point(px(f32::MAX), px(f32::MAX)),
                size(px(f32::MAX), px(f32::MAX)),
            ),
            Bounds::new(
                point(px(f32::MIN), px(f32::MIN)),
                size(px(f32::MAX), px(f32::MAX)),
            ),
            Bounds::new(point(px(10.0), px(100.0)), size(px(-5.0), px(-20.0))),
        ];
        for bounds in cases {
            let pt = anchor_for_chip(bounds);
            assert!(f32::from(pt.x).is_finite());
            assert!(f32::from(pt.y).is_finite());

            let exp = expand_anchor_bounds_for_gap(bounds);
            assert!(is_finite_bounds(exp));
        }

        let neg_h = Bounds::new(point(px(10.0), px(100.0)), size(px(50.0), px(-20.0)));
        assert_eq!(anchor_for_chip(neg_h), point(px(10.0), px(106.0)));
        let exp = expand_anchor_bounds_for_gap(neg_h);
        assert_eq!(exp.origin, point(px(10.0), px(94.0)));
        assert_eq!(exp.size, size(px(50.0), px(12.0)));
    }

    #[test]
    fn duplicate_chips_prefer_visible_mask_pin_hovered_and_bound_instances() {
        let map = ChipBoundsMap::new();
        let rect = |x, y| Bounds::new(point(px(x), px(y)), size(px(72.0), px(19.0)));
        let mask = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)));
        let (vis1, vis2, off) = (rect(40.0, 120.0), rect(40.0, 320.0), rect(40.0, 900.0));
        let url = "https://github.com/acme/widget/pull/42";
        let (canon, files) = (Some("acme/widget#42"), format!("{url}/files"));
        let rec = |id, b, m| map.record_chip(id, url, canon, b, m);
        rec("chip:1", vis1, mask);
        rec("chip:2", off, mask);
        assert_eq!((map.get(url), map.get_pr(&files)), (Some(vis1), Some(vis1)));
        map.clear();
        rec("chip:2", off, mask);
        rec("chip:1", vis1, mask);
        let nan_mask = Bounds::new(point(px(f32::NAN), px(0.0)), size(px(800.0), px(600.0)));
        rec("chip:3", vis2, nan_mask);
        assert_eq!(map.get_pr("acme/widget#42"), Some(vis1));
        rec("chip:2", vis2, mask);
        assert_eq!(map.get_pr(url), Some(vis2));
        let c1 = HoverSource::chip("chip:1".into(), url, canon);
        let c2 = HoverSource::chip("chip:2".into(), url, canon);
        let card = HoverSource::Card("github-pr-hover-card");
        let act = TranscriptAction::HoverPr(url.into());
        let (ok, clr) = (Some(act.clone()), Some(TranscriptAction::ClearHover));
        let go = |h, s: &HoverSource| map.transition_hover(h, s, &act);
        assert_eq!(go(true, &c1), ok);
        rec("chip:2", vis2, mask);
        assert_eq!(map.get_pr(url), Some(vis1));
        assert_eq!((go(false, &c1), go(true, &card)), (clr.clone(), ok.clone()));
        assert_eq!(map.get_pr("acme/widget#42"), Some(vis1));
        let scrolled = rect(40.0, 90.0);
        rec("chip:1", scrolled, mask);
        assert_eq!(map.get_pr(url), Some(scrolled));
        assert_eq!(go(true, &c2), ok);
        assert_eq!(map.get_pr(url), Some(vis2));
        assert!(begin_render(Some(&map)).is_none());
        rec("chip:1", off, mask);
        rec("chip:2", off, mask);
        assert_eq!((go(false, &c2), go(false, &card)), (None, clr));
        finish_render(Some(&map), false);
        assert_eq!(map.get_pr(url), Some(off));
        for i in 0..(MAX_CHIP_BOUNDS_ENTRIES + 64) {
            map.record_chip(&format!("chip:x{i}"), &format!("k:{i}"), None, vis1, mask);
        }
        assert_eq!(map.0.borrow().instances.len(), MAX_CHIP_BOUNDS_ENTRIES);
        assert!(map.0.borrow().inst_order.len() <= MAX_CHIP_BOUNDS_ENTRIES * 2);
    }
}
