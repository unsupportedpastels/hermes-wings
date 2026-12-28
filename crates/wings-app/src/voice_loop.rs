//! The hands-free conversation as a pure state machine: listen, transcribe, submit, speak the
//! reply, listen again. It holds no device, socket or window; `voice_conv.rs` runs its effects.
//!
//! Ports Desktop `use-voice-conversation.ts` and `voice-barge-in.ts`. Time is counted in captured
//! audio, so it never drifts from the microphone.
//!
//! Hermes must not answer its own voice. As on Desktop the echo is canceled before the sound gets
//! here; `voice_barge.rs` adds a higher trigger during playback, and the transcript is compared
//! with the spoken text.

use std::collections::VecDeque;

use wings_composer::voice_ui::TalkStatus;
use wings_platform::audio_in::{AudioInError, VOICE_SAMPLE_RATE_HZ};
use wings_platform::voice_clean::Heard;
use wings_protocol::speech_text::speakable;
use wings_protocol::voice_prefs::VoicePrefs;
use wings_protocol::voice_text::{endpoint_hold_ms, is_own_speech};

use crate::voice_barge::{Monitor, Reading};
use crate::voice_mic::{LEVEL_WINDOW, MicFault, readings};

const WINDOW_MS: u64 = LEVEL_WINDOW as u64 * 1_000 / VOICE_SAMPLE_RATE_HZ as u64;
const IDLE_LISTEN_MS: u64 = 12_000;
const STOP_FOLLOW_UP_MS: u64 = 1_500;
const TURN_MAX_MS: u64 = 60_000;
const PRE_ROLL: usize = VOICE_SAMPLE_RATE_HZ as usize;
const BARGE_MAX_MS: u64 = 30_000;
/// A take that starts this soon after a reply can still hear its last words.
const ECHO_WINDOW_MS: u64 = 5_000;
const ECHO_MIN_CHARS: usize = 10;
const INTERRUPT_SETTLE_MS: u64 = 5_000;
const MIC_FAULT_LIMIT: u32 = 2;
/// How much of the told text is looked for when a reply was rewritten.
const RESUME_BYTES: usize = 48;
/// How much spoken text is kept to compare with what the microphone hears.
const HEARD_BYTES: usize = 4_000;

/// Something the user should be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Mic(AudioInError),
    Transcription(String),
    Playback(String),
    /// Replies stay in the chat because nothing here can play them.
    NoSpeech,
}

/// Work for the owner of the microphone, sockets and chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    OpenMic,
    CloseMic,
    /// Speech began: stream these samples and every later frame of the take.
    StreamStart {
        take: u64,
        pcm: Vec<i16>,
    },
    /// Audio that continues the take named by the last `StreamStart`.
    StreamPcm(Vec<i16>),
    StreamCancel,
    Transcribe {
        take: u64,
        pcm: Vec<i16>,
    },
    Submit(String),
    /// Hand words to the running turn. Answer with [`VoiceLoop::aside_result`].
    Aside(String),
    Interrupt,
    /// Starts speaking a reply. More of it may follow, until [`Effect::SpeakEnd`].
    Speak(String),
    SpeakMore(String),
    SpeakEnd,
    StopSpeech,
    /// Leave words in the draft because the chat would not take them.
    Park(String),
    Notify(Notice),
    Ended,
}

#[derive(Debug, Default)]
struct Take {
    id: u64,
    pcm: Vec<i16>,
    started: u64,
    heard_at: Option<u64>,
    quiet_since: Option<u64>,
}

/// Words captured while the user talked over a turn.
#[derive(Debug)]
struct Barge {
    take: Take,
    mid_turn: bool,
    echo: String,
}

/// The take being transcribed.
#[derive(Debug)]
struct Pending {
    take: u64,
    /// Set when it interrupted something: whether a turn was running, and what was audible.
    barge: Option<(bool, String)>,
    /// It began soon enough after a reply to have heard the end of it.
    tail: bool,
}

#[derive(Debug)]
pub(crate) struct VoiceLoop {
    prefs: VoicePrefs,
    can_speak: bool,
    told_silent: bool,
    status: TalkStatus,
    muted: bool,
    ended: bool,
    mic_open: bool,
    mic_faults: u32,
    now: u64,
    next_take: u64,
    pre_roll: VecDeque<i16>,
    take: Option<Take>,
    barge: Option<Barge>,
    monitor: Monitor,
    pending: Option<Pending>,
    /// Streamed windows not handed out yet.
    unsent: Vec<i16>,
    /// Words waiting for an interrupted turn to stop.
    after_interrupt: Option<(String, u64)>,
    aside: Option<String>,
    turn_busy: bool,
    /// A reply is owed for the last thing said.
    awaiting: bool,
    /// A reply that finished while the user was talking.
    owed: Option<String>,
    speaking: bool,
    playing: bool,
    /// The part of the turn's reply already handed over to be spoken.
    told: String,
    /// The next text answers words added to the running turn, not what came before.
    fresh: bool,
    /// Speaking failed: the rest of this reply is only shown.
    voiceless: bool,
    /// What the loudspeakers really said, for telling an echo from the user.
    heard: String,
    reply_ended: Option<u64>,
    stop_pending: bool,
    words: String,
}

impl VoiceLoop {
    pub(crate) fn new(prefs: VoicePrefs, can_speak: bool) -> Self {
        Self {
            prefs,
            can_speak,
            told_silent: false,
            status: TalkStatus::Idle,
            muted: false,
            ended: false,
            mic_open: false,
            mic_faults: 0,
            now: 0,
            next_take: 0,
            pre_roll: VecDeque::new(),
            take: None,
            barge: None,
            monitor: Monitor::default(),
            pending: None,
            unsent: Vec::new(),
            after_interrupt: None,
            aside: None,
            turn_busy: false,
            awaiting: false,
            owed: None,
            speaking: false,
            playing: false,
            told: String::new(),
            fresh: false,
            voiceless: false,
            heard: String::new(),
            reply_ended: None,
            stop_pending: false,
            words: String::new(),
        }
    }

    pub(crate) const fn status(&self) -> TalkStatus {
        self.status
    }
    pub(crate) const fn muted(&self) -> bool {
        self.muted
    }
    pub(crate) fn words(&self) -> &str {
        &self.words
    }
    /// Whether nothing can be heard although the agent is at work.
    pub(crate) const fn waits_in_silence(&self) -> bool {
        let waits = matches!(self.status, TalkStatus::Thinking | TalkStatus::Speaking);
        waits && !self.playing && !self.muted && self.prefs.thinking_sound
    }
    pub(crate) fn prefs(&self) -> &VoicePrefs {
        &self.prefs
    }

    /// The settings arrive after the microphone opens; they apply from the next reading.
    pub(crate) fn set_prefs(&mut self, prefs: VoicePrefs) {
        self.prefs = prefs;
    }

    pub(crate) fn start(&mut self) -> Vec<Effect> {
        vec![Effect::OpenMic]
    }

    pub(crate) fn end(&mut self) -> Vec<Effect> {
        if std::mem::replace(&mut self.ended, true) {
            return Vec::new();
        }
        self.status = TalkStatus::Idle;
        self.mic_open = false;
        (self.take, self.barge, self.pending) = (None, None, None);
        self.words.clear();
        vec![
            Effect::StreamCancel,
            Effect::StopSpeech,
            Effect::CloseMic,
            Effect::Ended,
        ]
    }

    pub(crate) fn mic_opened(&mut self) -> Vec<Effect> {
        if self.ended || self.muted {
            return vec![Effect::CloseMic];
        }
        self.mic_open = true;
        self.monitor = Monitor::default();
        if self.status == TalkStatus::Idle {
            return self.listen();
        }
        Vec::new()
    }

    fn begin_take(&mut self) {
        self.next_take += 1;
        self.words.clear();
        self.take = Some(Take {
            id: self.next_take,
            started: self.now,
            ..Take::default()
        });
        self.status = TalkStatus::Listening;
    }

    /// Goes back to waiting for the user, reopening the microphone when it is closed.
    fn listen(&mut self) -> Vec<Effect> {
        self.status = TalkStatus::Idle;
        self.words.clear();
        if self.turn_busy {
            // Like Desktop, a chat that is still working is not listened to yet.
            self.status = TalkStatus::Thinking;
        }
        if self.ended || self.muted {
            return Vec::new();
        }
        if self.mic_open {
            if !self.turn_busy {
                self.begin_take();
            }
            return Vec::new();
        }
        vec![Effect::OpenMic]
    }

    fn after_empty(&mut self) -> Vec<Effect> {
        if self.stop_pending {
            return self.end();
        }
        self.listen()
    }

    pub(crate) fn toggle_mute(&mut self) -> Vec<Effect> {
        if self.ended {
            return Vec::new();
        }
        self.muted = !self.muted;
        if !self.muted {
            return vec![Effect::OpenMic];
        }
        self.mic_open = false;
        self.pre_roll.clear();
        self.unsent.clear();
        let mut out = vec![Effect::StreamCancel, Effect::CloseMic];
        if self.take.take().is_some() | self.barge.take().is_some() {
            // What was being said is dropped, but a running turn still owes its answer.
            out.extend(self.resume());
        }
        out
    }

    pub(crate) fn mic_fault(&mut self, fault: &MicFault) -> Vec<Effect> {
        if self.ended {
            return Vec::new();
        }
        self.mic_open = false;
        let MicFault::Device(err) = fault else {
            return self.end();
        };
        self.mic_faults += 1;
        let fatal = matches!(err, AudioInError::Denied | AudioInError::Unsupported);
        if fatal || self.mic_faults >= MIC_FAULT_LIMIT {
            let mut out = vec![Effect::Notify(Notice::Mic(*err))];
            out.extend(self.end());
            return out;
        }
        let mut out = vec![Effect::CloseMic];
        if let Some(barge) = self.barge.take() {
            out.extend(self.close_barge(barge));
        } else if let Some(take) = self.take.take() {
            out.extend(self.close_take(take));
        } else {
            out.push(Effect::OpenMic);
        }
        out
    }

    /// Live words of the current take. They also decide how long a pause ends it.
    pub(crate) fn partial(&mut self, take: u64, text: String) {
        let current = self.take.as_ref().or(self.barge.as_ref().map(|b| &b.take));
        let current = current
            .map(|t| t.id)
            .or(self.pending.as_ref().map(|p| p.take));
        if current == Some(take) {
            self.words = text;
        }
    }

    pub(crate) fn frame(&mut self, heard: &Heard) -> Vec<Effect> {
        let mut out = Vec::new();
        for (window, reading) in readings(heard) {
            if self.ended || !self.mic_open {
                break;
            }
            self.now += WINDOW_MS;
            out.extend(self.window(window, reading));
            self.pre_roll.extend(window);
            let extra = self.pre_roll.len().saturating_sub(PRE_ROLL);
            self.pre_roll.drain(..extra);
        }
        out.extend(self.flush());
        let late = |p: &(String, u64)| self.now - p.1 >= INTERRUPT_SETTLE_MS;
        if let Some((text, _)) = self.after_interrupt.take_if(|p| late(p)) {
            out.push(Effect::Park(text));
            out.extend(self.listen());
        }
        out
    }

    fn flush(&mut self) -> Option<Effect> {
        (!self.unsent.is_empty()).then(|| Effect::StreamPcm(std::mem::take(&mut self.unsent)))
    }

    fn hold_ms(&self) -> u64 {
        use wings_protocol::voice_prefs::LiveWords;
        if self.prefs.conversation_words == LiveWords::Stream && !self.words.is_empty() {
            endpoint_hold_ms(&self.words, &self.prefs)
        } else {
            self.prefs.silence_ms()
        }
    }

    fn window(&mut self, window: &[i16], reading: Reading) -> Vec<Effect> {
        let (now, hold) = (self.now, self.hold_ms());
        if let Some(mut barge) = self.barge.take() {
            barge.take.pcm.extend(window);
            self.unsent.extend(window);
            let quiet = quiet_for(&mut barge.take, reading, now);
            if quiet >= hold || now - barge.take.started >= BARGE_MAX_MS {
                return self.close_barge(barge);
            }
            self.barge = Some(barge);
            return Vec::new();
        }
        if let Some(mut take) = self.take.take() {
            let mut out = Vec::new();
            if reading.is_speech() && take.heard_at.is_none() {
                take.heard_at = Some(now);
                take.pcm = self.pre_roll.iter().copied().collect();
                let mut pcm = take.pcm.clone();
                pcm.extend(window);
                out.push(Effect::StreamStart { take: take.id, pcm });
            } else if take.heard_at.is_some() {
                self.unsent.extend(window);
            }
            let quiet = quiet_for(&mut take, reading, now);
            let limit = match (take.heard_at.is_some(), self.stop_pending) {
                (true, _) => hold,
                (false, true) => STOP_FOLLOW_UP_MS,
                (false, false) => IDLE_LISTEN_MS,
            };
            if take.heard_at.is_some() {
                take.pcm.extend(window);
            }
            if quiet >= limit || now - take.started >= TURN_MAX_MS {
                out.extend(self.close_take(take));
            } else {
                self.take = Some(take);
            }
            return out;
        }
        let over = matches!(self.status, TalkStatus::Thinking | TalkStatus::Speaking);
        if over
            && self.prefs.barge_in
            && self.after_interrupt.is_none()
            && self.aside.is_none()
            && self
                .monitor
                .hears_user(reading, now, self.playing, self.prefs.barge_multiplier)
        {
            return self.talk_over(window);
        }
        Vec::new()
    }

    fn talk_over(&mut self, window: &[i16]) -> Vec<Effect> {
        self.next_take += 1;
        self.words.clear();
        let mut pcm: Vec<i16> = self.pre_roll.iter().copied().collect();
        pcm.extend(window);
        let recent = self
            .reply_ended
            .is_some_and(|at| self.now - at <= ECHO_WINDOW_MS);
        let audible = self.playing || recent;
        let take = Take {
            id: self.next_take,
            pcm: pcm.clone(),
            started: self.now,
            heard_at: Some(self.now),
            quiet_since: None,
        };
        let id = take.id;
        self.barge = Some(Barge {
            take,
            mid_turn: self.turn_busy,
            echo: if audible {
                self.heard.clone()
            } else {
                String::new()
            },
        });
        if self.speaking {
            self.stop_speaking();
        }
        self.monitor = Monitor::default();
        self.status = TalkStatus::Listening;
        vec![Effect::StopSpeech, Effect::StreamStart { take: id, pcm }]
    }

    fn stop_speaking(&mut self) {
        if self.playing {
            self.reply_ended = Some(self.now);
        }
        (self.speaking, self.playing) = (false, false);
    }

    fn close_take(&mut self, take: Take) -> Vec<Effect> {
        let Some(heard_at) = take.heard_at else {
            let mut out = vec![Effect::StreamCancel];
            out.extend(self.after_empty());
            return out;
        };
        self.mic_faults = if self.mic_open { 0 } else { self.mic_faults };
        self.status = TalkStatus::Transcribing;
        let tail = self
            .reply_ended
            .is_some_and(|at| heard_at.saturating_sub(at) <= ECHO_WINDOW_MS);
        self.pending = Some(Pending {
            take: take.id,
            barge: None,
            tail,
        });
        self.transcribe(take)
    }

    fn close_barge(&mut self, barge: Barge) -> Vec<Effect> {
        self.status = TalkStatus::Transcribing;
        self.pending = Some(Pending {
            take: barge.take.id,
            barge: Some((barge.mid_turn, barge.echo)),
            tail: false,
        });
        self.transcribe(barge.take)
    }

    fn transcribe(&mut self, take: Take) -> Vec<Effect> {
        let clip = Effect::Transcribe {
            take: take.id,
            pcm: take.pcm,
        };
        self.flush().into_iter().chain([clip]).collect()
    }

    pub(crate) fn transcript(&mut self, take: u64, out: Result<String, String>) -> Vec<Effect> {
        let Some(Pending { barge, tail, .. }) = self.pending.take_if(|p| p.take == take) else {
            return Vec::new();
        };
        let text = match out {
            Ok(text) => text.trim().to_owned(),
            Err(err) => {
                let mut out = vec![Effect::Notify(Notice::Transcription(err))];
                out.extend(self.resume());
                return out;
            }
        };
        match barge {
            None => self.take_heard(text, tail),
            Some((mid_turn, echo)) => self.barge_heard(text, mid_turn, &echo),
        }
    }

    /// Listens again, after saying a reply that finished while the user was talking.
    fn resume(&mut self) -> Vec<Effect> {
        match self.owed.take() {
            Some(reply) => self.say(&reply),
            None => self.listen(),
        }
    }

    fn take_heard(&mut self, text: String, tail: bool) -> Vec<Effect> {
        let own =
            tail && text.chars().count() >= ECHO_MIN_CHARS && is_own_speech(&text, &self.heard);
        if text.is_empty() || own {
            return self.after_empty();
        }
        self.stop_command(&text)
            .unwrap_or_else(|| self.submit(text))
    }

    /// The first bare "stop" ends the reply and listens briefly: "Stop. Actually, …" is a new
    /// request. Nothing more, or a second stop, ends the conversation.
    fn stop_command(&mut self, text: &str) -> Option<Vec<Effect>> {
        if !self.prefs.stop.matches(text) {
            self.stop_pending = false;
            return None;
        }
        if std::mem::replace(&mut self.stop_pending, true) {
            return Some(self.end());
        }
        (self.awaiting, self.owed) = (false, None);
        Some(self.listen())
    }

    fn submit(&mut self, text: String) -> Vec<Effect> {
        self.owed = None;
        if self.turn_busy {
            return self.interrupt_then_submit(text);
        }
        (self.awaiting, self.turn_busy) = (true, true);
        self.told.clear();
        self.heard.clear();
        (self.fresh, self.voiceless) = (false, false);
        self.monitor = Monitor::default();
        self.status = TalkStatus::Thinking;
        let mut out = vec![Effect::Submit(text)];
        if !self.mic_open && !self.muted && self.prefs.barge_in {
            out.push(Effect::OpenMic);
        }
        out
    }

    fn barge_heard(&mut self, text: String, tripped_mid_turn: bool, echo: &str) -> Vec<Effect> {
        if text.is_empty() {
            return self.resume();
        }
        let mid_turn = tripped_mid_turn && self.turn_busy;
        if self.prefs.stop.matches(&text) {
            let mut out = Vec::new();
            if mid_turn {
                out.push(Effect::Interrupt);
            }
            out.extend(self.stop_command(&text).unwrap_or_default());
            return out;
        }
        self.stop_pending = false;
        if is_own_speech(&text, echo) {
            return self.resume();
        }
        if !mid_turn {
            return self.submit(text);
        }
        if self.prefs.stop.cancels_task(&text) {
            return self.interrupt_then_submit(text);
        }
        self.status = TalkStatus::Thinking;
        self.aside = Some(text.clone());
        vec![Effect::Aside(text)]
    }

    fn interrupt_then_submit(&mut self, text: String) -> Vec<Effect> {
        self.awaiting = false;
        self.status = TalkStatus::Thinking;
        self.after_interrupt = Some((text, self.now));
        vec![Effect::Interrupt]
    }

    /// Whether the running turn accepted the words. A refused aside interrupts it instead.
    pub(crate) fn aside_result(&mut self, accepted: bool) -> Vec<Effect> {
        let Some(text) = self.aside.take().filter(|_| !self.ended) else {
            return Vec::new();
        };
        if accepted && self.turn_busy {
            // Its answer replaces what was not heard of the one before.
            (self.awaiting, self.fresh) = (true, true);
            self.monitor = Monitor::default();
            return Vec::new();
        }
        if !self.turn_busy {
            return self.submit(text);
        }
        self.interrupt_then_submit(text)
    }

    /// The chat refused the words: they stay in the draft.
    pub(crate) fn submit_failed(&mut self, text: String) -> Vec<Effect> {
        (self.awaiting, self.turn_busy) = (false, false);
        let mut out = vec![Effect::Park(text)];
        out.extend(self.listen());
        out
    }

    /// The chat's turn started, or ended with `reply` (nothing when it failed or was stopped).
    pub(crate) fn turn(&mut self, busy: bool, reply: Option<String>) -> Vec<Effect> {
        let was_busy = std::mem::replace(&mut self.turn_busy, busy);
        if self.ended || busy || !was_busy {
            return Vec::new();
        }
        if let Some((text, _)) = self.after_interrupt.take() {
            return self.submit(text);
        }
        let reply = reply.filter(|r| self.awaiting && !r.trim().is_empty());
        self.awaiting = false;
        if self.speaking {
            let Some(reply) = reply else {
                // Stopped or failed: the voice stops with it.
                self.stop_speaking();
                let mut out = vec![Effect::StopSpeech];
                out.extend(self.listen());
                return out;
            };
            let rest = self.untold(&reply);
            let rest = (!rest.is_empty()).then_some(Effect::SpeakMore(rest));
            return rest.into_iter().chain([Effect::SpeakEnd]).collect();
        }
        if self.status != TalkStatus::Thinking || self.aside.is_some() {
            self.owed = reply;
            return Vec::new();
        }
        match reply {
            Some(reply) => self.say(&reply),
            None => self.listen(),
        }
    }

    /// The running turn's reply so far. It is spoken while the rest is still being written.
    pub(crate) fn reply_grew(&mut self, reply: &str) -> Vec<Effect> {
        let waits = self.status == TalkStatus::Thinking || self.speaking;
        let blocked = self.aside.is_some() || self.after_interrupt.is_some() || self.voiceless;
        if self.ended || !self.turn_busy || !self.awaiting || !waits || blocked || !self.can_speak {
            return Vec::new();
        }
        let before = (self.told.clone(), self.fresh);
        let more = self.untold(reply);
        if self.speaking {
            return (!more.is_empty())
                .then_some(Effect::SpeakMore(more))
                .into_iter()
                .collect();
        }
        if speakable(&more).is_empty() {
            // Nothing to say yet, such as the start of a code block: it is taken up again later.
            (self.told, self.fresh) = before;
            return Vec::new();
        }
        vec![self.begin_speaking(more)]
    }

    /// Returns what `reply` adds to the part already told, and counts it as told.
    fn untold(&mut self, reply: &str) -> String {
        let fresh = std::mem::take(&mut self.fresh);
        let rest = if let Some(rest) = reply.strip_prefix(self.told.as_str()) {
            rest
        } else {
            // The text before may have been rewritten; what follows the last words told is new.
            let from = self
                .told
                .floor_char_boundary(self.told.len().saturating_sub(RESUME_BYTES));
            match reply.rfind(&self.told[from..]) {
                Some(at) => &reply[at + self.told.len() - from..],
                None if fresh => reply,
                None => return String::new(),
            }
        };
        let rest = rest.to_owned();
        reply.clone_into(&mut self.told);
        rest
    }

    fn begin_speaking(&mut self, text: String) -> Effect {
        self.words.clear();
        (self.speaking, self.playing) = (true, false);
        self.status = TalkStatus::Speaking;
        Effect::Speak(text)
    }

    /// Speaks what is left of a finished reply.
    fn say(&mut self, reply: &str) -> Vec<Effect> {
        if !self.can_speak {
            let mut out = Vec::new();
            if !std::mem::replace(&mut self.told_silent, true) {
                out.push(Effect::Notify(Notice::NoSpeech));
            }
            out.extend(self.listen());
            return out;
        }
        let rest = self.untold(reply);
        if self.voiceless || speakable(&rest).is_empty() {
            return self.listen();
        }
        vec![self.begin_speaking(rest), Effect::SpeakEnd]
    }

    /// The loudspeakers are saying `text`. The first call may be empty: sound has started.
    pub(crate) fn heard(&mut self, text: &str) {
        self.playing = self.speaking;
        if self.speaking && !text.is_empty() {
            self.heard.push_str(text);
            self.heard.push(' ');
            let extra = self.heard.len().saturating_sub(HEARD_BYTES);
            self.heard.drain(..self.heard.ceil_char_boundary(extra));
        }
    }

    pub(crate) fn playback_ended(&mut self, out: Result<(), String>) -> Vec<Effect> {
        if self.ended || !self.speaking {
            return Vec::new();
        }
        self.stop_speaking();
        let mut effects = Vec::new();
        if let Err(err) = out {
            self.voiceless = true;
            effects.push(Effect::Notify(Notice::Playback(err)));
        }
        effects.extend(self.listen());
        effects
    }
}

/// Updates the silence clock of `take` and returns how long it has been quiet.
fn quiet_for(take: &mut Take, reading: Reading, now: u64) -> u64 {
    if reading.is_speech() {
        take.quiet_since = None;
        return 0;
    }
    let from = if take.heard_at.is_some() {
        now
    } else {
        take.started
    };
    now - *take.quiet_since.get_or_insert(from)
}

#[cfg(test)]
#[path = "voice_loop_tests.rs"]
mod tests;
