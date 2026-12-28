//! What a call does with what is said: which words become a Hermes turn, when its answer is read out,
//! and which card the user's words answer. Desktop `hooks/use-voice-live-conversation.ts`.
//!
//! It follows the shown chat through [`Call::tick`] and leaves work in [`Call::take`].

use super::captions::{Captions, Line};
use super::cards::{self, Answer, Card, Kind as CardKind, answer};
use super::floor::{Cadence, Floor};
use super::reply::{Ledger, cap, sentences, unheard};
use super::words::{self, answered_by_voice, is_status_question, request_key};
use super::{Action, Event, Fragment, Ms, Speaker, Transcript, progress};
use crate::speech_text::speakable;
use crate::voice_text::StopPhrases;

const SUBMIT_GRACE_MS: Ms = 15_000;
const IDLE_MS: Ms = 1_500;
/// A redirect ends the turn and starts it again.
const STEERED_IDLE_MS: Ms = 4_000;
const UTTERANCE_MS: Ms = 1_500;
/// "Stop. Actually, ..." is an interruption, not the end of the call.
const STOP_MORE_MS: Ms = 1_500;
const NOTE_HOLD_MS: Ms = 2_500;
const FINISHED_HOLD_MS: Ms = 2_000;
/// Wait after playback stops before treating a transcript as a fresh answer to a card.
const ECHO_GUARD_MS: Ms = 600;
/// How long an exact copy of the voice's own previous turn is ignored as a permission answer.
const VOICE_ECHO_MATCH_MS: Ms = 5_000;
/// A call left completely silent with no running task ends instead of staying open and billing.
const IDLE_CALL_MS: Ms = 5 * 60_000;
const UNREACHABLE: &str = "Sorry, I could not reach Hermes for that request.";

/// What a new request does to a turn that is still running (`display.busy_input_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Busy {
    #[default]
    Interrupt,
    Steer,
    Queue,
}

/// The shown chat now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chat {
    pub busy: bool,
    /// Everything Hermes wrote since the request.
    pub reply: Option<String>,
    /// The user stopped the turn.
    pub stopped: bool,
    pub note: Option<String>,
    pub card: Option<Card>,
    pub last_row: Option<u64>,
}

/// Work for the window that owns the call.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Speak(String),
    Think(String),
    Progress(Option<String>),
    WrapUp {
        answer: String,
        more_items: usize,
    },
    DropReply,
    /// Send a message. `context` is for the model only. Answer with [`Call::submitted`].
    Submit {
        text: String,
        context: String,
    },
    /// Change the running turn. `redirect`: end its answer and start again. Answer with
    /// [`Call::steered`].
    Steer {
        text: String,
        redirect: bool,
    },
    Interrupt,
    /// Drop what waits for its turn.
    CancelQueued,
    /// The answer was dealt with: the next one starts after it.
    ReplyTaken,
    Card {
        key: String,
        answer: Answer,
    },
    Line(Line),
    Error(String),
    /// The user said the word that ends the call.
    HangUp,
    /// The call was left silent with no running task for [`IDLE_CALL_MS`].
    IdleTimeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Listening,
    Thinking,
    Speaking,
}

/// The request whose answer the call waits for.
#[derive(Debug)]
struct Task {
    key: Option<String>,
    since: Ms,
    /// Its turn was seen at work.
    seen: bool,
    /// The turn it replaced still runs.
    behind: bool,
    idle_since: Option<Ms>,
    idle_for: Ms,
    noted: Option<String>,
    done_noted: bool,
}

#[derive(Debug)]
struct Steering {
    text: String,
    context: String,
    key: Option<String>,
}

/// The card that was queued to be read aloud, and when an answer to it may begin.
#[derive(Debug)]
struct Asked {
    key: String,
    speaking_seen: bool,
    ready_at: Option<Ms>,
}

#[derive(Debug, Default)]
pub struct Call {
    out: Vec<Do>,
    stop: StopPhrases,
    busy: Busy,
    transcript: Transcript,
    captions: Captions,
    floor: Floor,
    cadence: Cadence,
    ledger: Ledger,
    chat: Chat,
    task: Option<Task>,
    queued: Vec<Option<String>>,
    steering: Option<Steering>,
    had_task: bool,
    /// The answer is being read: more of it follows without waiting for silence.
    flowing: bool,
    /// The user's last fragment that was dealt with, and where that stood before the captions last
    /// took words as answered by the voice.
    through: u64,
    before_captions: Option<u64>,
    utterance: String,
    utterance_ends: Option<Ms>,
    utterance_eligible: bool,
    hang_up_at: Option<Ms>,
    /// A hand-off that said nothing but "stop", until more words came or not.
    stop_request: Option<(Ms, u64, Action, Option<String>)>,
    asked: Option<Asked>,
    answered: Option<String>,
    last_voice_end: Option<Ms>,
    last_voice_text: String,
    user_speaking: bool,
    last_user_start: Option<Ms>,
    last_user_start_used: bool,
    last_activity: Ms,
    activity_started: bool,
    finished: Option<(Ms, Option<String>)>,
}

impl Call {
    pub fn new(stop: StopPhrases, busy: Busy) -> Self {
        Self {
            stop,
            busy,
            ..Self::default()
        }
    }

    /// The words that end the call, once the settings are read.
    pub fn set_stop(&mut self, stop: StopPhrases) {
        self.stop = stop;
    }

    pub fn take(&mut self) -> Vec<Do> {
        let lines = self.captions.take_lines().into_iter().map(Do::Line);
        let mut out: Vec<Do> = lines.collect();
        out.append(&mut self.out);
        out
    }

    pub fn status(&self) -> Status {
        if self.floor.voice() {
            Status::Speaking
        } else if self.task.is_some() || !self.queued.is_empty() {
            Status::Thinking
        } else {
            Status::Listening
        }
    }

    /// The user's words that are not in the chat yet.
    pub fn interim(&self) -> String {
        self.captions.interim()
    }

    fn touch(&mut self, now: Ms) {
        self.activity_started = true;
        self.last_activity = now;
    }

    fn clear_utterance(&mut self) {
        self.utterance.clear();
        self.utterance_ends = None;
        self.utterance_eligible = false;
    }

    fn clear_card_state(&mut self) {
        self.asked = None;
        self.answered = None;
        self.utterance_eligible = false;
    }

    fn card_ready(&self, at: Ms) -> bool {
        let (Some(card), Some(asked)) = (&self.chat.card, &self.asked) else {
            return false;
        };
        if asked.key != card.key || self.answered.as_ref() == Some(&card.key) {
            return false;
        }
        let Some(ready_at) = asked.ready_at else {
            return false;
        };
        at >= ready_at
            && !self.floor.voice()
            && self
                .last_voice_end
                .is_none_or(|ended| at >= ended + ECHO_GUARD_MS)
    }

    pub fn event(&mut self, event: Event, now: Ms) {
        if !self.activity_started {
            self.touch(now);
        }
        match event {
            Event::Said(fragment) => self.said(fragment, now),
            Event::Cut { item, heard } => self.captions.cut(&item, &heard),
            Event::Hearing(text) => self.captions.hearing(text),
            Event::UserSpeaking(speaking) => {
                self.touch(now);
                self.floor.user_speaking(speaking, now);
                let began = speaking && !self.user_speaking;
                self.user_speaking = speaking;
                if began {
                    self.last_user_start = Some(now);
                    self.last_user_start_used = false;
                }
                if speaking {
                    self.flowing = false;
                    self.tell_finished();
                }
            }
            Event::Speaking(speaking) => {
                self.touch(now);
                self.floor.voice_speaking(speaking, now);
                if speaking {
                    self.last_voice_text.clear();
                    self.utterance_eligible = false;
                    if let Some(asked) = &mut self.asked {
                        asked.speaking_seen = true;
                    }
                } else {
                    self.last_voice_end = Some(now);
                    if let Some(asked) = &mut self.asked
                        && asked.speaking_seen
                        && asked.ready_at.is_none()
                    {
                        asked.ready_at = Some(now + ECHO_GUARD_MS);
                        self.clear_utterance();
                    }
                }
            }
            Event::Handoff {
                action,
                request,
                settled,
            } => self.handoff(action, request, settled, now),
            Event::Error(text) => self.out.push(Do::Error(text)),
            Event::Reconnected => {
                self.clear_card_state();
                self.user_speaking = false;
                self.last_user_start = None;
                self.last_user_start_used = true;
                self.clear_utterance();
            }
        }
        self.after_captions();
    }

    /// The call is over: what was said last still goes into the chat.
    pub fn over(&mut self, now: Ms) {
        self.captions.flush(now);
    }

    /// The chat's own Stop ended the turn.
    pub fn stopped_by_hand(&mut self) {
        self.steering = None;
        self.stop_request = None;
        if !std::mem::take(&mut self.queued).is_empty() {
            self.out.push(Do::CancelQueued);
        }
    }

    fn said(&mut self, fragment: Fragment, now: Ms) {
        self.touch(now);
        let fragment = self.transcript.push(fragment);
        self.captions.said(&fragment, now);
        if fragment.speaker == Speaker::Voice {
            if self.last_voice_text.len() < 256 {
                self.last_voice_text.push_str(&fragment.text);
            }
            return;
        }
        let start_ok = match self.last_user_start.filter(|_| !self.last_user_start_used) {
            Some(started) => self.card_ready(started),
            None => true,
        };
        if !self.user_speaking {
            self.last_user_start_used = true;
        }
        let fresh_ok = self.card_ready(now) && start_ok;
        if self.utterance.is_empty() {
            self.utterance_eligible = fresh_ok;
        } else {
            self.utterance_eligible &= fresh_ok;
        }
        self.floor.user_heard(now);
        self.flowing = false;
        self.tell_finished();
        self.utterance.push_str(&fragment.text);
        self.utterance_ends = Some(now + UTTERANCE_MS);
        self.hang_up_at = None;
    }

    /// Small talk the voice answered is never part of a later request.
    fn after_captions(&mut self) {
        for filed in self.captions.take_filed() {
            if filed > self.through && answered_by_voice(&self.transcript.window(), filed) {
                self.before_captions = Some(self.through);
                self.through = filed;
            }
        }
    }

    /// Whether the words answered the card that finished being read out.
    fn answers_card(&mut self, text: &str, now: Ms) -> bool {
        if !self.card_ready(now) {
            return false;
        }
        let Some(card) = &self.chat.card else {
            return false;
        };
        if card.kind == CardKind::Permission
            && self
                .last_voice_end
                .is_some_and(|ended| now <= ended + VOICE_ECHO_MATCH_MS)
        {
            let said = cards::normalized(text);
            if !said.is_empty() && said == cards::normalized(&self.last_voice_text) {
                return false;
            }
        }
        let Some(answer) = answer(card, text) else {
            return false;
        };
        let key = card.key.clone();
        self.answered = Some(key.clone());
        self.out.push(Do::Card { key, answer });
        true
    }

    /// The card could not be answered, so the user's next words may.
    pub fn card_refused(&mut self) {
        self.answered = None;
    }

    fn handoff(&mut self, action: Action, wanted: Option<String>, settled: bool, now: Ms) {
        self.touch(now);
        let window = self.transcript.window();
        let taken = self.before_captions.take();
        let mut from = self.through;
        let mut heard = words::request(&window, from);
        if let Some(before) = taken.filter(|_| heard.prompt.is_empty()) {
            from = before;
            heard = words::request(&window, from);
        }
        if action == Action::Cancel {
            self.through = heard.through;
            return self.cancel();
        }
        // These words answered a card or were a request already.
        let nothing_new = heard.prompt.is_empty() && self.answered.is_some() && settled;
        // The chat shows the user's words; the voice's version of them only reaches the model.
        let own = if settled {
            heard.prompt.clone()
        } else {
            String::new()
        };
        let wanted_text = wanted.clone().unwrap_or_default();
        let text = if own.is_empty() && !wanted_text.is_empty() {
            wanted_text.clone()
        } else {
            heard.prompt.clone()
        };
        let text = self.without_status(text);
        if nothing_new || text.is_empty() || (self.had_task && is_status_question(&text)) {
            self.through = heard.through;
            return;
        }
        let speaking = self.floor.voice();
        self.captions.delegated(now, speaking);
        // Provider tool calls never answer a card directly or bypass utterance settle.
        if let Some(card) = &self.chat.card {
            let pending = self.utterance_ends.is_some()
                && self.asked.as_ref().is_some_and(|a| a.key == card.key)
                && answer(card, &self.utterance).is_some();
            if pending {
                return;
            }
            if heard.prompt.is_empty() && answer(card, &text).is_some() {
                self.through = heard.through;
                return;
            }
        }
        if self.stop.matches(&text) {
            self.stop_request = Some((now + UTTERANCE_MS, from, action, wanted));
            return;
        }
        self.through = heard.through;
        let mut context = heard.context;
        if !own.is_empty() && !wanted_text.is_empty() && wanted_text != own {
            context.push_str("\nVoice assistant's restatement of the request: ");
            context.push_str(&wanted_text);
        }
        self.request(action, text, context, wanted.as_deref(), now);
    }

    fn without_status(&self, text: String) -> String {
        if !self.had_task {
            return text;
        }
        let rest = words::without_status_questions(&text);
        if rest.is_empty() { text } else { rest }
    }

    fn cancel(&mut self) {
        if self.task.is_some() && self.chat.busy {
            self.out.push(Do::Interrupt);
        }
        self.stopped_by_hand();
        self.task = None;
        self.flowing = false;
        self.clear_card_state();
        self.forget_reply();
        self.out.push(Do::ReplyTaken);
    }

    fn forget_reply(&mut self) {
        self.ledger.clear();
        self.out.push(Do::DropReply);
    }

    fn request(
        &mut self,
        action: Action,
        text: String,
        context: String,
        wanted: Option<&str>,
        now: Ms,
    ) {
        let key = request_key(wanted);
        // Gemini can hand the same request over twice, a second apart.
        let running = self.task.as_ref().is_some_and(|t| t.key == key);
        if action == Action::Ask && key.is_some() && (running || self.queued.contains(&key)) {
            return;
        }
        let joins = self.busy == Busy::Steer && self.task.is_some();
        if self.chat.busy && (action == Action::Steer || joins) {
            let redirect = action == Action::Steer;
            if let Some(task) = self.task.as_mut() {
                task.idle_for = STEERED_IDLE_MS;
                task.idle_since = None;
                if !redirect {
                    task.key.clone_from(&key);
                }
            }
            self.forget_reply();
            self.steering = Some(Steering {
                text: text.clone(),
                context,
                key,
            });
            self.out.push(Do::Steer { text, redirect });
            return;
        }
        self.submit(text, context, key, now);
    }

    /// Whether the running turn took the change. If not, it becomes a request of its own.
    pub fn steered(&mut self, accepted: bool, now: Ms) {
        if let Some(s) = self.steering.take().filter(|_| !accepted) {
            self.submit(s.text, s.context, s.key, now);
        }
    }

    fn submit(&mut self, text: String, mut context: String, key: Option<String>, now: Ms) {
        let unsaid = self.unsaid_answer();
        if !unsaid.is_empty() {
            context.push('\n');
            context.push_str(&unheard(&unsaid));
        }
        self.had_task = true;
        self.floor.user_heard(now);
        let waits = self.chat.busy || self.task.is_some() || !self.queued.is_empty();
        if self.busy != Busy::Interrupt && waits {
            self.queued.push(key);
            self.out.push(Do::Submit { text, context });
            return;
        }
        let behind = self.chat.busy;
        if behind {
            self.out.push(Do::Interrupt);
        }
        self.forget_reply();
        self.begin(key, behind, now);
        self.out.push(Do::ReplyTaken);
        self.out.push(Do::Submit { text, context });
    }

    fn begin(&mut self, key: Option<String>, behind: bool, now: Ms) {
        self.cadence = Cadence::default();
        self.flowing = false;
        self.finished = None;
        self.chat.reply = None;
        self.task = Some(Task {
            key,
            since: now,
            seen: false,
            behind,
            idle_since: None,
            idle_for: IDLE_MS,
            noted: None,
            done_noted: false,
        });
    }

    /// Whether the message of the last [`Do::Submit`] was taken.
    pub fn submitted(&mut self, accepted: bool) {
        if accepted {
            return;
        }
        if self.queued.pop().is_none() {
            self.task = None;
        }
        self.out.push(Do::Speak(UNREACHABLE.to_owned()));
    }

    /// Sentences of a finished answer that were not read out.
    fn unsaid_answer(&self) -> Vec<String> {
        let reply = self.chat.reply.as_deref();
        let done = self.task.is_some() && !self.chat.busy && !self.chat.stopped;
        reply.filter(|_| done).map_or_else(Vec::new, |reply| {
            self.ledger.unsaid(sentences(reply, true, true))
        })
    }

    /// Goes on with what waits. `chat` is read afresh every time.
    pub fn tick(&mut self, chat: Chat, now: Ms) {
        if !self.activity_started {
            self.touch(now);
        }
        if self
            .asked
            .as_ref()
            .is_some_and(|a| chat.card.as_ref().map(|c| &c.key) != Some(&a.key))
        {
            self.clear_card_state();
            self.touch(now);
        }
        self.captions.after = chat.last_row;
        self.chat = chat;
        self.captions.tick(now, self.floor.voice());
        self.after_captions();
        if self.utterance_ends.is_some_and(|at| now >= at) && !self.floor.user_talks(now) {
            self.utterance_ends = None;
            let eligible = std::mem::take(&mut self.utterance_eligible);
            let said = std::mem::take(&mut self.utterance);
            if eligible && self.answers_card(&said, now) {
                self.through = words::request(&self.transcript.window(), self.through).through;
                self.captions.delegated(now, self.floor.voice());
            } else if self.stop.matches(&said) {
                self.hang_up_at = Some(now + STOP_MORE_MS);
            }
        }
        if self.hang_up_at.is_some_and(|at| now >= at) {
            self.hang_up_at = None;
            self.out.push(Do::HangUp);
            return;
        }
        if let Some((at, from, action, wanted)) = self.stop_request.take() {
            if now < at {
                self.stop_request = Some((at, from, action, wanted));
            } else {
                let heard = words::request(&self.transcript.window(), from);
                self.through = heard.through;
                if heard.prompt.is_empty() || self.stop.matches(&heard.prompt) {
                    self.out.push(Do::HangUp);
                    return;
                }
                self.request(action, heard.prompt, heard.context, wanted.as_deref(), now);
                return;
            }
        }
        if self
            .finished
            .as_ref()
            .is_some_and(|(at, _)| now >= at + FINISHED_HOLD_MS && self.floor.free(now))
        {
            self.tell_finished();
        }
        if self.task.is_none() && self.chat.busy && !self.queued.is_empty() {
            let key = self.queued.remove(0);
            self.ledger.clear();
            self.begin(key, false, now);
        }
        self.follow(now);
        let working = (self.task.is_some() || !self.queued.is_empty())
            && self.chat.busy
            && self.chat.card.is_none();
        if working || self.floor.voice() || self.floor.user_talks(now) {
            self.touch(now);
        } else if now >= self.last_activity + IDLE_CALL_MS {
            self.out.push(Do::IdleTimeout);
        }
    }

    fn tell_finished(&mut self) {
        if let Some((_, result)) = self.finished.take()
            && self.task.is_none()
        {
            self.out
                .push(Do::Think(progress::finished(result.as_deref(), true)));
        }
    }

    fn follow(&mut self, now: Ms) {
        let Some(task) = self.task.as_mut() else {
            return;
        };
        let busy = self.chat.busy;
        if busy {
            if task.behind {
                return;
            }
            task.seen = true;
            task.idle_since = None;
        } else {
            task.behind = false;
            task.idle_since.get_or_insert(now);
        }
        let idle = task.idle_since.is_some_and(|at| now >= at + task.idle_for);
        if busy && now >= task.since + NOTE_HOLD_MS && self.chat.note != task.noted {
            task.noted.clone_from(&self.chat.note);
            self.out.extend(self.chat.note.clone().map(Do::Think));
        }
        if let Some(card) = &self.chat.card
            && self.asked.as_ref().map(|a| &a.key) != Some(&card.key)
            && self.floor.free(now)
        {
            self.asked = Some(Asked {
                key: card.key.clone(),
                speaking_seen: false,
                ready_at: None,
            });
            self.utterance.clear();
            self.utterance_ends = None;
            self.utterance_eligible = false;
            self.before_captions = None;
            self.through = words::request(&self.transcript.window(), self.through).through;
            self.activity_started = true;
            self.last_activity = now;
            self.out.push(Do::Speak(card.say.clone()));
        }
        let note = self.chat.note.as_deref();
        let silent = self.chat.reply.is_none() && self.chat.card.is_none();
        let quiet = self.floor.quiet_for(now).min(now - task.since);
        if silent && busy && self.ledger.is_empty() && self.cadence.due(now, quiet, note) {
            self.cadence.said(now, note);
            self.out.push(Do::Progress(note.map(str::to_owned)));
        }
        if self.chat.reply.is_some() {
            self.read_out(idle, now);
        } else if idle && (task.seen || now >= task.since + SUBMIT_GRACE_MS) {
            let silent = self.ledger.is_empty().then_some((now, None));
            self.settle(silent);
        }
    }

    fn settle(&mut self, finished: Option<(Ms, Option<String>)>) {
        self.task = None;
        self.clear_card_state();
        self.ledger.clear();
        self.finished = finished;
        self.out.push(Do::ReplyTaken);
    }

    /// Says what of the answer is new, once nobody speaks.
    fn read_out(&mut self, idle: bool, now: Ms) {
        let whole = self.chat.reply.clone().unwrap_or_default();
        let done = !self.chat.busy;
        let Some(task) = self.task.as_mut().filter(|_| !whole.is_empty()) else {
            return;
        };
        task.seen = true;
        if self.chat.stopped {
            self.out.push(Do::DropReply);
            return self.settle(Some((now, None)));
        }
        if done && !std::mem::replace(&mut task.done_noted, true) {
            let note = progress::finished(Some(&whole), false);
            self.out.push(Do::Think(note));
        }
        let capped = cap(&whole, !done);
        let said = sentences(&capped.text, done || capped.cut, idle || capped.cut);
        let unsaid = self.ledger.unsaid(said);
        let may = if self.flowing {
            !self.floor.user_talks(now)
        } else {
            self.floor.free(now)
        };
        if !unsaid.is_empty() && may {
            self.out.push(Do::Speak(unsaid.join(" ")));
            self.ledger.mark(&unsaid);
            self.flowing = true;
        }
        let waits = !may && (!unsaid.is_empty() || capped.cut);
        if !done || !idle || waits {
            return;
        }
        if !capped.ask.is_empty() {
            self.out.push(Do::Speak(capped.closing()));
        } else if capped.cut {
            self.out.push(Do::WrapUp {
                answer: speakable(&whole),
                more_items: capped.more_items,
            });
        }
        self.settle(Some((now, Some(whole))));
    }
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
