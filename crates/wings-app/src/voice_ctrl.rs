//! Dictation for [`WingsWorkspace`]: records, shows words as they are recognized, and puts the
//! transcript in the draft. Also owns the window's one conversation (`voice_conv.rs`), so the two
//! never hold the microphone together.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui::{App, Context, Global};
use wings_composer::model::ComposerAction;
use wings_platform::audio_in::{AudioInError, VOICE_SAMPLE_RATE_HZ};
use wings_platform::audio_out::Pcm;
use wings_protocol::api::Connection;
use wings_protocol::voice::{
    VoiceError, check_voice_ready_for_profile_with_cancel, transcribe_wav_with_cancel,
};
use wings_shell::model::ToastTone;

use crate::runtime::sanitize_error_message;
use crate::voice_io::{Live, Route, io};
use crate::voice_mic::Mic;
use crate::voice_start::Conversation;
use crate::workspace::{ConnectionMode, WingsWorkspace};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;
type Out = Result<String, String>;
type StartOut = Result<Mic, AudioInError>;

const TITLE: &str = "Voice input";
const FAIL: &str = "Voice transcription failed";
const FIXTURE_MSG: &str = "Voice input is not yet enabled in Wings";
const OFFLINE_MSG: &str = "Connect to a Hermes server to use voice input";
const DENIED_MSG: &str = "Microphone access denied — enable it in System Settings";
const UNAVAILABLE_MSG: &str = "Microphone is unavailable — check your audio input device";
const UNSUPPORTED_MSG: &str = "Voice input is not supported on this platform";
const NOT_READY_MSG: &str = "Gateway HTTP client is not ready.";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct VoiceTarget {
    target_session_id: Option<String>,
    target_tab_id: Option<String>,
    target_profile: String,
    started_conn_gen: u64,
    room: Option<room::RoomVoiceScope>,
}

fn in_group_room(ws: &Ws) -> bool {
    crate::workspace_mutations::group_chat_glue::has_active_room(ws)
}

fn active_tab_id(ws: &Ws) -> Option<String> {
    ws.shell.active_tab().map(|t| t.id.clone())
}

impl VoiceTarget {
    fn capture(ws: &Ws) -> Self {
        Self {
            target_session_id: ws.workspace.active_session_id.clone(),
            target_tab_id: active_tab_id(ws),
            target_profile: crate::workspace_mutations::norm_profile(&ws.workspace.active_profile)
                .to_owned(),
            started_conn_gen: ws.live.connection_generation,
            room: room::capture_scope(ws),
        }
    }

    fn matches(&self, ws: &Ws) -> bool {
        if ws.live.connection_generation != self.started_conn_gen
            || crate::workspace_mutations::norm_profile(&ws.workspace.active_profile)
                != self.target_profile
        {
            return false;
        }
        if let Some(scope) = self.room.as_ref() {
            room::matches_scope(scope, ws)
        } else {
            crate::voice_start::Place::on_chat_page(ws)
                && ws.workspace.active_session_id == self.target_session_id
                && active_tab_id(ws) == self.target_tab_id
        }
    }

    fn route(&self, ws: &Ws) -> Option<Route> {
        match self.room.as_ref() {
            Some(scope) => room::route_for(scope, ws),
            None => Route::of(ws),
        }
    }
}

#[derive(Default)]
struct DictationCount(Arc<AtomicUsize>);

impl Global for DictationCount {}

#[derive(Debug)]
pub(crate) struct DictationGuard(Arc<AtomicUsize>);

impl DictationGuard {
    pub(crate) fn acquire(cx: &mut App) -> Self {
        let counter = if let Some(existing) = cx.try_global::<DictationCount>() {
            Arc::clone(&existing.0)
        } else {
            let counter = Arc::new(AtomicUsize::new(0));
            cx.set_global(DictationCount(Arc::clone(&counter)));
            counter
        };
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}

impl Drop for DictationGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Returns how many windows are dictating or holding a conversation.
pub(crate) fn active_dictation_count(cx: &App) -> usize {
    cx.try_global::<DictationCount>()
        .map_or(0, |c| c.0.load(Ordering::Acquire))
}

/// What follows once the dictated words are in the draft.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Next {
    #[default]
    Nothing,
    Send,
    Talk,
}

/// One dictation being recorded.
#[derive(Debug)]
struct Capture {
    _mic: Mic,
    pcm: Vec<i16>,
    /// Samples the recording may reach; `usize::MAX` for no limit.
    limit: usize,
    live: Option<Live>,
}

/// Active mic recorder, target chat scope, cancellation flag, and generation counter so stale
/// results after reconnect, cancel, or switch are ignored and cancelled uploads abort.
#[derive(Debug, Default)]
pub struct VoiceController {
    recorder: Option<Capture>,
    next: Next,
    pub(crate) talk: Option<Conversation>,
    talk_ids: u64,
    generation: u64,
    in_flight_gen: Option<u64>,
    in_flight_cancel: Option<Arc<AtomicBool>>,
    target: Option<VoiceTarget>,
    starting: bool,
    dictation_guard: Option<DictationGuard>,
    room_ui: room::RoomDictationUi,
}

impl Drop for VoiceController {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl VoiceController {
    /// Returns `true` when microphone capture is currently active.
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }
    /// Returns `true` while dictating, transcribing, or in a conversation.
    pub fn is_busy(&self) -> bool {
        self.dictating() || self.talk.is_some()
    }
    /// Escape owns the take from the moment the recording controls appear.
    pub(crate) fn capturing(&self) -> bool {
        self.starting || self.is_recording()
    }
    pub(crate) fn dictating(&self) -> bool {
        self.recorder.is_some() || self.in_flight_gen.is_some()
    }
    pub(super) fn targeting_room(&self) -> bool {
        self.target.as_ref().is_some_and(|t| t.room.is_some())
    }
    pub(crate) fn next_id(&mut self) -> u64 {
        self.talk_ids += 1;
        self.talk_ids
    }
    /// Returns the monotonic generation bumped on each stop or cancel.
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Ends any conversation and recording, closing the microphone, and signals an in-flight
    /// worker to skip its upload.
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(flag) = self.in_flight_cancel.take() {
            flag.store(true, Ordering::Release);
        }
        (self.recorder, self.talk, self.next) = (None, None, Next::Nothing);
        self.dictation_guard = None;
        self.clear_in_flight();
    }
    fn recording(&mut self, vgen: u64) -> Option<&mut Capture> {
        let current = self.generation == vgen;
        self.recorder.as_mut().filter(|_| current)
    }
    fn clear_in_flight(&mut self) {
        (self.in_flight_gen, self.in_flight_cancel) = (None, None);
        (self.target, self.starting) = (None, false);
        if self.recorder.is_none() {
            self.dictation_guard = None;
        }
    }
    fn sync_dictation_guard(&mut self, cx: &mut App) {
        if self.dictating() {
            if self.dictation_guard.is_none() {
                self.dictation_guard = Some(DictationGuard::acquire(cx));
            }
        } else {
            self.dictation_guard = None;
        }
    }
}

/// Appends `transcript` onto `draft`, joining non-empty drafts with one space.
pub fn append_transcript(draft: &str, transcript: &str) -> String {
    let piece = transcript.trim();
    if piece.is_empty() {
        return draft.to_owned();
    }
    if draft.trim().is_empty() {
        return piece.to_owned();
    }
    if draft.chars().last().is_some_and(char::is_whitespace) {
        format!("{draft}{piece}")
    } else {
        format!("{draft} {piece}")
    }
}

pub(crate) fn active_conn(ws: &Ws) -> Option<Connection> {
    Some(ws.secondary.upstream().http_client()?.connection().clone())
}

fn warn(ws: &mut Ws, title: &str, msg: &str, cx: &mut Cx<'_>) {
    ws.push_toast(title, Some(msg.to_owned()), ToastTone::Warning);
    cx.notify();
}

fn begin_in_flight(ws: &mut Ws, target: VoiceTarget, starting: bool) -> (u64, Arc<AtomicBool>) {
    let (vgen, flag) = (
        ws.voice.generation.wrapping_add(1),
        Arc::new(AtomicBool::new(false)),
    );
    (
        ws.voice.generation,
        ws.voice.in_flight_gen,
        ws.voice.starting,
    ) = (vgen, Some(vgen), starting);
    (ws.voice.in_flight_cancel, ws.voice.target) = (Some(Arc::clone(&flag)), Some(target));
    (vgen, flag)
}

pub(crate) fn cancel_voice(ws: &mut Ws) {
    if ws.voice.is_busy()
        || ws.workspace.composer.transcribing
        || ws.voice.room_ui.active
        || ws.voice.room_ui.transcribing
    {
        ws.voice.cancel();
    }
    ws.workspace.composer.voice_active = false;
    ws.workspace.composer.transcribing = false;
    room::clear_ui(ws);
    clear_words(ws);
    crate::voice_conv::project(ws);
}

fn clear_words(ws: &mut Ws) {
    room::clear_words(ws);
}

/// Cancels active capture/transcription on disconnect or connection/session/tab/profile change.
pub(crate) fn cancel_if_disconnected(ws: &mut Ws) {
    let stale = ws.voice.target.as_ref().is_some_and(|t| !t.matches(ws));
    if ws.connection_mode != ConnectionMode::Connected || stale {
        cancel_voice(ws);
    }
    crate::voice_conv::end_if_elsewhere(ws);
}

pub(crate) fn cancel_if_active_tab(ws: &mut Ws, id: &str) {
    if ws.shell.active_tab().is_some_and(|t| t.id == id)
        || ws.workspace.active_session_id.as_deref() == Some(id)
    {
        cancel_voice(ws);
    }
}

pub(crate) fn cancel_if_tab_changes(ws: &mut Ws, id: &str) {
    let same_tab = ws.shell.active_tab().is_some_and(|t| t.id == id);
    let same_session = ws.workspace.active_session_id.as_deref() == Some(id);
    if !same_tab && !same_session {
        cancel_voice(ws);
    }
}

pub(crate) fn audio_in_error_message(err: AudioInError) -> String {
    match err {
        AudioInError::Denied => DENIED_MSG.to_owned(),
        AudioInError::Unsupported => UNSUPPORTED_MSG.to_owned(),
        AudioInError::Unavailable => UNAVAILABLE_MSG.to_owned(),
        AudioInError::Backend(_) => sanitize_error_message(&err.to_string(), &[]),
    }
}

fn apply_start_result(ws: &mut Ws, result: StartOut, cx: &mut Cx<'_>) {
    let target = VoiceTarget::capture(ws);
    let for_room = target.room.is_some();
    match result {
        Ok(mic) => {
            ws.voice.target = Some(target);
            record::record(ws, mic, cx);
            ws.voice.sync_dictation_guard(cx);
            room::set_ui_active(ws, for_room, true, false);
            cx.notify();
        }
        Err(err) => {
            ws.voice.target = None;
            ws.voice.sync_dictation_guard(cx);
            room::set_ui_active(ws, for_room, false, false);
            ws.voice.next = Next::Nothing;
            let msg = audio_in_error_message(err);
            warn(ws, TITLE, &msg, cx);
        }
    }
}

#[cfg(test)]
pub(crate) fn begin_test_dictation(ws: &mut Ws, cx: &mut Cx<'_>) {
    let target = VoiceTarget::capture(ws);
    let _ = begin_in_flight(ws, target, true);
    ws.voice.sync_dictation_guard(cx);
    ws.workspace.composer.voice_active = true;
}

#[cfg(test)]
pub(crate) fn start_capture_failing<F: FnOnce() + Send + 'static>(
    ws: &mut Ws,
    wait: F,
    cx: &mut Cx<'_>,
) {
    start_capture_with(
        ws,
        cx.background_executor().spawn(async move {
            wait();
            Err(AudioInError::Unavailable)
        }),
        cx,
    );
}

fn start_capture_with(
    ws: &mut Ws,
    opened: impl Future<Output = StartOut> + 'static,
    cx: &mut Cx<'_>,
) {
    let target = VoiceTarget::capture(ws);
    let for_room = target.room.is_some();
    let (vgen, _) = begin_in_flight(ws, target.clone(), true);
    ws.voice.sync_dictation_guard(cx);
    room::set_ui_active(ws, for_room, true, false);
    cx.spawn(async move |weak, cx| {
        // A microphone nobody waits for any more closes when `out` is dropped.
        let out = opened.await;
        let _ = weak.update(cx, |ws, cx| {
            finish_start(ws, vgen, &target, Some(out), cx);
        });
    })
    .detach();
    cx.notify();
}

fn finish_start(ws: &mut Ws, vgen: u64, tgt: &VoiceTarget, out: Option<StartOut>, cx: &mut Cx<'_>) {
    let for_room = tgt.room.is_some();
    if ws.voice.generation != vgen
        || ws.connection_mode != ConnectionMode::Connected
        || !tgt.matches(ws)
    {
        if ws.voice.in_flight_gen == Some(vgen) {
            ws.voice.clear_in_flight();
            room::set_ui_active(ws, for_room, false, false);
            cx.notify();
        }
        return;
    }
    ws.voice.clear_in_flight();
    match out {
        Some(res) => apply_start_result(ws, res, cx),
        None => {
            room::set_ui_active(ws, for_room, false, false);
            warn(ws, TITLE, "Microphone worker exited unexpectedly.", cx);
        }
    }
    crate::wake_glue::resume_after_voice(ws, cx);
}

/// Whether this window can record now. Says why when it cannot.
pub(crate) fn ready_to_record(ws: &mut Ws, cx: &mut Cx<'_>) -> bool {
    let in_room = in_group_room(ws);
    if in_room && !room::can_start(ws) {
        return false;
    }
    let mode = ws.connection_mode;
    if mode != ConnectionMode::Connected {
        cancel_voice(ws);
    }
    if !in_room {
        ws.workspace
            .composer
            .apply_action(ComposerAction::DismissMenu);
    }
    let (msg, tone) = match mode {
        ConnectionMode::Fixture => (FIXTURE_MSG.to_owned(), ToastTone::Neutral),
        ConnectionMode::Disconnected | ConnectionMode::Connecting => {
            (OFFLINE_MSG.to_owned(), ToastTone::Warning)
        }
        ConnectionMode::Connected if ws.voice.dictating() => return true,
        ConnectionMode::Connected => {
            let refusal = io(cx).refusal();
            if refusal != Some(AudioInError::Unsupported) && active_conn(ws).is_none() {
                (NOT_READY_MSG.to_owned(), ToastTone::Warning)
            } else if let Some(err) = refusal {
                (audio_in_error_message(err), ToastTone::Warning)
            } else {
                return true;
            }
        }
    };
    ws.push_toast(TITLE, Some(msg), tone);
    cx.notify();
    false
}

/// Takes the microphone from read-aloud, the wake word and every other window.
pub(crate) fn take_microphone(cx: &mut Cx<'_>) {
    crate::speech_glue::stop_speaking(cx);
    crate::wake_glue::pause_for_voice(cx);
    let me = cx.entity_id();
    cx.defer(move |cx| {
        for window in crate::wake_feed::live_workspace_windows(cx) {
            let _ = window.update(cx, |ws, _, cx| {
                if cx.entity_id() == me || !ws.voice.is_busy() {
                    return;
                }
                // Like Desktop, words already dictated in the other window stay in its draft.
                if ws.voice.recorder.is_some() {
                    finish_recording(ws, cx);
                } else if ws.voice.starting || ws.voice.talk.is_some() {
                    cancel_voice(ws);
                }
                cx.notify();
            });
        }
    });
}

/// The dictation switch: records, stops and transcribes, or cancels a start or transcription.
pub(crate) fn toggle_voice(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.voice.talk.is_some() {
        return;
    }
    let in_room = in_group_room(ws);
    if in_room && ws.voice.dictating() {
        if ws.voice.target.as_ref().is_none_or(|t| !t.matches(ws))
            || ws.voice.room_ui.transcribing
            || ws.voice.starting
        {
            return cancel_dictation(ws, cx);
        }
        if ws.voice.recorder.is_some() {
            return finish_recording(ws, cx);
        }
        return;
    }
    if in_room && !room::can_start(ws) {
        return;
    }
    if ws.connection_mode == ConnectionMode::Connected {
        if ws.workspace.composer.transcribing || ws.voice.starting {
            ws.workspace
                .composer
                .apply_action(ComposerAction::DismissMenu);
            return cancel_dictation(ws, cx);
        }
        if ws.voice.recorder.is_some() {
            ws.workspace
                .composer
                .apply_action(ComposerAction::DismissMenu);
            return finish_recording(ws, cx);
        }
        if ws.voice.in_flight_gen.is_some() {
            return;
        }
    }
    if !ready_to_record(ws, cx) {
        return;
    }
    take_microphone(cx);
    let opened = io(cx).open_mic();
    let opened = async move {
        opened
            .recv()
            .await
            .unwrap_or(Err(AudioInError::Unavailable))
    };
    start_capture_with(ws, opened, cx);
}

/// Discards the recording or transcription. The draft stays as it was.
pub(crate) fn cancel_dictation(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.voice.talk.is_some() {
        return;
    }
    cancel_voice(ws);
    crate::wake_glue::resume_after_voice(ws, cx);
    cx.notify();
}

/// Stops recording and sends the draft once the words are in it.
pub(crate) fn finish_and_send(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.voice.target.as_ref().is_some_and(|t| !t.matches(ws)) {
        cancel_dictation(ws, cx);
        return;
    }
    if ws.voice.recorder.is_some() {
        ws.voice.next = Next::Send;
        finish_recording(ws, cx);
    }
}

/// Turns dictation off ahead of a conversation. True when the conversation starts later.
pub(crate) fn finish_before_talk(ws: &mut Ws, cx: &mut Cx<'_>) -> bool {
    if ws.voice.recorder.is_some() {
        ws.voice.next = Next::Talk;
        finish_recording(ws, cx);
        return ws.voice.next == Next::Talk;
    }
    if ws.voice.starting {
        cancel_voice(ws);
        return false;
    }
    let waiting = ws.voice.in_flight_gen.is_some();
    if waiting {
        ws.voice.next = Next::Talk;
    }
    waiting
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkerOutcome {
    Canceled,
    Done(Out),
}

fn finish_recording(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(rec) = ws.voice.recorder.take() else {
        return;
    };
    let for_room = ws.voice.targeting_room();
    room::set_ui_active(ws, for_room, false, false);
    let Some(target) = ws.voice.target.take().filter(|t| t.matches(ws)) else {
        return cancel_dictation(ws, cx);
    };
    let Some(route) = target.route(ws) else {
        cancel_voice(ws);
        return warn(ws, TITLE, NOT_READY_MSG, cx);
    };
    let (voice_gen, cancel) = begin_in_flight(ws, target.clone(), false);
    ws.voice.sync_dictation_guard(cx);
    room::set_ui_active(ws, for_room, false, true);
    room::clear_levels(ws, for_room);
    let Capture {
        _mic: mic,
        pcm,
        live,
        ..
    } = rec;
    drop(mic);
    let (io, tok) = (io(cx), route.conn.token.clone());
    cx.spawn(async move |weak, cx| {
        let streamed = match live {
            Some(live) => live.finish().await,
            None => None,
        };
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let outcome = if let Some(text) = streamed {
            Some(WorkerOutcome::Done(Ok(text)))
        } else {
            let pcm = Pcm {
                sample_rate: VOICE_SAMPLE_RATE_HZ,
                samples: pcm,
            };
            let done = io.transcribe(route, pcm, Arc::clone(&cancel));
            done.recv().await.ok()
        };
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let _ = weak.update(cx, |this, cx| {
            finish_worker_outcome(this, voice_gen, &target, &tok, outcome, cx);
        });
    })
    .detach();
    cx.notify();
}

pub(crate) fn transcribe_pcm(
    pcm: &Pcm,
    conn: &Connection,
    prof: Option<&str>,
    cancel_flag: &AtomicBool,
) -> WorkerOutcome {
    let canceled = Cell::new(false);
    let out = transcribe_pcm_with(
        pcm,
        cancel_flag,
        || match check_voice_ready_for_profile_with_cancel(conn, prof, cancel_flag) {
            Ok(ready) => Ok(ready),
            Err(VoiceError::Transport("canceled")) => {
                canceled.set(true);
                Ok(false)
            }
            Err(e) => Err(format!("Could not check voice readiness: {e}")),
        },
        |wav| match transcribe_wav_with_cancel(conn, wav, prof, cancel_flag) {
            Ok(r) => {
                r.ok.then_some(r.transcript)
                    .ok_or_else(|| "Gateway rejected the transcription request.".to_owned())
            }
            Err(VoiceError::Transport("canceled")) => {
                canceled.set(true);
                Ok(String::new())
            }
            Err(e) => Err(e.to_string()),
        },
    );
    if canceled.get() || cancel_flag.load(Ordering::Acquire) {
        WorkerOutcome::Canceled
    } else {
        WorkerOutcome::Done(out)
    }
}

fn transcribe_pcm_with(
    pcm: &Pcm,
    cancel_flag: &AtomicBool,
    check_ready: impl FnOnce() -> Result<bool, String>,
    upload: impl FnOnce(&[u8]) -> Out,
) -> Out {
    if cancel_flag.load(Ordering::Acquire) || pcm.samples.is_empty() {
        return Ok(String::new());
    }
    let ready = check_ready();
    if cancel_flag.load(Ordering::Acquire) {
        return Ok(String::new());
    }
    if !ready? {
        return Err("Speech-to-text is disabled in settings.".to_owned());
    }
    let wav = pcm.to_wav();
    if cancel_flag.load(Ordering::Acquire) {
        return Ok(String::new());
    }
    let out = upload(&wav);
    if cancel_flag.load(Ordering::Acquire) {
        return Ok(String::new());
    }
    out
}

fn clear_in_flight_if_gen(ws: &mut Ws, voice_gen: u64, cx: &mut Cx<'_>) {
    if ws.voice.in_flight_gen == Some(voice_gen) {
        let for_room = ws.voice.targeting_room();
        ws.voice.clear_in_flight();
        room::set_ui_active(ws, for_room, false, false);
        ws.voice.next = Next::Nothing;
        clear_words(ws);
        crate::wake_glue::resume_after_voice(ws, cx);
        cx.notify();
    }
}

fn finish_worker_outcome(
    ws: &mut Ws,
    voice_gen: u64,
    target: &VoiceTarget,
    tok: &str,
    outcome: Option<WorkerOutcome>,
    cx: &mut Cx<'_>,
) {
    match outcome {
        Some(WorkerOutcome::Canceled) => clear_in_flight_if_gen(ws, voice_gen, cx),
        Some(WorkerOutcome::Done(out)) => {
            finish_transcription(ws, voice_gen, target, tok, Some(out), cx);
        }
        None => finish_transcription(ws, voice_gen, target, tok, None, cx),
    }
}

fn finish_transcription(
    ws: &mut Ws,
    voice_gen: u64,
    target: &VoiceTarget,
    tok: &str,
    out: Option<Out>,
    cx: &mut Cx<'_>,
) {
    let stale = ws.voice.generation != voice_gen
        || ws.connection_mode != ConnectionMode::Connected
        || !target.matches(ws);
    if stale {
        clear_in_flight_if_gen(ws, voice_gen, cx);
        return;
    }
    let for_room = target.room.is_some();
    ws.voice.clear_in_flight();
    room::set_ui_active(ws, for_room, false, false);
    clear_words(ws);
    let next = std::mem::take(&mut ws.voice.next);
    if next == Next::Talk && !for_room {
        // The conversation starts whether or not anything was dictated.
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = owner.update(cx, crate::voice_start::start);
        });
    } else {
        crate::wake_glue::resume_after_voice(ws, cx);
    }
    match out {
        Some(Ok(t)) if for_room => {
            if !room::deliver(ws, &t, next == Next::Send, cx) {
                warn(ws, "No speech detected", "Try again.", cx);
            }
        }
        Some(Ok(t)) if t.trim().is_empty() && next == Next::Talk => {}
        Some(Ok(t)) if t.trim().is_empty() => warn(ws, "No speech detected", "Try again.", cx),
        Some(Ok(t)) if ws.composer_input.read(cx).marked_range().is_some() => {
            // New IME composition started in flight; keep both inputs until a fresh Send.
            ws.composer_input
                .update(cx, |i, cx| i.append_dictation_while_marked(&t, cx));
            cx.notify();
        }
        Some(Ok(t)) => {
            let input = ws.composer_input.read(cx).text();
            let cur = &ws.workspace.composer.text;
            let draft = if cur.is_empty() { input } else { cur };
            ws.workspace.composer.text = append_transcript(draft, &t);
            ws.flush_live_draft(cx);
            ws.sync_composer_input(cx);
            if next == Next::Send {
                ws.handle_composer_action(ComposerAction::Submit, cx);
            }
            cx.notify();
        }
        Some(Err(raw)) => {
            let card = ws.active_card_token(cx);
            let clean = sanitize_error_message(&raw, &[tok, card.as_str()]);
            let msg = if clean.is_empty() {
                "Could not transcribe audio."
            } else {
                &clean
            };
            warn(ws, FAIL, msg, cx);
        }
        None => warn(ws, FAIL, "Transcription worker exited unexpectedly.", cx),
    }
}

pub use room::preview as preview_room_dictation;
pub(crate) use room::{
    handle_action as handle_room_strip_action, render_strip as render_room_strip,
};

#[path = "voice_record.rs"]
mod record;
#[path = "voice_room.rs"]
mod room;
#[cfg(test)]
#[path = "voice_room_tests.rs"]
mod room_tests;
#[cfg(test)]
#[path = "voice_ctrl_tests.rs"]
mod tests;
