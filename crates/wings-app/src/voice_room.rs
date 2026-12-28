//! Group-chat room dictation scope, UI state, strip rendering, and delivery
//! (`Hermes Desktop` `plugins/hermes-bots/room-composer-claim.ts`).
//!
//! All state stays inside [`super::VoiceController`] and [`ActiveGroupRoom`] (zero globals).
//! Dictating inside a group room never mutates the hidden 1:1 `workspace.composer` voice fields.

use std::rc::Rc;
use std::time::Instant;

use gpui::{App, Div, Window};
use wings_composer::model::ComposerAction;
use wings_composer::voice_ui::{VoiceAction, VoiceUi, render_dictation_strip};
use wings_ui::Theme;

use super::{Cx, Ws, cancel_dictation, finish_and_send, toggle_voice};
use crate::voice_io::Route;
use crate::workspace_mutations::group_chat_glue::{self as gc, ActiveGroupRoom, norm_conn};
use crate::workspace_mutations::norm_profile;

/// Exact connection, agent profile, room, and monotonic open generation a room dictation belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RoomVoiceScope {
    pub(super) room_key: String,
    pub(super) connection_id: String,
    pub(super) profile: String,
    pub(super) room_id: String,
    pub(super) room_gen: u64,
}

/// UI state for an active room dictation strip (kept separate from the hidden 1:1 composer).
#[derive(Clone, Debug, Default)]
pub(super) struct RoomDictationUi {
    pub(super) active: bool,
    pub(super) transcribing: bool,
    pub(super) voice: VoiceUi,
    pub(super) started_at: Option<Instant>,
    pub(super) elapsed_override: Option<u64>,
}

/// Returns `true` when `room` cannot accept dictation at all (non-canonical, journal not restored,
/// stopping, or an unconfirmed `pending_send` awaiting retry).
///
/// An in-flight send (`room.sending == true`) is **not** hard-locked for an already-running take:
/// words settling while a message is on its way wait in `held_dictation` (and at most one
/// stop-and-send is queued) until the send settles (`room-composer-claim.ts:81-131`).
pub(super) fn is_hard_locked(room: &ActiveGroupRoom) -> bool {
    !room.is_canonical
        || !room.journal_restored
        || room.stopping
        || (!room.sending && room.pending_send.is_some())
}

/// Returns `true` when the currently visible canonical group room may start a new dictation.
pub(super) fn can_start(ws: &Ws) -> bool {
    ws.shell.active_nav.is_native()
        && !ws.show_connect()
        && ws.group_chats.active_room.as_ref().is_some_and(|r| {
            !is_hard_locked(r)
                && !r.sending
                && norm_conn(&r.connection_id) == norm_conn(&ws.workspace.connection_id)
        })
}

/// Captures the active group room's scope when one is open.
pub(super) fn capture_scope(ws: &Ws) -> Option<RoomVoiceScope> {
    let r = ws.group_chats.active_room.as_ref()?;
    Some(RoomVoiceScope {
        room_key: r.room_key.clone(),
        connection_id: norm_conn(&r.connection_id).to_owned(),
        profile: norm_profile(&r.profile).to_owned(),
        room_id: r.room_id.clone(),
        room_gen: r.room_gen,
    })
}

/// Returns `true` only while the exact same connection, profile, room, and open generation are
/// visible and not hard-locked.
pub(super) fn matches_scope(scope: &RoomVoiceScope, ws: &Ws) -> bool {
    ws.shell.active_nav.is_native()
        && !ws.show_connect()
        && norm_conn(&ws.workspace.connection_id) == scope.connection_id
        && ws.group_chats.active_room.as_ref().is_some_and(|r| {
            r.room_key == scope.room_key
                && norm_conn(&r.connection_id) == scope.connection_id
                && norm_profile(&r.profile) == scope.profile
                && r.room_id == scope.room_id
                && r.room_gen == scope.room_gen
                && !is_hard_locked(r)
        })
}

/// Resolves the HTTP/STT [`Route`] for a room dictation using the room's own profile (never the
/// hidden 1:1 tab's profile), refusing if the active connection ID does not match.
pub(super) fn route_for(scope: &RoomVoiceScope, ws: &Ws) -> Option<Route> {
    if norm_conn(&ws.workspace.connection_id) != scope.connection_id {
        return None;
    }
    Route::for_profile(ws, Some(&scope.profile))
}

pub(super) fn set_ui_active(ws: &mut Ws, for_room: bool, active: bool, transcribing: bool) {
    if for_room {
        let ui = &mut ws.voice.room_ui;
        let was_busy = ui.active || ui.transcribing;
        ui.active = active;
        ui.transcribing = transcribing;
        if (active || transcribing) && !was_busy {
            ui.started_at = Some(Instant::now());
            ui.elapsed_override = None;
        } else if !active && !transcribing {
            ui.started_at = None;
            ui.elapsed_override = None;
        }
    } else {
        ws.workspace.composer.voice_active = active;
        ws.workspace.composer.transcribing = transcribing;
    }
}

pub(super) fn clear_ui(ws: &mut Ws) {
    ws.voice.room_ui = RoomDictationUi::default();
}

pub(super) fn clear_levels(ws: &mut Ws, for_room: bool) {
    if for_room {
        ws.voice.room_ui.voice.levels.clear();
    } else {
        ws.workspace.composer.voice.levels.clear();
    }
}

pub(super) fn clear_words(ws: &mut Ws) {
    ws.voice.room_ui.voice.words.clear();
    ws.voice.room_ui.voice.levels.clear();
    if ws.voice.talk.is_none() {
        let ui = &mut ws.workspace.composer.voice;
        ui.words.clear();
        ui.levels.clear();
    }
}

pub(super) fn push_level(ws: &mut Ws, level: f32) {
    if ws.voice.targeting_room() {
        ws.voice.room_ui.voice.push_level(level);
    } else {
        ws.workspace.composer.voice.push_level(level);
    }
}

pub(super) fn set_words(ws: &mut Ws, text: String) {
    if ws.voice.targeting_room() {
        ws.voice.room_ui.voice.words = text;
    } else {
        ws.workspace.composer.voice.words = text;
    }
}

type StripHandler = Rc<dyn Fn(ComposerAction, &mut Window, &mut App)>;

/// Renders the dictation strip for `room_gen` when this window's active dictation targets it.
pub(crate) fn render_strip(
    ws: &Ws,
    room_gen: u64,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Option<Div> {
    let ui = &ws.voice.room_ui;
    if !ui.active && !ui.transcribing {
        return None;
    }
    let matches = ws
        .voice
        .target
        .as_ref()
        .and_then(|t| t.room.as_ref())
        .is_some_and(|s| s.room_gen == room_gen && matches_scope(s, ws));
    if !matches {
        return None;
    }
    let elapsed = ui
        .elapsed_override
        .unwrap_or_else(|| ui.started_at.map_or(0, |t| t.elapsed().as_secs()));
    let handler: StripHandler = Rc::new(on_action);
    Some(render_dictation_strip(
        &ui.voice,
        ui.transcribing,
        elapsed,
        theme,
        &handler,
    ))
}

/// Dispatches a click from the active room's dictation strip.
pub(crate) fn handle_action(ws: &mut Ws, action: ComposerAction, cx: &mut Cx<'_>) {
    match action {
        ComposerAction::Voice(VoiceAction::CancelDictation) => cancel_dictation(ws, cx),
        ComposerAction::ToggleVoice => toggle_voice(ws, cx),
        ComposerAction::Voice(VoiceAction::SendDictation) => finish_and_send(ws, cx),
        _ => {}
    }
}

/// Delivers a settled room transcript to the active group room's draft (or holds it while a send
/// is in flight, optionally queuing at most one follow-up send). Returns `false` when there is
/// nothing to place or send so the caller can show the "No speech detected" warning.
pub(super) fn deliver(ws: &mut Ws, text: &str, send_now: bool, cx: &mut Cx<'_>) -> bool {
    gc::deliver_dictation(ws, text, send_now, cx)
}

/// Fixture-only helper populating the room dictation strip for offline headless render captures.
/// No-op when `ws.options.fixture_mode` is `false`.
pub fn preview(
    ws: &mut Ws,
    words: &str,
    levels: Vec<u8>,
    transcribing: bool,
    elapsed_secs: u64,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    if !ws.options.fixture_mode {
        return;
    }
    ws.options.fixture_mode = false;
    ws.connection_mode = crate::workspace::ConnectionMode::Connected;
    ws.workspace.connection_id = "local".into();
    ws.workspace.active_profile = "default".into();
    ws.workspace.is_online = true;
    gc::sync_for_render(ws, cx);
    let key = "canonical:local:default:preview-room".to_owned();
    if !ws.group_chats.sidebar.rooms.iter().any(|r| r.key == key) {
        ws.group_chats
            .sidebar
            .rooms
            .push(wings_sidebar::group_chat_section::GroupChatRow {
                key: key.clone(),
                room_id: "preview-room".into(),
                name: "Release Room".into(),
                member_count: 2,
                is_canonical: true,
                ..Default::default()
            });
    }
    gc::handle_group_action(
        ws,
        wings_sidebar::group_chat_section::GroupChatAction::OpenRoom(key),
        window,
        cx,
    );
    if let Some(r) = ws.group_chats.active_room.as_mut() {
        r.journal_restored = true;
        r.loading = false;
        r.state_meta.loaded = true;
        r.state_meta.pushes = true;
        r.state_meta.driver_status =
            Some(wings_protocol::groups_room::CanonicalDriverStatus::default());
        r.draft = if transcribing {
            String::new()
        } else {
            "Ready for QA?".into()
        };
    }
    let target = super::VoiceTarget::capture(ws);
    if target.room.is_none() {
        return;
    }
    ws.voice.target = Some(target);
    ws.voice.room_ui = RoomDictationUi {
        active: !transcribing,
        transcribing,
        voice: VoiceUi {
            words: words.to_owned(),
            levels,
            ..VoiceUi::default()
        },
        started_at: Some(Instant::now()),
        elapsed_override: Some(elapsed_secs),
    };
    cx.notify();
}
