//! Pure thread-timeline derivation, focus-curve sizing, active-tick selection,
//! and overlay vertical scrollbar geometry.
//!
//! Mirrors Hermes Desktop (`6ecdb1f5`) `components/assistant-ui/thread/timeline-data.ts`,
//! `timeline-rail.tsx`, `timeline.css`, `timeline.tsx`, and `redesign.css:1670-1694`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use crate::model::{MessageRole, TranscriptMessage};
use crate::timeline::{
    TIMELINE_TOOLTIP_CHROME_X_PX, TIMELINE_TOOLTIP_GAP_PX, TIMELINE_TOOLTIP_MARGIN_PX,
    TIMELINE_TOOLTIP_MAX_WIDTH_PX,
};
use crate::windowing::WindowTops;

/// Computes the outer maximum width (px) for the hovered timeline tooltip between
/// `pane_left` and `rail_left`, returning `None` when content wrap width would be `<= 0px`.
pub(crate) fn timeline_tooltip_max_width(pane_left: f32, rail_left: f32) -> Option<f32> {
    if !pane_left.is_finite() || !rail_left.is_finite() {
        return None;
    }
    let min_x = pane_left + TIMELINE_TOOLTIP_MARGIN_PX;
    let right_x = rail_left - TIMELINE_TOOLTIP_GAP_PX;
    let avail = (right_x - min_x).clamp(0.0, TIMELINE_TOOLTIP_MAX_WIDTH_PX);
    (avail > TIMELINE_TOOLTIP_CHROME_X_PX).then_some(avail)
}

/// Ticks built beyond each end of the rail.
const TICK_MARGIN: usize = 4;

/// The ticks inside a rail of `height` that is scrolled down by `top`.
pub(crate) fn visible_ticks(count: usize, height: f32, top: f32) -> Range<usize> {
    let total = count as f32 * TIMELINE_TICK_PITCH_PX;
    if !height.is_finite() || !top.is_finite() || height <= 0.0 || total <= height {
        return 0..count;
    }
    let top = top.clamp(0.0, total - height);
    let first = (top / TIMELINE_TICK_PITCH_PX) as usize;
    let last = ((top + height) / TIMELINE_TICK_PITCH_PX).ceil() as usize;
    first.saturating_sub(TICK_MARGIN)..(last + TICK_MARGIN).min(count)
}

/// Maximum Unicode scalar count retained for a timeline tick preview tooltip.
pub const TIMELINE_PREVIEW_MAX_CHARS: usize = 120;
/// Viewport-top slack (px) used when choosing the active timeline tick.
pub const TIMELINE_ACTIVE_SLACK_PX: f32 = 8.0;
/// Minimum user-message tick count required before mounting the timeline rail.
pub const TIMELINE_MIN_ENTRIES: usize = 2;
/// Maximum index distance from the active or hovered tick affected by the focus curve.
pub const TIMELINE_CURVE_RADIUS: f32 = 3.0;
/// Gaussian variance divisor matching `Math.exp(-(d * d) / 1.35)` in `timeline-data.ts`.
pub const TIMELINE_CURVE_VARIANCE: f32 = 1.35;
/// Vertical pitch per timeline tick row (`0.4375rem` / `7px`).
pub const TIMELINE_TICK_PITCH_PX: f32 = 7.0;
/// Width of the right-edge timeline hit rail (`3rem` / `48px`).
pub const TIMELINE_RAIL_WIDTH_PX: f32 = 48.0;
/// Internal right inset of each tick bar inside the rail (`0.375rem` / `6px`).
pub const TIMELINE_RAIL_INSET_PX: f32 = 6.0;
/// Resting tick bar width when the pointer is outside the rail (`0.5rem` / `8px`).
pub const TIMELINE_BAR_BASE_WIDTH_PX: f32 = 8.0;
/// Peak tick bar width when the focus curve returns `1.0` (`1rem` / `16px`).
pub const TIMELINE_BAR_MAX_WIDTH_PX: f32 = 16.0;
/// Thickness of each horizontal timeline tick bar (`0.0625rem` / `1px`).
pub const TIMELINE_BAR_HEIGHT_PX: f32 = 1.0;
/// Duration (ms) a wheel or touch scroll keeps the resting-hidden rail revealed.
pub const TIMELINE_SCROLL_REVEAL_MS: u64 = 900;
/// Maximum viewport height fraction occupied by a clamped timeline rail (`50%`).
pub const TIMELINE_MAX_VIEWPORT_FRACTION: f32 = 0.5;
/// Scroll overflow threshold (px) at or below which the overlay scrollbar stays hidden.
pub const SCROLLBAR_MIN_OFFSET_PX: f32 = 0.5;
/// Minimum vertical scrollbar thumb height (px) for very long transcripts.
pub const SCROLLBAR_MIN_THUMB_HEIGHT_PX: f32 = 24.0;

const PROCESS_NOTIFICATION_PREFIX: &str = "[IMPORTANT: Background process ";

/// Where each message starts, relative to the viewport top (px), by [`TranscriptMessage::id`].
pub type MessageTops = Rc<RefCell<Tops>>;

/// The tops of one drawn chat. A long chat is not listed row by row: a top is looked up in the
/// kept row heights when somebody asks for it.
#[derive(Clone, Debug, Default)]
pub struct Tops {
    listed: HashMap<String, f32>,
    window: Option<(WindowTops, f32)>,
}

impl PartialEq for Tops {
    fn eq(&self, other: &Self) -> bool {
        self.listed == other.listed && self.window.is_none() && other.window.is_none()
    }
}

impl Tops {
    pub fn get(&self, id: &str) -> Option<f32> {
        let listed = self.listed.get(id).copied();
        listed.or_else(|| {
            let (tops, base) = self.window.as_ref()?;
            Some(tops.top_of(id)? + base).filter(|top| top.is_finite())
        })
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    /// Whether every message has a top, the later ones further down.
    pub fn is_complete(&self) -> bool {
        self.listed.is_empty() && self.window.is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.listed.is_empty() && self.window.is_none()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn insert(&mut self, id: String, top: f32) {
        self.listed.insert(id, top);
    }

    /// Adds the top of `id` unless it has one.
    pub(crate) fn add(&mut self, id: &str, top: f32) {
        if !self.listed.contains_key(id) {
            self.listed.insert(id.to_owned(), top);
        }
    }

    /// Lists a long chat whose first row starts `base` below the viewport top.
    pub(crate) fn set_window(&mut self, tops: WindowTops, base: f32) {
        self.listed.clear();
        self.window = Some((tops, base));
    }

    /// First row that was drawn; no earlier one is on screen.
    pub fn first_drawn(&self) -> usize {
        self.window.as_ref().map_or(0, |(tops, _)| tops.first_drawn)
    }

    /// Moves every top by `delta`, after the chat was scrolled.
    pub fn shift(&mut self, delta: f32) {
        self.listed.values_mut().for_each(|top| *top += delta);
        if let Some((_, base)) = &mut self.window {
            *base += delta;
        }
    }
}

/// Single user-prompt tick entry rendered on the right-edge thread timeline rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEntry {
    /// Stable message identifier emitted via `TranscriptAction::JumpToMessage`.
    pub id: String,
    /// Zero-based index of the source message inside the transcript's `messages` slice.
    pub message_index: usize,
    /// Single-line whitespace-collapsed, scalar-truncated preview text for tooltips.
    pub preview: String,
}

/// A prefix of navigation / indexed ticks followed by the loaded prompts.
/// Borrow both slices so drawing or hovering need only visit visible ticks.
#[derive(Clone, Copy)]
pub struct TimelineTicks<'a> {
    pub prefix: &'a [TimelineEntry],
    pub loaded: &'a [TimelineEntry],
}

impl<'a> TimelineTicks<'a> {
    pub(crate) fn len(self) -> usize {
        self.prefix.len() + self.loaded.len()
    }

    pub(crate) fn get(self, index: usize) -> Option<&'a TimelineEntry> {
        self.prefix
            .get(index)
            .or_else(|| self.loaded.get(index.checked_sub(self.prefix.len())?))
    }
}

impl<'a> From<&'a [TimelineEntry]> for TimelineTicks<'a> {
    fn from(loaded: &'a [TimelineEntry]) -> Self {
        Self {
            prefix: &[],
            loaded,
        }
    }
}

/// Vertical scrollbar thumb position and height (px) relative to the top of its track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarGeometry {
    /// Top offset of the thumb clamped to `[0.0, viewport_h - thumb_h]`.
    pub thumb_y: f32,
    /// Rendered thumb height clamped to `[min(24.0, viewport_h), viewport_h]`.
    pub thumb_h: f32,
}

/// Returns `true` when trimmed user text matches Desktop's `PROCESS_NOTIFICATION_RE`
/// (`^\[IMPORTANT: Background process [\s\S]*\]$`).
pub fn is_process_notification(trimmed: &str) -> bool {
    trimmed.starts_with(PROCESS_NOTIFICATION_PREFIX) && trimmed.ends_with(']')
}

/// Collapses whitespace runs into single spaces, trims, and truncates to
/// [`TIMELINE_PREVIEW_MAX_CHARS`] Unicode scalar values (appending `…` when truncated).
pub fn timeline_preview(text: &str) -> String {
    timeline_preview_max(text, TIMELINE_PREVIEW_MAX_CHARS)
}

/// Collapses whitespace runs into single spaces, trims, and truncates to at most
/// `max_chars` Unicode scalar values without splitting multi-byte UTF-8 sequences.
pub fn timeline_preview_max(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let prefix: String = collapsed.chars().take(max_chars - 1).collect();
    let mut out = prefix.trim_end().to_owned();
    out.push('…');
    out
}

/// Derives timeline tick entries from `messages`, keeping non-empty user turns that
/// are not injected background-process notifications.
pub fn derive_timeline_entries(messages: &[TranscriptMessage]) -> Vec<TimelineEntry> {
    let rows = messages.iter().enumerate();
    rows.filter_map(|(row, message)| timeline_entry(row, message))
        .collect()
}

/// The tick of `message`, if it has one.
pub(crate) fn timeline_entry(
    message_index: usize,
    message: &TranscriptMessage,
) -> Option<TimelineEntry> {
    let trimmed = message.content.trim();
    let shown =
        message.role == MessageRole::User && !trimmed.is_empty() && !message.legacy_process_notice;
    shown.then(|| TimelineEntry {
        id: message.id.clone(),
        message_index,
        preview: timeline_preview(trimmed),
    })
}

/// Returns `true` when `a` and `b` represent the same timeline rail (`id` and `preview`).
pub fn same_timeline_entries(a: &[TimelineEntry], b: &[TimelineEntry]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(lhs, rhs)| lhs.id == rhs.id && lhs.preview == rhs.preview)
}

fn focus_curve(distance: f32) -> f32 {
    if !distance.is_finite() || distance.abs() > TIMELINE_CURVE_RADIUS {
        return 0.0;
    }
    let weight = (-(distance * distance) / TIMELINE_CURVE_VARIANCE).exp();
    if weight.is_finite() {
        weight.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Computes the normalized Gaussian focus-curve width factor in `[0.5, 1.0]` for tick `index`.
///
/// The active tick always retains its maximum (`1.0`), and finite `hover_index` values
/// expand neighboring ticks symmetrically within [`TIMELINE_CURVE_RADIUS`].
pub fn timeline_bar_width(index: usize, active_index: usize, hover_index: Option<f32>) -> f32 {
    let active_dist = (index as f64 - active_index as f64) as f32;
    let hover_weight = hover_index
        .filter(|h| h.is_finite())
        .map_or(0.0, |h| focus_curve((index as f64 - f64::from(h)) as f32));
    (0.5 + 0.5 * focus_curve(active_dist).max(hover_weight)).clamp(0.5, 1.0)
}

/// Computes the rendered tick bar width (px) in `[TIMELINE_BAR_BASE_WIDTH_PX, TIMELINE_BAR_MAX_WIDTH_PX]`.
pub fn timeline_bar_width_px(index: usize, active_index: usize, hover_index: Option<f32>) -> f32 {
    (timeline_bar_width(index, active_index, hover_index) * TIMELINE_BAR_MAX_WIDTH_PX)
        .clamp(TIMELINE_BAR_BASE_WIDTH_PX, TIMELINE_BAR_MAX_WIDTH_PX)
}

/// Selects the last tick whose finite viewport-relative top offset is `<= slack`,
/// falling back to the first rendered tick or `0` when none are measured.
pub fn active_timeline_index(offsets: &[Option<f32>], slack: f32) -> usize {
    let slack = if slack.is_finite() { slack } else { 0.0 };
    let mut active = None;
    let mut first_rendered = None;
    for (index, maybe_offset) in offsets.iter().enumerate() {
        let Some(offset) = (*maybe_offset).filter(|v| v.is_finite()) else {
            continue;
        };
        if first_rendered.is_none() {
            first_rendered = Some(index);
        }
        if offset <= slack {
            active = Some(index);
        }
    }
    active.or(first_rendered).unwrap_or(0)
}

/// Returns `true` when the thread timeline rail should mount for `entry_count`.
pub const fn should_show_timeline(entry_count: usize, hide_timeline: bool) -> bool {
    !hide_timeline && entry_count >= TIMELINE_MIN_ENTRIES
}

/// Returns the clamped timeline rail height (px): `min(entry_count * 7.0, viewport_h * 0.5)`.
pub fn timeline_rail_height_px(entry_count: usize, viewport_h: f32) -> f32 {
    if entry_count == 0 || !viewport_h.is_finite() || viewport_h <= 0.0 {
        return 0.0;
    }
    let natural = entry_count as f32 * TIMELINE_TICK_PITCH_PX;
    let cap = viewport_h * TIMELINE_MAX_VIEWPORT_FRACTION;
    if natural.is_finite() {
        natural.min(cap).max(0.0)
    } else {
        cap.max(0.0)
    }
}

/// Computes overlay vertical scrollbar thumb geometry for a non-negative scroll offset
/// `offset_y` (in GPUI, `-design(handle.offset().y)`).
///
/// Returns `None` when `max_offset_y <= 0.5`, `viewport_h <= 0.0`, or either is non-finite.
pub fn scrollbar_geometry(
    offset_y: f32,
    max_offset_y: f32,
    viewport_h: f32,
) -> Option<ScrollbarGeometry> {
    if !max_offset_y.is_finite()
        || !viewport_h.is_finite()
        || max_offset_y <= SCROLLBAR_MIN_OFFSET_PX
        || viewport_h <= 0.0
    {
        return None;
    }
    let scroll_y = if offset_y.is_finite() {
        offset_y.clamp(0.0, max_offset_y)
    } else {
        0.0
    };
    let min_h = SCROLLBAR_MIN_THUMB_HEIGHT_PX.min(viewport_h);
    let content_h = viewport_h + max_offset_y;
    let raw_h = if content_h.is_finite() && content_h > 0.0 {
        viewport_h * (viewport_h / content_h)
    } else {
        min_h
    };
    let thumb_h = raw_h.clamp(min_h, viewport_h);
    let travel = (viewport_h - thumb_h).max(0.0);
    let thumb_y = if travel <= 0.0 {
        0.0
    } else {
        (scroll_y / max_offset_y * travel).clamp(0.0, travel)
    };
    Some(ScrollbarGeometry { thumb_y, thumb_h })
}

/// Maps a thumb top offset `thumb_y` linearly onto a non-negative scroll offset in `[0.0, max_offset_y]`.
pub fn offset_from_thumb_y(thumb_y: f32, max_offset_y: f32, viewport_h: f32, thumb_h: f32) -> f32 {
    if !max_offset_y.is_finite()
        || max_offset_y <= SCROLLBAR_MIN_OFFSET_PX
        || !viewport_h.is_finite()
        || viewport_h <= 0.0
        || !thumb_h.is_finite()
        || !thumb_y.is_finite()
    {
        return 0.0;
    }
    let travel = (viewport_h - thumb_h.clamp(0.0, viewport_h)).max(0.0);
    if travel <= 0.0 {
        return 0.0;
    }
    (thumb_y.clamp(0.0, travel) / travel * max_offset_y).clamp(0.0, max_offset_y)
}

/// Maps a pointer `track_y` click coordinate (centering the thumb on `track_y`) onto `[0.0, max_offset_y]`.
pub fn offset_from_track_y(track_y: f32, max_offset_y: f32, viewport_h: f32, thumb_h: f32) -> f32 {
    if !track_y.is_finite() || !thumb_h.is_finite() {
        return 0.0;
    }
    offset_from_thumb_y(track_y - thumb_h * 0.5, max_offset_y, viewport_h, thumb_h)
}
