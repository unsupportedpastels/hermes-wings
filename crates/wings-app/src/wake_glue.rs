//! Voice wake word: the composer toggle, arming on connect, client mic streaming, and the hand-off
//! to voice input.
//!
//! The gateway owns the detector, so the toggle shows only what its replies say. When the gateway
//! reports client capture, [`crate::wake_feed`] streams this computer's microphone; without one,
//! arming is refused or undone before the listener shows as on.

use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, BorrowAppContext, Context, EntityId, Global, WeakEntity, Window};
use wings_composer::model::{ComposerAction, ComposerMenu};
use wings_i18n::generated::strings as s;
use wings_protocol::core::wake::wake_word::{
    WAKE_SURFACE, WakeDetected, WakeStartParams, WakeStartResult, is_client_capture,
};
use wings_protocol::core::{Client, Phase};
use wings_shell::model::ToastTone;
use wings_sidebar::model::SidebarAction;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::teammate_waits_glue::agent_open;
use crate::wake_feed::{self, CaptureStream};
use crate::wake_phrase::reason_text;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

const TITLE: &str = s::COMPOSER_WAKE_WORD_LABEL;
const OFFLINE_MSG: &str = "Connect to a Hermes server to use the wake word";
const CLIENT_CAPTURE_MSG: &str = "Microphone access is disabled for client wake streaming";
const TIMEOUT_MSG: &str = "The wake word didn't respond — try again";
const STOP_TIMEOUT_MSG: &str = "Wake word turned off locally; the server didn't respond to stop";
/// The first arm can install the detection engine.
pub(crate) const TOGGLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum wait for a cold agent switch to finish connecting before resuming wake listening.
const PENDING_CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);

struct PendingWakeCapture {
    id: u64,
    window: WeakEntity<Ws>,
    profile: String,
    view_id: Option<u64>,
    expires_at: Instant,
    dispatched: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetState {
    Ready,
    Connecting(u64),
    Mismatch,
}

/// App-wide listener state shared by every window.
#[derive(Default)]
struct WakeControl {
    /// Bumped whenever replies still in flight must be ignored.
    seq: u64,
    capture_seq: u64,
    listening: bool,
    /// Whether the armed listener is fed by this computer's microphone via `wake.feed`.
    client_capture: bool,
    pending: bool,
    /// Connection generation already checked for a saved "on".
    probed: Option<u64>,
    /// Window whose recording paused the listener.
    paused_by: Option<WeakEntity<Ws>>,
    /// Window currently switching tabs/agents for a fresh wake detection.
    routing_wake: Option<EntityId>,
    /// Deferred wake-triggered capture waiting for a cold agent switch to connect.
    pending_capture: Option<PendingWakeCapture>,
}

impl Global for WakeControl {}

impl WakeControl {
    /// A click flips the switch at once; a failed start flips it back with the reason.
    fn shown_on(&self) -> bool {
        self.listening != self.pending
    }
    fn begin(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.pending = true;
        self.seq
    }
    fn disarm_local(&mut self, clear_probed: bool) {
        (self.listening, self.client_capture) = (false, false);
        (self.paused_by, self.pending_capture) = (None, None);
        if clear_probed {
            self.probed = None;
        }
    }
    fn reset(&mut self) {
        *self = Self {
            seq: self.seq.wrapping_add(1),
            capture_seq: self.capture_seq.wrapping_add(1),
            ..Self::default()
        };
    }
}

fn control<R>(cx: &mut App, f: impl FnOnce(&mut WakeControl) -> R) -> R {
    cx.update_default_global::<WakeControl, _>(|c, _| f(c))
}

fn client<R>(cx: &mut App, f: impl FnOnce(&mut Client) -> R) -> R {
    cx.update_global::<Pcg, _>(|g, _| f(&mut g.0))
}

/// How an attempt to arm ended.
enum Armed {
    /// Listening, with optional unsaved reason and optional client-capture stream slot
    /// (`None` = gateway mic, `Some(Some(s))` = opened stream, `Some(None)` = deferred while
    /// dictation is active).
    On {
        unsaved: Option<String>,
        client: Option<Option<CaptureStream>>,
    },
    Off(String),
}

/// Checks the gateway, then starts its listener. `gesture` saves the setting as on; without it
/// the listener is armed only when the setting is already on.
async fn arm(seq: u64, gesture: bool, cx: &mut AsyncApp) -> Result<Armed, String> {
    let status = cx
        .update(|cx| client(cx, Client::wake_status))
        .recv()
        .await?;
    cx.update(|cx| crate::wake_phrase::note(status.phrase.as_deref(), cx));
    if !status.available {
        return Ok(Armed::Off(reason_text(None, status.hint.as_deref())));
    }
    if !gesture && !status.enabled {
        return Ok(Armed::Off(reason_text(Some("disabled"), None)));
    }
    let want_client = is_client_capture(status.capture.as_deref());
    let preflight = |sr, cx: &mut AsyncApp| {
        cx.update(|cx| wake_feed::preflight_message(sr, CLIENT_CAPTURE_MSG, cx))
    };
    if want_client && let Some(msg) = preflight(status.sample_rate, cx) {
        return Ok(Armed::Off(msg));
    }
    let params = WakeStartParams {
        surface: Some(WAKE_SURFACE.to_owned()),
        persist: gesture.then_some(true),
        client_capture: want_client.then_some(true),
        ..Default::default()
    };
    let started = cx.update(|cx| client(cx, |c| c.wake_start(&params)));
    let started = started.recv().await?;
    let got_client = started.started
        && started
            .capture
            .as_deref()
            .map_or(want_client, |m| is_client_capture(Some(m)));
    if !got_client {
        return Ok(armed(started, None));
    }
    let undo = started.enabled_persisted == Some(true);
    if let Some(msg) = preflight(started.sample_rate, cx) {
        drop(cx.update(|cx| client(cx, |c| c.wake_stop(undo))));
        return Ok(Armed::Off(msg));
    }
    let skip_open = cx.update(|cx| {
        !(control(cx, |c| c.seq == seq) && client(cx, |c| c.wake_listener_online()))
            || crate::voice_ctrl::active_dictation_count(cx) > 0
    });
    if skip_open {
        return Ok(armed(started, Some(None)));
    }
    let opened = cx
        .update(|cx| wake_feed::begin_open_stream(cx))
        .recv()
        .await;
    let res = opened.unwrap_or(Err(wings_platform::audio_in::AudioInError::Unavailable));
    match res {
        Ok(stream) => Ok(armed(started, Some(Some(stream)))),
        Err(err) => {
            undo_failed_client_start(seq, undo, cx);
            Ok(Armed::Off(wake_feed::audio_error_text(err)))
        }
    }
}

fn undo_failed_client_start(seq: u64, undo: bool, cx: &mut AsyncApp) {
    cx.update(|cx| {
        let current = control(cx, |c| c.seq == seq);
        if current || !control(cx, |c| c.pending || c.listening) {
            release_gateway_listener(current && undo, cx);
        }
    });
}

fn armed(result: WakeStartResult, client: Option<Option<CaptureStream>>) -> Armed {
    if result.started {
        Armed::On {
            unsaved: result.persist_error.filter(|e| !e.trim().is_empty()),
            client,
        }
    } else {
        Armed::Off(reason_text(
            result.reason.as_deref(),
            result.hint.as_deref(),
        ))
    }
}

/// Applies an arm result. Returns the message to show, or `None` when a newer action replaced it.
fn settle(seq: u64, mut out: Result<Armed, String>, cx: &mut App) -> Option<Option<String>> {
    let want_on = matches!(out, Ok(Armed::On { .. }));
    let is_client = matches!(
        out,
        Ok(Armed::On {
            client: Some(_),
            ..
        })
    );
    let on = want_on && client(cx, |c| c.wake_listener_online());
    let current = control(cx, |c| {
        let current = c.seq == seq;
        if current {
            (c.pending, c.listening, c.client_capture) = (false, on, on && is_client);
        }
        current
    });
    if !current {
        drop(out);
        if want_on && !control(cx, |c| c.pending || c.listening) {
            release_gateway_listener(false, cx);
        }
        return None;
    }
    if !on {
        wake_feed::stop(cx);
        client(cx, |c| c.wake.word.release());
    } else if let Ok(Armed::On {
        client: Some(s), ..
    }) = &mut out
    {
        wake_feed::attach_after_arm(s.take(), control(cx, |c| c.paused_by.is_some()), cx);
    } else {
        wake_feed::stop(cx);
    }
    let message = match out {
        Ok(Armed::On { unsaved, .. }) => {
            unsaved.map(|why| format!("On for this session only: {why}"))
        }
        Ok(Armed::Off(why)) | Err(why) => Some(why),
    };
    Some(crate::wake_phrase::explain(message, cx))
}

fn project(ws: &mut Ws, cx: &mut Cx<'_>) {
    let (on, pending) = control(cx, |c| (c.shown_on(), c.pending));
    crate::wake_phrase::project(ws, on, pending, cx);
    cx.notify();
}

fn warn(ws: &mut Ws, msg: &str, cx: &mut Cx<'_>) {
    let clean = ws.sanitize_toast_err(msg, cx);
    ws.push_toast(TITLE, clean, ToastTone::Warning);
    cx.notify();
}

/// Warns unless the open voice menu already shows the reason beside the switch.
fn warn_outside_voice(ws: &mut Ws, message: &str, cx: &mut Cx<'_>) {
    if ws.workspace.composer.open_menu != ComposerMenu::Voice {
        warn(ws, message, cx);
    }
}

fn start(gesture: bool, cx: &mut Cx<'_>) {
    let seq = control(cx, WakeControl::begin);
    cx.spawn(async move |weak, cx| {
        let out = arm(seq, gesture, cx).await;
        let Some(message) = cx.update(|cx| settle(seq, out, cx)) else {
            return;
        };
        let msg = message.filter(|_| gesture);
        wake_feed::notify_stop_outcome(&weak, msg.as_deref(), project, warn_outside_voice, cx);
    })
    .detach();
    spawn_expire(seq, false, gesture, cx.weak_entity(), cx);
}

fn finish_pending(seq: u64, bump: bool, clear_probed: Option<bool>, cx: &mut App) -> bool {
    let hit = control(cx, |c| {
        let hit = c.seq == seq && (!bump || c.pending);
        if hit {
            (c.pending, c.seq) = (false, c.seq.wrapping_add(u64::from(bump)));
            if let Some(clear) = clear_probed {
                c.disarm_local(clear);
            }
        }
        hit
    });
    if hit && clear_probed.is_some() {
        wake_feed::stop(cx);
        if cx.has_global::<Pcg>() {
            client(cx, |c| c.wake.word.release());
        }
    }
    hit
}

/// Frees the toggle when the gateway never answers.
fn spawn_expire(seq: u64, stopping: bool, explain: bool, weak: WeakEntity<Ws>, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(TOGGLE_TIMEOUT).await;
        if !cx.update(|cx| finish_pending(seq, true, stopping.then_some(true), cx)) {
            return;
        }
        if !stopping && explain {
            cx.update(|cx| crate::wake_phrase::explain(Some(TIMEOUT_MSG.to_owned()), cx));
        }
        let msg = stopping
            .then_some(STOP_TIMEOUT_MSG)
            .or_else(|| explain.then_some(TIMEOUT_MSG));
        let on_warn = if stopping { warn } else { warn_outside_voice };
        wake_feed::notify_stop_outcome(&weak, msg, project, on_warn, cx);
    })
    .detach();
}

fn stop(cx: &mut Cx<'_>) {
    wake_feed::stop(cx);
    let seq = control(cx, |c| {
        c.pending_capture = None;
        c.begin()
    });
    let (reply, weak, app): (_, _, &mut App) =
        (client(cx, |c| c.wake_stop(true)), cx.weak_entity(), cx);
    let stop_weak = weak.clone();
    app.spawn(async move |cx| {
        let out = reply.recv().await;
        if cx.update(|cx| finish_pending(seq, false, Some(out.is_err()), cx)) {
            let msg = out.err().map(|e| wake_feed::format_stop_error(&e));
            wake_feed::notify_stop_outcome(&stop_weak, msg.as_deref(), project, warn, cx);
        }
    })
    .detach();
    spawn_expire(seq, true, true, weak, app);
}

/// Handles the composer's "Wake word" toggle.
fn toggle_wake_word(ws: &mut Ws, cx: &mut Cx<'_>) {
    let composer = &mut ws.workspace.composer;
    if composer.open_menu != ComposerMenu::Voice {
        composer.apply_action(ComposerAction::DismissMenu);
    }
    composer.dismiss_completions();
    cx.notify();
    if ws.connection_mode == ConnectionMode::Fixture {
        return ws.push_toast(s::NOTIFICATIONS_VOICE_UNAVAILABLE, None, ToastTone::Neutral);
    }
    if !ws.is_live_online(cx) {
        return ws.push_toast(TITLE, Some(OFFLINE_MSG.to_owned()), ToastTone::Neutral);
    }
    let (pending, listening) = control(cx, |c| (c.pending, c.listening));
    if pending {
        return;
    }
    crate::wake_phrase::explain(None, cx);
    if listening {
        stop(cx);
    } else {
        start(true, cx);
    }
    project(ws, cx);
}

/// Pauses the listener so this window can record.
pub(crate) fn pause_for_voice(cx: &mut Cx<'_>) {
    let owner = cx.weak_entity();
    let pause = control(cx, |c| {
        let pause = c.listening && c.paused_by.is_none();
        if pause {
            c.paused_by = Some(owner);
        }
        pause
    });
    if pause {
        crate::wake_feed::stop(cx);
        drop(client(cx, Client::wake_pause));
    }
}

fn target_state(ws: &Ws, target: &str, expected_view: Option<u64>, cx: &App) -> TargetState {
    if !ws.is_live_mode() || norm_profile(&ws.workspace.active_profile) != target {
        return TargetState::Mismatch;
    }
    let Some(c) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return TargetState::Mismatch;
    };
    let tab = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| crate::workspace::draft_store::displayed_view_id(ws))
        .and_then(|vid| c.tabs.iter().find(|t| t.view_id == vid))
        .or_else(|| c.tabs.get(c.selected));
    let Some(tab) = tab else {
        return TargetState::Mismatch;
    };
    if norm_profile(&tab.profile) != target || expected_view.is_some_and(|v| v != tab.view_id) {
        return TargetState::Mismatch;
    }
    let tab_phase = c.phase_for(tab);
    if ws.connection_mode == ConnectionMode::Connected
        && tab_phase == Phase::Online
        && c.phase == Phase::Online
        && norm_profile(c.profile()) == target
    {
        TargetState::Ready
    } else if ws.connection_mode == ConnectionMode::Connecting || tab_phase == Phase::Connecting {
        TargetState::Connecting(tab.view_id)
    } else {
        TargetState::Mismatch
    }
}

fn rearm_after_resume(ws: &mut Ws, cx: &mut Cx<'_>, force: bool) -> bool {
    let ok = force || ws.is_live_online(cx);
    if ok {
        start(false, cx);
    }
    ok
}

fn finish_resume(seq: u64, resumed: bool, cx: &mut App) -> bool {
    let (idle, want_feed) = control(cx, |c| {
        let idle = c.seq == seq && !c.pending && c.paused_by.is_none();
        (idle, idle && c.listening && c.client_capture)
    });
    if !cx.has_global::<Pcg>() || !idle {
        return false;
    }
    if wake_feed::live_workspace_windows(cx).is_empty() {
        if resumed {
            on_all_windows_closed(cx);
        }
        return false;
    }
    if resumed && want_feed && client(cx, |c| c.wake_listener_online()) {
        wake_feed::resume_or_wait(cx);
    }
    true
}

/// Resumes the listener once the window that paused it no longer records.
pub(crate) fn resume_after_voice(ws: &Ws, cx: &mut Cx<'_>) {
    if ws.voice.is_busy() || ws.workspace.composer.transcribing {
        return;
    }
    let me = cx.entity_id();
    let resume = control(cx, |c| {
        if c.routing_wake == Some(me)
            || c.pending_capture
                .as_ref()
                .is_some_and(|p| p.window.entity_id() == me && p.window.upgrade().is_some())
        {
            return false;
        }
        let mine = |w: &WeakEntity<Ws>| w.entity_id() == me || w.upgrade().is_none();
        let resume = c.paused_by.as_ref().is_some_and(mine);
        if resume {
            c.paused_by = None;
        }
        resume && c.listening
    });
    if !resume {
        return;
    }
    let (seq, reply) = (control(cx, |c| c.seq), client(cx, Client::wake_resume));
    let (weak, app): (_, &mut App) = (cx.weak_entity(), cx);
    app.spawn(async move |cx| {
        let resumed = reply.recv().await.is_ok_and(|r| r.resumed);
        if cx.update(|cx| finish_resume(seq, resumed, cx)) {
            wake_feed::finish_resume_ui(&weak, resumed, project, rearm_after_resume, cx);
        }
    })
    .detach();
}

fn expire_pending_capture(id: u64, cx: &mut Cx<'_>) {
    cx.spawn(async move |weak, cx| {
        cx.background_executor()
            .timer(PENDING_CAPTURE_TIMEOUT)
            .await;
        let expired = cx.update(|cx| {
            control(cx, |c| {
                c.pending_capture
                    .take_if(|p| p.id == id && !p.dispatched)
                    .is_some()
            })
        });
        if expired {
            let _ = weak.update(cx, |ws, cx| resume_after_voice(ws, cx));
        }
    })
    .detach();
}

fn check_pending_capture(ws: &Ws, cx: &mut Cx<'_>) -> Option<u64> {
    let me = cx.entity_id();
    let now = Instant::now();
    let inspect = control(cx, |c| {
        if c.pending_capture
            .as_ref()
            .is_some_and(|p| p.window.upgrade().is_none() || (!p.dispatched && now >= p.expires_at))
        {
            c.pending_capture = None;
            return None;
        }
        let p = c.pending_capture.as_ref()?;
        if p.window.entity_id() != me || p.dispatched {
            return None;
        }
        Some((p.id, p.profile.clone(), p.view_id))
    });
    let (id, profile, view_id) = inspect?;
    if ws.voice.is_busy() || ws.workspace.composer.transcribing {
        control(cx, |c| {
            let _ = c.pending_capture.take_if(|p| p.id == id);
        });
        return None;
    }
    match target_state(ws, &profile, view_id, cx) {
        TargetState::Ready => control(cx, |c| {
            let p = c
                .pending_capture
                .as_mut()
                .filter(|p| p.id == id && !p.dispatched)?;
            p.dispatched = true;
            Some(id)
        }),
        TargetState::Connecting(_) => None,
        TargetState::Mismatch => {
            control(cx, |c| {
                let _ = c.pending_capture.take_if(|p| p.id == id);
            });
            None
        }
    }
}

fn trigger_pending_capture(id: u64, ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some((profile, view_id)) = control(cx, |c| {
        let p = c.pending_capture.take_if(|p| p.id == id)?;
        Some((p.profile, p.view_id))
    }) else {
        return;
    };
    if !ws.voice.is_busy()
        && !ws.workspace.composer.transcribing
        && target_state(ws, &profile, view_id, cx) == TargetState::Ready
    {
        crate::voice_start::start(ws, cx);
    }
    resume_after_voice(ws, cx);
}

/// Starts voice input for a heard phrase, in a new chat when the gateway asks for one.
fn on_wake_detected(ws: &mut Ws, hit: WakeDetected, window: &mut Window, cx: &mut Cx<'_>) {
    // The gateway already paused the listener before it sent the event.
    crate::wake_feed::stop(cx);
    let owner = cx.weak_entity();
    let me = cx.entity_id();
    control(cx, |c| {
        c.paused_by = Some(owner.clone());
        c.pending_capture = None;
    });
    if ws.voice.is_busy() {
        return;
    }
    let current = norm_profile(&ws.workspace.active_profile).to_owned();
    let target = hit
        .profile
        .as_deref()
        .map(norm_profile)
        .unwrap_or(&current)
        .to_owned();
    let other = hit.profile.filter(|p| norm_profile(p) != current);
    control(cx, |c| c.routing_wake = Some(me));
    match (other, hit.start_new_session) {
        (Some(p), true) => ws.handle_sidebar_action(SidebarAction::NewChatForAgent(p), window, cx),
        (Some(p), false) => agent_open::switch_profile(ws, p, window, cx),
        (None, true) => ws.start_new_chat(window, cx),
        (None, false) => {}
    }
    let state = target_state(ws, &target, None, cx);
    match state {
        TargetState::Ready => {
            control(cx, |c| c.routing_wake = None);
            crate::voice_start::start(ws, cx);
            resume_after_voice(ws, cx);
        }
        TargetState::Connecting(view_id) => {
            let capture_id = control(cx, |c| {
                c.routing_wake = None;
                c.capture_seq = c.capture_seq.wrapping_add(1);
                let id = c.capture_seq;
                c.pending_capture = Some(PendingWakeCapture {
                    id,
                    window: owner,
                    profile: target,
                    view_id: Some(view_id),
                    expires_at: Instant::now() + PENDING_CAPTURE_TIMEOUT,
                    dispatched: false,
                });
                id
            });
            expire_pending_capture(capture_id, cx);
        }
        TargetState::Mismatch => {
            control(cx, |c| c.routing_wake = None);
            resume_after_voice(ws, cx);
        }
    }
}

/// Hands a detection to the active window, or to `fallback` when no Wings window is active.
fn deliver(hit: WakeDetected, fallback: WeakEntity<Ws>, cx: &mut App) {
    let windows = cx.active_window().into_iter().chain(cx.windows());
    let mut handles: Vec<_> = windows.filter_map(|w| w.downcast::<Ws>()).collect();
    if cx
        .active_window()
        .and_then(|w| w.downcast::<Ws>())
        .is_none()
    {
        handles.retain(|h| {
            h.entity(cx)
                .is_ok_and(|e| e.entity_id() == fallback.entity_id())
        });
    }
    if let Some(handle) = handles.first() {
        let _ = handle.update(cx, |ws, window, cx| on_wake_detected(ws, hit, window, cx));
    }
}

/// Arms the listener when the server has the setting on, without changing it.
fn arm_if_enabled(ws: &Ws, cx: &mut Cx<'_>) {
    let generation = ws.live.connection_generation;
    let due = control(cx, |c| {
        !c.pending && !c.listening && c.probed.replace(generation) != Some(generation)
    });
    if due {
        start(false, cx);
    }
}

/// Follows the connection after each client sync: forgets a lost listener, arms a saved one, and
/// delivers detections.
fn on_sync(ws: &Ws, cx: &mut Cx<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let (has_home, online, hit) = client(cx, |c| {
        let has_home = c.wake.word.home().is_some();
        let online = c.wake_listener_online();
        if has_home && !online {
            c.wake.word.release();
        }
        let hit = online.then(|| c.wake.word.take_detected()).flatten();
        (has_home, online, hit)
    });
    let stale_online = ws.is_live_online(cx);
    let reset = control(cx, |c| {
        let stale =
            !has_home && (c.listening || c.paused_by.is_some() || c.pending_capture.is_some());
        let reset = (has_home && !online) || stale || (c.pending && !stale_online);
        if reset {
            c.reset();
        }
        reset
    });
    if reset || hit.is_some() {
        crate::wake_feed::stop(cx);
    }
    if !ws.is_live_online(cx) {
        control(cx, |c| {
            if !c.listening {
                c.probed = None;
            }
        });
    } else if ws.options.state_preset.is_none() && !real_web_view_denied() {
        arm_if_enabled(ws, cx);
    }
    let dispatch_capture = check_pending_capture(ws, cx);
    // Covers recordings that ended without a chance to resume, such as a closed tab.
    resume_after_voice(ws, cx);
    crate::wake_feed::sync_dictation(ws.voice.is_busy() || ws.workspace.composer.transcribing, cx);
    let owner = cx.weak_entity();
    let (on, pending) = control(cx, |c| (c.shown_on(), c.pending));
    if crate::wake_phrase::is_stale(ws, on, pending, cx) {
        let owner = owner.clone();
        cx.defer(move |cx| {
            let _ = owner.update(cx, project);
        });
    }
    if let Some(id) = dispatch_capture {
        let owner = owner.clone();
        cx.defer(move |cx| {
            if owner
                .update(cx, |ws, cx| trigger_pending_capture(id, ws, cx))
                .is_err()
            {
                control(cx, |c| {
                    let _ = c.pending_capture.take_if(|p| p.id == id);
                });
            }
        });
    }
    if let Some(hit) = hit {
        cx.defer(move |cx| deliver(hit, owner, cx));
    }
}

/// Returns whether client-side `wake.feed` capture should actively stream right now.
pub(crate) fn wants_client_feed(cx: &App) -> bool {
    let want = cx
        .try_global::<WakeControl>()
        .is_some_and(|c| c.listening && c.client_capture && c.paused_by.is_none());
    want && cx
        .try_global::<Pcg>()
        .is_some_and(|g| g.0.wake_listener_online())
}

fn release_gateway_listener(persist: bool, cx: &mut App) {
    if cx.has_global::<Pcg>() {
        if client(cx, |c| c.wake_listener_online()) {
            drop(client(cx, |c| c.wake_stop(persist)));
        }
        client(cx, |c| c.wake.word.release());
    }
}

/// Disarms the listener after a terminal client-capture fault, preserving `probed` to avoid loops.
pub(crate) fn on_feed_fault(msg: &str, cx: &mut App) {
    let active = control(cx, |c| {
        let active = c.listening && c.client_capture;
        if active {
            (c.seq, c.pending) = (c.seq.wrapping_add(1), false);
            c.disarm_local(false);
        }
        active
    });
    if !active {
        return;
    }
    release_gateway_listener(false, cx);
    wake_feed::broadcast_fault(msg.to_owned(), project, warn, cx);
}

/// Releases the client feed and gateway listener once the last workspace window closes.
pub(crate) fn on_all_windows_closed(cx: &mut App) {
    wake_feed::stop(cx);
    if listening(cx) {
        control(cx, WakeControl::reset);
        release_gateway_listener(false, cx);
    }
}

pub(crate) fn listening(cx: &App) -> bool {
    cx.try_global::<WakeControl>()
        .is_some_and(|c| c.listening || c.pending || c.paused_by.is_some())
}

impl WingsWorkspace {
    /// Turns the voice wake word on or off from the composer menu.
    pub fn toggle_wake_word(&mut self, cx: &mut Context<Self>) {
        toggle_wake_word(self, cx);
    }

    /// Follows the listener's connection and delivers wake phrases after a client sync.
    pub fn sync_wake_word(&self, cx: &mut Context<Self>) {
        on_sync(self, cx);
    }
}

#[cfg(test)]
pub(crate) fn test_state(cx: &App) -> (bool, bool, bool, bool) {
    let f = |c: &WakeControl| (c.listening, c.client_capture, c.pending, c.probed.is_some());
    cx.try_global::<WakeControl>()
        .map_or((false, false, false, false), f)
}

#[cfg(test)]
pub(crate) fn set_test_probed(cx: &mut App, gen_id: Option<u64>) {
    control(cx, |c| c.probed = gen_id);
}

#[cfg(test)]
#[path = "wake_glue_tests.rs"]
mod tests;
