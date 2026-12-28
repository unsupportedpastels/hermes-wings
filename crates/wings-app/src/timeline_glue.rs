//! App-layer wiring for the overlay vertical scrollbar and right-edge thread
//! timeline rail (`QA-9` Part 2).
//!
//! Keeps [`crate::workspace`], [`super`], and [`crate::prefs::prefs_aux`] within
//! their 800-LOC budgets while owning:
//! - viewport wrapping around the block-layout transcript scroll host (keeping
//!   `stage.children.get(1)` as the composer dock footer),
//! - `TranscriptAction::JumpToMessage` interception without editing
//!   `workspace_actions.rs`,
//! - [`TranscriptFollowState::jump_to_offset`] (disarms bottom-follow `pinned`),
//! - epoch-stamped, owner-scoped `900 ms` wheel/drag reveal (never triggered by
//!   streaming auto-follow), and
//! - single-read startup decoding + live guest sync for `hideThreadTimeline`.

use std::rc::Rc;
use std::time::Duration;
use wings_ui::scale::{design, px};

use gpui::{
    App, AvailableSpace, Bounds, ContentMask, Context, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels,
    ScrollEvent, ScrollHandle, Stateful, Style, Styled, Task, WeakEntity, Window, div, point, size,
};
use serde_json::{Map, Value};
use wings_transcript::model::{TranscriptAction, TranscriptState};
use wings_transcript::timeline::{
    TIMELINE_LAYER_PRIORITY, TIMELINE_RIGHT_OFFSET_PX, build_timeline_rail_content,
};
use wings_transcript::timeline_data::{TIMELINE_ACTIVE_SLACK_PX, TIMELINE_SCROLL_REVEAL_MS};
use wings_transcript::{
    MessageTops, TimelineEntries, TimelineEntry, TimelineState, Tops, active_timeline_index,
    render_overlay_scrollbar,
};
use wings_ui::{PortalAccent, Theme};

use super::TranscriptFollowState;
use crate::live_project::subagent_sidebar_sync as sss;
use crate::prefs::{self, UiPrefs};
use crate::workspace::{ConnectionMode, WingsWorkspace, workspace_panes};

/// Duration a wheel or scrollbar-drag gesture keeps resting-hidden overlays visible.
pub(crate) const SCROLL_REVEAL_DURATION: Duration =
    Duration::from_millis(TIMELINE_SCROLL_REVEAL_MS);

/// Retains a compile-time reference to `subagent_sidebar_sync::load_startup_bundle`
/// without issuing a duplicate disk read of `wings-prefs.json` at startup.
const _: fn(bool) -> sss::StartupPrefsTuple = sss::load_startup_bundle;

/// Capture the displayed view, not whichever window last selected a client tab.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    generation: u64,
    scope: wings_protocol::core::history::timeline::Scope,
}

impl Owner {
    fn displayed(ws: &WingsWorkspace, cx: &App) -> Option<Self> {
        let client = &cx.try_global::<crate::globals::ProtocolClientGlobal>()?.0;
        let scope = client.timeline_scope(ws.live.last_timeline_rev?.0)?;
        if !ws.is_live_mode()
            || ws.workspace.active_session_id.as_ref()? != &scope.session
            || (!ws.live.multi_window_pinned
                && client.tabs.get(client.selected)?.view_id != scope.view)
        {
            return None;
        }
        Some(Self {
            generation: ws.live.connection_generation,
            scope,
        })
    }

    fn current(&self, client: &wings_protocol::core::Client, generation: u64) -> bool {
        self.generation == generation
            && client.timeline_scope(self.scope.view).as_ref() == Some(&self.scope)
    }
}

#[path = "timeline_actions.rs"]
pub(crate) mod actions;
#[path = "timeline_display.rs"]
pub(crate) mod display;
#[path = "timeline_navigation.rs"]
pub(crate) mod navigation;

/// Identity of the active transcript scope; any transition resets reveal state and tops.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TimelineScope {
    conn_gen: u64,
    mode: ConnectionMode,
    profile: String,
    session_id: Option<String>,
    tab_id: Option<String>,
}

impl TimelineScope {
    fn capture(ws: &WingsWorkspace) -> Self {
        Self {
            conn_gen: ws.live.connection_generation,
            mode: ws.connection_mode,
            profile: ws.workspace.active_profile.clone(),
            session_id: ws.workspace.active_session_id.clone(),
            tab_id: ws.shell.active_tab().map(|t| t.id.clone()),
        }
    }
}

/// Deterministic, epoch-stamped state machine for the `900 ms` wheel/drag reveal timer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RevealController {
    epoch: u64,
    revealed: bool,
    dragging: bool,
}

impl RevealController {
    /// Returns `true` while overlays are revealed by a recent wheel or active drag.
    pub(crate) const fn is_revealed(&self) -> bool {
        self.revealed
    }

    /// Returns the current monotonic reveal generation token.
    pub(crate) const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Records a vertical wheel/trackpad scroll gesture.
    ///
    /// Returns `(visibility_changed, Some(epoch))` to schedule a fresh `900 ms` hide
    /// timer (or `None` while a thumb drag holds the overlays open).
    pub(crate) fn on_wheel(&mut self) -> (bool, Option<u64>) {
        self.epoch = self.epoch.wrapping_add(1);
        let changed = !self.revealed;
        self.revealed = true;
        (changed, (!self.dragging).then_some(self.epoch))
    }

    /// Records a scrollbar thumb drag transition.
    ///
    /// Entering drag cancels any pending hide timer and holds overlays visible; leaving
    /// drag schedules a fresh `900 ms` hide timer carrying the returned epoch.
    pub(crate) fn on_drag_state(&mut self, dragging: bool) -> (bool, Option<u64>) {
        if dragging == self.dragging {
            return (false, None);
        }
        self.dragging = dragging;
        self.epoch = self.epoch.wrapping_add(1);
        let changed = !self.revealed;
        self.revealed = true;
        (changed, (!dragging).then_some(self.epoch))
    }

    /// Clears `revealed` only when `epoch` matches the active generation and not dragging.
    pub(crate) fn confirm_hide(&mut self, epoch: u64) -> bool {
        if self.epoch != epoch || self.dragging || !self.revealed {
            return false;
        }
        self.revealed = false;
        true
    }

    /// Clears reveal and drag flags and advances the epoch to invalidate pending timers.
    pub(crate) fn reset(&mut self) -> bool {
        self.epoch = self.epoch.wrapping_add(1);
        let changed = self.revealed || self.dragging;
        (self.revealed, self.dragging) = (false, false);
        changed
    }
}

/// Owner-scoped controller held by [`WingsWorkspace`] for timeline scope and reveal.
#[derive(Debug, Default)]
pub(crate) struct TimelineController {
    /// Generation-stamped `900 ms` wheel/drag reveal state machine.
    pub(crate) reveal: RevealController,
    hide_task: Option<Task<()>>,
    scope: Option<TimelineScope>,
    landing: Option<Pixels>,
    navigation: navigation::Navigation,
}

impl TimelineController {
    /// Cancels any pending reveal timer, clears stale measured tops, and resets overlay
    /// state on scope/preset transitions while preserving `transcript.hide_timeline`.
    pub(crate) fn reset(&mut self, transcript: &TranscriptState) {
        transcript.selection.clear();
        self.reset_overlays(transcript);
    }

    fn reset_overlays(&mut self, transcript: &TranscriptState) {
        self.landing = None;
        self.hide_task = None;
        let _ = self.reveal.reset();
        transcript.message_tops.borrow_mut().clear();
        *transcript.message_tops_scope.borrow_mut() = None;
        transcript.scrollbar.reset();
        transcript.timeline.reset();
        transcript
            .timeline
            .set_hide_timeline(transcript.hide_timeline);
    }
}

/// Returns the shared [`MessageTops`] map owned by [`TranscriptState`].
pub(crate) fn message_tops(ws: &WingsWorkspace) -> &MessageTops {
    &ws.workspace.transcript.message_tops
}

impl TranscriptFollowState {
    /// Scrolls `scroll` to the non-negative scroll-top `target_y` (clamped to
    /// `[0.0, max_y]` and written as `offset.y = -clamped`), cancelling pending
    /// bottom-follow and disarming `pinned` so streaming never yanks back to bottom.
    ///
    /// Returns `false` without mutating state when `target_y` is non-finite.
    pub(crate) fn jump_to_offset(&mut self, scroll: &ScrollHandle, target_y: f32) -> bool {
        if !target_y.is_finite() {
            return false;
        }
        let raw_max_y = design(scroll.max_offset().y);
        let max_y = if raw_max_y.is_finite() && raw_max_y > 0.0 {
            raw_max_y
        } else {
            0.0
        };
        let clamped = target_y.clamp(0.0, max_y);
        let next_offset_y = if clamped == 0.0 { 0.0 } else { -clamped };
        let cur_x = scroll.offset().x;
        (self.pending_bottom, self.arm_bottom, self.pinned) = (false, false, false);
        (self.last_offset_y, self.last_max_y) = (next_offset_y, max_y);
        scroll.set_offset(point(cur_x, px(next_offset_y)));
        self.sync_pin();
        true
    }
}

/// Decodes `hide_thread_timeline` from a raw `wings-prefs.json` map when present and valid.
pub(crate) fn decode_hide_timeline(raw: &Map<String, Value>) -> Option<bool> {
    raw.get(prefs::HIDE_THREAD_TIMELINE_KEY)
        .and_then(prefs::prefs_aux::parse_hide_thread_timeline_write)
}

/// Loads startup UI preferences, accent, autopredict flag, hidden status items, and
/// `hide_thread_timeline` from a single [`prefs::load_startup_bundle`] disk read.
pub(crate) fn load_startup_bundle(
    no_preset: bool,
    transcript: &mut TranscriptState,
) -> sss::StartupPrefsTuple {
    if !no_preset {
        transcript
            .timeline
            .set_hide_timeline(transcript.hide_timeline);
        return (UiPrefs::default(), PortalAccent::default(), true, None);
    }
    let b = prefs::load_startup_bundle();
    let raw = &b.raw;
    let acc = raw.get(prefs::PORTAL_ACCENT_KEY).and_then(Value::as_str);
    let accent = acc.and_then(prefs::parse_portal_accent).unwrap_or_default();
    let ap = raw
        .get(prefs::COMPOSER_AUTOPREDICT_KEY)
        .and_then(prefs::prefs_aux::parse_composer_autopredict_write);
    if let Some(hide) = decode_hide_timeline(raw) {
        transcript.hide_timeline = hide;
    }
    transcript
        .timeline
        .set_hide_timeline(transcript.hide_timeline);
    (b.ui, accent, ap.unwrap_or(true), b.hidden_status_items)
}

/// Applies an inbound `hermes.desktop.hideThreadTimeline` toggle to the workspace
/// immediately without emitting theme-change notifications.
pub(crate) fn apply_hide_pref(
    ws: &mut WingsWorkspace,
    hide: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    let tr = &mut ws.workspace.transcript;
    let field_changed = tr.hide_timeline != hide;
    tr.hide_timeline = hide;
    let state_changed = tr.timeline.set_hide_timeline(hide);
    if !hide && ws.timeline.reveal.is_revealed() {
        let _ = tr.timeline.set_revealed(true);
    }
    if field_changed || state_changed {
        cx.notify();
    }
}

fn apply_revealed(tr: &TranscriptState, revealed: bool) -> bool {
    let sb = tr.scrollbar.set_revealed(revealed);
    let tl = tr.timeline.set_revealed(revealed && !tr.hide_timeline);
    sb || tl
}

fn schedule_hide(ws: &mut WingsWorkspace, epoch: u64, cx: &mut Context<WingsWorkspace>) {
    ws.timeline.hide_task = Some(cx.spawn(async move |weak, cx| {
        cx.background_executor().timer(SCROLL_REVEAL_DURATION).await;
        let _ = weak.update(cx, |this, cx| {
            if this.timeline.reveal.epoch() == epoch {
                this.timeline.hide_task = None;
            }
            if this.timeline.reveal.confirm_hide(epoch) {
                let _ = apply_revealed(&this.workspace.transcript, false);
                cx.notify();
            }
        });
    }));
}

/// A jump to the first tick is not an upward scroll. Ignore repeated layout
/// checks at that position until the reader scrolls again.
pub(super) fn at_landing(ws: &mut WingsWorkspace) -> bool {
    let y = ws.transcript_scroll.offset().y;
    ws.timeline.landing.take_if(|at| *at != y);
    ws.timeline.landing.is_some()
}

/// Triggers the `900 ms` scroll reveal for a user wheel/trackpad gesture.
pub(crate) fn on_wheel_reveal(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    ws.timeline.landing = None;
    let (_, next_epoch) = ws.timeline.reveal.on_wheel();
    let visual = apply_revealed(&ws.workspace.transcript, true);
    match next_epoch {
        Some(epoch) => schedule_hide(ws, epoch, cx),
        None => ws.timeline.hide_task = None,
    }
    if visual {
        cx.notify();
    }
}

// Tearing out a twin can rename this strip's key from view-N back to the
// stored ID. Only the still-opening, pinned view can accept that rename.
fn rekeyed_on_resume(ws: &WingsWorkspace, old: &TimelineScope, current: &TimelineScope) -> bool {
    let Some((view, _, _)) = ws.live.last_timeline_rev else {
        return false;
    };
    ws.live.multi_window_pinned
        && ws.live.copy_scope.pending
        && old.tab_id == Some(format!("view-{view}"))
        && current.tab_id == current.session_id
        && current
            .tab_id
            .as_ref()
            .and_then(|id| ws.live.tab_view_ids.get(id))
            == Some(&view)
}

/// Synchronizes scope-change resets, hide preference, and thumb-drag reveal during render.
pub(crate) fn sync_for_render(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let current = TimelineScope::capture(ws);
    if let Some(old) = ws.timeline.scope.as_ref().filter(|old| **old != current) {
        // The rail, its targets and its timer always belong to the old mode.
        // Only a live text range can span a mode change in the same chat.
        if old.conn_gen == current.conn_gen
            && old.profile == current.profile
            && old.session_id == current.session_id
            && (old.tab_id == current.tab_id || rekeyed_on_resume(ws, old, &current))
            && crate::live_client::resume_selection::reading(ws)
        {
            ws.timeline.reset_overlays(&ws.workspace.transcript);
        } else {
            ws.timeline.reset(&ws.workspace.transcript);
        }
        ws.timeline.scope = Some(current);
        return;
    }
    ws.timeline.scope = Some(current);
    let visible = ws.shell.active_nav.is_native()
        && !ws.show_connect()
        && !ws.workspace.transcript.messages.is_empty();
    let tr = &ws.workspace.transcript;
    tr.timeline.set_hide_timeline(tr.hide_timeline);
    if !visible {
        ws.timeline.hide_task = None;
        let _ = ws.timeline.reveal.reset();
        let _ = apply_revealed(tr, false);
        if tr.messages.is_empty() {
            message_tops(ws).borrow_mut().clear();
            *tr.message_tops_scope.borrow_mut() = None;
        }
        return;
    }
    let dragging = tr.scrollbar.is_dragging();
    let (_, schedule_epoch) = ws.timeline.reveal.on_drag_state(dragging);
    if dragging {
        ws.timeline.hide_task = None;
    }
    let _ = apply_revealed(tr, ws.timeline.reveal.is_revealed());
    if let Some(epoch) = schedule_epoch {
        schedule_hide(ws, epoch, cx);
    }
}

/// Selects the active timeline tick index for `entries` from measured `tops`.
pub(crate) fn compute_active_index(
    entries: &[TimelineEntry],
    tops: &Tops,
    following_bottom: bool,
) -> usize {
    if entries.is_empty() {
        return 0;
    }
    if following_bottom {
        return entries.len() - 1;
    }
    if tops.is_complete() {
        let above = |e: &TimelineEntry| {
            let top = tops.get(&e.id);
            top.is_some_and(|top| top <= TIMELINE_ACTIVE_SLACK_PX)
        };
        return entries.partition_point(above).saturating_sub(1);
    }
    let offsets: Vec<Option<f32>> = entries.iter().map(|e| tops.get(&e.id)).collect();
    active_timeline_index(&offsets, TIMELINE_ACTIVE_SLACK_PX)
}

/// Returns `true` when a vertical scroll tick pushes further past an already-clamped edge.
///
/// Bottom clamping requires `following_bottom` so deliberate downward scroll while unpinned
/// at distance `0` can still propagate and re-pin auto-follow.
pub(crate) fn is_clamped_edge_scroll(
    dy: f32,
    cur_y: f32,
    max_y: f32,
    following_bottom: bool,
) -> bool {
    dy.is_finite()
        && dy != 0.0
        && cur_y.is_finite()
        && max_y.is_finite()
        && max_y >= 0.0
        && ((dy < 0.0 && cur_y <= -max_y && following_bottom) || (dy > 0.0 && cur_y >= 0.0))
}

/// Zero-size overlay sentinel mounted after `scroll` so the timeline rail resolves its
/// `active_index` from current-frame `message_tops` during prepaint and draws via
/// `window.defer_draw` without scheduling a follow-up `cx.notify()`.
struct TimelineRailOverlay {
    scroll: ScrollHandle,
    entries: TimelineEntries,
    owner: Option<Owner>,
    rail_generation: u64,
    prefix: Rc<Vec<TimelineEntry>>,
    positions: Rc<std::collections::HashMap<String, usize>>,
    selected: Option<TimelineEntries>,
    tops: MessageTops,
    state: TimelineState,
    following: bool,
    theme: Theme,
    weak: WeakEntity<WingsWorkspace>,
}

impl Element for TimelineRailOverlay {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(px(0.0).into(), px(0.0).into()),
            flex_shrink: 0.0,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.state.hide_timeline() || self.entries.len() + self.prefix.len() < 2 {
            return;
        }
        let bounds = self.scroll.bounds();
        let (w, h) = (design(bounds.size.width), design(bounds.size.height));
        if !w.is_finite() || !h.is_finite() || h <= 0.0 || w <= TIMELINE_RIGHT_OFFSET_PX {
            return;
        }
        self.state.set_pane_height(h);
        let cb = bind_transcript_cb_weak(self.weak.clone(), self.owner.clone());
        let outer = self.entries.with(|entries| {
            let active = if let Some(selected) = &self.selected {
                selected.with(|shown| {
                    let active = compute_active_index(shown, &self.tops.borrow(), false);
                    shown
                        .get(..=active)
                        .and_then(|range| {
                            range
                                .iter()
                                .rev()
                                .find_map(|e| self.positions.get(&e.id).copied())
                        })
                        .unwrap_or(0)
                })
            } else {
                compute_active_index(entries, &self.tops.borrow(), self.following)
                    + self.prefix.len()
            };
            let _ = self.state.set_active_index(active);
            let ticks = wings_transcript::timeline_data::TimelineTicks {
                prefix: &self.prefix,
                loaded: entries,
            };
            build_timeline_rail_content(ticks, &self.state, &self.theme, cb)
        });
        let Some(outer) = outer else {
            return;
        };
        let rail_w = px((w - TIMELINE_RIGHT_OFFSET_PX).max(0.0));
        let mut el = outer
            .id(("thread-timeline-scope", self.rail_generation as usize))
            .w(rail_w)
            .h(bounds.size.height)
            .into_any_element();
        el.layout_as_root(
            size(
                AvailableSpace::Definite(rail_w),
                AvailableSpace::Definite(bounds.size.height),
            ),
            window,
            cx,
        );
        window.defer_draw(
            el,
            bounds.origin,
            TIMELINE_LAYER_PRIORITY,
            Some(ContentMask { bounds }),
        );
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

/// Wraps `forward` so [`TranscriptAction::JumpToMessage`] routes to `on_jump` while
/// every other [`TranscriptAction`] is forwarded unchanged.
pub(crate) fn wrap_transcript_action<J, F>(
    on_jump: J,
    forward: F,
) -> impl Fn(TranscriptAction, &mut Window, &mut App) + 'static
where
    J: Fn(String, &mut Window, &mut App) + 'static,
    F: Fn(TranscriptAction, &mut Window, &mut App) + 'static,
{
    move |action, window, cx| match action {
        TranscriptAction::JumpToMessage(id) => on_jump(id, window, cx),
        other => forward(other, window, cx),
    }
}

fn bind_transcript_cb_weak(
    weak_jump: WeakEntity<WingsWorkspace>,
    owner: Option<Owner>,
) -> impl Fn(TranscriptAction, &mut Window, &mut App) + 'static + use<> {
    let weak_fwd = weak_jump.clone();
    wrap_transcript_action(
        move |id, _window, cx| {
            let _ = weak_jump.update(cx, |ws, cx| {
                if let Some(owner) = &owner {
                    navigation::click(ws, owner, &id, cx);
                } else if jump_to_message(ws, &id, cx) {
                    ws.timeline.landing = Some(ws.transcript_scroll.offset().y);
                }
            });
        },
        move |action, window, cx| {
            let _ = weak_fwd.update(cx, |ws, cx| {
                ws.handle_transcript_action_in(action, window, cx);
            });
        },
    )
}

/// Builds the workspace transcript callback wrapper that intercepts `JumpToMessage` and
/// forwards every other action to [`WingsWorkspace::handle_transcript_action_in`].
#[cfg(test)]
pub(crate) fn bind_transcript_cb(
    cx: &Context<WingsWorkspace>,
) -> impl Fn(TranscriptAction, &mut Window, &mut App) + 'static + use<> {
    bind_transcript_cb_weak(cx.weak_entity(), None)
}

/// Jumps the transcript to the measured top of `message_id` (minus `8px` slack) and
/// disarms bottom-follow pinning. Returns `true` when applied.
pub(crate) fn jump_to_message(
    ws: &mut WingsWorkspace,
    message_id: &str,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if message_id.is_empty() {
        return false;
    }
    let Some(rel_top) = message_tops(ws)
        .borrow()
        .get(message_id)
        .filter(|v| v.is_finite())
    else {
        return false;
    };
    let raw_off = design(ws.transcript_scroll.offset().y);
    let scroll_top = if raw_off.is_finite() {
        (-raw_off).max(0.0)
    } else {
        0.0
    };
    let target_y = (scroll_top + rel_top - TIMELINE_ACTIVE_SLACK_PX).max(0.0);
    if !ws
        .transcript_follow
        .jump_to_offset(&ws.transcript_scroll, target_y)
    {
        return false;
    }
    let tr = &ws.workspace.transcript;
    if !tr.hide_timeline {
        let entries = TimelineEntries::of(&tr.messages);
        let found = entries.with(|all| all.iter().position(|e| e.id == message_id));
        if let Some(idx) = found {
            let _ = tr.timeline.set_active_index(idx);
        }
    }
    if super::hold::can_auto_scroll(ws) {
        ws.workspace.composer.scrolled_up =
            !ws.transcript_follow.is_following_bottom() || ws.transcript_pill.is_visible();
    }
    cx.notify();
    true
}

/// Renders the transcript inside `scroll`, attaches the vertical wheel-reveal listener,
/// and mounts the persisted overlay scrollbar and timeline rail inside a `.relative()`
/// wrapper so `stage.children.get(1)` remains the composer dock footer.
pub(crate) fn build_viewport(
    ws: &WingsWorkspace,
    scroll: Stateful<Div>,
    bottom_pad_px: f32,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let tr = &ws.workspace.transcript;
    let hide = tr.hide_timeline;
    tr.timeline.set_hide_timeline(hide);
    let transcript = workspace_panes::build_transcript(ws, theme, cx);
    let rail = if hide {
        None
    } else {
        let entries = TimelineEntries::of(navigation::live(ws));
        let owner = ws.timeline.navigation.owner.clone();
        let prefix = ws.timeline.navigation.prefix.clone();
        if entries.len() + prefix.len() < 2 {
            if entries.len() == 1 {
                let _ = tr.timeline.set_active_index(0);
            }
            None
        } else {
            let following =
                super::hold::can_auto_scroll(ws) && ws.transcript_follow.is_following_bottom();
            Some(TimelineRailOverlay {
                scroll: ws.transcript_scroll.clone(),
                entries,
                owner,
                prefix,
                rail_generation: ws.timeline.navigation.generation,
                positions: ws.timeline.navigation.positions.clone(),
                selected: navigation::historical(ws).then(|| TimelineEntries::of(&tr.messages)),
                tops: Rc::clone(message_tops(ws)),
                state: tr.timeline.clone(),
                following,
                theme: *theme,
                weak: cx.weak_entity(),
            })
        }
    };
    let weak = cx.weak_entity();
    let weak_clamp = weak.clone();
    let sh = ws.transcript_scroll.clone();
    let transcript = transcript.on_scroll(move |event: &ScrollEvent, window, cx| {
        let dy = design(event.delta.pixel_delta(window.line_height()).y);
        let cur_y = design(sh.offset().y);
        let max_y = design(sh.max_offset().y);
        let Some(workspace) = weak_clamp.upgrade() else {
            return;
        };
        let ws = workspace.read(cx);
        let following = ws.transcript_follow.is_following_bottom();
        // Test the starting edge before the parent scroll handler moves the viewport.
        // A tick merely landing here mid-drag still waits for release.
        const WHEEL_EDGE_PX: f32 = 48.0;
        if dy.is_finite()
            && dy > 0.0
            && cur_y >= -WHEEL_EDGE_PX
            && event.source == gpui::ScrollSource::Pointer
            && !event.modifiers.control
            && !following
            && ws.workspace.transcript.scrollbar.is_dragging()
            && !navigation::historical(ws)
        {
            workspace.update(cx, super::older::held_wheel);
        } else if dy.is_finite() && ((dy > 0.0 && cur_y >= 0.0) || (dy < 0.0 && cur_y <= -max_y)) {
            workspace.update(cx, |ws, cx| navigation::edge(ws, dy, cx));
        }
        if is_clamped_edge_scroll(dy, cur_y, max_y, following) {
            cx.stop_propagation();
        }
    });
    let scroll = scroll
        .pb(px(bottom_pad_px))
        .on_scroll(move |event: &ScrollEvent, window, cx| {
            let dy = design(event.delta.pixel_delta(window.line_height()).y);
            if dy.is_finite() && dy != 0.0 {
                let _ = weak.update(cx, on_wheel_reveal);
            }
        })
        .child(transcript);
    let last = 2 + usize::from(rail.is_some());
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .with_dynamic_prepaint_order(move |_, _| std::iter::once(last).chain(0..last).collect())
        .child(scroll)
        .children(rail)
        .child(render_overlay_scrollbar(
            &ws.transcript_scroll,
            &tr.scrollbar,
            theme,
        ))
        .child(super::older::ScrollHold::new(ws))
}

#[cfg(test)]
#[path = "timeline_window_tests.rs"]
mod window_tests;

#[cfg(test)]
#[path = "timeline_glue_tests.rs"]
mod tests;
