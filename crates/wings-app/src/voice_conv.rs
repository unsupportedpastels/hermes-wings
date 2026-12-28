//! Runs a voice conversation in one window: owns the microphone, the sockets and the reply's
//! playback, and carries out what [`VoiceLoop`] decides.
//!
//! The conversation belongs to the chat it started in. Dropping [`Talk`] releases everything, so
//! every exit path (End, chat switch, closed window, disconnect) is the same one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use gpui::{BorrowAppContext, Context};
use wings_composer::voice_ui::{SpeechFailureUi, TalkUi, VoiceAction, classify_speech_failure};
use wings_i18n::generated::{function_signature, strings as s};
use wings_platform::audio_in::{AudioInError, VOICE_SAMPLE_RATE_HZ};
use wings_platform::audio_out::Pcm;
use wings_protocol::core::queue::BusyInputMode;
use wings_protocol::core::queue::reply_wire::Spoken;
use wings_protocol::tts::SpeakInput;
use wings_protocol::voice_prefs::VoicePrefs;
use wings_shell::model::ToastTone;

use crate::globals::{ProtocolClientGlobal as Pcg, SoundsGlobal};
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::runtime::sanitize_error_message;
use crate::speech_glue::voice::{TurnSnapshot, turn_snapshot};
use crate::voice_ctrl::{self, DictationGuard, WorkerOutcome};
use crate::voice_io::{Live, Route, VoiceIo, io, stream_mode};
use crate::voice_loop::{Effect, Notice, VoiceLoop};
use crate::voice_mic::{Mic, MicFault, MicFrame, frame_level};
use crate::voice_start::{Conversation, Place, Starting};
use crate::workspace::{ConnectionMode, WingsWorkspace};

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

/// A reply being spoken, and where the rest of it goes.
struct Speech {
    cancel: Arc<AtomicBool>,
    input: mpsc::Sender<SpeakInput>,
}

/// One running conversation and everything it holds open.
pub(crate) struct Talk {
    /// Separates this conversation's late answers from the next one's.
    pub(crate) id: u64,
    pub(crate) place: Place,
    machine: VoiceLoop,
    io: Arc<dyn VoiceIo>,
    route: Route,
    /// The submitted turn was seen running.
    seen_busy: bool,
    /// The newest reply and stop when the turn was submitted.
    before: (Option<u64>, u64),
    mic: Option<Mic>,
    /// Bumped whenever the microphone is asked to open or close.
    mic_turn: u64,
    opening: bool,
    live: Option<(u64, Live)>,
    speech: Option<Speech>,
    /// Blips while it is held.
    thinking: Option<Box<dyn std::any::Any>>,
    cancel: Arc<AtomicBool>,
    _busy: DictationGuard,
}

impl std::fmt::Debug for Talk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Talk")
            .field("id", &self.id)
            .field("status", &self.machine.status())
            .finish_non_exhaustive()
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.stop_speech();
    }
}

impl Talk {
    fn stop_speech(&mut self) {
        if let Some(speech) = self.speech.take() {
            speech.cancel.store(true, Ordering::Release);
        }
    }

    fn tell(&self, input: SpeakInput) {
        if let Some(speech) = &self.speech {
            // Nobody listens any more once the voice failed; that is reported on its own.
            let _ = speech.input.send(input);
        }
    }
}

fn sentence(key: &str, slot: &str, value: &str) -> String {
    function_signature(key)
        .and_then(|sig| sig.split_once("=>"))
        .map_or_else(String::new, |(_, body)| body.trim().replace(slot, value))
}

pub(crate) fn handle(ws: &mut Ws, action: VoiceAction, cx: &mut Cx<'_>) {
    match action {
        VoiceAction::ToggleTalk if ws.voice.talk.is_some() => end(ws, cx),
        VoiceAction::ToggleTalk => crate::voice_start::start(ws, cx),
        VoiceAction::ToggleMute if normal(ws).is_none() => crate::voice_call::toggle_mute(ws, cx),
        VoiceAction::ToggleMute => step(ws, VoiceLoop::toggle_mute, cx),
        VoiceAction::EndTalk => end(ws, cx),
        VoiceAction::CancelDictation => voice_ctrl::cancel_dictation(ws, cx),
        VoiceAction::SendDictation => voice_ctrl::finish_and_send(ws, cx),
    }
}

/// Opens a normal conversation: record, transcribe, answer, read aloud.
pub(crate) fn open(ws: &mut Ws, starting: Starting, cx: &mut Cx<'_>) {
    let Starting {
        id,
        route,
        place,
        busy,
    } = starting;
    let io = io(cx);
    let mut machine = VoiceLoop::new(VoicePrefs::default(), io.can_speak());
    let _ = machine.turn(place.chat.busy, None);
    let prefs = io.prefs(route.clone());
    ws.workspace.composer.voice.speech_failure = None;
    ws.voice.talk = Some(Conversation::Normal(Box::new(Talk {
        id,
        machine,
        io,
        route,
        seen_busy: place.chat.busy,
        before: (place.chat.reply_key, place.chat.stopped),
        place,
        mic: None,
        mic_turn: 0,
        opening: false,
        live: None,
        speech: None,
        thinking: None,
        cancel: Arc::new(AtomicBool::new(false)),
        _busy: busy,
    })));
    cx.spawn(async move |weak, cx| {
        let Ok(prefs) = prefs.recv().await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| apply_prefs(ws, id, prefs, cx));
    })
    .detach();
    step(ws, VoiceLoop::start, cx);
}

pub(crate) fn end(ws: &mut Ws, cx: &mut Cx<'_>) {
    match &ws.voice.talk {
        Some(Conversation::Normal(_)) => step(ws, VoiceLoop::end, cx),
        Some(Conversation::Live(_)) => crate::voice_call::end(ws, cx),
        Some(Conversation::Starting(_)) => closed(ws, cx),
        None => {}
    }
}

/// Leaves the conversation, whatever it was, and gives the microphone back to the wake word.
pub(crate) fn closed(ws: &mut Ws, cx: &mut Cx<'_>) {
    ws.voice.talk = None;
    crate::wake_glue::resume_after_voice(ws, cx);
    project(ws);
    cx.notify();
}

/// Names the word that ends the conversation.
pub(crate) fn tell_stop_word(ws: &mut Ws, phrase: Option<String>, cx: &mut Cx<'_>) {
    if let Some(phrase) = phrase {
        let tip = sentence("notifications.voice.sayStopToEnd", "{phrase}", &phrase);
        ws.push_toast(&tip, None, ToastTone::Neutral);
        cx.notify();
    }
}

fn apply_prefs(ws: &mut Ws, id: u64, prefs: VoicePrefs, cx: &mut Cx<'_>) {
    let Some(talk) = current(ws, id) else {
        return;
    };
    if !prefs.stt_enabled {
        let why = s::NOTIFICATIONS_VOICE_CONFIGURE_SPEECH_TO_TEXT.to_owned();
        notify(ws, s::NOTIFICATIONS_VOICE_UNAVAILABLE, Some(why), cx);
        return end(ws, cx);
    }
    let phrase = prefs.stop.advertised().map(str::to_owned);
    talk.machine.set_prefs(prefs);
    tell_stop_word(ws, phrase, cx);
}

fn normal(ws: &mut Ws) -> Option<&mut Talk> {
    match ws.voice.talk.as_mut() {
        Some(Conversation::Normal(talk)) => Some(talk),
        _ => None,
    }
}

fn current(ws: &mut Ws, id: u64) -> Option<&mut Talk> {
    normal(ws).filter(|t| t.id == id)
}

/// Feeds the state machine and carries out what it asks for.
fn step(ws: &mut Ws, feed: impl FnOnce(&mut VoiceLoop) -> Vec<Effect>, cx: &mut Cx<'_>) {
    let Some(talk) = normal(ws) else {
        return;
    };
    let effects = feed(&mut talk.machine);
    for effect in effects {
        run(ws, effect, cx);
    }
    think_aloud(ws, cx);
    project(ws);
    cx.notify();
}

/// Starts or stops the thinking sound to match the conversation.
fn think_aloud(ws: &mut Ws, cx: &Cx<'_>) {
    let Some(talk) = normal(ws) else {
        return;
    };
    let muted = cx
        .try_global::<SoundsGlobal>()
        .is_some_and(|s| s.0.is_muted());
    if muted || !talk.machine.waits_in_silence() || !talk.io.can_speak() {
        talk.thinking = None;
    } else if talk.thinking.is_none() {
        talk.thinking = Some(talk.io.think());
    }
}

fn step_if(
    ws: &mut Ws,
    id: u64,
    feed: impl FnOnce(&mut VoiceLoop) -> Vec<Effect>,
    cx: &mut Cx<'_>,
) {
    if current(ws, id).is_some() {
        step(ws, feed, cx);
    }
}

/// Copies the conversation into the composer, or clears it when there is none.
pub(crate) fn project(ws: &mut Ws) {
    let agent = agent_name(ws);
    let ui = &mut ws.workspace.composer.voice;
    let Some(talk) = &ws.voice.talk else {
        if ui.talk.take().is_some() {
            ui.words.clear();
            ui.levels.clear();
        }
        ui.speech_failure = None;
        return;
    };
    let (words, now) = match talk {
        Conversation::Starting(_) => {
            let agent = TalkUi {
                agent,
                ..TalkUi::default()
            };
            (String::new(), agent)
        }
        Conversation::Live(call) => (call.words(), call.ui(agent)),
        Conversation::Normal(talk) => {
            let now = TalkUi {
                agent,
                status: talk.machine.status(),
                muted: talk.machine.muted(),
                mic_open: talk.mic.is_some(),
            };
            (talk.machine.words().to_owned(), now)
        }
    };
    (ui.words, ui.talk) = (words, Some(now));
}

fn agent_name(ws: &Ws) -> String {
    let profile = ws.workspace.active_profile.as_str();
    let agents = &ws.workspace.sidebar.agents;
    let card = agents.iter().find(|a| a.profile == profile);
    let name = card.map_or(profile, |a| a.display_name.as_str()).trim();
    if name.is_empty() || name.eq_ignore_ascii_case("default") {
        "Hermes".to_owned()
    } else {
        name.to_owned()
    }
}

fn notify(ws: &mut Ws, title: &str, why: Option<String>, cx: &mut Cx<'_>) {
    ws.push_toast(title, why, ToastTone::Warning);
    cx.notify();
}

fn run(ws: &mut Ws, effect: Effect, cx: &mut Cx<'_>) {
    let Some(talk) = normal(ws) else {
        return;
    };
    match effect {
        Effect::OpenMic => open_mic(talk, cx),
        Effect::CloseMic => {
            (talk.mic, talk.opening) = (None, false);
            talk.mic_turn += 1;
            ws.workspace.composer.voice.levels.clear();
        }
        Effect::StreamStart { take, pcm } => start_words(talk, take, pcm, cx),
        Effect::StreamPcm(pcm) => {
            if let Some((_, live)) = &talk.live {
                live.push(pcm);
            }
        }
        Effect::StreamCancel => talk.live = None,
        Effect::Transcribe { take, pcm } => transcribe(talk, take, pcm, cx),
        Effect::Submit(text) => submit(ws, text, cx),
        Effect::Aside(text) => {
            let view = talk.place.chat.view_id;
            let accepted = steer(view, text, BusyInputMode::Steer, cx);
            follow_up(ws, move |m| m.aside_result(accepted), cx);
        }
        Effect::Interrupt => crate::queue_glue::stop_live_turn(ws, cx),
        Effect::Speak(text) => speak(talk, text, cx),
        Effect::SpeakMore(text) => talk.tell(SpeakInput::Text(text)),
        Effect::SpeakEnd => talk.tell(SpeakInput::End),
        Effect::StopSpeech => talk.stop_speech(),
        Effect::Park(text) => park(ws, &text, cx),
        Effect::Notify(notice) => tell(ws, notice, cx),
        Effect::Ended => {
            ws.voice.talk = None;
            crate::wake_glue::resume_after_voice(ws, cx);
        }
    }
}

/// Runs a nested decision without projecting twice.
fn follow_up(ws: &mut Ws, feed: impl FnOnce(&mut VoiceLoop) -> Vec<Effect>, cx: &mut Cx<'_>) {
    let Some(talk) = normal(ws) else {
        return;
    };
    for effect in feed(&mut talk.machine) {
        run(ws, effect, cx);
    }
}

fn open_mic(talk: &mut Talk, cx: &Cx<'_>) {
    if talk.mic.is_some() || talk.opening {
        return;
    }
    talk.opening = true;
    talk.mic_turn += 1;
    let (id, turn) = (talk.id, talk.mic_turn);
    let opened = talk.io.open_mic();
    cx.spawn(async move |weak, cx| {
        let result = opened.recv().await;
        let result = result.unwrap_or(Err(AudioInError::Unavailable));
        // A microphone nobody waits for any more closes here, when `result` is dropped.
        let _ = weak.update(cx, |ws, cx| mic_opened(ws, id, turn, result, cx));
    })
    .detach();
}

fn mic_opened(ws: &mut Ws, id: u64, turn: u64, result: Result<Mic, AudioInError>, cx: &mut Cx<'_>) {
    let Some(talk) = current(ws, id).filter(|t| t.mic_turn == turn) else {
        return;
    };
    talk.opening = false;
    let mic = match result {
        Ok(mic) => mic,
        Err(err) => return step(ws, |m| m.mic_fault(&MicFault::Device(err)), cx),
    };
    let frames = mic.frames.clone();
    talk.mic = Some(mic);
    cx.spawn(async move |weak, cx| {
        loop {
            let frame = Mic::next_frame(&frames).await;
            let fault = frame.is_err();
            let alive = weak.update(cx, |ws, cx| on_frame(ws, id, turn, frame, cx));
            if fault || !alive.unwrap_or(false) {
                return;
            }
        }
    })
    .detach();
    step(ws, VoiceLoop::mic_opened, cx);
}

fn on_frame(ws: &mut Ws, id: u64, turn: u64, frame: MicFrame, cx: &mut Cx<'_>) -> bool {
    let live = |ws: &mut Ws| current(ws, id).is_some_and(|t| t.mic_turn == turn);
    if !live(ws) {
        return false;
    }
    match frame {
        Ok(heard) => {
            let level = frame_level(&heard);
            ws.workspace.composer.voice.push_level(level);
            step(ws, |m| m.frame(&heard), cx);
        }
        Err(fault) => {
            if let Some(talk) = current(ws, id) {
                talk.mic = None;
            }
            step(ws, |m| m.mic_fault(&fault), cx);
        }
    }
    live(ws)
}

fn start_words(talk: &mut Talk, take: u64, pcm: Vec<i16>, cx: &Cx<'_>) {
    talk.live = None;
    let Some(mode) = stream_mode(talk.machine.prefs().conversation_words, true) else {
        return;
    };
    let (tx, words) = async_channel::unbounded();
    let live = talk.io.stream(talk.route.clone(), mode, tx);
    live.push(pcm);
    talk.live = Some((take, live));
    let id = talk.id;
    cx.spawn(async move |weak, cx| {
        while let Ok(text) = words.recv().await {
            let shown = weak.update(cx, |ws, cx| {
                step_if(
                    ws,
                    id,
                    |m| {
                        m.partial(take, text);
                        Vec::new()
                    },
                    cx,
                );
            });
            if shown.is_err() {
                return;
            }
        }
    })
    .detach();
}

fn transcribe(talk: &mut Talk, take: u64, samples: Vec<i16>, cx: &Cx<'_>) {
    let live = talk.live.take().filter(|l| l.0 == take).map(|l| l.1);
    let (id, io, route) = (talk.id, Arc::clone(&talk.io), talk.route.clone());
    let cancel = Arc::clone(&talk.cancel);
    let token = talk.route.conn.token.clone();
    cx.spawn(async move |weak, cx| {
        let streamed = match live {
            Some(live) => live.finish().await,
            None => None,
        };
        let out = if let Some(text) = streamed {
            Ok(text)
        } else if cancel.load(Ordering::Acquire) {
            return;
        } else {
            let pcm = Pcm {
                sample_rate: VOICE_SAMPLE_RATE_HZ,
                samples,
            };
            match io.transcribe(route, pcm, cancel).recv().await {
                Ok(WorkerOutcome::Done(out)) => out,
                Ok(WorkerOutcome::Canceled) => return,
                Err(_) => Err(String::new()),
            }
        };
        let out = out.map_err(|e| sanitize_error_message(&e, &[&token]));
        let _ = weak.update(cx, |ws, cx| {
            step_if(ws, id, |m| m.transcript(take, out), cx);
        });
    })
    .detach();
}

/// Sends spoken words as the next message, leaving any typed draft where it was. `call`: the recent
/// words of a live call. False when the chat cannot take the message.
pub(crate) fn send_spoken(ws: &mut Ws, text: &str, call: Option<String>, cx: &mut Cx<'_>) -> bool {
    let c = &ws.workspace.composer;
    if c.editing_message.is_some() || c.queue_ui.editing_id.is_some() || !cx.has_global::<Pcg>() {
        return false;
    }
    let displayed = crate::workspace::draft_store::displayed_view_id(ws);
    let draft = std::mem::replace(&mut ws.workspace.composer.text, text.to_owned());
    let spoken = Spoken {
        text: text.to_owned(),
        call,
    };
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        if let Some((_, prev)) = focus_displayed_view_guard(c, displayed) {
            c.spoken = Some(spoken);
            restore_view_guard(c, prev);
        }
    });
    let sent = ws.submit_live_draft_admitted(cx);
    if !sent {
        cx.update_global::<Pcg, _>(|g, _| {
            let c = &mut g.0;
            if let Some((_, prev)) = focus_displayed_view_guard(c, displayed) {
                c.spoken = None;
                c.clear_held_enter();
                restore_view_guard(c, prev);
            }
        });
    }
    ws.workspace.composer.text = draft;
    ws.flush_live_draft(cx);
    ws.sync_composer_input(cx);
    sent
}

fn submit(ws: &mut Ws, text: String, cx: &mut Cx<'_>) {
    let before = turn_snapshot(ws, cx).map(|t| (t.reply_key, t.stopped));
    if !send_spoken(ws, &text, None, cx) {
        return follow_up(ws, |m| m.submit_failed(text), cx);
    }
    if let Some(talk) = normal(ws) {
        (talk.seen_busy, talk.before) = (false, before.unwrap_or_default());
    }
}

/// Adds words to the running turn of a chat. False when it cannot take them.
pub(crate) fn steer(view: u64, text: String, mode: BusyInputMode, cx: &mut Cx<'_>) -> bool {
    if !cx.has_global::<Pcg>() {
        return false;
    }
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let Some((i, prev)) = focus_displayed_view_guard(c, Some(view)) else {
            return false;
        };
        let draft = std::mem::replace(&mut c.tabs[i].draft, text);
        let sent = c.steer_draft(mode);
        c.tabs[i].draft = draft;
        restore_view_guard(c, prev);
        sent
    })
}

fn park(ws: &mut Ws, text: &str, cx: &mut Cx<'_>) {
    let draft = voice_ctrl::append_transcript(&ws.workspace.composer.text, text);
    ws.workspace.composer.text = draft;
    ws.flush_live_draft(cx);
    ws.sync_composer_input(cx);
}

fn speak(talk: &mut Talk, text: String, cx: &Cx<'_>) {
    talk.stop_speech();
    let cancel = Arc::new(AtomicBool::new(false));
    let (input, words) = mpsc::channel();
    talk.speech = Some(Speech {
        cancel: Arc::clone(&cancel),
        input,
    });
    talk.tell(SpeakInput::Text(text));
    let (tell, sentences) = async_channel::unbounded();
    let done = talk
        .io
        .speak(talk.route.clone(), words, Arc::clone(&cancel), tell);
    let (id, token) = (talk.id, talk.route.conn.token.clone());
    let stopped = Arc::clone(&cancel);
    cx.spawn(async move |weak, cx| {
        while let Ok(sentence) = sentences.recv().await {
            if stopped.load(Ordering::Acquire) {
                return;
            }
            let _ = weak.update(cx, |ws, cx| {
                if let Some(talk) = current(ws, id) {
                    talk.machine.heard(&sentence);
                    if ws.workspace.composer.voice.speech_failure.take().is_some() {
                        cx.notify();
                    }
                    think_aloud(ws, cx);
                }
            });
        }
    })
    .detach();
    cx.spawn(async move |weak, cx| {
        let out = done.recv().await.unwrap_or_else(|_| Err(String::new()));
        // A stopped reply was already dealt with where it was stopped.
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let out = out.map_err(|e| sanitize_error_message(&e, &[&token]));
        let _ = weak.update(cx, |ws, cx| {
            if out.is_ok() && current(ws, id).is_some() {
                ws.workspace.composer.voice.speech_failure = None;
            }
            step_if(ws, id, |m| m.playback_ended(out), cx);
        });
    })
    .detach();
}

fn tell(ws: &mut Ws, notice: Notice, cx: &mut Cx<'_>) {
    let (title, why) = match notice {
        Notice::Mic(err) => (
            s::NOTIFICATIONS_VOICE_MICROPHONE_FAILED,
            voice_ctrl::audio_in_error_message(err),
        ),
        Notice::Transcription(why) => (s::NOTIFICATIONS_VOICE_TRANSCRIPTION_FAILED, why),
        Notice::Playback(why) => {
            ws.workspace.composer.voice.speech_failure = Some(classify_speech_failure(&why));
            cx.notify();
            return;
        }
        Notice::NoSpeech => {
            ws.workspace.composer.voice.speech_failure = Some(SpeechFailureUi::unavailable());
            cx.notify();
            return;
        }
    };
    notify(ws, title, Some(why).filter(|w| !w.is_empty()), cx);
}

/// Follows the chat's turns after each client sync.
pub(crate) fn on_sync(ws: &Ws, cx: &mut Cx<'_>) {
    let unavailable = io(cx).refusal() == Some(AudioInError::Unsupported);
    if ws.workspace.composer.voice.unavailable != unavailable {
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |ws, cx| {
                ws.workspace.composer.voice.unavailable = unavailable;
                cx.notify();
            });
        });
    }
    let Some(Conversation::Normal(talk)) = &ws.voice.talk else {
        return;
    };
    let id = talk.id;
    let now = turn_snapshot(ws, cx);
    let owner = cx.weak_entity();
    cx.defer(move |cx| {
        let _ = owner.update(cx, |ws, cx| follow_turn(ws, id, now, cx));
    });
}

fn follow_turn(ws: &mut Ws, id: u64, now: Option<TurnSnapshot>, cx: &mut Cx<'_>) {
    let Some(talk) = current(ws, id) else {
        return;
    };
    let Some(now) = now.filter(|n| talk.place.follow(n)) else {
        return end(ws, cx);
    };
    if now.busy {
        talk.seen_busy = true;
        let text = now.reply_after(talk.before.0);
        return step(
            ws,
            |m| {
                let mut out = m.turn(true, None);
                out.extend(text.map(|t| m.reply_grew(&t)).unwrap_or_default());
                out
            },
            cx,
        );
    }
    let answered = now.reply_key != talk.before.0 && now.reply_key.is_some();
    let stopped = now.stopped > talk.before.1;
    if std::mem::take(&mut talk.seen_busy) || answered {
        let text = now.reply_after(talk.before.0);
        talk.before = (now.reply_key, now.stopped);
        let reply = text.filter(|_| now.reply.is_some() && answered && !stopped);
        step(ws, |m| m.turn(false, reply), cx);
    }
}

/// Ends a conversation whose chat, connection or page is no longer the one shown.
pub(crate) fn end_if_elsewhere(ws: &mut Ws) {
    let stale = ws.connection_mode != ConnectionMode::Connected
        || ws
            .voice
            .talk
            .as_ref()
            .is_some_and(|t| !t.place().is_shown(ws));
    if stale && ws.voice.talk.take().is_some() {
        project(ws);
    }
}

#[cfg(test)]
#[path = "voice_conv_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "voice_conv_notice_tests.rs"]
mod notice_tests;
