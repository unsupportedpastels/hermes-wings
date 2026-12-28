//! A live voice call in one window: owns the microphone and the line to the provider, and carries
//! out in the chat what [`Call`] decides.
//!
//! Dropping [`LiveCall`] closes the microphone and hangs up, so every way out is the same one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime};

use gpui::{App, BorrowAppContext, Context, Subscription};
use serde_json::{Value, json};
use wings_composer::voice_ui::{TalkStatus, TalkUi};
use wings_i18n::generated::strings as s;
use wings_i18n::voice_live as t;
use wings_platform::audio_in::AudioInError;
use wings_protocol::core::queue::BusyInputMode;
use wings_protocol::core::{Client, Tab};
use wings_protocol::voice_live::call::{Busy, Call, Chat, Do, Status};
use wings_protocol::voice_live::line::{Command, Signal};
use wings_protocol::voice_live::progress::{Progress, note};
use wings_protocol::voice_live::session::{Engine, Fallback, History};
use wings_protocol::voice_live::{End, Event, Ms, Speaker};
use wings_shell::model::ToastTone;

use crate::error_card_glue::now_ms;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::runtime::sanitize_error_message;
use crate::speech_glue::voice::{TurnSnapshot, turn_snapshot};
use crate::voice_barge::Monitor;
use crate::voice_conv;
use crate::voice_ctrl::{DictationGuard, audio_in_error_message};
use crate::voice_io::{Route, io};
use crate::voice_mic::{LEVEL_WINDOW, Mic, MicFault, MicFrame, SLEEP_GAP, readings};
use crate::voice_start::{Conversation, Place, Starting, decide, ended, refuse};
use crate::workspace::{ConnectionMode, WingsWorkspace};

#[path = "voice_cards.rs"]
mod cards;

type Ws = WingsWorkspace;
type Cx<'a> = Context<'a, Ws>;

const TICK: Duration = Duration::from_millis(200);
/// Keep raw (uncleaned) microphone output silenced briefly after playback stops for room echo.
const ECHO_TAIL_MS: u64 = 500;
/// The meter moves ten times a second.
const METER_FRAMES: u32 = 3;
const SAMPLES_PER_MS: usize = 16;

/// One running call and everything it holds open.
pub(crate) struct LiveCall {
    pub(crate) id: u64,
    pub(crate) place: Place,
    route: Route,
    engine: Engine,
    /// What Auto chose from, and the engines it gave up on.
    auto: Option<(Value, Vec<Engine>)>,
    call: Call,
    line: mpsc::Sender<Command>,
    connected: bool,
    /// Something was said, so the engine works.
    talked: bool,
    mic: Option<Mic>,
    /// Bumped whenever the microphone is asked to open or close.
    mic_turn: u64,
    muted: bool,
    /// The voice is heard right now.
    playing: Arc<AtomicBool>,
    now: Ms,
    last_wall: SystemTime,
    started_ms: i64,
    /// The newest text and stop that belong to an answer already dealt with.
    before: (Option<u64>, u64),
    /// Messages of this call, to find those that still wait.
    sent: Vec<String>,
    busy: Option<DictationGuard>,
    _on_quit: Subscription,
}

impl std::fmt::Debug for LiveCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveCall")
            .field("id", &self.id)
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

impl Drop for LiveCall {
    fn drop(&mut self) {
        // The microphone's worker holds a sender too, so dropping ours is not enough.
        let _ = self.line.send(Command::HangUp);
    }
}

impl LiveCall {
    pub(crate) fn ui(&self, agent: String) -> TalkUi {
        TalkUi {
            agent,
            status: match self.call.status() {
                _ if !self.connected => TalkStatus::Idle,
                Status::Listening => TalkStatus::Listening,
                Status::Thinking => TalkStatus::Thinking,
                Status::Speaking => TalkStatus::Speaking,
            },
            muted: self.muted,
            mic_open: self.mic.is_some(),
        }
    }

    pub(crate) fn words(&self) -> String {
        self.call.interim()
    }

    fn tell(&self, command: Command) {
        // A line that is gone says so itself.
        let _ = self.line.send(command);
    }

    #[cfg(test)]
    pub(crate) fn wind_wall_back(&mut self, by: Duration) {
        self.last_wall = self
            .last_wall
            .checked_sub(by)
            .unwrap_or(SystemTime::UNIX_EPOCH);
    }
}

fn live(ws: &mut Ws, id: u64) -> Option<&mut LiveCall> {
    match ws.voice.talk.as_mut() {
        Some(Conversation::Live(call)) if call.id == id => Some(call),
        _ => None,
    }
}

/// The chat's words, for the voice to start from.
fn history(view: u64, cx: &Cx<'_>) -> History {
    let tab = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.tabs.iter().find(|t| t.view_id == view));
    let turn = |role: &str| match role {
        "user" => Some(Speaker::User),
        "assistant" | "model" => Some(Speaker::Voice),
        _ => None,
    };
    let rows = tab.map_or(&[][..], Tab::rows).iter();
    let turns: Vec<_> = rows
        .filter_map(|r| Some((turn(r.role)?, r.text.clone())))
        .collect();
    History::of_chat(&turns)
}

fn busy_mode(client: Option<&Client>, view: u64) -> Busy {
    let tab = client.and_then(|c| c.tabs.iter().find(|t| t.view_id == view));
    match tab.and_then(|t| t.busy_input_mode) {
        Some(BusyInputMode::Steer) => Busy::Steer,
        Some(BusyInputMode::Queue) => Busy::Queue,
        _ => Busy::Interrupt,
    }
}

/// Calls `engine`. `auto`: Auto chose it, from this status and after these engines.
pub(crate) fn open(
    ws: &mut Ws,
    starting: Starting,
    engine: Engine,
    auto: Option<(Value, Vec<Engine>)>,
    cx: &mut Cx<'_>,
) {
    let io = io(cx);
    if !io.can_speak() {
        drop(starting);
        let title = t::could_not_start(t::engine(engine.id()));
        let why = s::NOTIFICATIONS_VOICE_SPEECH_UNAVAILABLE.to_owned();
        return refuse(ws, &title, why, cx);
    }
    let Starting {
        id,
        route,
        place,
        busy,
    } = starting;
    let view = place.chat.view_id;
    let mode = busy_mode(cx.try_global::<Pcg>().map(|g| &g.0), view);
    let (line, signals) = io.call(route.clone(), engine, history(view, cx));
    let prefs = io.live_prefs(route.clone());
    let before = (place.chat.newest(), place.chat.stopped);
    let quit_ws = cx.weak_entity();
    let quit_line = line.clone();
    let on_quit = App::on_app_quit(cx, move |cx| {
        let _ = quit_line.send(Command::HangUp);
        let _ = quit_ws.update(cx, end);
        async {}
    });
    ws.voice.talk = Some(Conversation::Live(Box::new(LiveCall {
        id,
        place,
        route,
        engine,
        auto,
        call: Call::new(Default::default(), mode),
        line,
        connected: false,
        talked: false,
        mic: None,
        mic_turn: 0,
        muted: false,
        playing: Arc::default(),
        now: 0,
        last_wall: SystemTime::now(),
        started_ms: now_ms(),
        before,
        sent: Vec::new(),
        busy: Some(busy),
        _on_quit: on_quit,
    })));
    cx.spawn(async move |weak, cx| {
        while let Ok(signal) = signals.recv().await {
            if weak
                .update(cx, |ws, cx| on_signal(ws, id, signal, cx))
                .is_err()
            {
                return;
            }
        }
        // The line went away without a word; after its last signal the call is gone already.
        let _ = weak.update(cx, |ws, cx| {
            if live(ws, id).is_some() {
                over(ws, End::ConnectionLost, 0, cx);
            }
        });
    })
    .detach();
    cx.spawn(async move |weak, cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            let alive = weak.update(cx, |ws, cx| tick(ws, id, cx));
            if !alive.unwrap_or(false) {
                return;
            }
        }
    })
    .detach();
    cx.spawn(async move |weak, cx| {
        let Ok(prefs) = prefs.recv().await else {
            return;
        };
        let _ = weak.update(cx, |ws, cx| {
            if let Some(call) = live(ws, id) {
                let phrase = prefs.stop.advertised().map(str::to_owned);
                call.call.set_stop(prefs.stop);
                voice_conv::tell_stop_word(ws, phrase, cx);
            }
        });
    })
    .detach();
    voice_conv::project(ws);
    cx.notify();
}

/// Ends the call. What was said last still goes into the chat.
pub(crate) fn end(ws: &mut Ws, cx: &mut Cx<'_>) {
    finish(ws, cx);
    voice_conv::closed(ws, cx);
}

/// Takes the call out of the window, which hangs up.
fn finish(ws: &mut Ws, cx: &mut Cx<'_>) -> Option<Box<LiveCall>> {
    let is_live = |c: &mut Conversation| matches!(c, Conversation::Live(_));
    let Some(Conversation::Live(mut call)) = ws.voice.talk.take_if(is_live) else {
        return None;
    };
    call.tell(Command::HangUp);
    call.mic = None;
    call.call.over(call.now);
    for work in call.call.take() {
        if let Do::Line(line) = work {
            keep(ws, &call.place.chat, call.started_ms, line, cx);
        }
    }
    Some(call)
}

pub(crate) fn toggle_mute(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(Conversation::Live(call)) = ws.voice.talk.as_mut() else {
        return;
    };
    call.muted = !call.muted;
    call.tell(Command::Mute(call.muted));
    if call.muted {
        (call.mic, call.mic_turn) = (None, call.mic_turn + 1);
        ws.workspace.composer.voice.levels.clear();
    } else {
        open_mic(ws, cx);
    }
    voice_conv::project(ws);
    cx.notify();
}

fn open_mic(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(Conversation::Live(call)) = ws.voice.talk.as_mut() else {
        return;
    };
    if !call.connected || call.muted || call.mic.is_some() {
        return;
    }
    call.mic_turn += 1;
    let (id, turn) = (call.id, call.mic_turn);
    let opened = io(cx).open_mic();
    cx.spawn(async move |weak, cx| {
        let result = opened.recv().await;
        let result = result.unwrap_or(Err(AudioInError::Unavailable));
        // A microphone nobody waits for any more closes here, when `result` is dropped.
        let _ = weak.update(cx, |ws, cx| mic_opened(ws, id, turn, result, cx));
    })
    .detach();
}

fn mic_opened(ws: &mut Ws, id: u64, turn: u64, result: Result<Mic, AudioInError>, cx: &mut Cx<'_>) {
    let Some(call) = live(ws, id).filter(|c| c.mic_turn == turn) else {
        return;
    };
    let mic = match result {
        Ok(mic) => mic,
        Err(err) => return mic_failed(ws, &MicFault::Device(err), cx),
    };
    // Off the window's thread, so that a busy window never holds back what the user says.
    let (meter, levels) = async_channel::unbounded();
    let feed = listen(
        mic.frames.clone(),
        call.line.clone(),
        Arc::clone(&call.playing),
        meter,
    );
    call.mic = Some(mic);
    cx.background_executor().spawn(feed).detach();
    cx.spawn(async move |weak, cx| {
        while let Ok(level) = levels.recv().await {
            let alive = weak.update(cx, |ws, cx| {
                if live(ws, id).is_none_or(|c| c.mic_turn != turn) {
                    return false;
                }
                match level {
                    Ok(level) => ws.workspace.composer.voice.push_level(level),
                    Err(fault) => mic_failed(ws, &fault, cx),
                }
                cx.notify();
                true
            });
            if !alive.unwrap_or(false) {
                return;
            }
        }
        // If the microphone worker exits unexpectedly without a fault, end the call so the
        // provider socket does not stay open and keep billing in silence.
        let _ = weak.update(cx, |ws, cx| {
            if live(ws, id).is_some_and(|c| c.mic_turn == turn) {
                mic_failed(ws, &MicFault::Device(AudioInError::Unavailable), cx);
            }
        });
    })
    .detach();
    voice_conv::project(ws);
    cx.notify();
}

fn mic_failed(ws: &mut Ws, fault: &MicFault, cx: &mut Cx<'_>) {
    end(ws, cx);
    if let MicFault::Device(err) = fault {
        let title = s::NOTIFICATIONS_VOICE_MICROPHONE_FAILED;
        let why = audio_in_error_message(*err);
        ws.push_toast(title, Some(why), ToastTone::Warning);
    }
    cx.notify();
}

/// Passes the microphone's sound on to the line until the microphone closes.
async fn listen(
    frames: async_channel::Receiver<MicFrame>,
    line: mpsc::Sender<Command>,
    playing: Arc<AtomicBool>,
    meter: async_channel::Sender<Result<f32, MicFault>>,
) {
    let mut monitor = Monitor::default();
    let (mut now, mut over_before) = (0_u64, false);
    let (mut was_playing, mut quiet_until) = (false, 0_u64);
    let (mut loudest, mut count) = (0.0_f32, 0);
    while let Ok(frame) = frames.recv().await {
        let heard = match frame {
            Ok(heard) => heard,
            Err(fault) => {
                let _ = meter.try_send(Err(fault));
                return;
            }
        };
        let playing = playing.load(Ordering::Acquire);
        if was_playing && !playing {
            quiet_until = now.saturating_add(ECHO_TAIL_MS);
        }
        was_playing = playing;
        let active = playing || now < quiet_until;
        let (mut voice, mut over) = (false, false);
        for (_, reading) in readings(&heard) {
            now += (LEVEL_WINDOW / SAMPLES_PER_MS) as u64;
            voice |= reading.is_speech();
            over |= monitor.hears_user(reading, now, active, None);
            loudest = loudest.max(reading.level);
        }
        // Without echo cancelling the voice would hear and answer itself, including room reverb.
        let echo = active && heard.clean.is_empty() && !over;
        let pcm = if echo {
            vec![0; heard.samples.len()]
        } else if heard.clean.is_empty() {
            heard.samples
        } else {
            heard.clean
        };
        let began = playing && over && !std::mem::replace(&mut over_before, over);
        over_before = over;
        let command = Command::Mic {
            pcm,
            voice,
            over: began,
        };
        if line.send(command).is_err() {
            return;
        }
        count += 1;
        if count == METER_FRAMES {
            let _ = meter.try_send(Ok(loudest));
            (loudest, count) = (0.0, 0);
        }
    }
}

fn on_signal(ws: &mut Ws, id: u64, signal: Signal, cx: &mut Cx<'_>) {
    let shown = matches!(
        &ws.voice.talk,
        Some(Conversation::Live(call))
            if call.id == id
                && ws.connection_mode == ConnectionMode::Connected
                && call.place.is_shown(ws)
    );
    if !shown {
        if live(ws, id).is_some() {
            end(ws, cx);
        }
        return;
    }
    let Some(call) = live(ws, id) else {
        return;
    };
    match signal {
        Signal::Connected { fallback } => {
            call.connected = true;
            let engine = call.engine;
            if let Some(fallback) = fallback {
                tell_account(ws, engine, &fallback);
            }
            open_mic(ws, cx);
        }
        Signal::Event(event) => {
            if let Event::Speaking(speaking) = event {
                call.playing.store(speaking, Ordering::Release);
            }
            call.talked |= matches!(event, Event::Said(_) | Event::Speaking(_));
            let now = call.now;
            call.call.event(event, now);
            work(ws, id, cx);
        }
        Signal::Ended { end, seconds } => return over(ws, end, seconds, cx),
    }
    voice_conv::project(ws);
    cx.notify();
}

fn tell_account(ws: &mut Ws, engine: Engine, fallback: &Fallback) {
    let name = t::engine(engine.id());
    let (vendor, account) = match engine {
        Engine::Gpt => ("OpenAI", "OpenAI"),
        Engine::Grok => ("xAI", "Grok"),
        Engine::Gemini => ("Google", "Google"),
        Engine::ElevenLabs => ("ElevenLabs", "ElevenLabs"),
    };
    let text = if fallback.to_nous {
        let from = if fallback.from_key {
            format!("{vendor} API key")
        } else {
            format!("{account} plan")
        };
        t::auth_to_nous(name, &from)
    } else if fallback.quota {
        t::auth_quota(name, account, vendor)
    } else {
        t::auth_refused(name, account, vendor)
    };
    ws.push_toast(&text, None, ToastTone::Warning);
}

/// The line closed by itself.
fn over(ws: &mut Ws, end: End, seconds: u64, cx: &mut Cx<'_>) {
    let Some(mut call) = finish(ws, cx) else {
        return;
    };
    let token = call.route.conn.token.clone();
    let clean = |why: &str| sanitize_error_message(why, &[&token]);
    let why = match &end {
        End::Refused(why) if !call.talked => {
            if let (Some((status, mut tried)), Some(busy)) = (call.auto.take(), call.busy.take()) {
                tried.push(call.engine);
                let starting = Starting {
                    id: call.id,
                    route: call.route.clone(),
                    place: call.place.clone(),
                    busy,
                };
                return decide(ws, starting, Ok(Some(status)), tried, cx);
            }
            let title = t::could_not_start(t::engine(call.engine.id()));
            return refuse(ws, &title, clean(why), cx);
        }
        End::Refused(why) => clean(why),
        End::Closed => s::NOTIFICATIONS_VOICE_LIVE_ENDED_CLOSED.to_owned(),
        End::ConnectionLost => s::NOTIFICATIONS_VOICE_LIVE_ENDED_CONNECTION_LOST.to_owned(),
        End::SessionLimit => s::NOTIFICATIONS_VOICE_LIVE_ENDED_SESSION_LIMIT.to_owned(),
    };
    ended(ws, format!("{why} ({seconds}s)"), cx);
}

fn tick(ws: &mut Ws, id: u64, cx: &mut Cx<'_>) -> bool {
    let shown = matches!(
        &ws.voice.talk,
        Some(Conversation::Live(call))
            if call.id == id
                && ws.connection_mode == ConnectionMode::Connected
                && call.place.is_shown(ws)
    );
    if !shown {
        if live(ws, id).is_some() {
            end(ws, cx);
        }
        return false;
    }
    let now = turn_snapshot(ws, cx);
    let overlay = cards::OverlayBlock::of(ws, cx);
    let Some(call) = live(ws, id) else {
        return false;
    };
    let wall = SystemTime::now();
    let slept = wall.duration_since(call.last_wall).unwrap_or_default() >= SLEEP_GAP;
    call.last_wall = wall;
    if slept {
        end(ws, cx);
        return false;
    }
    let Some(now) = now.filter(|n| call.place.follow(n)) else {
        end(ws, cx);
        return false;
    };
    let before = call.before;
    let tab = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.tabs.iter().find(|t| t.view_id == now.view_id));
    let chat = tab.map(|tab| read_chat(tab, &now, before, overlay));
    call.now += TICK.as_millis() as Ms;
    let at = call.now;
    call.call.tick(chat.unwrap_or_default(), at);
    let shown = ws.workspace.composer.voice.clone();
    work(ws, id, cx);
    voice_conv::project(ws);
    if ws.workspace.composer.voice != shown {
        cx.notify();
    }
    live(ws, id).is_some()
}

fn read_chat(
    tab: &Tab,
    now: &TurnSnapshot,
    before: (Option<u64>, u64),
    overlay: cards::OverlayBlock,
) -> Chat {
    let turn = tab.rows().iter().rev().take_while(|r| r.role != "user");
    let tools: Vec<_> = turn.filter(|r| r.tool.is_some()).collect();
    let tool = tools.first().and_then(|r| {
        let tool = r.tool.as_ref().filter(|_| r.streaming)?;
        let args = json!({"query": tool.search_query});
        Some((tool.name.clone(), args))
    });
    let steps = tools.iter().filter(|r| !r.streaming).count();
    Chat {
        busy: now.busy,
        reply: now.reply_after(before.0),
        stopped: !now.busy && now.stopped > before.1,
        note: note(&Progress {
            tool,
            steps,
            ..Progress::default()
        }),
        card: cards::card(tab, overlay).map(|c| c.0),
        last_row: tab.rows().last().map(|r| r.key),
    }
}

/// Puts a line of the call into the chat it was said in.
fn keep(
    ws: &mut Ws,
    chat: &TurnSnapshot,
    started_ms: i64,
    line: wings_protocol::voice_live::captions::Line,
    cx: &mut Cx<'_>,
) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    cx.update_global::<Pcg, _>(|g, _| {
        let tab = g.0.tabs.iter_mut().find(|t| t.view_id == chat.view_id);
        if let Some(tab) = tab {
            let at = started_ms + i64::try_from(line.start).unwrap_or(0);
            tab.voice_lines.add(&tab.chat.stored, at, line);
        }
    });
    ws.project_client_now(cx);
}

/// Carries out what the call decided.
fn work(ws: &mut Ws, id: u64, cx: &mut Cx<'_>) {
    loop {
        let Some(call) = live(ws, id) else {
            return;
        };
        let todo = call.call.take();
        if todo.is_empty() {
            return;
        }
        for work in todo {
            carry_out(ws, id, work, cx);
        }
    }
}

fn carry_out(ws: &mut Ws, id: u64, work: Do, cx: &mut Cx<'_>) {
    let Some(call) = live(ws, id) else {
        return;
    };
    let view = call.place.chat.view_id;
    match work {
        Do::Speak(text) => call.tell(Command::Speak(text)),
        Do::Think(note) => call.tell(Command::Think(note)),
        Do::Progress(note) => call.tell(Command::Progress(note)),
        Do::WrapUp { answer, more_items } => call.tell(Command::WrapUp { answer, more_items }),
        Do::DropReply => call.tell(Command::DropReply),
        Do::Submit { text, context } => {
            call.sent.push(text.clone());
            let sent = voice_conv::send_spoken(ws, &text, Some(context), cx);
            if let Some(call) = live(ws, id) {
                call.call.submitted(sent);
            }
            if !sent {
                let title = s::NOTIFICATIONS_VOICE_LIVE_DELEGATION_FAILED;
                ws.push_toast(title, None, ToastTone::Warning);
            }
        }
        Do::Steer { text, redirect } => {
            let mode = if redirect {
                BusyInputMode::Interrupt
            } else {
                BusyInputMode::Steer
            };
            let accepted = voice_conv::steer(view, text, mode, cx);
            if let Some(call) = live(ws, id) {
                let now = call.now;
                call.call.steered(accepted, now);
            }
        }
        Do::Interrupt => crate::queue_glue::stop_live_turn(ws, cx),
        Do::CancelQueued => {
            let sent = std::mem::take(&mut call.sent);
            cancel_queued(view, &sent, cx);
        }
        Do::ReplyTaken => {
            let now = turn_snapshot(ws, cx);
            if let (Some(call), Some(now)) = (live(ws, id), now) {
                call.before = (now.newest(), now.stopped);
            }
        }
        Do::Card { key, answer } => {
            let place = call.place.clone();
            let sent = cards::answer_card(ws, &place, &key, &answer, cx);
            if let Some(call) = live(ws, id).filter(|_| !sent) {
                call.call.card_refused();
            }
            ws.project_client_now(cx);
        }
        Do::Line(line) => {
            let (chat, started) = (call.place.chat.clone(), call.started_ms);
            keep(ws, &chat, started, line, cx);
        }
        Do::Error(text) => {
            let text = sanitize_error_message(&text, &[&call.route.conn.token]);
            let title = s::NOTIFICATIONS_VOICE_LIVE_ERROR;
            ws.push_toast(title, Some(text), ToastTone::Warning);
        }
        Do::HangUp => end(ws, cx),
        Do::IdleTimeout => {
            let seconds = call.now / 1_000;
            if finish(ws, cx).is_some() {
                ended(ws, format!("{} ({seconds}s)", t::ENDED_IDLE), cx);
            }
        }
    }
}

/// Takes back messages of this call that still wait behind another turn.
fn cancel_queued(view: u64, sent: &[String], cx: &mut Cx<'_>) {
    cx.update_global::<Pcg, _>(|g, _| {
        let c = &mut g.0;
        let Some((i, prev)) = focus_displayed_view_guard(c, Some(view)) else {
            return;
        };
        let ours = |text: &String| sent.contains(text);
        let queue = &c.tabs[i].queue;
        let local: Vec<String> = queue
            .entries
            .iter()
            .filter(|e| ours(&e.text))
            .map(|e| e.id.clone())
            .collect();
        let remote: Vec<String> = queue
            .canonical
            .rows
            .iter()
            .filter(|r| ours(&r.text))
            .map(|r| r.admission_id.clone())
            .collect();
        for id in local {
            c.delete_queued(&id);
        }
        for id in remote {
            c.cancel_queued_admission(&id);
        }
        restore_view_guard(c, prev);
    });
}
