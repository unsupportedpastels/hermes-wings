//! Owner-scoped active canonical group chat room controller and fenced RPCs (`QA-8` Part 3).
//!
//! All state lives inside [`super::GroupChatController`] (zero global statics) and is cleared on
//! disconnect, profile switch, room disband, or explicit close. Async replies and poll ticks are
//! fenced by connection generation, sidebar epoch, scope generation, and monotonic `room_gen`.

use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext, Context, Entity, Focusable, Pixels, Point, Task, Window};
use wings_composer::model::ComposerState;
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings;
use wings_protocol::groups::{CanonicalRoom, CanonicalRoomMember};
use wings_protocol::groups_room::{
    CanonicalDriverStatus, CanonicalPendingAction, CanonicalRoomContext, CanonicalRoomEvent,
    PausedDiscussion, parse_canonical_group_key, paused_discussions,
};
use wings_protocol::groups_status::{RoomLive, RoomLog};
use wings_shell::model::NavDestination;

use super::room_view::history::RoomPart;
use super::room_view::overview::ItemsCache;
use super::room_view::settings::RoomSettings;
use super::room_view::{RoomReply, StickyScroll, keep_draft, refresh_mentions, restore_draft};
use super::rpc::{FlightFence, fence_for, is_scope_stale};
use super::{
    GroupChatController, is_offline_workspace, is_test_isolated, norm_conn, sync_sidebar_flag,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_dialog::SingleFlightSlot;
use crate::workspace_mutations::norm_profile;

#[path = "group_chat_room_actions.rs"]
mod actions;
#[path = "group_chat_feed.rs"]
mod feed;
#[path = "group_chat_send.rs"]
pub(super) mod send;
#[path = "group_chat_send_journal.rs"]
pub(super) mod send_journal;

use actions::update_room_context_unguarded;
pub(super) use actions::{act_room_approval, continue_room, rename_room};
#[cfg(test)]
pub(super) use actions::{act_room_approval_unguarded, continue_room_unguarded};
use send::InFlightSend;
pub(crate) use send::deliver_dictation;
pub(super) use send::{reload_journal, send_room_message, stop_room};
#[cfg(test)]
pub(super) use send::{send_room_message_unguarded, stop_room_unguarded};
pub(crate) use send_journal::{HeldDraft, PreparedSend};

pub(crate) use feed::poll_active_room_if_due;
use feed::{drain_group_changes, schedule_poll};
#[cfg(test)]
pub(super) use feed::{drain_group_changes_unguarded, fetch_room_log, fetch_room_state};
pub(super) use feed::{
    fetch_room_log_unguarded, fetch_room_state_unguarded, read_after_change, refresh_active_room,
};

const POLL_ACTIVE_INTERVAL: Duration = Duration::from_secs(2);
const POLL_IDLE_INTERVAL: Duration = Duration::from_secs(5);
/// A gateway that pushes `groups.changed` is read again this often, in case a push was lost.
const POLL_BACKSTOP_INTERVAL: Duration = Duration::from_secs(60);

/// Metadata snapshot synced from `groups.state` for the active canonical room.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RoomStateMeta {
    pub(crate) latest_seq: Option<u64>,
    pub(crate) authority_epoch: Option<u64>,
    pub(crate) context: Option<CanonicalRoomContext>,
    pub(crate) driver_status: Option<CanonicalDriverStatus>,
    pub(crate) loaded: bool,
    /// The gateway pushes this room's changes.
    pub(crate) pushes: bool,
}

/// Owner-scoped state for the currently opened canonical (or legacy-notice) group chat room.
pub(crate) struct ActiveGroupRoom {
    pub(crate) room_key: String,
    pub(crate) connection_id: String,
    pub(crate) profile: String,
    pub(crate) room_id: String,
    pub(crate) is_canonical: bool,
    pub(crate) unsupported_notice: Option<String>,
    pub(crate) room: Option<CanonicalRoom>,
    pub(crate) state_meta: RoomStateMeta,
    pub(crate) events: Vec<CanonicalRoomEvent>,
    pub(crate) last_seq: u64,
    pub(crate) loading: bool,
    pub(crate) sending: bool,
    pub(crate) stopping: bool,
    pub(crate) action_busy: bool,
    pub(crate) pending_send: Option<PreparedSend>,
    pub(crate) restored_pending: bool,
    pub(crate) editing_send: Option<String>,
    pub(crate) delivered_send: Option<String>,
    pub(crate) journal_restored: bool,
    pub(crate) journal_error: Option<String>,
    pub(crate) send_hint: Option<String>,
    pub(crate) held_draft: Option<HeldDraft>,
    /// Dictated words that settled while a send was in flight (`room-composer-claim.ts:81-116`).
    pub(crate) held_dictation: String,
    pub(crate) draft_thread: Option<String>,
    pub(crate) stop_intent: Option<String>,
    pub(crate) in_flight_send: Option<InFlightSend>,
    pub(crate) draft: String,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) discard: Option<CanonicalPendingAction>,
    pub(crate) reply: Option<RoomReply>,
    pub(crate) settings: Option<RoomSettings>,
    /// Where its `...` menu is open.
    pub(crate) menu_at: Option<Point<Pixels>>,
    /// The `@` list of its message box.
    pub(crate) mentions: ComposerState,
    /// Each new set of candidates retires presses on the previous rows.
    pub(super) mention_gen: u64,
    pub(crate) room_gen: u64,
    pub(crate) state_flight: SingleFlightSlot,
    pub(crate) log_flight: SingleFlightSlot,
    pub(crate) send_flight: SingleFlightSlot,
    pub(crate) action_flight: SingleFlightSlot,
    pub(crate) last_poll_at: Option<Instant>,
    pub(super) input_owner: RoomFence,
    pub(crate) composer: Option<Entity<ComposerInput>>,
    pub(crate) poll_task: Option<Task<()>>,
    /// The room moved while a read was out, so that answer may be old: read once more.
    pub(crate) read_again: bool,
    /// The room moved while nobody could see it: read when it shows again.
    pub(crate) missed: bool,
    /// The window showing it is on screen.
    pub(crate) seen: bool,
    pub(crate) live: RefCell<LiveCache>,
    pub(crate) scroll: StickyScroll,
    pub(crate) metrics: wings_transcript::windowing::WindowMetrics,
    pub(crate) projection: std::rc::Rc<RefCell<super::room_view::RoomProjection>>,
    pub(crate) last_scale: std::cell::Cell<f32>,
    pub(crate) pending_heights: RefCell<Option<wings_transcript::windowing::SavedHeights>>,
    pub(crate) pending_scroll: std::cell::Cell<Option<(Pixels, bool)>>,
    pub(crate) pending_anchor: std::cell::Cell<Option<(u64, f32)>>,
    pub(crate) selection: wings_transcript::TranscriptSelection,
    pub(crate) chip_bounds: wings_transcript::ChipBoundsMap,
    pub(crate) items: ItemsCache,
    /// The messages, kept as drawn while only a clock moves.
    pub(crate) history: Entity<RoomPart>,
    /// The rows of the members at work, which the clock draws again.
    pub(crate) typing: Entity<RoomPart>,
    /// Redraws the running clocks once a second while a member works.
    pub(crate) clock: Option<Task<()>>,
}

/// What the log was when it was read: its length, its newest entry, its epoch, the roster.
type LogKey = (usize, u64, Option<u64>, Vec<CanonicalRoomMember>);
pub(crate) type Pauses = HashMap<u64, PausedDiscussion>;

/// What the room is doing, and what that was read from. Drawing the room reads none of it again.
#[derive(Default)]
pub(crate) struct LiveCache {
    log_from: Option<LogKey>,
    log: Rc<RoomLog>,
    from: Option<(Option<String>, Option<CanonicalDriverStatus>)>,
    live: Rc<RoomLive>,
    /// The limit they were read for; a group may have none.
    pauses_from: Option<Option<u64>>,
    pauses: Rc<Pauses>,
}

impl ActiveGroupRoom {
    pub(crate) fn is_working(&self) -> bool {
        self.state_meta
            .driver_status
            .as_ref()
            .is_some_and(|d| d.working || !d.member_activity.is_empty())
    }

    fn members(&self) -> &[CanonicalRoomMember] {
        self.room.as_ref().map_or(&[], |r| &r.members)
    }

    /// The log's part, read again only when the log or the roster changed.
    fn log_cache(&self) -> RefMut<'_, LiveCache> {
        let mut cache = self.live.borrow_mut();
        let (len, epoch) = (self.events.len(), self.state_meta.authority_epoch);
        let fresh = cache.log_from.as_ref().is_some_and(|(n, seq, e, roster)| {
            (*n, *seq, *e) == (len, self.last_seq, epoch) && roster == self.members()
        });
        if !fresh {
            *cache = LiveCache {
                log_from: Some((len, self.last_seq, epoch, self.members().to_vec())),
                log: Rc::new(RoomLog::read(&self.events, self.members())),
                ..LiveCache::default()
            };
        }
        cache
    }

    pub(crate) fn log(&self) -> Rc<RoomLog> {
        Rc::clone(&self.log_cache().log)
    }

    /// Read again only when the log, the driver or the roster changed.
    pub(crate) fn live(&self) -> Rc<RoomLive> {
        let driver = self.state_meta.driver_status.as_ref();
        let thread = self.reply.as_ref().and_then(|r| r.thread.as_deref());
        let mut cache = self.log_cache();
        let from = cache.from.as_ref();
        if !from.is_some_and(|(t, d)| t.as_deref() == thread && d.as_ref() == driver) {
            let live = RoomLive::with(&cache.log, &self.events, driver, self.members(), thread);
            cache.live = Rc::new(live);
            cache.from = Some((thread.map(str::to_owned), driver.cloned()));
        }
        Rc::clone(&cache.live)
    }

    /// Where discussions paused, read in one pass each time the log changes.
    pub(crate) fn pauses(&self) -> Rc<Pauses> {
        let driver = self.state_meta.driver_status.as_ref();
        let max = driver.and_then(|d| d.max_continues);
        let mut cache = self.log_cache();
        if cache.pauses_from != Some(max) {
            let pauses = max.map(|max| paused_discussions(&self.events, max));
            cache.pauses = Rc::new(pauses.unwrap_or_default());
            cache.pauses_from = Some(max);
        }
        Rc::clone(&cache.pauses)
    }

    pub(crate) fn poll_interval(&self) -> Duration {
        if self.state_meta.pushes {
            POLL_BACKSTOP_INTERVAL
        } else if self.is_working() || self.sending || self.stopping || self.action_busy {
            POLL_ACTIVE_INTERVAL
        } else {
            POLL_IDLE_INTERVAL
        }
    }

    pub(crate) fn title(&self) -> &str {
        if let Some(name) = self
            .room
            .as_ref()
            .map(|r| r.name.trim())
            .filter(|s| !s.is_empty())
        {
            return name;
        }
        let id = self.room_id.trim();
        if !id.is_empty() {
            id
        } else {
            strings::BOTS_CANONICAL_LOADING_GROUP
        }
    }

    fn clear_flights(&mut self) {
        self.state_flight.reset();
        self.log_flight.reset();
        self.send_flight.reset();
        self.action_flight.reset();
        self.poll_task = None;
        self.clock = None;
        self.in_flight_send = None;
    }
}

#[derive(Clone, Copy)]
pub(super) struct RoomFence {
    pub(super) scope: FlightFence,
    pub(super) room_gen: u64,
    pub(super) token: u64,
}

pub(super) fn room_fence(ws: &WingsWorkspace, room_gen: u64, token: u64, cx: &App) -> RoomFence {
    RoomFence {
        scope: fence_for(ws, 0, cx),
        room_gen,
        token,
    }
}

pub(super) fn is_room_stale(ws: &WingsWorkspace, fence: RoomFence, cx: &App) -> bool {
    is_scope_stale(ws, fence.scope, cx)
        || ws.group_chats.room_generation != fence.room_gen
        || ws
            .group_chats
            .active_room
            .as_ref()
            .is_none_or(|r| r.room_gen != fence.room_gen)
}

pub(super) fn is_room_online(ws: &WingsWorkspace) -> bool {
    !is_offline_workspace(ws)
        && ws.connection_mode == ConnectionMode::Connected
        && ws.workspace.is_online
}

#[cfg(test)]
std::thread_local! {
    pub(super) static TEST_LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
pub(super) fn can_dispatch_live(ws: &WingsWorkspace) -> bool {
    #[cfg(test)]
    if TEST_LIVE.get() {
        return is_room_online(ws);
    }
    is_room_online(ws) && !is_test_isolated()
}

fn bump_room_gen(gc: &mut GroupChatController) -> u64 {
    gc.room_generation = gc.room_generation.wrapping_add(1).max(1);
    gc.room_generation
}

// GPUI can deliver Changed after the switch, even after another preedit.
// Roll back only that candidate on the retiring editor before stashing it.
fn keep_departing_draft(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    ws.group_chats.room_composer_sub = None;
    if let Some(room) = ws.group_chats.active_room.as_mut()
        && let Some(input) = &room.composer
    {
        input.update(cx, |i, _| {
            i.reset_undo_history();
            if room.draft != i.text() {
                i.text().clone_into(&mut room.draft);
            }
        });
    }
    keep_draft(ws, true, cx);
}

// A platform adapter may still address the previous editor. Only a reselect
// of the current visit can reuse its input, subscription and undo history.
fn new_composer(
    ws: &mut WingsWorkspace,
    owner: RoomFence,
    cx: &mut Context<WingsWorkspace>,
) -> Entity<ComposerInput> {
    let input =
        cx.new(|cx| ComposerInput::new(strings::BOTS_CANONICAL_COMPOSER_PLACEHOLDER, false, cx));
    let sub = cx.subscribe(&input, move |this, _, ev, cx| match ev {
        _ if is_room_stale(this, owner, cx) => {}
        ComposerInputEvent::Changed(text) => {
            if let Some(active) = this.group_chats.active_room.as_mut()
                && active.draft != *text
            {
                active.draft = text.clone();
                refresh_mentions(this, cx);
                keep_draft(this, false, cx);
                cx.notify();
            }
        }
        ComposerInputEvent::Submit(text) => {
            if let Some(active) = this.group_chats.active_room.as_mut()
                && (active.sending || active.pending_send.is_none())
            {
                active.draft = text.clone();
            }
            let _ = super::room_view::send_room_message_with_attachments(this, cx);
        }
        ComposerInputEvent::FocusChanged(true) => {
            if let Some(active) = this.group_chats.active_room.as_mut()
                && (active.selection.is_dragging() || active.selection != Default::default())
                && active.selection.clear()
            {
                cx.notify();
            }
        }
        ComposerInputEvent::Escape if !super::dismiss_or_transient(this, cx) => {
            if this.voice.is_recording() {
                crate::voice_ctrl::cancel_dictation(this, cx);
            } else {
                stop_on_escape(this, cx);
            }
        }
        _ => {}
    });
    ws.group_chats.room_composer = Some(input.clone());
    ws.group_chats.room_composer_sub = Some(sub);
    input
}

/// Returns `true` when a canonical or legacy-notice group chat room is currently open.
pub(crate) fn has_active_room(ws: &WingsWorkspace) -> bool {
    ws.group_chats.active_room.is_some()
}

/// Whether the open group has a card that waits for the user.
pub(crate) fn waits_for_user(ws: &WingsWorkspace) -> bool {
    let room = ws.group_chats.active_room.as_ref();
    let driver = room.and_then(|room| room.state_meta.driver_status.as_ref());
    driver.is_some_and(|d| !d.pending_actions.is_empty())
}

/// Reads the open group again. `false` when none is open.
pub(crate) fn reload(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) -> bool {
    let open = has_active_room(ws);
    if open {
        refresh_active_room(ws, cx);
    }
    open
}

/// Escape stops the group's work, unless it waits for the user.
pub(crate) fn stop_on_escape(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let can = ws.group_chats.active_room.as_ref().is_some_and(|room| {
        let driver = room.state_meta.driver_status.as_ref();
        let waits = driver.is_none_or(|d| !d.pending_actions.is_empty());
        !waits && (room.is_working() || room.sending) && !room.stopping
    });
    if can && !ws.voice.is_busy() {
        let _ = stop_room(ws, cx);
    }
}

/// Clears any open room during scope/offline resets without triggering `cx.notify`.
pub(super) fn reset_for_scope(gc: &mut GroupChatController, cx: &mut Context<WingsWorkspace>) {
    let rgen = bump_room_gen(gc);
    gc.room_composer_sub = None;
    gc.room_rename = None;
    if let Some(mut active) = gc.active_room.take() {
        active.clear_flights();
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |ws, _| crate::voice_ctrl::cancel_if_disconnected(ws));
        });
    }
    if let Some(input) = gc.room_composer.as_ref()
        && !input.read(cx).text().is_empty()
    {
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |ws, cx| {
                if ws.group_chats.room_generation == rgen
                    && ws.group_chats.active_room.is_none()
                    && let Some(input) = ws.group_chats.room_composer.as_ref()
                    && !input.read(cx).text().is_empty()
                {
                    input.update(cx, |i, cx| i.clear(cx));
                }
            });
        });
    }
}

const MAX_SAVED_ROOMS: usize = 16;

fn remember_room_view(gc: &mut GroupChatController, active: &ActiveGroupRoom) {
    let key = active.room_key.clone();
    if gc.saved_scroll.len() >= MAX_SAVED_ROOMS && !gc.saved_scroll.contains_key(&key) {
        gc.saved_scroll.clear();
        gc.saved_heights.clear();
        gc.saved_anchor.clear();
    }
    if let Some(pending) = active.pending_scroll.get() {
        gc.saved_scroll.insert(key.clone(), pending);
        if let Some(anchor) = active.pending_anchor.get() {
            gc.saved_anchor.insert(key.clone(), anchor);
        }
        if let Some(heights) = active.pending_heights.borrow().clone() {
            gc.saved_heights.insert(key, heights);
        }
        return;
    }
    let saved = active.scroll.saved_offset();
    gc.saved_scroll.insert(key.clone(), saved);
    if !saved.1
        && let Some(anchor) = super::room_view::history::capture_anchor(active)
    {
        gc.saved_anchor.insert(key.clone(), anchor);
    } else {
        gc.saved_anchor.remove(&key);
    }
    let scale = active.last_scale.get();
    if let Some(heights) = active.metrics.capture_saved_heights(scale, 0) {
        gc.saved_heights.insert(key, heights);
    }
}

/// Closes the active room without calling `cx.notify` (for callers that already notify).
pub(super) fn close_active_room_silent(
    ws: &mut WingsWorkspace,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if ws.group_chats.active_room.is_none() {
        return false;
    }
    if ws.voice.dictating() {
        crate::voice_ctrl::cancel_dictation(ws, cx);
    }
    keep_departing_draft(ws, cx);
    let Some(mut active) = ws.group_chats.active_room.take() else {
        return false;
    };
    remember_room_view(&mut ws.group_chats, &active);
    ws.group_chats.room_rename = None;
    bump_room_gen(&mut ws.group_chats);
    let key = active.room_key.clone();
    active.clear_flights();
    if ws.group_chats.sidebar.selected_key.as_deref() == Some(key.as_str()) {
        ws.group_chats.sidebar.selected_key = None;
    }
    if let Some(input) = ws.group_chats.room_composer.as_ref() {
        input.update(cx, |i, cx| i.clear(cx));
    }
    true
}

/// Closes the currently open group chat room, cancelling polling and fencing late replies.
pub(crate) fn close_active_room(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if close_active_room_silent(ws, cx) {
        cx.notify();
    }
}

/// Opens a group chat room from its sidebar key, handling both canonical and legacy keys.
pub(super) fn open_room_by_key(
    ws: &mut WingsWorkspace,
    key: &str,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let row = ws
        .group_chats
        .sidebar
        .rooms
        .iter()
        .find(|r| r.key == key)
        .cloned();
    let parsed = parse_canonical_group_key(key);
    let (is_canonical, connection_id, profile, room_id) = match parsed {
        Some(k) => (true, k.connection_id, k.profile, k.room_id),
        None => (
            false,
            norm_conn(&ws.workspace.connection_id).to_owned(),
            norm_profile(&ws.workspace.active_profile).to_owned(),
            row.as_ref()
                .map(|r| r.room_id.clone())
                .unwrap_or_else(|| key.to_owned()),
        ),
    };
    let seeded = ws
        .group_chats
        .cached_rooms
        .get(&room_id)
        .cloned()
        .or_else(|| {
            row.map(|r| {
                let updated_at = Some(r.updated_at());
                CanonicalRoom {
                    room_id: r.room_id,
                    name: r.name,
                    profile: Some(profile.clone()),
                    updated_at,
                    ..CanonicalRoom::default()
                }
            })
        });
    open_room(
        ws,
        OpenRoomSpec {
            key: key.to_owned(),
            connection_id,
            profile,
            room_id,
            is_canonical,
            seeded,
        },
        window,
        cx,
    );
}

/// Opens a newly created canonical room immediately after `groups.create` succeeds.
pub(super) fn open_created_room(
    ws: &mut WingsWorkspace,
    room: CanonicalRoom,
    key: &str,
    profile: &str,
    cx: &mut Context<WingsWorkspace>,
) {
    let conn = norm_conn(&ws.workspace.connection_id).to_owned();
    let room_id = room.room_id.clone();
    ws.workspace
        .sidebar
        .visit_all_rows_mut(|row| row.selected = false);
    open_room(
        ws,
        OpenRoomSpec {
            key: key.to_owned(),
            connection_id: conn,
            profile: profile.to_owned(),
            room_id,
            is_canonical: true,
            seeded: Some(room),
        },
        None,
        cx,
    );
}

struct OpenRoomSpec {
    key: String,
    connection_id: String,
    profile: String,
    room_id: String,
    is_canonical: bool,
    seeded: Option<CanonicalRoom>,
}

fn open_room(
    ws: &mut WingsWorkspace,
    spec: OpenRoomSpec,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    let same_open = ws.group_chats.active_room.as_ref().is_some_and(|r| {
        r.room_key == spec.key
            && r.connection_id == spec.connection_id
            && r.is_canonical == spec.is_canonical
    });
    if !same_open {
        if ws.group_chats.active_room.is_some() {
            keep_departing_draft(ws, cx);
        }
        if ws.voice.dictating() {
            crate::voice_ctrl::cancel_dictation(ws, cx);
        }
        if ws.workspace.composer.open_menu == wings_composer::model::ComposerMenu::Model {
            ws.workspace.composer.open_menu = wings_composer::model::ComposerMenu::None;
        }
        ws.workspace.transcript.approval_ui.menu = None;
        let room_gen = bump_room_gen(&mut ws.group_chats);
        ws.group_chats.room_rename = None;
        if let Some(mut prev) = ws.group_chats.active_room.take() {
            remember_room_view(&mut ws.group_chats, &prev);
            prev.clear_flights();
        }
        let input_owner = room_fence(ws, room_gen, 0, cx);
        let composer = new_composer(ws, input_owner, cx);
        let unsupported_notice =
            (!spec.is_canonical).then(|| strings::BOTS_CANONICAL_LEGACY_ROOM.to_owned());
        let initial_epoch = spec.seeded.as_ref().and_then(|r| r.authority_epoch);
        let initial_loading = spec.is_canonical && can_dispatch_live(ws);
        let (history, typing) = (RoomPart::history(cx), RoomPart::typing(cx));
        let scroll = StickyScroll::default();
        let metrics = wings_transcript::windowing::WindowMetrics::new();
        metrics.set_scroll(scroll.handle());
        let saved_heights = ws.group_chats.saved_heights.remove(&spec.key);
        let saved_scroll = ws.group_chats.saved_scroll.remove(&spec.key);
        let saved_anchor = ws.group_chats.saved_anchor.remove(&spec.key);
        if let Some((y, false)) = saved_scroll {
            scroll.arm_restore(y);
        }
        ws.group_chats.active_room = Some(ActiveGroupRoom {
            room_key: spec.key.clone(),
            connection_id: spec.connection_id,
            profile: spec.profile,
            room_id: spec.room_id,
            is_canonical: spec.is_canonical,
            unsupported_notice,
            room: spec.seeded,
            state_meta: RoomStateMeta {
                authority_epoch: initial_epoch,
                ..RoomStateMeta::default()
            },
            events: Vec::new(),
            last_seq: 0,
            loading: initial_loading,
            sending: false,
            stopping: false,
            action_busy: false,
            pending_send: None,
            restored_pending: false,
            editing_send: None,
            delivered_send: None,
            journal_restored: !spec.is_canonical,
            journal_error: None,
            send_hint: None,
            held_draft: None,
            held_dictation: String::new(),
            draft_thread: None,
            stop_intent: None,
            in_flight_send: None,
            draft: String::new(),
            error: None,
            notice: None,
            discard: None,
            reply: None,
            settings: None,
            menu_at: None,
            mentions: ComposerState::default(),
            mention_gen: 0,
            room_gen,
            state_flight: SingleFlightSlot::default(),
            log_flight: SingleFlightSlot::default(),
            send_flight: SingleFlightSlot::default(),
            action_flight: SingleFlightSlot::default(),
            last_poll_at: None,
            input_owner,
            composer: Some(composer),
            poll_task: None,
            read_again: false,
            missed: false,
            seen: true,
            live: RefCell::default(),
            scroll,
            metrics,
            projection: std::rc::Rc::default(),
            last_scale: std::cell::Cell::new(0.0),
            pending_heights: RefCell::new(saved_heights),
            pending_scroll: std::cell::Cell::new(saved_scroll),
            pending_anchor: std::cell::Cell::new(saved_anchor),
            selection: wings_transcript::TranscriptSelection::default(),
            chip_bounds: wings_transcript::ChipBoundsMap::default(),
            items: ItemsCache::default(),
            history,
            typing,
            clock: None,
        });
    }
    if !same_open && spec.is_canonical {
        restore_draft(ws, cx);
    }
    ws.group_chats.sidebar.selected_key = Some(spec.key);
    ws.group_chats.sidebar.dismiss_menu();
    if let Some(w) = window {
        if !ws.shell.active_nav.is_native() {
            ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
        }
        if let Some(composer) = &ws.group_chats.room_composer {
            w.focus(&composer.read(cx).focus_handle(cx), cx);
        }
    } else if !ws.shell.active_nav.is_native() {
        ws.shell.select_nav(NavDestination::Chats);
        ws.shell.show_tab_bar = true;
    }
    (
        ws.workspace.composer.focused,
        ws.workspace.sidebar.search_focused,
    ) = (false, false);
    sync_sidebar_flag(ws);
    if !same_open && spec.is_canonical && can_dispatch_live(ws) {
        if let Some(active) = ws.group_chats.active_room.as_mut() {
            active.last_poll_at = Some(Instant::now());
        }
        let _ = fetch_room_state_unguarded(ws, cx);
        let _ = fetch_room_log_unguarded(ws, true, cx);
        // Sidebar opens can bypass Create. Never put the capability read ahead of the room.
        if ws.group_chats.last_capabilities.is_none() {
            let _ = super::request_capabilities_unguarded(ws, cx);
        }
        schedule_poll(ws, cx);
    }
    cx.notify();
}

impl WingsWorkspace {
    /// Drains queued group-change WS pushes and refreshes affected room or sidebar state.
    ///
    /// `seen`: the window is on screen. An open room nobody can see is read when it shows again.
    pub fn drain_group_changes(&mut self, seen: bool, cx: &mut Context<Self>) -> bool {
        feed::set_seen(self, seen, cx);
        let plan = drain_group_changes(self, cx);
        plan.refresh_active_room || plan.refresh_room_list
    }

    /// Renames a canonical group chat room via `groups.rename` when online and unguarded.
    pub fn rename_room(&mut self, room_id: &str, new_title: &str, cx: &mut Context<Self>) -> bool {
        rename_room(self, room_id, new_title, cx)
    }

    /// Updates a canonical group chat room's context via `groups.context` when online and unguarded.
    pub fn update_room_context(
        &mut self,
        room_id: &str,
        context: CanonicalRoomContext,
        cx: &mut Context<Self>,
    ) -> bool {
        can_dispatch_live(self) && update_room_context_unguarded(self, room_id, &context, cx)
    }
}

#[cfg(test)]
#[path = "group_chat_send_tests.rs"]
mod send_tests;
